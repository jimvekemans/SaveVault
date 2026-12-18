//! Per-game save folders, Steam multi-account toggles, file selection, exclusions, and mod lists.

use super::GameAction;
use crate::app::SaveVaultApp;
use crate::app::draft_text::FieldFocus;
use crate::app::views::field_focus;
use crate::detect::mods::scan_mod_fingerprint;
use crate::detect::template::{PathContext, tokenize_path};
use crate::models::{
    AccountSync, GameEntry, ModSource, ModSourceKind, RootKind, SaveRoot,
    SyncSelectionMode,
};
use crate::steam_accounts::SteamAccountId;
use crate::ui::FoldBelow;
use crate::ui::TextLook;
use crate::ui::{
    ActionButton, Badge, BadgeStyle, JizihubPalette, Noun, TrailingActionRow,
    card_title, combo_box, glass_frame_2, plural, text_field,
};
use crate::ui::{ButtonState, Gap, Spacing, subcard_frame};
use eframe::egui;
use std::collections::BTreeSet;

const COLLAPSED_FILE_PREVIEW_LIMIT: usize = 12;

fn scan_mod_fingerprint_cached(
    app: &mut SaveVaultApp,
    game: &GameEntry,
) -> Option<usize> {
    if app.mods_cache.as_ref().map(|(id, _)| id) != Some(&game.id) {
        let count = scan_mod_fingerprint(&game.mod_sources).map(|f| f.entries.len());
        app.mods_cache = Some((game.id.clone(), count));
    }
    app.mods_cache.as_ref().and_then(|(_, c)| *c)
}

impl SaveVaultApp {
    pub(super) fn detail_folders(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        self.render_shared_folder_notice(ui, pal, game);
        self.render_steam_accounts_card(ui, pal, game, actions);
        self.render_database_folder_card(ui, pal, game, actions);
        self.render_primary_save_folder_section(ui, pal, game, actions);
        self.render_extra_folders_section(ui, pal, game, actions);
        self.render_excludes_section(ui, pal, game);
        self.render_mods_section(ui, pal, game);
    }

