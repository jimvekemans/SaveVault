//! Game detail Overview tab: status alerts, categories, manual backup, RetroArch card, storage breakdown, and file preview.

use super::GameAction;
use crate::app::{AppTab, ConflictChoice, SaveVaultApp};
use crate::models::{CategoryMembership, GameEntry, MouseKeyboardControls, Provider};
use crate::sync_engine::{GameHealth, GameStorageStats, LiveState, human_bytes};
use crate::ui::FoldBelow;
use crate::ui::TextLook;
use crate::ui::{
    ActionButton, Badge, ButtonState, ButtonTone, ChipAction, JizihubPalette,
    MenuButton, Noun, RemovableChip, TrailingActionRow, card_title,
    outline_controls_in_menu, plural, relative_time_human, subcard_frame, text_field,
};
use crate::ui::{BAR_RADIUS, FieldWidth, IconSize, MENU_MIN_WIDTH, TAG_HEIGHT};
use crate::ui::{DENSE_ROW_HEIGHT, RowLook, notice_frame, row_frame};
use crate::ui::{Gap, Spacing};
use chrono::Local;
use eframe::egui;

/// Narrower than this, the storage figures stack in one column.
const STORAGE_THREE_COLUMNS_MIN_WIDTH: f32 = 340.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StorageLoadState {
    Loading,
    Loaded,
}

impl From<bool> for StorageLoadState {
    fn from(loaded: bool) -> Self {
        if loaded { Self::Loaded } else { Self::Loading }
    }
}

struct VaultBarSpec {
    snap_bytes: u64,
    safety_bytes: u64,
    total_w: f32,
    min_seg: f32,
}

struct SnapshotStorageInfo {
    count: usize,
    snap_bytes: u64,
    raw_bytes: u64,
    load_state: StorageLoadState,
}

struct StorageStatColumn<'a> {
    swatch: egui::Color32,
    label: &'a str,
    size_text: String,
    detail: String,
    tooltip: Option<&'a str>,
}

struct StorageCardView<'a> {
    live: Option<&'a LiveState>,
    storage: Option<&'a GameStorageStats>,
    load_state: StorageLoadState,
}

impl SaveVaultApp {
    pub(super) fn detail_overview(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        health: &GameHealth,
        actions: &mut Vec<GameAction>,
    ) {
        ui.label(egui::RichText::new(health.explain()).color(pal.text_2));
        ui.gap(Gap::Tight);
        self.render_overview_categories_row(ui, pal, game, actions);
        ui.gap(Gap::Item);

        if self.render_overview_status_alerts(ui, pal, game, health, actions) {
            return;
        }
        self.render_overview_backup_bar(ui, pal, game, actions);

        let density = ui.density();
        if self.running.contains(&game.id) {
            ui.small(
                egui::RichText::new(
                    "The game is running: a snapshot is taken automatically when you close it.",
                )
                .color(pal.accent_text),
            );
        }
        ui.add_space(density.gap_section);

        self.render_retroarch_overview_card(ui, pal, game, actions);

        let live_state_here = self.live_states.get(&game.id);
        let storage_here = self.storage_stats.get(&game.id);
        let show_storage_card = self.is_tracking_enabled(game)
            || storage_here.is_some_and(|s| s.vault_bytes() > 0);
        if show_storage_card {
            render_storage_card(
                ui,
                pal,
                StorageCardView {
                    live: live_state_here,
                    storage: storage_here,
                    load_state: StorageLoadState::from(self.storage_stats_loaded),
                },
            );
            ui.add_space(density.gap_section);
        }

        self.render_overview_facts_grid(
            ui,
            pal,
            game,
            live_state_here,
            show_storage_card,
            actions,
        );
        ui.gap(Gap::Item);
        self.render_overview_files_preview(ui, pal, game, actions);
    }

