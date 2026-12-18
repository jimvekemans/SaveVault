//! RetroArch launcher path, the switch for the optional mouse & keyboard controls, and their
//! default template.

use super::SettingsEffects;
use crate::app::SaveVaultApp;
use crate::app::kbm_ui::{KbmProfileEditor, KbmProfileTarget, KbmRebindScope};
use crate::app::plugins_ui::OfferLook;
use crate::models::MouseKeyboardControls;
use crate::plugins::{MOUSE_LOOK, PluginError};
use crate::ui::FoldBelow;
use crate::ui::{
    ActionButton, CardHeader, JizihubPalette, Noun, TrailingActionRow, UiDensity,
    notice_frame, panel_frame, plural, text_field,
};
use crate::ui::{Gap, Spacing};
use eframe::egui;

impl SaveVaultApp {
    pub(super) fn render_settings_retroarch(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> SettingsEffects {
        let mut effects = SettingsEffects::default();
        let density = ui.density();

        self.render_retroarch_launcher_card(ui, pal, density, &mut effects);
        ui.add_space(density.gap_section);
        self.render_mouse_keyboard_switch_card(ui, pal, density);
        if self.config.mouse_keyboard_controls.is_on() {
            ui.add_space(density.gap_section);
            self.render_default_kbm_template_card(ui, pal, density, &mut effects);
        }
        effects
    }

    fn render_mouse_keyboard_switch_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
    ) {
        let mut wanted = self.config.mouse_keyboard_controls;
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Mouse & keyboard controls")
                .subtitle("Play RetroArch games that expect a gamepad with your mouse and keyboard.")
                .show(ui, pal);
            let mut on = wanted.is_on();
            if ui
                .checkbox(&mut on, "Add mouse & keyboard controls to RetroArch games")
                .changed()
            {
                wanted = if on {
                    MouseKeyboardControls::On
                } else {
                    MouseKeyboardControls::Off
                };
            }
            ui.gap(Gap::Item);
            notice_frame(pal, density, pal.warn_fg).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    egui::RichText::new("While this is on, SaveVault:").color(pal.text_1),
                );
                for line in [
                    "adds a few lines to RetroArch's settings for each game you give these controls, and takes them out again when you turn this off;",
                    "on Linux, installs the Mouse look plugin (see Plugins) and runs its helper while those games are open. It reads your mouse and passes it to RetroArch as a gamepad stick. It needs a one-time permission, which a game's Controls tab shows you how to give. Turning this off removes the plugin again.",
                ] {
                    ui.label(egui::RichText::new(format!("•  {line}")).color(pal.text_2));
                }
            });
            if wanted.is_on() && cfg!(target_os = "linux") {
                ui.gap(Gap::Item);
                self.render_plugin_offer(ui, pal, MOUSE_LOOK, OfferLook::Inline);
            }
        });
        if wanted != self.config.mouse_keyboard_controls {
            self.set_mouse_keyboard_controls(wanted);
        }
    }

    /// Flips the switch, saves it, and brings RetroArch's files in line with it.
    fn set_mouse_keyboard_controls(&mut self, wanted: MouseKeyboardControls) {
        let before = self.config.mouse_keyboard_controls;
        self.config.mouse_keyboard_controls = wanted;
        if self.save_config().is_err() {
            self.config.mouse_keyboard_controls = before;
            return;
        }
        if self.ctx.is_read_only() {
            return;
        }
        let update = crate::retroarch::update_retroarch_for_controls(
            &self.ctx.paths().config_path,
            &self.config,
        );
        if let Some(failure) = update.failures.first() {
            self.set_error_status(format!(
                "Saved, but RetroArch's settings for {} could not be changed: {}",
                failure.game, failure.reason
            ));
        } else {
            let message = match (wanted, update.games) {
                (MouseKeyboardControls::On, _) => {
                    "Mouse & keyboard controls are on. Set them up in a RetroArch game's Controls tab."
                        .to_string()
                }
                (MouseKeyboardControls::Off, 0) => {
                    "Mouse & keyboard controls are off.".to_string()
                }
                (MouseKeyboardControls::Off, games) => format!(
                    "Mouse & keyboard controls are off. SaveVault's lines were taken out of RetroArch's settings for {}.",
                    plural(games, Noun::GAME)
                ),
            };
            self.set_status(message);
        }
        // Last, so a download in progress is what the status line says.
        if let Err(err) = self.follow_controls_with_plugin(wanted) {
            self.set_error_status(err.to_string());
        }
    }

    /// Turning the controls on fetches the mouse-look plugin when this system has a download of
    /// it; turning them off deletes the downloaded copy.
    fn follow_controls_with_plugin(
        &mut self,
        wanted: MouseKeyboardControls,
    ) -> Result<(), PluginError> {
        match wanted {
            MouseKeyboardControls::On => {
                if cfg!(target_os = "linux") && self.mouse_look_helper().is_none() {
                    self.start_plugin_install(MOUSE_LOOK);
                }
            }
            MouseKeyboardControls::Off => {
                self.remove_plugin(MOUSE_LOOK)?;
            }
        }
        Ok(())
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
            CardHeader::new("RetroArch launcher")
                .subtitle("Executable or command used when launching RetroArch games.")
                .show(ui, pal);

            let mut bin_changed = false;
            let mut reset_clicked = false;
            TrailingActionRow::new("retroarch_binary_row")
                .stack_below(FoldBelow::Standard)
                .show(
                    ui,
                    |ui| {
                        if ui
                            .add(
                                text_field(&mut self.config.retroarch_binary)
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
            CardHeader::new("Default mouse & keyboard template")
                .subtitle(
                    "Applied automatically when you enable Mouse & Keyboard overrides on a new RetroArch game.",
                )
                .show(ui, pal);
            if ActionButton::secondary("Reset to FPS defaults")
                .show(ui, pal)
                .clicked()
            {
                self.config.default_kbm_profile = crate::models::KbmProfile::default();
                effects.changed = true;
            }
            ui.gap(Gap::Item);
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
