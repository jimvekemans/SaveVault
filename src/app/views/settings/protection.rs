//! Protection settings: auto-backup cadence, safety zips, detection database, and compaction.

use super::SettingsEffects;
use crate::app::SaveVaultApp;
use crate::app::views::field_focus;
use crate::app::views::sync_rate_text;
use crate::models::{ConflictPolicy, SyncRate};
use crate::ui::FieldWidth;
use crate::ui::{
    ActionButton, Badge, ButtonState, CardHeader, FormGrid, JizihubPalette, Noun,
    UiDensity, combo_box, panel_frame, plural, text_field,
};
use crate::ui::{Gap, Spacing};
use crate::ui::{LabelColumn, ReadableWidth};
use eframe::egui;

impl SaveVaultApp {
    pub(super) fn render_settings_protection(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> SettingsEffects {
        let mut effects = SettingsEffects::default();
        let density = ui.density();

        self.render_auto_protection_card(ui, pal, density, &mut effects);
        ui.add_space(density.gap_section);
        self.render_detection_settings_card(ui, pal, density, &mut effects);
        ui.add_space(density.gap_section);
        self.render_history_compaction_card(ui, pal, density);
        effects
    }

    fn render_auto_protection_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        effects: &mut SettingsEffects,
    ) {
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Automatic protection")
                .subtitle(
                    "Control when snapshots run, safety zips, and conflict resolution.",
                )
                .show(ui, pal);

            FormGrid::new("settings_protection_grid")
                .label_width(LabelColumn::Standard)
                .max_width(ReadableWidth::Standard)
                .show(ui, pal, |rows| {
                    rows.row("This PC is called", |ui| {
                        self.render_machine_name_input(ui, effects);
                    });
                    rows.row("Check all games", |ui| {
                        self.render_sync_cadence_combo(ui, effects);
                    });
                    rows.row("Conflict resolution", |ui| {
                        self.render_conflict_policy_combo(ui, pal, effects);
                    });
                });

            ui.gap(Gap::Item);
            if ui
                .checkbox(
                    &mut self.config.backup_on_game_exit,
                    "Take a snapshot when I close a game",
                )
                .changed()
            {
                effects.changed = true;
            }
            ui.horizontal_wrapped(|ui| {
                let keep_zips = ui.checkbox(
                    &mut self.config.safety_backups,
                    "Keep a safety zip before replacing files in a save folder",
                );
                let count = egui::DragValue::new(&mut self.config.safety_backup_keep)
                    .range(1..=100)
                    .prefix("last ")
                    .suffix(" per game");
                let kept = ui.add_enabled(self.config.safety_backups, count);
                effects.changed |= keep_zips.changed() || kept.changed();
            });
        });
    }

    fn render_machine_name_input(
        &mut self,
        ui: &mut egui::Ui,
        effects: &mut SettingsEffects,
    ) {
        if ui
            .add(
                text_field(&mut self.config.machine_name)
                    .desired_width(FieldWidth::Medium.within(ui)),
            )
            .on_hover_text(
                "Shown next to snapshots so you can tell your computers apart",
            )
            .changed()
        {
            effects.changed = true;
        }
    }

    fn render_sync_cadence_combo(
        &mut self,
        ui: &mut egui::Ui,
        effects: &mut SettingsEffects,
    ) {
        ui.horizontal_wrapped(|ui| {
            combo_box("global_sync_rate_combo")
                .selected_text(sync_rate_text(self.config.global_sync_rate))
                .show_ui(ui, |ui| {
                    for (rate, label) in [
                        (SyncRate::OnStartup, sync_rate_text(SyncRate::OnStartup)),
                        (SyncRate::Manual, sync_rate_text(SyncRate::Manual)),
                        (
                            SyncRate::EveryMinutes(self.custom_minutes_buffer),
                            "Every few minutes".to_string(),
                        ),
                    ] {
                        if ui
                            .selectable_value(
                                &mut self.config.global_sync_rate,
                                rate,
                                label,
                            )
                            .changed()
                        {
                            effects.changed = true;
                        }
                    }
                });
            if let SyncRate::EveryMinutes(mins) = &mut self.config.global_sync_rate
                && ui
                    .add(egui::DragValue::new(mins).range(1..=1440).suffix(" min"))
                    .changed()
            {
                self.custom_minutes_buffer = *mins;
                effects.changed = true;
            }
        });
    }

    fn render_conflict_policy_combo(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        effects: &mut SettingsEffects,
    ) {
        ui.vertical(|ui| {
            combo_box("conflict_policy")
                .selected_text(self.config.conflict_policy.display_name())
                .show_ui(ui, |ui| {
                    for p in [
                        ConflictPolicy::Ask,
                        ConflictPolicy::PreferLocal,
                        ConflictPolicy::PreferCloud,
                    ] {
                        if ui
                            .selectable_value(
                                &mut self.config.conflict_policy,
                                p,
                                p.display_name(),
                            )
                            .changed()
                        {
                            effects.changed = true;
                        }
                    }
                });
            ui.small(
                egui::RichText::new(
                    "If two PCs both have new saves, the other version is always kept in history or a safety zip.",
                )
                .color(pal.text_3),
            );
        });
    }

    fn render_detection_settings_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        effects: &mut SettingsEffects,
    ) {
        let is_busy = self.busy;
        let mut update_db_clicked = false;
        let db_ref = &self.db;
        let mut typed_excludes = None;

        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Finding games & saves").show(ui, pal);

            if ui
                .checkbox(
                    &mut self.config.auto_track_new_games,
                    "Protect newly installed games automatically",
                )
                .changed()
            {
                effects.changed = true;
            }
            if ui
                .checkbox(
                    &mut self.config.include_config_roots,
                    "Also back up game settings (graphics, key bindings) for new games",
                )
                .changed()
            {
                effects.changed = true;
            }
            if ui
                .checkbox(
                    &mut self.config.auto_update_detection_db,
                    "Keep the save location database up to date (weekly download from ludusavi-manifest)",
                )
                .changed()
            {
                effects.changed = true;
            }
            ui.gap(Gap::Tight);
            ui.horizontal_wrapped(|ui| {
                match db_ref {
                    Some(db) => {
                        Badge::accent(&format!(
                            "{} known",
                            plural(db.len(), Noun::GAME)
                        ))
                        .show(ui, pal);
                        if let Some(t) = db.meta.fetched_at {
                            ui.small(
                                egui::RichText::new(format!(
                                    "database from {}",
                                    t.format("%Y-%m-%d")
                                ))
                                .color(pal.text_3),
                            );
                        }
                    }
                    None => {
                        Badge::subtle("Database not loaded").show(ui, pal);
                        ui.small(
                            egui::RichText::new(
                                "Steam Cloud folders, smart scan, and learn-while-playing still work.",
                            )
                            .color(pal.text_3),
                        );
                    }
                }
                if ui
                    .add_enabled(!is_busy, egui::Button::new("Update now"))
                    .clicked()
                {
                    update_db_clicked = true;
                }
            });
            ui.gap(Gap::Item);
            ui.label("Never back up, for any game (one pattern per line)");
            let current = self.config.global_exclude_globs.join("\n");
            let text = self.global_excludes_draft.text_mut("global", &current);
            let resp = ui.add(
                egui::TextEdit::multiline(text)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text("e.g. *.log\nScreenshots"),
            );
            let focus = field_focus(ui, &resp);
            typed_excludes = self.global_excludes_draft.after_field(focus);
        });
        if let Some(typed) = typed_excludes {
            self.apply_typed_global_excludes(typed);
        }
        if update_db_clicked {
            self.start_db_update();
        }
    }

    fn render_history_compaction_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
    ) {
        let mut compact = false;
        let is_busy = self.busy;
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("History size & compaction")
                .subtitle(
                    "Snapshots are kept forever unless you compact. Compacting folds unlabelled snapshots older than the chosen age into a single starting point while keeping labelled snapshots and saving a backup of the old history first.",
                )
                .show(ui, pal);
            ui.horizontal_wrapped(|ui| {
                ui.label("Keep individual snapshots for");
                let mut days = self.compact_keep_days as i32;
                if ui
                    .add(egui::DragValue::new(&mut days).range(1..=3650).suffix(" days"))
                    .changed()
                {
                    self.compact_keep_days = days.clamp(1, 3650) as u32;
                    self.compact_confirming = false;
                }
                if !self.compact_confirming {
                    if ui
                        .add_enabled(
                            !is_busy,
                            egui::Button::new("Compact older snapshots..."),
                        )
                        .clicked()
                    {
                        self.compact_confirming = true;
                    }
                } else {
                    if ActionButton::primary("Yes, compact now")
                        .state(ButtonState::from(!is_busy))
                        .show(ui, pal)
                        .clicked()
                    {
                        compact = true;
                    }
                    if ui.button("Cancel").clicked() {
                        self.compact_confirming = false;
                    }
                }
            });
            if self.compact_confirming {
                ui.gap(Gap::Tight);
                ui.small(
                    egui::RichText::new(format!(
                        "Unlabelled snapshots older than {} cannot be restored one by one afterwards. Your other PCs switch to the shorter history on their next sync; update SaveVault on them first.",
                        plural(self.compact_keep_days as usize, Noun::DAY)
                    ))
                    .color(pal.warn_fg),
                );
            }
        });
        if compact {
            self.compact_confirming = false;
            self.start_compact_history(self.compact_keep_days);
        }
    }
}
