//! Game store library toggles, library path management, and global Steam account labels.

use super::SettingsEffects;
use crate::app::SaveVaultApp;
use crate::models::{Platform, Provider, ProviderLibraryConfig};
use crate::providers::default_library_paths;
use crate::steam_accounts::{SteamAccountId, display_name_of, gather_steam_accounts};
use crate::sync_engine::human_bytes;
use crate::ui::{
    ActionButton, Badge, BadgeStyle, ButtonState, CardHeader, Disclosure,
    DisclosureState, JizihubPalette, Noun, TrailingActionRow, UiDensity, panel_frame,
    plural,
};
use eframe::egui;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreToggleState {
    Enabled,
    Disabled,
}

impl From<bool> for StoreToggleState {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

struct ProviderTotals {
    active_tracked: usize,
    live_bytes: u64,
    vault_bytes: Option<u64>,
}

impl ProviderTotals {
    fn from_stats(stats: &HashMap<Provider, ProviderStorageSummary>) -> Self {
        let mut active_tracked = 0usize;
        let mut live_bytes = 0u64;
        let mut vault_bytes = 0u64;
        let mut has_vault = false;
        for s in stats.values() {
            active_tracked += s.active_tracked;
            live_bytes = live_bytes.saturating_add(s.live_bytes);
            vault_bytes = vault_bytes.saturating_add(s.vault_bytes);
            has_vault |= s.has_vault_stats;
        }
        Self {
            active_tracked,
            live_bytes,
            vault_bytes: has_vault.then_some(vault_bytes),
        }
    }

    fn format_summary(&self) -> Option<String> {
        let vault_total = self.vault_bytes.unwrap_or(0);
        if self.active_tracked == 0 && vault_total == 0 {
            return None;
        }
        let mut parts = Vec::new();
        if self.active_tracked > 0 {
            parts.push(format!("{} tracked", self.active_tracked));
            parts.push(format!("{} live", human_bytes(self.live_bytes)));
        }
        if let Some(vault) = self.vault_bytes
            && (vault > 0 || self.active_tracked > 0)
        {
            parts.push(format!("{} vault", human_bytes(vault)));
        }
        Some(parts.join(" · "))
    }
}

impl SaveVaultApp {
    pub(super) fn render_settings_stores(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> SettingsEffects {
        let mut effects = SettingsEffects::default();
        let density = UiDensity::from_width(ui.available_width());
        self.render_game_stores(ui, pal);
        ui.add_space(density.section_gap);
        if self.render_steam_accounts(ui, pal) {
            effects.changed = true;
        }
        effects
    }

    /// One switch per game store. Off stops finding its games and pauses the tracked ones.
    fn render_game_stores(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let platform = Platform::current();
        let provider_stats = self.gather_provider_stats();
        let grand_summary =
            ProviderTotals::from_stats(&provider_stats).format_summary();
        let (active_indices, missing_indices) =
            partition_store_indices(&self.config.provider_libraries, &provider_stats);
        let is_busy = self.busy;
        let mut find_clicked = false;
        let mut toggled: Option<(Provider, StoreToggleState)> = None;
        let mut folders_changed = false;

        let density = UiDensity::from_width(ui.available_width());
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            render_stores_card_header(
                ui,
                pal,
                grand_summary.as_deref(),
                ButtonState::from(!is_busy),
                &mut find_clicked,
            );
            ui.label(
                egui::RichText::new(
                    "Turn a store off to stop looking for its games. Games already tracked from it are paused: kept, not backed up automatically until you turn it back on.",
                )
                .color(pal.text_2),
            );
            ui.add_space(6.0);
            ui.separator();

            self.render_store_groups(
                ui,
                pal,
                StoreGroupsView {
                    active_indices: &active_indices,
                    missing_indices: &missing_indices,
                    stats: &provider_stats,
                    platform,
                    toggled: &mut toggled,
                    folders_changed: &mut folders_changed,
                },
            );

            if let Some(total) = &grand_summary {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(format!("Tracked total: {total}"))
                        .monospace()
                        .small()
                        .color(pal.text_2),
                );
            }
        });

