//! Per-game schedule, provider cross-sync, safety backups, trial history, and danger zone.

use super::GameAction;
use crate::app::SaveVaultApp;
use crate::app::trial_ui::TrialHistoryView;
use crate::app::views::sync_rate_text;
use crate::detect::version::detect_launcher_version_preview;
use crate::game_version::{observe_installed_version_with_roots, provider_roots_for};
use crate::models::{DetectionSource, GameEntry, SyncRate, VersionTracking};
use crate::providers::find_multi_provider_groups;
use crate::safety::{SafetyBackup, list_safety_backups, safety_root};
use crate::sync_engine::human_bytes;
use crate::ui::{
    ActionButton, ButtonState, FormGrid, JizihubPalette, TrailingActionRow, card_title,
    combo_box, danger_zone_frame, text_field,
};
use crate::ui::{FoldBelow, LabelColumn, ReadableWidth};
use crate::ui::{Gap, Spacing};
use eframe::egui;

impl SaveVaultApp {
    pub(super) fn detail_advanced(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        self.render_game_protection_schedule(ui, pal, game, actions);
        ui.gap(Gap::Group);
        self.render_game_versions_section(ui, pal, game);
        ui.gap(Gap::Group);
        self.render_safety_backups_section(ui, pal, game, actions);
        self.render_trial_history(ui, pal, TrialHistoryView { game, actions });
        ui.gap(Gap::Section);
        render_game_danger_zone(
            ui,
            pal,
            ButtonState::from(!self.busy && game.trial.is_none()),
            actions,
        );
    }

