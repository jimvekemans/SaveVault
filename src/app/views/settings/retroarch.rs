//! RetroArch launcher path and global default Mouse & Keyboard settings.

use super::SettingsEffects;
use crate::app::SaveVaultApp;
use crate::app::kbm_ui::{KbmProfileEditor, KbmProfileTarget, KbmRebindScope};
use crate::ui::{
    ActionButton, BadgeStyle, CardHeader, JizihubPalette, TrailingActionRow, UiDensity,
    panel_frame,
};
use eframe::egui;

impl SaveVaultApp {
    pub(super) fn render_settings_retroarch(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> SettingsEffects {
        let mut effects = SettingsEffects::default();
        let density = UiDensity::from_width(ui.available_width());

        self.render_retroarch_launcher_card(ui, pal, density, &mut effects);
        ui.add_space(density.section_gap);
        self.render_default_kbm_template_card(ui, pal, density, &mut effects);
        effects
    }

    fn render_retroarch_launcher_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        effects: &mut SettingsEffects,
    ) {
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("RetroArch Launcher")
                .subtitle("Executable or command used when launching RetroArch games.")
                .show(ui, pal);

            ui.label("RetroArch binary / command:");
            let mut bin_changed = false;
            let mut reset_clicked = false;
            TrailingActionRow::new("retroarch_binary_row")
                .stack_below(360.0)
                .show(
                    ui,
                    |ui| {
                        if ui
                            .add(
                                egui::TextEdit::singleline(
                                    &mut self.config.retroarch_binary,
                                )
                                .desired_width(ui.available_width()),
                            )
                            .changed()
                        {
                            bin_changed = true;
                        }
                    },
                    |ui| {
                        if ui.button("Reset").clicked() {
                            reset_clicked = true;
                        }
                    },
                );
            if reset_clicked {
                self.config.retroarch_binary =
                    crate::models::default_retroarch_binary();
                effects.changed = true;
            } else if bin_changed {
                effects.changed = true;
            }
        });
    }

    fn render_default_kbm_template_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        effects: &mut SettingsEffects,
    ) {
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Default KBM Override Template")
                .badge("NEW GAMES", BadgeStyle::Subtle)
                .subtitle(
                    "Applied automatically when you enable Mouse & Keyboard overrides on a new RetroArch game.",
                )
                .show(ui, pal);
            if ActionButton::secondary("Reset Template to FPS Defaults")
                .show(ui, pal)
                .clicked()
            {
                self.config.default_kbm_profile = crate::models::KbmProfile::default();
                effects.changed = true;
            }
            ui.add_space(8.0);
            let mut target = KbmProfileTarget {
                profile: &mut self.config.default_kbm_profile,
                rebind: &mut self.kbm_rebind,
            };
            let kbm_outcome = KbmProfileEditor::new(
                "default_kbm_template",
                KbmRebindScope::DefaultTemplate,
            )
            .show(ui, pal, &mut target);
            if kbm_outcome.commit {
                self.kbm_dirty_default = false;
                effects.changed = true;
            } else if kbm_outcome.changed {
                self.kbm_dirty_default = true;
            }
        });
    }
}