        if find_clicked {
            self.scan_libraries_into_config();
        }
        if let Some((provider, state)) = toggled {
            let total_here = provider_stats.get(&provider).map_or(0, |s| s.total_games);
            self.announce_store_toggle(provider, state, total_here);
        }
        if toggled.is_some() || folders_changed {
            self.discovered_steam_accounts =
                gather_steam_accounts(&self.config.provider_libraries);
            self.persist_config();
        }
    }

    fn render_store_groups(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        view: StoreGroupsView<'_>,
    ) {
        if view.active_indices.is_empty() {
            ui.small(
                egui::RichText::new(
                    "No detected stores with existing library folders or tracked games yet.",
                )
                .color(pal.text_3),
            );
        } else {
            let mut grid = StoreSwitchGrid {
                id_salt: "game_store_switches_active",
                libraries: &mut self.config.provider_libraries,
                indices: view.active_indices,
                stats_map: view.stats,
                platform: view.platform,
                toggled: view.toggled,
            };
            grid.show(ui, pal);
        }

        if !view.missing_indices.is_empty() {
            ui.add_space(6.0);
            let title = format!(
                "Other stores ({} not found on this PC)",
                view.missing_indices.len()
            );
            Disclosure::new("other_stores_not_found", &title)
                .default_state(DisclosureState::Collapsed)
                .show(ui, pal, |ui| {
                    let mut grid = StoreSwitchGrid {
                        id_salt: "game_store_switches_missing",
                        libraries: &mut self.config.provider_libraries,
                        indices: view.missing_indices,
                        stats_map: view.stats,
                        platform: view.platform,
                        toggled: view.toggled,
                    };
                    grid.show(ui, pal);
                });
        }

        ui.add_space(6.0);
        Disclosure::new("store_folders", "Folders for each store")
            .default_state(DisclosureState::Collapsed)
            .show(ui, pal, |ui| {
                for library in &mut self.config.provider_libraries {
                    ui.strong(library.provider.display_name());
                    *view.folders_changed |=
                        render_library_folders(ui, pal, library, view.platform);
                    ui.add_space(6.0);
                }
            });
    }

    /// Labels for Steam accounts, used by every multi-account game. Returns `true` if config changed.
    fn render_steam_accounts(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> bool {
        let accounts = self.gather_known_accounts();
        let mut changed = false;
        let account_noun = Noun::new("account", "accounts");
        let badge_text =
            (!accounts.is_empty()).then(|| plural(accounts.len(), account_noun));

        panel_frame(pal, UiDensity::from_width(ui.available_width())).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut header = CardHeader::new("Steam Accounts").subtitle(
                "Label Steam account IDs globally (accepts 32-bit Account IDs or 17-digit SteamID64s). Labels apply across every multi-account or family-shared Steam game.",
            );
            if let Some(badge) = badge_text.as_deref() {
                header = header.badge(badge, BadgeStyle::Subtle);
            }
            header.show(ui, pal);
            ui.separator();
            ui.add_space(4.0);
            if accounts.is_empty() {
                ui.small(
                    egui::RichText::new(
                        "No Steam accounts discovered yet. Add an ID below or click Find games now.",
                    )
                    .color(pal.text_3),
                );
            } else {
                changed |= self.render_account_label_rows(ui, pal, &accounts);
            }
            ui.add_space(8.0);
            changed |= self.render_add_account_label(ui, pal);
        });
        changed
    }

    /// Accounts found on this PC, labelled by the user, or owning a game's save folder.
    fn gather_known_accounts(&self) -> BTreeSet<SteamAccountId> {
        let discovered = self
            .discovered_steam_accounts
            .iter()
            .map(|a| a.account.clone());
        let labelled = self.config.steam_account_labels.keys().cloned();
        let in_games = self
            .config
            .games
            .iter()
            .flat_map(|g| g.steam_account_roots())
            .map(|r| r.account);
        discovered.chain(labelled).chain(in_games).collect()
    }

    fn render_account_label_rows(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        accounts: &BTreeSet<SteamAccountId>,
    ) -> bool {
        let mut changed = false;
        let label_w = steam_label_input_width(ui.available_width());
        egui::Grid::new("steam_account_labels_grid")
            .num_columns(3)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                for account in accounts {
                    match self.render_account_label_row(ui, pal, account, label_w) {
                        LabelEdit::Unchanged => {}
                        LabelEdit::Saved(label) => {
                            self.config.set_steam_account_label(account, &label);
                            changed = true;
                        }
                        LabelEdit::Cleared => {
                            self.config.set_steam_account_label(account, "");
                            self.steam_account_drafts.remove(account);
                            changed = true;
                        }
                    }
                    ui.end_row();
                }
            });
        changed
    }

    fn render_account_label_row(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        account: &SteamAccountId,
        label_w: f32,
    ) -> LabelEdit {
        let persona = display_name_of(&self.discovered_steam_accounts, account)
            .map(str::to_string);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(account.as_str()).monospace())
                .on_hover_text(format!("SteamID64: {}", account.steam_id64()));
            if let Some(persona) = &persona {
                Badge::subtle(persona).show(ui, pal);
            }
        });
        let saved_label = self
            .config
            .steam_account_label(account)
            .unwrap_or_default()
            .to_string();
        let draft = self
            .steam_account_drafts
            .entry(account.clone())
            .or_insert(saved_label);
        let row_h = ui.spacing().interact_size.y;
        let response = ui.add_sized(
            egui::vec2(label_w, row_h),
            egui::TextEdit::singleline(draft)
                .hint_text("e.g. Alice, Kids, My Main")
                .desired_width(label_w),
        );
        let edit = if (response.changed() && !draft.trim().is_empty())
            || response.lost_focus()
        {
            LabelEdit::Saved(draft.clone())
        } else {
            LabelEdit::Unchanged
        };
        let has_label = self.config.steam_account_label(account).is_some();
        if has_label && ui.small_button("Clear").clicked() {
            return LabelEdit::Cleared;
        }
        edit
    }

    fn render_add_account_label(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> bool {
        let mut saved = false;
        let account = SteamAccountId::parse(&self.new_steam_account_id);
        let row_h = ui.spacing().interact_size.y;
        let add_id_w = 200.0_f32.min(ui.available_width());
        let add_label_w = steam_label_input_width(ui.available_width())
            .min(260.0)
            .min(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label("Add account ID:");
            ui.add_sized(
                egui::vec2(add_id_w, row_h),
                egui::TextEdit::singleline(&mut self.new_steam_account_id)
                    .hint_text("Account ID or SteamID64")
                    .desired_width(add_id_w),
            );
            ui.add_sized(
                egui::vec2(add_label_w, row_h),
                egui::TextEdit::singleline(&mut self.new_steam_account_label)
                    .hint_text("Label")
                    .desired_width(add_label_w),
            );
            let can_add =
                account.is_some() && !self.new_steam_account_label.trim().is_empty();
            if ui
                .add_enabled(can_add, egui::Button::new("Save label"))
                .clicked()
                && let Some(account) = &account
            {
                let label = self.new_steam_account_label.trim().to_string();
                self.config.set_steam_account_label(account, &label);
                self.steam_account_drafts.insert(account.clone(), label);
                self.new_steam_account_id.clear();
                self.new_steam_account_label.clear();
                saved = true;
            }
        });
        if !self.new_steam_account_id.trim().is_empty() && account.is_none() {
            ui.small(
                egui::RichText::new(
                    "Enter a positive Steam3 Account ID or 17-digit SteamID64.",
                )
                .color(pal.warn_fg),
            );
        }
        saved
    }

    fn gather_provider_stats(&self) -> HashMap<Provider, ProviderStorageSummary> {
        let mut stats: HashMap<Provider, ProviderStorageSummary> = HashMap::new();
        for game in &self.config.games {
            let entry = stats.entry(game.provider).or_default();
            entry.total_games += 1;
            if self.is_tracking_enabled(game) {
                entry.active_tracked += 1;
                if let Some(live) = self.live_states.get(&game.id) {
                    entry.live_bytes = entry.live_bytes.saturating_add(live.bytes);
                }
            }
            if let Some(st) = self.storage_stats.get(&game.id) {
                entry.vault_bytes = entry.vault_bytes.saturating_add(st.vault_bytes());
            }
            if self.storage_stats_loaded {
                entry.has_vault_stats = true;
            }
        }
        stats
    }

    fn announce_store_toggle(
        &mut self,
        provider: Provider,
        state: StoreToggleState,
        tracked: usize,
    ) {
        let name = provider.display_name();
        let games_word = plural(tracked, Noun::GAME);
        let message = match (state, tracked) {
            (StoreToggleState::Enabled, 0) => {
                format!("{name} turned on. Use Find games now to look for its games.")
            }
            (StoreToggleState::Enabled, _) => {
                format!("{name} turned on: its {games_word} are backed up again.")
            }
            (StoreToggleState::Disabled, 0) => format!("{name} turned off."),
            (StoreToggleState::Disabled, _) => format!(
                "{name} turned off: {tracked} tracked paused (kept, not deleted)."
            ),
        };
        self.set_status(message);
    }
}