    fn render_overview_categories_row(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let all_categories = self.config.all_categories();
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Categories").color(pal.text_3));
            for cat in &game.categories {
                render_overview_category_chip(ui, pal, cat, actions);
            }
            MenuButton::new(("game_categories_menu", game.id.as_str()), "Add category")
                .tone(ButtonTone::Ghost)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(ui, pal, |ui| {
                    ui.set_min_width(MENU_MIN_WIDTH);
                    if all_categories.is_empty() {
                        ui.small(
                            egui::RichText::new("No categories yet. Add one below.")
                                .color(pal.text_3),
                        );
                    } else {
                        ui.scope(|ui| {
                            outline_controls_in_menu(ui, pal);
                            for cat in &all_categories {
                                let mut checked = game.has_category(cat);
                                if ui.checkbox(&mut checked, cat).changed() {
                                    actions.push(GameAction::SetCategory(
                                        cat.clone(),
                                        if checked {
                                            CategoryMembership::Assigned
                                        } else {
                                            CategoryMembership::Unassigned
                                        },
                                    ));
                                }
                            }
                        });
                    }
                    ui.separator();
                    self.render_category_menu_quick_add(ui, pal, actions);
                    ui.separator();
                    if ui.button("Manage categories...").clicked() {
                        self.manage_categories_open = true;
                        ui.close();
                    }
                });
        });
    }

    fn render_category_menu_quick_add(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        actions: &mut Vec<GameAction>,
    ) {
        ui.horizontal(|ui| {
            outline_controls_in_menu(ui, pal);
            let edit_resp = ui.add(
                text_field(&mut self.detail_new_category_input)
                    .hint_text("New category...")
                    .desired_width(FieldWidth::Short.points()),
            );
            let enter_pressed =
                edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let can_add =
                crate::models::normalize_category_name(&self.detail_new_category_input)
                    .is_some();
            let clicked = ActionButton::ghost("Add")
                .state(ButtonState::from(can_add))
                .show(ui, pal)
                .clicked();
            if (clicked || enter_pressed) && can_add {
                actions.push(GameAction::CreateAndAssignCategory(
                    self.detail_new_category_input.clone(),
                ));
            }
        });
    }

    /// Returns `true` if `game` is a placeholder (nothing further on Overview).
    fn render_overview_status_alerts(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        health: &GameHealth,
        actions: &mut Vec<GameAction>,
    ) -> bool {
        if let Some(conflict) = &game.sync_state.conflict {
            render_conflict_alert_card(
                ui,
                pal,
                conflict,
                ButtonState::from(!self.busy),
                actions,
            );
            ui.gap(Gap::Item);
        }
        if let Some(det) = self.suggestions.get(&game.id)
            && let Some(better) = det.saves.first()
        {
            render_location_suggestion_card(
                ui,
                pal,
                game,
                det,
                better,
                ButtonState::from(!self.busy),
                actions,
            );
            ui.gap(Gap::Item);
        }
        if game.is_placeholder() {
            render_placeholder_alert_card(
                ui,
                pal,
                game,
                health,
                ButtonState::from(!self.busy),
                actions,
            );
            return true;
        }
        if matches!(health, GameHealth::NeedsReview) {
            render_review_folder_alert_card(
                ui,
                pal,
                game,
                ButtonState::from(!self.busy),
                actions,
            );
            ui.gap(Gap::Item);
        }
        false
    }

    fn render_overview_backup_bar(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let mut sync_clicked = false;
        let mut open_clicked = false;
        let can_backup = !self.busy && game.trial.is_none();
        let label_buf = &mut self.sync_label_input;
        TrailingActionRow::new(("overview_backup_bar", game.id.as_str()))
            .stack_below(FoldBelow::Wide)
            .show(
                ui,
                |ui| {
                    ui.add(
                        text_field(label_buf)
                            .hint_text(
                                "Name this moment (optional), e.g. Before final boss",
                            )
                            .desired_width(ui.available_width()),
                    );
                },
                |ui| {
                    if ActionButton::primary("Back up now")
                        .state(ButtonState::from(can_backup))
                        .show(ui, pal)
                        .on_disabled_hover_text(
                            "Backups wait until the temporary trial ends.",
                        )
                        .clicked()
                    {
                        sync_clicked = true;
                    }
                    if ui.button("Open folder").clicked() {
                        open_clicked = true;
                    }
                },
            );
        if sync_clicked {
            let lbl = self.sync_label_input.trim().to_string();
            actions.push(GameAction::Sync((!lbl.is_empty()).then_some(lbl)));
        }
        if open_clicked {
            actions.push(GameAction::OpenFolder(game.save_dir.clone()));
        }
    }

    fn render_retroarch_overview_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let controls = self.config.mouse_keyboard_controls;
        let Some(meta) = &game.retroarch else {
            if game.provider == Provider::RetroArch && !controls.is_on() {
                super::controls::render_attach_rom_card(
                    ui,
                    pal,
                    ui.density(),
                    controls,
                    actions,
                );
            }
            return;
        };
        if self.save_states_cache.as_ref().map(|(id, _)| id) != Some(&game.id) {
            let states = crate::retroarch::list_retroarch_save_states(game);
            self.save_states_cache = Some((game.id.clone(), states));
        }
        let state_files = self
            .save_states_cache
            .as_ref()
            .map(|(_, s)| s.clone())
            .unwrap_or_default();

        let density = ui.density();
        subcard_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                Badge::accent("RetroArch").show(ui, pal);
                card_title(ui, pal, &format!("Core: {}", meta.core_name));
                if let Some(sys) = &meta.system_name {
                    ui.label(egui::RichText::new(sys).small().color(pal.text_3));
                }
                match (controls, meta.kbm_enabled) {
                    (MouseKeyboardControls::Off, _) => {}
                    (MouseKeyboardControls::On, true) => {
                        Badge::accent(&format!(
                            "KBM on ({:.0}x)",
                            meta.kbm_profile.mouse_sensitivity
                        ))
                        .show(ui, pal);
                    }
                    (MouseKeyboardControls::On, false) => {
                        Badge::subtle("Gamepad mode").show(ui, pal);
                    }
                }
            });
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("ROM: {}", meta.rom_path.display()))
                        .small_mono()
                        .color(pal.text_2),
                )
                .truncate(),
            )
            .on_hover_text(meta.rom_path.display().to_string());
            ui.horizontal_wrapped(|ui| {
                if controls.is_on()
                    && ActionButton::secondary("Key bindings & sensitivity")
                        .show(ui, pal)
                        .clicked()
                {
                    actions.push(GameAction::OpenControlsTab);
                }
                if let Some(states_root) =
                    game.extra_roots.iter().find(|r| r.id == "savestates")
                    && ui.button("Open save states").clicked()
                {
                    actions.push(GameAction::OpenFolder(states_root.path.clone()));
                }
            });
            ui.small(
                egui::RichText::new(format!(
                    "Tracked save states: {}{}",
                    plural(state_files.len(), Noun::FILE),
                    if state_files.is_empty() {
                        ""
                    } else {
                        " (backed up & restored with SRM saves)"
                    }
                ))
                .color(pal.text_3),
            );
            for st in state_files.iter().take(6) {
                if let Some(name) = st.file_name().and_then(|n| n.to_str()) {
                    ui.label(
                        egui::RichText::new(format!("  {name}"))
                            .small_mono()
                            .color(pal.ok_fg),
                    );
                }
            }
        });
        ui.add_space(density.gap_section);
    }

    fn render_overview_facts_grid(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        live_state_here: Option<&LiveState>,
        show_storage_card: bool,
        actions: &mut Vec<GameAction>,
    ) {
        let max_fact_col = (ui.available_width() - 130.0).max(140.0);
        egui::Grid::new("overview_facts")
            .num_columns(2)
            .spacing(ui.density().grid_spacing())
            .min_row_height(TAG_HEIGHT)
            .max_col_width(max_fact_col)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("Last snapshot").color(pal.text_3));
                ui.label(match game.last_synced_at {
                    Some(t) => format!(
                        "{} ({})",
                        t.with_timezone(&Local).format("%Y-%m-%d %H:%M"),
                        relative_time_human(t.timestamp())
                    ),
                    None => "never".to_string(),
                });
                ui.end_row();
                if let Some(st) = &game.last_sync_status {
                    ui.label(egui::RichText::new("Last result").color(pal.text_3));
                    let formatted_status = st
                        .replace(" 1 file(s)", " 1 file")
                        .replace("file(s)", "files");
                    ui.label(formatted_status);
                    ui.end_row();
                }
                if !show_storage_card && let Some(live) = live_state_here {
                    ui.label(egui::RichText::new("Right now").color(pal.text_3));
                    ui.label(format!(
                        "{}, {}",
                        plural(live.files, Noun::FILE),
                        human_bytes(live.bytes)
                    ));
                    ui.end_row();
                }
                ui.label(egui::RichText::new("Save folder").color(pal.text_3));
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(game.save_dir.display().to_string())
                            .small_mono(),
                    )
                    .truncate(),
                )
                .on_hover_text(game.save_dir.display().to_string());
                ui.end_row();
                if let Some(d) = &game.detection {
                    ui.label(egui::RichText::new("Found by").color(pal.text_3));
                    ui.label(dedupe_detection_summary(
                        d.source.display_name(),
                        &d.reason,
                    ));
                    ui.end_row();
                }
                self.render_facts_steam_and_extra_rows(ui, pal, game, actions);
            });
    }

    fn render_facts_steam_and_extra_rows(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let steam_accounts = game.steam_account_roots();
        if steam_accounts.len() >= 2 {
            let synced = steam_accounts.iter().filter(|a| a.enabled).count();
            let labels: Vec<String> = steam_accounts
                .iter()
                .map(|a| {
                    let name = self.steam_account_display(&a.account);
                    if a.enabled {
                        name
                    } else {
                        format!("{name} (skipped)")
                    }
                })
                .collect();
            ui.label(egui::RichText::new("Steam accounts").color(pal.text_3));
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} ({synced}/{} synced)",
                    labels.join(", "),
                    steam_accounts.len()
                ));
                if ActionButton::ghost("Choose accounts")
                    .compact()
                    .show(ui, pal)
                    .clicked()
                {
                    actions.push(GameAction::OpenFoldersTab);
                }
            });
            ui.end_row();
        }
        let extra = game.extra_roots.iter().filter(|r| r.enabled).count();
        let mods_count = game.mod_sources.iter().filter(|m| m.enabled).count();
        if extra > 0 || !game.mod_sources.is_empty() {
            let folder_noun = Noun::new("more folder", "more folders");
            let mod_noun = Noun::new("mod list source", "mod list sources");
            ui.label(egui::RichText::new("Also tracked").color(pal.text_3));
            ui.label(format!(
                "{}, {}",
                plural(extra, folder_noun),
                plural(mods_count, mod_noun)
            ));
            ui.end_row();
        }
    }

    fn render_overview_files_preview(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let mut open_editor_tab = false;
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                card_title(
                    ui,
                    pal,
                    &format!("Files ({})", self.available_files_cache.len()),
                );
            },
            |ui| {
                if !self.available_files_cache.is_empty()
                    && ActionButton::ghost("Open in editor")
                        .compact()
                        .show(ui, pal)
                        .clicked()
                {
                    open_editor_tab = true;
                }
                if ActionButton::ghost("Refresh")
                    .compact()
                    .show(ui, pal)
                    .clicked()
                {
                    actions.push(GameAction::RefreshFiles);
                }
            },
        );
        if open_editor_tab {
            self.active_tab = AppTab::SaveEditor;
        }
        if self.cached_files_for_game.as_ref() != Some(&game.id) {
            actions.push(GameAction::RefreshFiles);
        }
        let preview_limit = 12usize;
        for (row, f) in self
            .available_files_cache
            .iter()
            .take(preview_limit)
            .enumerate()
        {
            ui.spacing_mut().item_spacing.y = 0.0;
            row_frame(pal, ui.density(), RowLook::striped_at(row)).show(ui, |ui| {
                egui::Sides::new()
                    .shrink_left()
                    .height(DENSE_ROW_HEIGHT)
                    .show(
                        ui,
                        |ui| {
                            let name =
                                egui::RichText::new(f).small_mono().color(pal.text_2);
                            ui.add(egui::Label::new(name).truncate()).on_hover_text(f);
                        },
                        |ui| {
                            if ActionButton::ghost("View")
                                .compact()
                                .show(ui, pal)
                                .clicked()
                            {
                                actions.push(GameAction::OpenEditor(
                                    game.save_dir.join(f),
                                ));
                            }
                        },
                    );
            });
        }
        if self.available_files_cache.len() > preview_limit {
            ui.small(
                egui::RichText::new(format!(
                    "...and {} more (open Folders or Save editor to browse all).",
                    self.available_files_cache.len() - preview_limit
                ))
                .color(pal.text_3),
            );
        }
    }
}