    fn render_game_protection_schedule(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let id = game.id.clone();
        let global_rate = self.config.global_sync_rate;

        let mut enabled = game.enabled;
        if ui.checkbox(&mut enabled, "Protect this game").changed() {
            self.with_game_mut(&id, |g| g.enabled = enabled);
        }

        ui.gap(Gap::Tight);
        let mut rate = game.sync_rate_override;
        let mut rate_changed = false;
        let mut choice = game.backup_on_exit;
        let mut exit_changed = false;
        let global_exit = self.config.backup_on_game_exit;

        FormGrid::new("game_advanced_schedule_grid")
            .label_width(LabelColumn::Standard)
            .max_width(ReadableWidth::Narrow)
            .compact_below(FoldBelow::Wide)
            .show(ui, pal, |rows| {
                rows.row("Check for changes", |ui| {
                    render_game_rate_combo(
                        ui,
                        global_rate,
                        &mut rate,
                        &mut rate_changed,
                    );
                });
                rows.row("When I close the game", |ui| {
                    render_game_exit_combo(
                        ui,
                        global_exit,
                        &mut choice,
                        &mut exit_changed,
                    );
                });
            });

        if rate_changed {
            self.with_game_mut(&id, |g| g.sync_rate_override = rate);
        }
        if exit_changed {
            self.with_game_mut(&id, |g| g.backup_on_exit = choice);
        }

        self.render_cross_store_link_checkbox(ui, game);

        ui.gap(Gap::Item);
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Export saves as .zip...")
                .on_hover_text("To share with a friend or keep elsewhere")
                .clicked()
            {
                actions.push(GameAction::Export);
            }
            if ui.button("Detect location again").clicked() {
                self.with_game_mut(&id, |g| {
                    if g.detection
                        .as_ref()
                        .is_some_and(|d| d.source == DetectionSource::Manual)
                    {
                        g.detection = None;
                    }
                });
                actions.push(GameAction::Rescan);
            }
        });
    }

    fn render_game_versions_section(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
    ) {
        if self.manual_version_draft_for.as_ref() != Some(&game.id) {
            self.manual_version_draft = game.manual_version.clone().unwrap_or_default();
            self.manual_version_draft_for = Some(game.id.clone());
        }
        card_title(ui, pal, "Game versions");
        ui.small(
            egui::RichText::new(
                "Optionally tag snapshots with the installed release and keep the last save of each old version across updates (ideal for early-access games).",
            )
            .color(pal.text_3),
        );
        ui.gap(Gap::Tight);

        let id = game.id.clone();
        let roots = provider_roots_for(&self.config, game.provider);
        let launcher_ver = detect_launcher_version_preview(game, &roots);
        let mut tracking = game.version_tracking;
        let mut tracking_changed = false;
        let mut apply_manual = false;

        FormGrid::new("game_advanced_versions_grid")
            .label_width(LabelColumn::Standard)
            .max_width(ReadableWidth::Narrow)
            .compact_below(FoldBelow::Wide)
            .show(ui, pal, |rows| {
                rows.row("Track versions", |ui| {
                    combo_box("game_version_tracking")
                        .selected_text(tracking.display_name())
                        .show_ui(ui, |ui| {
                            for mode in [
                                VersionTracking::Off,
                                VersionTracking::Auto,
                                VersionTracking::Manual,
                            ] {
                                tracking_changed |= ui
                                    .selectable_value(
                                        &mut tracking,
                                        mode,
                                        mode.display_name(),
                                    )
                                    .changed();
                            }
                        });
                });
                if tracking != VersionTracking::Off {
                    rows.value_row("Detected by launcher", |ui| match &launcher_ver {
                        Some(v) => {
                            ui.label(format!(
                                "{} ({})",
                                v.name,
                                v.source.display_name()
                            ));
                        }
                        None => {
                            ui.small(
                                egui::RichText::new(
                                    "Your launcher doesn't report versions. Switch to Manual.",
                                )
                                .color(pal.text_3),
                            );
                        }
                    });
                    rows.row("Manual version", |ui| {
                        let hint = if tracking == VersionTracking::Auto {
                            "Optional override (e.g. 0.7.2)"
                        } else {
                            "e.g. 0.7.2"
                        };
                        let draft = &mut self.manual_version_draft;
                        let mut apply_enter = false;
                        let mut apply_click = false;
                        TrailingActionRow::new(("manual_version_row", id.as_str()))
                            .stack_below(FoldBelow::Narrow)
                            .show(
                                ui,
                                |ui| {
                                    let resp = ui.add(
                                        text_field(draft)
                                            .hint_text(hint)
                                            .desired_width(ui.available_width()),
                                    );
                                    if resp.lost_focus()
                                        && ui
                                            .input(|i| i.key_pressed(egui::Key::Enter))
                                    {
                                        apply_enter = true;
                                    }
                                },
                                |ui| {
                                    if ActionButton::secondary("Apply")
                                        .show(ui, pal)
                                        .clicked()
                                    {
                                        apply_click = true;
                                    }
                                },
                            );
                        apply_manual = apply_enter || apply_click;
                    });
                }
            });

        if tracking_changed {
            self.with_game_mut(&id, |g| {
                g.version_tracking = tracking;
                if tracking != VersionTracking::Off {
                    observe_installed_version_with_roots(g, &roots, chrono::Utc::now());
                }
            });
            self.invalidate_timeline();
        }
        if apply_manual {
            let trimmed = self.manual_version_draft.trim().to_string();
            let manual_opt = (!trimmed.is_empty()).then_some(trimmed);
            self.with_game_mut(&id, |g| {
                g.manual_version = manual_opt;
                observe_installed_version_with_roots(g, &roots, chrono::Utc::now());
            });
            self.invalidate_timeline();
            self.set_status("Updated manual game version.");
        }
    }

    fn render_cross_store_link_checkbox(
        &mut self,
        ui: &mut egui::Ui,
        game: &GameEntry,
    ) {
        let multi = find_multi_provider_groups(&self.config.games);
        let Some(stores) = multi.get(&game.game_slug) else {
            return;
        };
        let names: Vec<&str> = stores.iter().map(|p| p.display_name()).collect();
        let mut linked = game.sync_across_providers;
        if ui
            .checkbox(
                &mut linked,
                format!("Share saves between my copies on {}", names.join(" and ")),
            )
            .on_hover_text(
                "The newest saves are copied to the other store's save folder on every snapshot",
            )
            .changed()
        {
            let slug = game.game_slug.clone();
            for g in &mut self.config.games {
                if g.game_slug == slug {
                    g.sync_across_providers = linked;
                }
            }
            self.persist_config();
        }
    }

    fn render_safety_backups_section(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                card_title(ui, pal, "Safety backups");
            },
            |ui| {
                if ActionButton::ghost("Open folder")
                    .compact()
                    .show(ui, pal)
                    .clicked()
                {
                    actions.push(GameAction::OpenFolder(safety_root(&self.config)));
                }
            },
        );
        ui.small(
            egui::RichText::new(
                "Before SaveVault replaces files in the save folder (restore, profile switch, newer cloud saves) it keeps a zip of what was there.",
            )
            .color(pal.text_3),
        );
        if self.safety_cache.as_ref().map(|(g, _)| g) != Some(&game.id) {
            self.safety_cache =
                Some((game.id.clone(), list_safety_backups(&self.config, game)));
        }
        let backups = self
            .safety_cache
            .as_ref()
            .map(|(_, b)| b.clone())
            .unwrap_or_default();
        if backups.is_empty() {
            ui.small(egui::RichText::new("None yet.").color(pal.text_3));
            return;
        }
        for backup in backups.iter().take(20) {
            render_safety_backup_row(
                ui,
                pal,
                backup,
                &mut self.confirm_delete_safety,
                actions,
            );
        }
    }
}