    /// Says which other games track this game's folder as a whole, and how to separate them.
    fn render_shared_folder_notice(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
    ) {
        let others = self.shares_folder_with(&game.id);
        if others.is_empty() {
            return;
        }
        crate::ui::notice_frame(pal, ui.density(), pal.warn_fg).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("!").strong().color(pal.warn_fg));
                ui.label(
                    egui::RichText::new(format!("This save folder is shared with {}", others.join(", ")))
                        .strong()
                        .color(pal.text_1),
                );
            });
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Both games back up the whole folder, so restoring one would roll the other back too. Choose \"Only selected files / patterns\" below and keep just this game's files, or pick another folder.",
                    )
                    .small()
                    .color(pal.text_2),
                )
                .wrap(),
            );
        });
        ui.gap(Gap::Item);
    }

    /// The save database's folder for this game, when it differs from the one in use: also
    /// after the player chose to keep theirs, so changing their mind is one click.
    fn render_database_folder_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let known = self
            .database_folder
            .as_ref()
            .filter(|(id, _)| id == &game.id)
            .map(|(_, det)| det.clone());
        let det = match known {
            Some(det) => det,
            None => {
                let det = crate::detect::detect_game_on(
                    self.ctx.host_dirs(),
                    game,
                    self.db.as_deref(),
                );
                let worth_showing =
                    crate::detect::detection_differs(game, &det) && det.has_files();
                let det = worth_showing.then_some(det);
                self.database_folder = Some((game.id.clone(), det.clone()));
                det
            }
        };
        let Some(det) = det else {
            return;
        };
        let Some(better) = det.saves.first() else {
            return;
        };
        let mut use_it = false;
        subcard_frame(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_title(ui, pal, "The save database knows another folder");
            let why = if crate::detect::folder_chosen_by_player(game) {
                "You kept your own folder, so SaveVault does not suggest this one any more. It is here if you change your mind."
            } else {
                "SaveVault would use this folder for this game."
            };
            ui.label(egui::RichText::new(why).small().color(pal.text_3));
            ui.add(
                egui::Label::new(
                    egui::RichText::new(better.path.display().to_string())
                        .small_mono()
                        .color(pal.ok_fg),
                )
                .wrap(),
            );
            ui.small(format!(
                "{}, {} there. Existing snapshots stay in the timeline.",
                crate::ui::plural(better.stats.files, crate::ui::Noun::FILE),
                crate::sync_engine::human_bytes(better.stats.bytes)
            ));
            use_it = ActionButton::secondary("Use this folder")
                .state(ButtonState::from(!self.busy))
                .show(ui, pal)
                .clicked();
        });
        ui.gap(Gap::Item);
        if use_it {
            self.suggestions.insert(game.id.clone(), det);
            self.database_folder = None;
            actions.push(GameAction::ApplySuggestion);
        }
    }

    fn render_steam_accounts_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let steam_accounts = game.steam_account_roots();
        if steam_accounts.len() < 2 {
            return;
        }
        glass_frame_2(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_title(ui, pal, "Steam accounts (partial sync)");
            ui.small(
                egui::RichText::new(
                    "Multiple Steam accounts have saves for this game. Uncheck accounts you want to skip during backup and restore.",
                )
                .color(pal.text_3),
            );
            let mut account_toggles: Vec<(SteamAccountId, AccountSync)> = Vec::new();
            for acct in &steam_accounts {
                let mut checked = acct.enabled;
                let display = self.steam_account_display(&acct.account);
                ui.horizontal_wrapped(|ui| {
                    if ui.checkbox(&mut checked, display).changed() {
                        let sync = if checked {
                            AccountSync::On
                        } else {
                            AccountSync::Off
                        };
                        account_toggles.push((acct.account.clone(), sync));
                    }
                    if ActionButton::ghost("Open").compact().show(ui, pal).clicked() {
                        actions.push(GameAction::OpenFolder(acct.path.clone()));
                    }
                });
                ui.small(
                    egui::RichText::new(acct.path.display().to_string())
                        .monospace()
                        .color(pal.text_3),
                );
            }
            if steam_accounts.iter().all(|a| !a.enabled) {
                ui.small(
                    egui::RichText::new(
                        "No Steam accounts selected: nothing will be backed up for this game.",
                    )
                    .color(pal.warn_fg),
                );
            }
            if !account_toggles.is_empty() {
                self.with_game_mut(&game.id, |g| {
                    for (account, sync) in account_toggles {
                        g.set_steam_account_sync(&account, sync);
                    }
                });
            }
        });
        ui.gap(Gap::Item);
    }

    fn render_primary_save_folder_section(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        card_title(ui, pal, "Save folder");
        let current = game.save_dir.display().to_string();
        let mut focus = FieldFocus::Idle;
        let mut open_clicked = false;
        let mut browse_clicked = false;
        TrailingActionRow::new(("primary_save_folder", game.id.as_str()))
            .stack_below(FoldBelow::Standard)
            .show(
                ui,
                |ui| {
                    // What is typed stays in the draft until the player leaves the field.
                    let text =
                        self.save_folder_draft.text_mut(game.id.as_str(), &current);
                    let resp =
                        ui.add(text_field(text).desired_width(ui.available_width()));
                    focus = field_focus(ui, &resp);
                },
                |ui| {
                    if ui.button("Open").clicked() {
                        open_clicked = true;
                    }
                    if ui.button("Browse...").clicked() {
                        browse_clicked = true;
                    }
                },
            );
        if open_clicked {
            actions.push(GameAction::OpenFolder(game.save_dir.clone()));
        }
        if browse_clicked {
            actions.push(GameAction::ChooseFolder);
        }
        if let Some(typed) = self.save_folder_draft.after_field(focus) {
            self.apply_typed_save_folder(typed);
        }

        if let Some(t) = &game.save_dir_template {
            ui.small(
                egui::RichText::new(format!("Portable location: {t}"))
                    .monospace()
                    .color(pal.text_3),
            )
            .on_hover_text(
                "This is how another PC (or a reinstall) finds the same folder.",
            );
        }

        let is_entire = matches!(game.sync_selection, SyncSelectionMode::EntireFolder);
        ui.horizontal_wrapped(|ui| {
            if ui.radio(is_entire, "Everything in the folder").clicked() && !is_entire {
                self.with_game_mut(&game.id, |g| {
                    g.sync_selection = SyncSelectionMode::EntireFolder
                });
            }
            if ui
                .radio(!is_entire, "Only selected files / patterns")
                .clicked()
                && is_entire
            {
                let all = self.available_files_cache.clone();
                self.with_game_mut(&game.id, |g| {
                    g.sync_selection = SyncSelectionMode::SelectedFiles(all)
                });
            }
        });

        if let SyncSelectionMode::SelectedFiles(selected) = &game.sync_selection {
            self.render_selected_files_checklist(ui, pal, game, selected);
        }
    }

    fn render_selected_files_checklist(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        selected: &[String],
    ) {
        let patterns: Vec<&String> = selected
            .iter()
            .filter(|s| crate::pattern::has_glob_chars(s))
            .collect();
        if !patterns.is_empty() {
            ui.small(format!(
                "Patterns: {}",
                patterns
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let checklist_id =
            ui.make_persistent_id(("files_checklist_expanded", game.id.as_str()));
        let mut expanded =
            ui.data_mut(|d| d.get_temp::<bool>(checklist_id).unwrap_or(false));
        let total_files = self.available_files_cache.len();
        let shown_limit = if expanded {
            total_files
        } else {
            COLLAPSED_FILE_PREVIEW_LIMIT
        };
        let mut set: BTreeSet<String> = selected.iter().cloned().collect();
        let mut changed = false;
        let mut new_excludes: Vec<String> = Vec::new();
        let matcher = crate::pattern::PatternSet::new(selected);

        glass_frame_2(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if self.available_files_cache.is_empty() {
                ui.small(
                    egui::RichText::new("No files found in this folder yet.")
                        .color(pal.text_3),
                );
                return;
            }
            for f in self.available_files_cache.iter().take(shown_limit) {
                let mut checked = matcher.matches(f);
                if ui
                    .checkbox(&mut checked, egui::RichText::new(f).small_mono())
                    .changed()
                {
                    if checked {
                        set.insert(f.clone());
                    } else if !set.remove(f) {
                        new_excludes.push(f.clone());
                    }
                    changed = true;
                }
            }
            if total_files > COLLAPSED_FILE_PREVIEW_LIMIT {
                ui.gap(Gap::Tight);
                let toggle_text = if expanded {
                    "Show fewer files".to_string()
                } else {
                    format!("Show all {total_files} files")
                };
                if ActionButton::ghost(&toggle_text)
                    .compact()
                    .show(ui, pal)
                    .clicked()
                {
                    expanded = !expanded;
                    ui.data_mut(|d| d.insert_temp(checklist_id, expanded));
                }
            }
        });

        if changed {
            let list: Vec<String> = set.into_iter().collect();
            self.with_game_mut(&game.id, |g| {
                g.sync_selection = SyncSelectionMode::SelectedFiles(list);
                for f in new_excludes {
                    if !g.exclude_globs.contains(&f) {
                        g.exclude_globs.push(f);
                    }
                }
            });
        }
    }

    fn render_extra_folders_section(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        ui.gap(Gap::Group);
        card_title(ui, pal, "More folders for this game");
        ui.small(
            egui::RichText::new(
                "Settings, a second save location, or mod configuration. \"Same for every profile\" folders are not swapped when you switch profile.",
            )
            .color(pal.text_3),
        );
        let mut remove_root: Option<usize> = None;
        let mut root_edits: Vec<(usize, ExtraRootEdit)> = Vec::new();
        for (i, root) in game.extra_roots.iter().enumerate() {
            let acct_label = root
                .steam_account_id
                .as_ref()
                .map(|account| self.steam_account_display(account));
            render_extra_root_card(
                ui,
                pal,
                ExtraRootCardView {
                    root,
                    acct_label,
                    idx: i,
                },
                &mut root_edits,
                &mut remove_root,
                actions,
            );
        }
        if !root_edits.is_empty() || remove_root.is_some() {
            self.with_game_mut(&game.id, |g| {
                for (i, edit) in root_edits {
                    if let Some(r) = g.extra_roots.get_mut(i) {
                        r.enabled = edit.enabled;
                        r.shared_across_profiles = edit.shared_across_profiles;
                    }
                }
                if let Some(i) = remove_root {
                    g.extra_roots.remove(i);
                }
            });
        }
        self.render_add_extra_root_controls(ui, &game.id);
    }

    fn render_add_extra_root_controls(
        &mut self,
        ui: &mut egui::Ui,
        id: &crate::models::GameId,
    ) {
        ui.horizontal_wrapped(|ui| {
            combo_box("add_root_kind")
                .selected_text(self.add_root_kind.display_name())
                .show_ui(ui, |ui| {
                    for k in [RootKind::Saves, RootKind::Config, RootKind::Mods] {
                        ui.selectable_value(
                            &mut self.add_root_kind,
                            k,
                            k.display_name(),
                        );
                    }
                });
            if ui.button("Add folder...").clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                let kind = self.add_root_kind;
                self.with_game_mut(id, |g| {
                    let base = match kind {
                        RootKind::Saves => "saves",
                        RootKind::Config => "config",
                        RootKind::Mods => "mods",
                    };
                    let mut rid = base.to_string();
                    let mut n = 2;
                    while rid == crate::models::PRIMARY_ROOT_ID
                        || g.extra_roots.iter().any(|r| r.id == rid)
                    {
                        rid = format!("{base}_{n}");
                        n += 1;
                    }
                    let template = tokenize_path(&dir, &PathContext::for_game(g));
                    g.extra_roots.push(SaveRoot {
                        id: rid,
                        label: dir
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| kind.display_name().to_string()),
                        kind,
                        path: dir,
                        enabled: true,
                        shared_across_profiles: kind != RootKind::Saves,
                        template,
                        ..Default::default()
                    });
                });
            }
        });
    }

    fn render_excludes_section(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
    ) {
        ui.gap(Gap::Group);
        card_title(ui, pal, "Never back up");
        ui.small(
            egui::RichText::new(
                "One pattern per line, e.g. autosave*  or  Screenshots  or  **/*.log",
            )
            .color(pal.text_3),
        );
        let current = game.exclude_globs.join("\n");
        let text = self
            .game_excludes_draft
            .text_mut(game.id.as_str(), &current);
        let resp = ui.add(
            egui::TextEdit::multiline(text)
                .desired_rows(2)
                .desired_width(ui.available_width()),
        );
        let focus = field_focus(ui, &resp);
        if let Some(typed) = self.game_excludes_draft.after_field(focus) {
            self.apply_typed_game_excludes(typed);
        }
    }

    fn render_mods_section(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
    ) {
        ui.gap(Gap::Group);
        card_title(ui, pal, "Mod list");
        ui.small(
            egui::RichText::new(
                "SaveVault records which mods are installed with every snapshot and warns you before restoring a save made with a different setup. Only names are recorded, mod files are not copied.",
            )
            .color(pal.text_3),
        );
        let mut remove_mod: Option<usize> = None;
        let mut mod_toggles: Vec<(usize, bool)> = Vec::new();
        for (i, m) in game.mod_sources.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                let mut enabled = m.enabled;
                if ui.checkbox(&mut enabled, &m.label).changed() {
                    mod_toggles.push((i, enabled));
                }
                ui.label(
                    egui::RichText::new(m.path.display().to_string())
                        .small_mono()
                        .color(pal.text_3),
                );
                if ActionButton::ghost("Remove")
                    .compact()
                    .show(ui, pal)
                    .clicked()
                {
                    remove_mod = Some(i);
                }
            });
        }
        let mod_entry_noun = Noun::new("mod entry", "mod entries");
        if game.mod_sources.is_empty() {
            ui.small(
                egui::RichText::new("No mod folders found for this game.")
                    .color(pal.text_3),
            );
        } else if let Some(fp) = scan_mod_fingerprint_cached(self, game) {
            ui.small(format!(
                "{} installed right now.",
                plural(fp, mod_entry_noun)
            ));
        }
        if !mod_toggles.is_empty() || remove_mod.is_some() {
            self.with_game_mut(&game.id, |g| {
                for (i, e) in mod_toggles {
                    if let Some(m) = g.mod_sources.get_mut(i) {
                        m.enabled = e;
                    }
                }
                if let Some(i) = remove_mod {
                    g.mod_sources.remove(i);
                }
            });
            self.mods_cache = None;
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Add mods folder...").clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                self.with_game_mut(&game.id, |g| {
                    g.mod_sources.push(ModSource {
                        label: dir
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Mods".to_string()),
                        path: dir,
                        kind: ModSourceKind::Folder,
                        enabled: true,
                    });
                });
                self.mods_cache = None;
            }
            if ui
                .button("Add load order file...")
                .on_hover_text(
                    "plugins.txt, loadorder.txt, a Mod Organizer modlist.txt, ...",
                )
                .clicked()
                && let Some(file) = rfd::FileDialog::new().pick_file()
            {
                self.with_game_mut(&game.id, |g| {
                    g.mod_sources.push(ModSource {
                        label: "Load order".to_string(),
                        path: file,
                        kind: ModSourceKind::ListFile,
                        enabled: true,
                    });
                });
                self.mods_cache = None;
            }
        });
    }
}