struct StoreGroupsView<'a> {
    active_indices: &'a [usize],
    missing_indices: &'a [usize],
    stats: &'a HashMap<Provider, ProviderStorageSummary>,
    platform: Platform,
    toggled: &'a mut Option<(Provider, StoreToggleState)>,
    folders_changed: &'a mut bool,
}

fn partition_store_indices(
    libraries: &[ProviderLibraryConfig],
    stats: &HashMap<Provider, ProviderStorageSummary>,
) -> (Vec<usize>, Vec<usize>) {
    let mut active = Vec::new();
    let mut missing = Vec::new();
    for (idx, library) in libraries.iter().enumerate() {
        let entry = stats.get(&library.provider).copied().unwrap_or_default();
        let found_folders = library.library_paths.iter().filter(|p| p.exists()).count();
        if entry.total_games > 0 || found_folders > 0 {
            active.push(idx);
        } else {
            missing.push(idx);
        }
    }
    (active, missing)
}

fn render_stores_card_header(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    grand_summary: Option<&str>,
    scan_state: ButtonState,
    find_clicked: &mut bool,
) {
    egui::Sides::new().shrink_left().show(
        ui,
        |ui| {
            CardHeader::new("Game Stores").show(ui, pal);
        },
        |ui| {
            if ActionButton::secondary("Find games now")
                .state(scan_state)
                .show(ui, pal)
                .clicked()
            {
                *find_clicked = true;
            }
            if let Some(summary) = grand_summary {
                ui.label(
                    egui::RichText::new(summary)
                        .monospace()
                        .small()
                        .color(pal.text_3),
                );
            }
        },
    );
}