fn render_overview_category_chip(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    cat: &str,
    actions: &mut Vec<GameAction>,
) {
    if RemovableChip::new(cat, "Remove from category").show(ui, pal)
        == ChipAction::Removed
    {
        actions.push(GameAction::SetCategory(
            cat.to_string(),
            CategoryMembership::Unassigned,
        ));
    }
}

fn render_conflict_alert_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    conflict: &crate::models::ConflictInfo,
    btn_state: ButtonState,
    actions: &mut Vec<GameAction>,
) {
    notice_frame(pal, ui.density(), pal.warn_fg)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.colored_label(pal.warn_fg, "Two different sets of saves");
            ui.label(format!(
                "This PC has new progress, and so does {}{}. Nothing has been overwritten.",
                conflict
                    .cloud_machine
                    .as_deref()
                    .map(|m| format!("\"{m}\""))
                    .unwrap_or_else(|| "the cloud".to_string()),
                conflict
                    .cloud_time
                    .as_deref()
                    .map(|t| format!(" (saved {t})"))
                    .unwrap_or_default()
            ));
            ui.small("Whichever you pick, the other one is kept: in Safety backups or in the timeline.");
            ui.horizontal_wrapped(|ui| {
                if ActionButton::primary("Keep this PC's saves")
                    .state(btn_state)
                    .show(ui, pal)
                    .clicked()
                {
                    actions.push(GameAction::ResolveConflict(ConflictChoice::UseLocal));
                }
                if ActionButton::secondary("Use the other saves")
                    .state(btn_state)
                    .show(ui, pal)
                    .clicked()
                {
                    actions.push(GameAction::ResolveConflict(ConflictChoice::UseCloud));
                }
            });
        });
}

