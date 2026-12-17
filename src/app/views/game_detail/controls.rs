//! Per-game RetroArch ROM attachment, Mouse & Keyboard bindings, and bridge readiness.

use super::{CommitPersistence, GameAction, RetroArchMetaUpdate};
use crate::app::kbm_ui::{KbmProfileEditor, KbmProfileTarget, KbmRebindScope};
use crate::app::{BridgeAction, SaveVaultApp};
use crate::models::{GameEntry, RetroArchGameMeta};
use crate::ui::{
    ActionButton, Badge, JizihubPalette, UiDensity, ViewportClass, card_title,
    subcard_frame,
};
use eframe::egui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KbmBridgeDemand {
    NeedsKeyboard,
    MouseOnly,
}

impl From<bool> for KbmBridgeDemand {
    fn from(wants_keyboard: bool) -> Self {
        if wants_keyboard {
            Self::NeedsKeyboard
        } else {
            Self::MouseOnly
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GameRunState {
    Running,
    Stopped,
}

impl From<bool> for GameRunState {
    fn from(running: bool) -> Self {
        if running {
            Self::Running
        } else {
            Self::Stopped
        }
    }
}

struct KbmHeaderView<'a> {
    density: UiDensity,
    run_state: GameRunState,
    game: &'a GameEntry,
    meta: &'a mut RetroArchGameMeta,
}

struct KbmHeaderOutcome {
    modified: bool,
    commit: bool,
    toggled_on: bool,
    status_note: Option<String>,
}

impl SaveVaultApp {
    pub(super) fn detail_controls(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let density = UiDensity::from_width(ui.available_width());
        let Some(mut meta) = game.retroarch.clone() else {
            render_attach_rom_card(ui, pal, density, actions);
            return;
        };

        let run_state = GameRunState::from(self.running.contains(&game.id));
        let header = self.render_kbm_override_header_card(
            ui,
            pal,
            KbmHeaderView {
                density,
                run_state,
                game,
                meta: &mut meta,
            },
            actions,
        );

        if meta.kbm_enabled {
            self.render_bridge_setup_status(
                ui,
                pal,
                KbmBridgeDemand::from(meta.kbm_profile.capture_keyboard),
            );
        }

        ui.add_space(6.0);
        let mut target = KbmProfileTarget {
            profile: &mut meta.kbm_profile,
            rebind: &mut self.kbm_rebind,
        };
        let editor_outcome = KbmProfileEditor::new(
            game.id.as_str(),
            KbmRebindScope::Game(game.id.clone()),
        )
        .game_hint(&game.name)
        .show(ui, pal, &mut target);

        let modified = header.modified || editor_outcome.changed;
        if editor_outcome.changed {
            meta.kbm_customized = true;
        }
        if modified || editor_outcome.commit {
            actions.push(GameAction::UpdateRetroArchMeta(RetroArchMetaUpdate {
                meta: Box::new(meta),
                persistence: if header.commit || editor_outcome.commit {
                    CommitPersistence::CommitAndSync
                } else {
                    CommitPersistence::LivePreviewOnly
                },
                bridge_action: BridgeAction::from(header.toggled_on),
                status_note: header.status_note,
            }));
        }
    }

    fn render_kbm_override_header_card(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        view: KbmHeaderView<'_>,
        actions: &mut Vec<GameAction>,
    ) -> KbmHeaderOutcome {
        let density = view.density;
        let compact = matches!(density.viewport, ViewportClass::Compact);
        let is_running = view.run_state == GameRunState::Running;
        let game = view.game;
        let meta = view.meta;
        let mut out = KbmHeaderOutcome {
            modified: false,
            commit: false,
            toggled_on: false,
            status_note: None,
        };
        let tip = if is_running {
            "This game is currently running: keybinding and mouse sensitivity edits apply live within ~200 ms without restarting."
        } else {
            "Saved per game. You can edit sensitivity and bindings both before and during gameplay; new games inherit your Default KBM Template from Settings."
        };

        subcard_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                Badge::subtle(&meta.core_name).show(ui, pal);
                if is_running {
                    Badge::accent("Changes apply live").show(ui, pal);
                }
                let toggle_label = if compact {
                    "Use mouse & keyboard (KBM)"
                } else {
                    "Use mouse & keyboard (KBM) for this game"
                };
                if ui
                    .checkbox(&mut meta.kbm_enabled, toggle_label)
                    .on_hover_text(tip)
                    .changed()
                {
                    if meta.kbm_enabled && !meta.kbm_customized {
                        meta.kbm_profile = self.config.default_kbm_profile.clone();
                        meta.kbm_customized = true;
                    }
                    out.toggled_on = meta.kbm_enabled;
                    out.modified = true;
                    out.commit = true;
                    out.status_note = Some(if meta.kbm_enabled {
                        format!("Enabled KBM override for {} (applied live).", game.name)
                    } else {
                        format!("Disabled KBM override for {}.", game.name)
                    });
                }
            });

            if !compact || is_running {
                ui.small(egui::RichText::new(tip).color(if is_running {
                    pal.ok_fg
                } else {
                    pal.text_3
                }));
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let reset_lbl = if compact {
                    "Reset to default"
                } else {
                    "Reset to default KBM template"
                };
                if ui
                    .button(reset_lbl)
                    .on_hover_text("Overwrite this game's KBM bindings & sensitivity from Settings -> RetroArch & KBM")
                    .clicked()
                {
                    meta.kbm_profile = self.config.default_kbm_profile.clone();
                    meta.kbm_customized = true;
                    out.modified = true;
                    out.commit = true;
                    out.status_note = Some(format!(
                        "Reset {} KBM profile to your default template.",
                        game.name
                    ));
                }
                let save_lbl = if compact {
                    "Save as default"
                } else {
                    "Save as default for new games"
                };
                if ActionButton::secondary(save_lbl)
                    .show(ui, pal)
                    .on_hover_text("Use this game's current sensitivity and bindings as the default template when enabling KBM on future games")
                    .clicked()
                {
                    actions.push(GameAction::SaveDefaultKbmTemplate(Box::new(
                        meta.kbm_profile.clone(),
                    )));
                }
            });
        });
        out
    }

    /// Tells the user whether mouse look can work on this machine and how to fix it if not.
    fn render_bridge_setup_status(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        demand: KbmBridgeDemand,
    ) {
        use crate::retroarch::BridgeSetup;
        let setup = self
            .bridge_setup
            .get_or_insert_with(crate::retroarch::check_bridge_setup)
            .clone();
        let mut recheck = false;
        ui.add_space(6.0);
        match setup {
            BridgeSetup::Ready { keyboards_readable } => {
                ui.horizontal_wrapped(|ui| {
                    ui.small(
                        egui::RichText::new(
                            "Mouse look is ready. SaveVault reads mouse motion only while this game runs.",
                        )
                        .color(pal.ok_fg),
                    );
                });
                if demand == KbmBridgeDemand::NeedsKeyboard && !keyboards_readable {
                    ui.horizontal_wrapped(|ui| {
                        ui.small(
                            egui::RichText::new(
                                "Key combos are on, but SaveVault may not read the keyboard. Uncomment the optional keyboard line in /etc/udev/rules.d/69-savevault-uinput.rules, or switch key combos off.",
                            )
                            .color(pal.warn_fg),
                        );
                        recheck |= ActionButton::ghost("Check again").compact().show(ui, pal).clicked();
                    });
                }
            }
            BridgeSetup::NeedsSetup(reason) => {
                render_bridge_needs_setup_card(ui, pal, &reason, &mut recheck);
            }
            BridgeSetup::Unavailable(reason) => {
                ui.horizontal_wrapped(|ui| {
                    ui.small(
                        egui::RichText::new(format!(
                            "Mouse look is unavailable: {reason} Keys and mouse buttons still work through RetroArch."
                        ))
                        .color(pal.warn_fg),
                    );
                    recheck |= ActionButton::ghost("Check again").compact().show(ui, pal).clicked();
                });
            }
        }
        if recheck {
            self.bridge_setup = None;
        }
    }
}