struct StoreSwitchGrid<'a> {
    id_salt: &'a str,
    libraries: &'a mut [ProviderLibraryConfig],
    indices: &'a [usize],
    stats_map: &'a HashMap<Provider, ProviderStorageSummary>,
    platform: Platform,
    toggled: &'a mut Option<(Provider, StoreToggleState)>,
}

impl StoreSwitchGrid<'_> {
    fn show(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        egui::Grid::new(self.id_salt)
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                for &idx in self.indices {
                    let library = &mut self.libraries[idx];
                    let stats = self
                        .stats_map
                        .get(&library.provider)
                        .copied()
                        .unwrap_or_default();
                    let mut row = StoreGridRow {
                        library,
                        stats: &stats,
                        platform: self.platform,
                        toggled: self.toggled,
                    };
                    row.show(ui, pal);
                }
            });
    }
}

struct StoreGridRow<'a> {
    library: &'a mut ProviderLibraryConfig,
    stats: &'a ProviderStorageSummary,
    platform: Platform,
    toggled: &'a mut Option<(Provider, StoreToggleState)>,
}

impl StoreGridRow<'_> {
    fn show(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        if ui
            .checkbox(
                &mut self.library.enabled,
                self.library.provider.display_name(),
            )
            .changed()
        {
            *self.toggled = Some((
                self.library.provider,
                StoreToggleState::from(self.library.enabled),
            ));
        }
        let summary = store_summary_parts(self.library, self.stats, self.platform);
        ui.label(summary.into_layout_job(ui, pal));
        ui.end_row();
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ProviderStorageSummary {
    total_games: usize,
    active_tracked: usize,
    live_bytes: u64,
    vault_bytes: u64,
    has_vault_stats: bool,
}

/// Computes a comfortable width for Steam account label inputs outside `egui::Grid`'s cell shrinking.
fn steam_label_input_width(avail_width: f32) -> f32 {
    let max_fit = (avail_width - 180.0).max(160.0);
    (avail_width * 0.42).clamp(220.0, 380.0).min(max_fit)
}

struct StoreSummaryParts {
    count_part: Option<String>,
    size_part: Option<String>,
    folders: String,
}

impl StoreSummaryParts {
    fn into_layout_job(
        self,
        ui: &egui::Ui,
        pal: &JizihubPalette,
    ) -> egui::text::LayoutJob {
        let small_font = egui::TextStyle::Small.resolve(ui.style());
        let mono_small = egui::FontId::monospace(small_font.size);
        let mut job = egui::text::LayoutJob::default();
        let mut has_prev = false;
        if let Some(p) = self.count_part {
            job.append(
                &p,
                0.0,
                egui::TextFormat::simple(small_font.clone(), pal.text_3),
            );
            has_prev = true;
        }
        if let Some(s) = self.size_part {
            if has_prev {
                job.append(
                    " · ",
                    0.0,
                    egui::TextFormat::simple(small_font.clone(), pal.text_3),
                );
            }
            job.append(&s, 0.0, egui::TextFormat::simple(mono_small, pal.text_2));
            has_prev = true;
        }
        if has_prev {
            job.append(
                " · ",
                0.0,
                egui::TextFormat::simple(small_font.clone(), pal.text_3),
            );
        }
        job.append(
            &self.folders,
            0.0,
            egui::TextFormat::simple(small_font, pal.text_3),
        );
        job
    }
}

fn store_summary_parts(
    library: &ProviderLibraryConfig,
    stats: &ProviderStorageSummary,
    platform: Platform,
) -> StoreSummaryParts {
    let found = library.library_paths.iter().filter(|p| p.exists()).count();
    let folders = if library.library_paths.is_empty() {
        match library.provider {
            Provider::Rockstar | Provider::BattleNet | Provider::Humble
                if platform != Platform::Windows =>
            {
                "looked for inside Wine prefixes (Lutris, Bottles, Heroic, Faugus, ~/Games)"
                    .to_string()
            }
            _ => "no folders".to_string(),
        }
    } else if found == 0 {
        "not found on this PC".to_string()
    } else {
        format!("{found} of {} folders found", library.library_paths.len())
    };
    if stats.total_games == 0 {
        return StoreSummaryParts {
            count_part: None,
            size_part: None,
            folders,
        };
    }
    let count_part = if library.enabled && stats.active_tracked > 0 {
        if stats.active_tracked == stats.total_games {
            format!("{} tracked", stats.active_tracked)
        } else {
            format!(
                "{} tracked ({} paused)",
                stats.active_tracked,
                stats.total_games - stats.active_tracked
            )
        }
    } else {
        format!("{} paused", stats.total_games)
    };
    let mut size_parts = Vec::new();
    if library.enabled && stats.active_tracked > 0 {
        size_parts.push(format!("{} live", human_bytes(stats.live_bytes)));
    }
    if stats.has_vault_stats
        && (stats.vault_bytes > 0 || (library.enabled && stats.active_tracked > 0))
    {
        size_parts.push(format!("{} vault", human_bytes(stats.vault_bytes)));
    }
    let size_part = (!size_parts.is_empty()).then(|| size_parts.join(" · "));
    StoreSummaryParts {
        count_part: Some(count_part),
        size_part,
        folders,
    }
}

#[cfg(test)]
fn store_summary(
    library: &ProviderLibraryConfig,
    stats: &ProviderStorageSummary,
    platform: Platform,
) -> String {
    let parts_s = store_summary_parts(library, stats, platform);
    let mut parts = Vec::new();
    if let Some(c) = parts_s.count_part {
        parts.push(c);
    }
    if let Some(s) = parts_s.size_part {
        parts.push(s);
    }
    parts.push(parts_s.folders);
    parts.join(" · ")
}

/// The folders one store is looked for in. Returns whether the user changed them.
fn render_library_folders(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    library: &mut ProviderLibraryConfig,
    platform: Platform,
) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        if ui.button("Add Library Folder...").clicked()
            && let Some(dir) = rfd::FileDialog::new().pick_folder()
            && !library.library_paths.contains(&dir)
        {
            library.library_paths.push(dir);
            changed = true;
        }
        if ui.button("Reset to Platform Defaults").clicked() {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
            library.library_paths =
                default_library_paths(library.provider, platform, &home);
            changed = true;
        }
    });
    let mut remove_idx = None;
    for (idx, path) in library.library_paths.iter_mut().enumerate() {
        let mut remove_this = false;
        let exists = path.exists();
        TrailingActionRow::new(("lib_folder_row", library.provider, idx))
            .stack_below(340.0)
            .show(
                ui,
                |ui| {
                    ui.horizontal(|ui| {
                        let badge = if exists {
                            Badge::accent("FOUND")
                        } else {
                            Badge::subtle("MISSING")
                        };
                        badge.show(ui, pal);
                        let mut path_str = path.display().to_string();
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut path_str)
                                    .desired_width(ui.available_width()),
                            )
                            .changed()
                        {
                            *path = PathBuf::from(path_str);
                            changed = true;
                        }
                    });
                },
                |ui| {
                    if ui.button("Remove").clicked() {
                        remove_this = true;
                    }
                },
            );
        if remove_this {
            remove_idx = Some(idx);
        }
    }
    if let Some(i) = remove_idx {
        library.library_paths.remove(i);
        changed = true;
    }
    changed
}

