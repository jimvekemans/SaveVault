//! Per-game save profiles: switch, rename, delete, and branch new runs.

use super::GameAction;
use crate::app::SaveVaultApp;
use crate::models::GameEntry;
use crate::profiles::{ProfileSummary, profile_summaries};
use crate::ui::{
    ActionButton, Badge, ButtonState, FormGrid, JizihubPalette, ScrollWheelBehavior,
    SplitHeader, TrailingActionRow, VectorIcon, card_title, glass_frame_2,
    relative_time_human, text_field,
};
use crate::ui::{FoldBelow, LabelColumn, ReadableWidth, RowHeight};
use crate::ui::{Gap, Spacing};
use eframe::egui;

impl SaveVaultApp {
    pub(super) fn detail_profiles(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        ui.label(
            egui::RichText::new(
                "Profiles are separate sets of saves for the same game: another character, a modded run, \
                 someone else on this PC. Switching swaps the files in the game's save folder; each profile \
                 keeps its own timeline.",
            )
            .color(pal.text_2),
        );
        ui.gap(Gap::Item);
        if game.is_placeholder() {
            ui.label("Profiles become available once the game's save folder is known.");
            return;
        }

        if self.profile_cache.as_ref().map(|(id, _)| id) != Some(&game.id) {
            self.profile_cache =
                Some((game.id.clone(), profile_summaries(&self.config, &game.id)));
        }
        let summaries = self
            .profile_cache
            .as_ref()
            .map(|(_, s)| s.clone())
            .unwrap_or_default();
        let running = self.running.contains(&game.id);

        for p in &summaries {
            self.render_profile_summary_card(ui, pal, game, p, running, actions);
            ui.gap(Gap::Tight);
        }
        if running {
            ui.small(
                egui::RichText::new("Close the game to switch profiles.")
                    .color(pal.warn_fg),
            );
        }

        ui.gap(Gap::Item);
        self.render_new_profile_card(ui, pal, actions);
    }

    fn render_profile_summary_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        p: &ProfileSummary,
        running: bool,
        actions: &mut Vec<GameAction>,
    ) {
        glass_frame_2(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let is_busy = self.busy;
            let mut start_rename = false;
            SplitHeader::new(("profile_header", game.id.as_str(), p.id.as_str()))
                .row_height(RowHeight::Control)
                .stack_below(FoldBelow::Wide)
                .wheel(ScrollWheelBehavior::VerticalParent)
                .show(
                    ui,
                    |ui| {
                        card_title(ui, pal, &p.name);
                        if p.active {
                            Badge::accent("In use").show(ui, pal);
                        }
                        if !p.note.is_empty() {
                            ui.label(
                                egui::RichText::new(&p.note).small().color(pal.text_3),
                            );
                        }
                    },
                    |ui| {
                        if !p.active {
                            if ActionButton::secondary("Switch to this")
                                .state(ButtonState::from(!is_busy && !running))
                                .show(ui, pal)
                                .on_hover_text("Saves your current profile first, then puts this profile's files in place")
                                .clicked()
                            {
                                actions.push(GameAction::SwitchProfile(p.id.clone()));
                            }
                            if !p.id.is_empty()
                                && ActionButton::quiet_danger("Delete")
                                    .show(ui, pal)
                                    .clicked()
                            {
                                actions.push(GameAction::DeleteProfile(p.id.clone()));
                            }
                        }
                        if ui.button("Rename").clicked() {
                            start_rename = true;
                        }
                    },
                );
            if start_rename {
                self.renaming_profile = Some((p.id.clone(), p.name.clone()));
            }
            ui.small(
                egui::RichText::new(match &p.last_snapshot {
                    Some(c) => format!(
                        "Last snapshot {} ({})",
                        relative_time_human(c.unix_time),
                        c.timestamp
                    ),
                    None => "No snapshots yet: starts fresh.".to_string(),
                })
                .color(pal.text_3),
            );
            if let Some((rid, text)) = self.renaming_profile.as_mut()
                && *rid == p.id
            {
                let mut done = false;
                let mut save_name = false;
                TrailingActionRow::new(("rename_profile", rid.as_str()))
                    .stack_below(FoldBelow::Standard)
                    .show(
                        ui,
                        |ui| {
                            ui.add(
                                text_field(text)
                                    .desired_width(ui.available_width()),
                            );
                        },
                        |ui| {
                            if ui.button("Save name").clicked() {
                                save_name = true;
                            }
                            if ui.button("Cancel").clicked() {
                                done = true;
                            }
                        },
                    );
                if save_name {
                    actions.push(GameAction::RenameProfile {
                        profile_id: rid.clone(),
                        name: text.clone(),
                    });
                }
                if done {
                    self.renaming_profile = None;
                }
            }
        });
    }

    fn render_new_profile_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        actions: &mut Vec<GameAction>,
    ) {
        glass_frame_2(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_title(ui, pal, "New profile");
            ui.gap(Gap::Tight);

            let new_profile = &mut self.new_profile;
            let mut clear_branch = false;
            let mut create_clicked = false;
            let busy = self.busy;
            FormGrid::new("new_profile_grid")
                .label_width(LabelColumn::Narrow)
                .max_width(ReadableWidth::Narrow)
                .compact_below(FoldBelow::Wide)
                .show(ui, pal, |rows| {
                    rows.row("Name", |ui| {
                        ui.add(
                            text_field(&mut new_profile.name)
                                .hint_text("e.g. Mage, Hardcore run, Sam")
                                .desired_width(ui.available_width()),
                        );
                    });
                    rows.row("Note", |ui| {
                        ui.add(
                            text_field(&mut new_profile.note)
                                .hint_text("optional")
                                .desired_width(ui.available_width()),
                        );
                    });
                    rows.row("Start from", |ui| {
                        if let Some((_, commit)) = &new_profile.from_commit {
                            let short = commit[..commit.len().min(7)].to_string();
                            ui.horizontal(|ui| {
                                Badge::accent(&format!("Snapshot {short}"))
                                    .show(ui, pal);
                                if ActionButton::icon("clear_branch", VectorIcon::Close)
                                    .compact()
                                    .show(ui, pal)
                                    .clicked()
                                {
                                    clear_branch = true;
                                }
                            });
                        } else {
                            ui.horizontal_wrapped(|ui| {
                                ui.radio_value(
                                    &mut new_profile.copy_current,
                                    false,
                                    "Fresh start (no saves)",
                                );
                                ui.radio_value(
                                    &mut new_profile.copy_current,
                                    true,
                                    "Copy of current saves",
                                );
                            });
                        }
                    });
                    rows.full_row(|ui| {
                        ui.checkbox(
                            &mut new_profile.switch_after,
                            "Switch to it right away",
                        );
                    });
                    rows.full_row(|ui| {
                        let ready = !busy && !new_profile.name.trim().is_empty();
                        if ActionButton::primary("Create profile")
                            .state(ButtonState::from(ready))
                            .show(ui, pal)
                            .clicked()
                        {
                            create_clicked = true;
                        }
                    });
                });
            if clear_branch {
                self.new_profile.from_commit = None;
            }
            if create_clicked {
                actions.push(GameAction::CreateProfile);
            }
        });
    }
}