fn render_location_suggestion_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    game: &GameEntry,
    det: &crate::detect::Detection,
    better: &crate::detect::DetectedRoot,
    btn_state: ButtonState,
    actions: &mut Vec<GameAction>,
) {
    let density = ui.density();
    subcard_frame(pal, density).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            Badge::accent("Tip").show(ui, pal);
            card_title(ui, pal, "A more precise save location is known");
        });
        ui.small(egui::RichText::new(&det.info.reason).color(pal.text_3));
        ui.label(
            egui::RichText::new(format!("Now:    {}", game.save_dir.display()))
                .small_mono(),
        );
        let include = if better.include.is_empty() {
            String::new()
        } else {
            format!("   only: {}", better.include.join(", "))
        };
        ui.label(
            egui::RichText::new(format!("Better: {}{include}", better.path.display()))
                .small_mono()
                .color(pal.ok_fg),
        );
        ui.small(format!(
            "{}, {} there. Existing snapshots stay in the timeline.",
            plural(better.stats.files, Noun::FILE),
            human_bytes(better.stats.bytes)
        ));
        ui.horizontal_wrapped(|ui| {
            if ActionButton::primary("Use the precise location")
                .state(btn_state)
                .show(ui, pal)
                .clicked()
            {
                actions.push(GameAction::ApplySuggestion);
            }
            if ui.button("Keep mine").clicked() {
                actions.push(GameAction::DismissSuggestion);
            }
        });
    });
}