enum LabelEdit {
    Unchanged,
    Saved(String),
    Cleared,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn store_summary_includes_totals_when_tracked_and_hides_size_when_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        let existing_dir = tmp.path().join("steam");
        fs::create_dir_all(&existing_dir).unwrap();
        let mut library = ProviderLibraryConfig {
            provider: Provider::Steam,
            enabled: true,
            library_paths: vec![existing_dir],
        };

        let empty = ProviderStorageSummary::default();
        assert_eq!(
            store_summary(&library, &empty, Platform::Linux),
            "1 of 1 folders found"
        );

        let with_live_and_vault = ProviderStorageSummary {
            total_games: 3,
            active_tracked: 3,
            live_bytes: 2 * 1024 * 1024,
            vault_bytes: 5 * 1024 * 1024,
            has_vault_stats: true,
        };
        assert_eq!(
            store_summary(&library, &with_live_and_vault, Platform::Linux),
            "3 tracked · 2.0 MB live · 5.0 MB vault · 1 of 1 folders found"
        );

        let live_only_pending = ProviderStorageSummary {
            total_games: 2,
            active_tracked: 2,
            live_bytes: 1024,
            vault_bytes: 0,
            has_vault_stats: false,
        };
        assert_eq!(
            store_summary(&library, &live_only_pending, Platform::Linux),
            "2 tracked · 1.0 KB live · 1 of 1 folders found"
        );

        library.enabled = false;
        let paused_with_vault = ProviderStorageSummary {
            total_games: 2,
            active_tracked: 0,
            live_bytes: 0,
            vault_bytes: 3 * 1024 * 1024,
            has_vault_stats: true,
        };
        assert_eq!(
            store_summary(&library, &paused_with_vault, Platform::Linux),
            "2 paused · 3.0 MB vault · 1 of 1 folders found"
        );
    }

    #[test]
    fn steam_label_input_width_stays_wide_across_screen_sizes() {
        let narrow = steam_label_input_width(360.0);
        let medium = steam_label_input_width(800.0);
        let wide = steam_label_input_width(1400.0);
        assert!(narrow >= 160.0, "narrow={narrow}");
        assert!((220.0..=380.0).contains(&medium), "medium={medium}");
        assert!((220.0..=380.0).contains(&wide), "wide={wide}");
    }
}
