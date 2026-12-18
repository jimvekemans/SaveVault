//! First-run onboarding view for selecting store folders and scanning installed games.

use crate::app::{SaveVaultApp, ScanMode};
use crate::models::ProviderLibraryConfig;
use crate::ui::ReadableWidth;
use crate::ui::{
    ActionButton, Badge, ButtonState, JizihubPalette, Noun, glass_frame_3, page_title,
    plural, readable_column,
};
use crate::ui::{Gap, Spacing};
use eframe::egui;
use std::collections::BTreeSet;

impl SaveVaultApp {
    pub(crate) fn render_onboarding(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        ui.gap(Gap::Group);
        readable_column(ui, ReadableWidth::Standard, |ui| {
            glass_frame_3(pal, ui.density()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    page_title(ui, pal, "Let's protect your saves");
                    Badge::accent("Welcome").show(ui, pal);
                });
                ui.gap(Gap::Tight);
                ui.label(
                    egui::RichText::new(
                        "SaveVault finds your installed games and where they keep their saves, then keeps a history of every \
                         change on this PC. Nothing leaves this computer unless you connect a cloud later in Settings.",
                    )
                    .color(pal.text_2),
                );
                ui.gap(Gap::Group);
                self.render_onboarding_store_choice(ui, pal);
                ui.gap(Gap::Group);
                self.render_onboarding_actions(ui, pal);
            });
        });
    }

    fn render_onboarding_actions(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        ui.horizontal_wrapped(|ui| {
            if ActionButton::primary("Find my games and protect them")
                .state(ButtonState::from(!self.busy))
                .show(ui, pal)
                .clicked()
            {
                self.config.onboarding_done = true;
                self.persist_config();
                self.start_scan(ScanMode::Interactive);
            }
            if ui.button("I'll add games myself").clicked() {
                self.config.onboarding_done = true;
                self.persist_config();
                self.add_game_draft.open = true;
            }
        });
        ui.gap(Gap::Tight);
        let db_count = self.db.as_ref().map(|d| d.len());
        let status_note = match db_count {
            Some(n) => {
                format!("Save location database ready ({}).", plural(n, Noun::GAME))
            }
            None if self.busy => "Preparing the save location database...".to_string(),
            None => {
                "Save location database not available; SaveVault will use its own scan."
                    .to_string()
            }
        };
        ui.small(egui::RichText::new(status_note).color(pal.text_3));
    }

    /// "Look in:" with a switch for every store that has a folder on this PC.
    fn render_onboarding_store_choice(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let mut changed = false;
        let tracked: BTreeSet<_> =
            self.config.games.iter().map(|g| g.provider).collect();
        let is_present = |library: &ProviderLibraryConfig| {
            tracked.contains(&library.provider)
                || library.library_paths.iter().any(|path| path.exists())
        };
        if !self.config.provider_libraries.iter().any(is_present) {
            ui.label(
                egui::RichText::new(
                    "No game store folders found on this PC yet. You can add games yourself.",
                )
                .color(pal.text_2),
            );
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Look in").color(pal.text_2));
            for library in self
                .config
                .provider_libraries
                .iter_mut()
                .filter(|l| is_present(l))
            {
                changed |= ui
                    .checkbox(&mut library.enabled, library.provider.display_name())
                    .changed();
            }
        });
        ui.small(
            egui::RichText::new(
                "Stores not listed have no folder or game on this PC yet. Change this any time in Settings.",
            )
            .color(pal.text_3),
        );
        if changed {
            self.persist_config();
        }
    }
}