fn render_placeholder_alert_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    game: &GameEntry,
    health: &GameHealth,
    btn_state: ButtonState,
    actions: &mut Vec<GameAction>,
) {
    let density = ui.density();
    subcard_frame(pal, density).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_title(
            ui,
            pal,
            if matches!(health, GameHealth::NotInstalled) {
                "Saved on another PC"
            } else {
                "SaveVault does not know where this game saves yet"
            },
        );
        ui.label(
            game.detection
                .as_ref()
                .map(|d| d.reason.clone())
                .unwrap_or_else(|| {
                    "Play it once: SaveVault watches which files change and learns the location."
                        .to_string()
                }),
        );
        ui.horizontal_wrapped(|ui| {
            if ActionButton::secondary("Choose the folder myself...")
                .state(btn_state)
                .show(ui, pal)
                .clicked()
            {
                actions.push(GameAction::ChooseFolder);
            }
            if ui.button("Look again").clicked() {
                actions.push(GameAction::Rescan);
            }
        });
    });
}

fn render_review_folder_alert_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    game: &GameEntry,
    btn_state: ButtonState,
    actions: &mut Vec<GameAction>,
) {
    let density = ui.density();
    subcard_frame(pal, density).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.colored_label(pal.warn_fg, "Is this the right folder?");
        ui.label(
            egui::RichText::new(game.save_dir.display().to_string())
                .small_mono(),
        );
        if let Some(d) = &game.detection {
            ui.small(egui::RichText::new(&d.reason).color(pal.text_3));
        }
        ui.small("Not sure? Just play: SaveVault learns the location from the files that change.");
        ui.horizontal_wrapped(|ui| {
            if ActionButton::primary("Yes, protect it")
                .state(btn_state)
                .show(ui, pal)
                .clicked()
            {
                actions.push(GameAction::ConfirmLocation);
            }
            if ui.button("Open folder").clicked() {
                actions.push(GameAction::OpenFolder(game.save_dir.clone()));
            }
            if ui.button("Choose another folder...").clicked() {
                actions.push(GameAction::ChooseFolder);
            }
        });
    });
}