fn render_attach_rom_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    density: UiDensity,
    actions: &mut Vec<GameAction>,
) {
    subcard_frame(pal, density).show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_title(ui, pal, "Set up RetroArch launch & controls");
        ui.label(
            egui::RichText::new(
                "Attach a ROM file so SaveVault can launch this game directly in RetroArch and manage per-game Mouse & Keyboard bindings.",
            )
            .color(pal.text_2),
        );
        ui.add_space(4.0);
        if ActionButton::primary("Pick ROM file...").show(ui, pal).clicked() {
            actions.push(GameAction::AttachRetroArchRom);
        }
    });
}

fn render_bridge_needs_setup_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    reason: &str,
    recheck: &mut bool,
) {
    let density = UiDensity::from_width(ui.available_width());
    subcard_frame(pal, density).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            Badge::accent("One-time setup needed").show(ui, pal);
            ui.label(egui::RichText::new(reason).color(pal.warn_fg));
        });
        ui.small(
            egui::RichText::new(
                "Mouse look needs permission to create a virtual pad and read mouse motion (never the keyboard). Run this once in a terminal, then check again:",
            )
            .color(pal.text_2),
        );
        let command = crate::retroarch::udev_install_commands();
        ui.add(
            egui::Label::new(
                egui::RichText::new(&command)
                    .monospace()
                    .small()
                    .color(pal.text_1),
            )
            .wrap(),
        );
        ui.horizontal(|ui| {
            if ui.button("Copy command").clicked() {
                ui.ctx().copy_text(command.clone());
            }
            *recheck |= ui.button("Check again").clicked();
        });
    });
}