struct ExtraRootCardView<'a> {
    root: &'a SaveRoot,
    acct_label: Option<String>,
    idx: usize,
}

struct ExtraRootEdit {
    enabled: bool,
    shared_across_profiles: bool,
}

fn render_extra_root_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    view: ExtraRootCardView<'_>,
    root_edits: &mut Vec<(usize, ExtraRootEdit)>,
    remove_root: &mut Option<usize>,
    actions: &mut Vec<GameAction>,
) {
    let root = view.root;
    let acct_label = view.acct_label;
    let idx = view.idx;
    glass_frame_2(pal, ui.density()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            let mut enabled = root.enabled;
            let mut shared = root.shared_across_profiles;
            let c1 = ui.checkbox(&mut enabled, "").changed();
            Badge::new(
                root.kind.display_name(),
                if root.enabled {
                    BadgeStyle::Accent
                } else {
                    BadgeStyle::Subtle
                },
            )
            .show(ui, pal);
            let display_label = acct_label.unwrap_or_else(|| root.label.clone());
            ui.label(display_label);
            let c2 = ui.checkbox(&mut shared, "Same for every profile").changed();
            if c1 || c2 {
                root_edits.push((
                    idx,
                    ExtraRootEdit {
                        enabled,
                        shared_across_profiles: shared,
                    },
                ));
            }
            if ActionButton::ghost("Open")
                .compact()
                .show(ui, pal)
                .clicked()
            {
                actions.push(GameAction::OpenFolder(root.path.clone()));
            }
            if ActionButton::ghost("Remove")
                .compact()
                .show(ui, pal)
                .clicked()
            {
                *remove_root = Some(idx);
            }
        });
        let include = if root.include.is_empty() {
            String::new()
        } else {
            format!("   only: {}", root.include.join(", "))
        };
        ui.label(
            egui::RichText::new(format!("{}{include}", root.path.display()))
                .small_mono()
                .color(pal.text_3),
        );
    });
}