fn dedupe_detection_summary(source: &str, reason: &str) -> String {
    let reason_trimmed = reason.trim();
    if reason_trimmed
        .to_ascii_lowercase()
        .starts_with(&source.to_ascii_lowercase())
    {
        reason_trimmed.to_string()
    } else {
        format!("{source} · {reason_trimmed}")
    }
}

/// Distributes bar widths proportionally across non-zero buckets, ensuring any non-zero category
/// stays visible (`>= min_seg`) without exceeding `total_w`.
fn compute_storage_segments(values: &[u64; 3], total_w: f32, min_seg: f32) -> [f32; 3] {
    let total: u64 = values.iter().copied().sum();
    if total == 0 || total_w <= 0.0 {
        return [0.0; 3];
    }
    let non_zero = values.iter().filter(|&&v| v > 0).count();
    let min_w = min_seg.min(total_w / non_zero as f32);
    let remaining = (total_w - min_w * non_zero as f32).max(0.0);
    let mut out = [0.0; 3];
    for (i, &val) in values.iter().enumerate() {
        if val > 0 {
            out[i] = min_w + remaining * (val as f64 / total as f64) as f32;
        }
    }
    out
}

/// Vault bar displays only vault storage (`Snapshots` + `Safety zips`), excluding `Live saves`.
fn compute_vault_bar_segments(spec: VaultBarSpec) -> [f32; 2] {
    let segs = compute_storage_segments(
        &[spec.snap_bytes, spec.safety_bytes, 0],
        spec.total_w,
        spec.min_seg,
    );
    [segs[0], segs[1]]
}

fn format_snapshot_storage_detail(info: &SnapshotStorageInfo) -> String {
    if info.load_state == StorageLoadState::Loaded && info.raw_bytes > info.snap_bytes {
        format!(
            "{} · holds {}",
            plural(info.count, Noun::SNAPSHOT),
            human_bytes(info.raw_bytes)
        )
    } else {
        plural(info.count, Noun::SNAPSHOT)
    }
}