fn like_everything_else(global_rate: SyncRate) -> String {
    let global = match global_rate {
        SyncRate::Manual => "only when I click".to_string(),
        SyncRate::OnStartup => "when SaveVault starts".to_string(),
        every => sync_rate_text(every).to_lowercase(),
    };
    format!("Like everything else ({global})")
}

fn render_game_rate_combo(
    ui: &mut egui::Ui,
    global_rate: SyncRate,
    rate: &mut Option<SyncRate>,
    rate_changed: &mut bool,
) {
    let current = match *rate {
        None => like_everything_else(global_rate),
        Some(r) => sync_rate_text(r),
    };
    combo_box("game_sync_rate")
        .selected_text(current)
        .show_ui(ui, |ui| {
            *rate_changed |= ui
                .selectable_value(rate, None, like_everything_else(global_rate))
                .changed();
            for choice in [
                SyncRate::OnStartup,
                SyncRate::Manual,
                SyncRate::EveryMinutes(5),
                SyncRate::EveryMinutes(15),
                SyncRate::EveryMinutes(60),
            ] {
                *rate_changed |= ui
                    .selectable_value(rate, Some(choice), sync_rate_text(choice))
                    .changed();
            }
        });
}

fn render_game_exit_combo(
    ui: &mut egui::Ui,
    global_exit: bool,
    choice: &mut Option<bool>,
    exit_changed: &mut bool,
) {
    let text = |c: Option<bool>| match c {
        None => format!(
            "Like everything else ({})",
            if global_exit { "snapshot" } else { "nothing" }
        ),
        Some(true) => "Always take a snapshot".to_string(),
        Some(false) => "Do nothing".to_string(),
    };
    combo_box("game_exit_backup")
        .selected_text(text(*choice))
        .show_ui(ui, |ui| {
            for c in [None, Some(true), Some(false)] {
                *exit_changed |= ui.selectable_value(choice, c, text(c)).changed();
            }
        });
}

fn render_safety_backup_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    b: &SafetyBackup,
    confirm_delete_safety: &mut Option<std::path::PathBuf>,
    actions: &mut Vec<GameAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(b.created.format("%Y-%m-%d %H:%M").to_string());
        ui.label(
            egui::RichText::new(format!("{} · {}", b.reason, human_bytes(b.bytes)))
                .small()
                .color(pal.text_3),
        );
        if ActionButton::ghost("Put back").compact().show(ui, pal)
            .on_hover_text("Copies these files back into the save folder (a new safety backup of the current files is made first)")
            .clicked()
        {
            actions.push(GameAction::Undo(b.path.clone()));
        }
        if ActionButton::ghost("Show file").compact().show(ui, pal).clicked() {
            actions.push(GameAction::OpenFolder(b.path.clone()));
        }
        if confirm_delete_safety.as_ref() == Some(&b.path) {
            if ActionButton::danger("Delete?").compact().show(ui, pal)
                .clicked()
            {
                actions.push(GameAction::DeleteSafetyBackup(b.path.clone()));
            }
            if ActionButton::ghost("Cancel").compact().show(ui, pal).clicked() {
                *confirm_delete_safety = None;
            }
        } else if ActionButton::quiet_danger("Delete").compact().show(ui, pal)
            .on_hover_text("Permanently delete this safety backup zip")
            .clicked()
        {
            *confirm_delete_safety = Some(b.path.clone());
        }
    });
}

fn render_game_danger_zone(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    purge_state: ButtonState,
    actions: &mut Vec<GameAction>,
) {
    danger_zone_frame(pal, ui.density()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            egui::RichText::new("Danger zone")
                .strong()
                .color(pal.error_fg),
        );
        ui.small(
            egui::RichText::new(
                "Removing a game or erasing backups never deletes your live save files on disk.",
            )
            .color(pal.text_2),
        );
        ui.gap(Gap::Tight);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Stop tracking this game...").clicked() {
                actions.push(GameAction::Remove);
            }
            if ActionButton::danger("Delete all backups...")
                .state(purge_state)
                .show(ui, pal)
                .on_hover_text("Permanently erase all snapshots, safety zips, and trial logs for this game (never deletes live saves)")
                .on_disabled_hover_text("End the temporary trial first.")
                .clicked()
            {
                actions.push(GameAction::PurgeBackups);
            }
        });
    });
}