fn render_storage_stat(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    stat: StorageStatColumn<'_>,
) {
    let resp = ui
        .vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.horizontal(|ui| {
                let (rect, _) = ui
                    .allocate_exact_size(IconSize::Tiny.square(), egui::Sense::hover());
                ui.painter().rect_filled(rect, BAR_RADIUS, stat.swatch);
                ui.label(egui::RichText::new(stat.label).small().color(pal.text_3));
            });
            ui.label(
                egui::RichText::new(stat.size_text)
                    .strong()
                    .color(pal.text_1),
            );
            ui.small(egui::RichText::new(stat.detail).color(pal.text_3));
        })
        .response;
    if let Some(tip) = stat.tooltip {
        resp.on_hover_text(tip);
    }
}

fn render_storage_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    view: StorageCardView<'_>,
) {
    let loaded = view.load_state == StorageLoadState::Loaded;
    let live_bytes = view.live.map_or(0, |l| l.bytes);
    let live_files = view.live.map_or(0, |l| l.files);
    let snap_bytes = view.storage.map_or(0, |s| s.snapshot_bytes);
    let snap_raw_bytes = view.storage.map_or(0, |s| s.snapshot_raw_bytes);
    let snap_count = view.storage.map_or(0, |s| s.snapshot_count);
    let safety_bytes = view.storage.map_or(0, |s| s.safety_bytes);
    let safety_count = view.storage.map_or(0, |s| s.safety_count);
    let vault_bytes = snap_bytes.saturating_add(safety_bytes);
    let density = ui.density();

    subcard_frame(pal, density).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| card_title(ui, pal, "Space used"),
            |ui| {
                let header_right = if loaded {
                    format!("Backups use {}", human_bytes(vault_bytes))
                } else {
                    "Measuring...".to_string()
                };
                let label_resp = ui.label(
                    egui::RichText::new(header_right).small().color(pal.text_2),
                );
                if loaded {
                    label_resp.on_hover_text(format!(
                        "{} of snapshots, packed down from {} of saves, plus {} of undo copies.",
                        human_bytes(snap_bytes),
                        human_bytes(snap_raw_bytes),
                        human_bytes(safety_bytes),
                    ));
                }
            },
        );
        ui.gap(Gap::Tight);
        paint_vault_breakdown_bar(ui, pal, snap_bytes, safety_bytes);
        ui.gap(Gap::Item);

        let snap_size = if loaded {
            human_bytes(snap_bytes)
        } else {
            "...".to_string()
        };
        let snap_detail = format_snapshot_storage_detail(&SnapshotStorageInfo {
            count: snap_count,
            snap_bytes,
            raw_bytes: snap_raw_bytes,
            load_state: view.load_state,
        });
        let snap_tip = loaded.then(|| {
            format!(
                "{} hold {} of saves. Files that did not change are stored once, so they take {}.",
                plural(snap_count, Noun::SNAPSHOT),
                human_bytes(snap_raw_bytes),
                human_bytes(snap_bytes),
            )
        });
        let safety_size = if loaded {
            human_bytes(safety_bytes)
        } else {
            "...".to_string()
        };
        let undo_noun = Noun::new("undo copy", "undo copies");
        let stats = [
            StorageStatColumn {
                swatch: pal.accent,
                label: "Your saves now",
                size_text: human_bytes(live_bytes),
                detail: plural(live_files, Noun::FILE),
                tooltip: Some("The game's save files as they are right now."),
            },
            StorageStatColumn {
                swatch: pal.ok_fg,
                label: "Snapshots",
                size_text: snap_size,
                detail: snap_detail,
                tooltip: snap_tip.as_deref(),
            },
            StorageStatColumn {
                swatch: pal.warn_fg,
                label: "Undo copies",
                size_text: safety_size,
                detail: plural(safety_count, undo_noun),
                tooltip: Some("Copies kept from before each restore, so it can be undone."),
            },
        ];
        if ui.available_width() >= STORAGE_THREE_COLUMNS_MIN_WIDTH {
            ui.columns(stats.len(), |cols| {
                for (col, stat) in cols.iter_mut().zip(stats) {
                    render_storage_stat(col, pal, stat);
                }
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                for stat in stats {
                    render_storage_stat(ui, pal, stat);
                }
            });
        }
    });
}

fn paint_vault_breakdown_bar(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    snap_bytes: u64,
    safety_bytes: u64,
) {
    let bar_w = ui.available_width().max(40.0);
    let (bar_rect, _) =
        ui.allocate_exact_size(egui::vec2(bar_w, 7.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(bar_rect, BAR_RADIUS, pal.border_glass);
    let vault_segs = compute_vault_bar_segments(VaultBarSpec {
        snap_bytes,
        safety_bytes,
        total_w: bar_w,
        min_seg: 4.0,
    });
    let colors = [pal.ok_fg, pal.warn_fg];
    let mut x = bar_rect.left();
    for (&w, &color) in vault_segs.iter().zip(colors.iter()) {
        if w > 0.0 {
            let seg_rect = egui::Rect::from_min_max(
                egui::pos2(x, bar_rect.top()),
                egui::pos2((x + w).min(bar_rect.right()), bar_rect.bottom()),
            );
            ui.painter().rect_filled(seg_rect, BAR_RADIUS, color);
            x += w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_segments_keep_small_nonzero_slices_visible_and_sum_to_bar_width() {
        assert_eq!(
            compute_storage_segments(&[0, 0, 0], 300.0, 4.0),
            [0.0, 0.0, 0.0]
        );
        let segs = compute_storage_segments(&[1_000_000_000, 1024, 512], 300.0, 4.0);
        assert!(segs[0] > segs[1]);
        assert!(segs[1] >= 4.0);
        assert!(segs[2] >= 4.0);
        let total: f32 = segs.iter().sum();
        assert!((total - 300.0).abs() < 0.01, "total={total}");

        let two = compute_storage_segments(&[4096, 0, 2048], 200.0, 4.0);
        assert_eq!(two[1], 0.0);
        assert!(two[0] > two[2] && two[2] >= 4.0);
        assert!(((two[0] + two[2]) - 200.0).abs() < 0.01);
    }

    #[test]
    fn storage_card_vault_bar_excludes_live_saves_from_vault_total() {
        let segs = compute_vault_bar_segments(VaultBarSpec {
            snap_bytes: 37_000,
            safety_bytes: 0,
            total_w: 300.0,
            min_seg: 4.0,
        });
        assert!((segs[0] - 300.0).abs() < 0.01, "segs={segs:?}");
        assert_eq!(segs[1], 0.0);

        let empty = compute_vault_bar_segments(VaultBarSpec {
            snap_bytes: 0,
            safety_bytes: 0,
            total_w: 300.0,
            min_seg: 4.0,
        });
        assert_eq!(empty, [0.0, 0.0]);
    }

    #[test]
    fn format_snapshot_storage_detail_shows_raw_size_when_compressed() {
        assert_eq!(
            format_snapshot_storage_detail(&SnapshotStorageInfo {
                count: 24,
                snap_bytes: 25 * 1024 * 1024,
                raw_bytes: 524 * 1024 * 1024,
                load_state: StorageLoadState::Loaded,
            }),
            "24 snapshots · holds 524.0 MB"
        );
        assert_eq!(
            format_snapshot_storage_detail(&SnapshotStorageInfo {
                count: 3,
                snap_bytes: 1024,
                raw_bytes: 1024,
                load_state: StorageLoadState::Loaded,
            }),
            "3 snapshots"
        );
        assert_eq!(
            format_snapshot_storage_detail(&SnapshotStorageInfo {
                count: 24,
                snap_bytes: 25 * 1024 * 1024,
                raw_bytes: 524 * 1024 * 1024,
                load_state: StorageLoadState::Loading,
            }),
            "24 snapshots"
        );
    }

    #[test]
    fn dedupe_detection_summary_removes_repeated_source_prefix() {
        assert_eq!(
            dedupe_detection_summary(
                "Smart scan",
                "Smart scan: folder name matches the game"
            ),
            "Smart scan: folder name matches the game"
        );
        assert_eq!(
            dedupe_detection_summary(
                "Save database",
                "Matched \"Baby Steps\" in the save location database."
            ),
            "Save database · Matched \"Baby Steps\" in the save location database."
        );
    }
}
