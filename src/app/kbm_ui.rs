//! Shared UI component for editing RetroArch Mouse & Keyboard (KBM) profiles,
//! multi-key combos, and RetroArch emulator hotkeys (used both per-game in `Controls & KBM`
//! and globally in `Settings -> Default KBM Override`).

use crate::kbm::keys::{
    KbmAction, KbmProfile, RetroArchHotkey, egui_key_to_binding_name,
};
use crate::kbm::mapping::{builtin_aim_overhaul_presets, resolve_aim_overhaul_preset};
use crate::models::GameId;
use crate::ui::CardFrame;
use crate::ui::TextLook;
use crate::ui::{
    ActionButton, Badge, CONTROL_HEIGHT, FormGrid, JizihubPalette, PillSelection,
    SegmentedPill, VectorIcon, add_styled_slider, card_title, combo_box, glass_frame_2,
};
use crate::ui::{FoldBelow, KEY_BUTTON_WIDTH, LabelColumn, ReadableWidth};
use crate::ui::{Gap, Spacing};
use crate::ui::{MENU_MIN_WIDTH, ScrollCap};
use eframe::egui;

#[derive(Debug, Clone, Copy, Default)]
pub struct KbmEditorOutcome {
    pub changed: bool,
    pub commit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KbmRebindScope {
    Game(GameId),
    DefaultTemplate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KbmRebindTarget {
    Action(KbmAction),
    Hotkey(RetroArchHotkey),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbmRebindState {
    pub scope: KbmRebindScope,
    pub target: KbmRebindTarget,
    pub slot: usize,
    pub armed_frame: u8,
    pub pending_solo_modifier: Option<&'static str>,
}

/// Mutable KBM profile + active capture state passed to [`KbmProfileEditor::show`].
pub struct KbmProfileTarget<'a> {
    pub profile: &'a mut KbmProfile,
    pub rebind: &'a mut Option<KbmRebindState>,
}

/// Fluent builder for editing mouse sensitivity, aim overhaul, action bindings, and hotkeys.
pub struct KbmProfileEditor<'a> {
    id_salt: &'a str,
    game_hint: Option<&'a str>,
    scope: KbmRebindScope,
}

impl<'a> KbmProfileEditor<'a> {
    pub fn new(id_salt: &'a str, scope: KbmRebindScope) -> Self {
        Self {
            id_salt,
            game_hint: None,
            scope,
        }
    }

    pub fn game_hint(mut self, game_hint: &'a str) -> Self {
        self.game_hint = Some(game_hint);
        self
    }

    /// Renders mouse sensitivity, DPI normalization, aiming overhaul, bindings, and hotkeys.
    /// Distinguishes continuous slider drags (`commit: false`) from finished edits (`commit: true`).
    pub fn show(
        self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        target: &mut KbmProfileTarget<'_>,
    ) -> KbmEditorOutcome {
        let mut outcome = KbmEditorOutcome::default();
        let pointer_down = ui.ctx().input(|i| i.pointer.any_down());

        if let Some((cap_target, slot, binding)) =
            poll_capture_for_scope(ui.ctx(), target.rebind, &self.scope)
        {
            match cap_target {
                KbmRebindTarget::Action(act) => {
                    target.profile.set_binding(act, slot, binding)
                }
                KbmRebindTarget::Hotkey(hk) => {
                    target.profile.set_hotkey(hk, slot, binding)
                }
            }
            outcome.changed = true;
            outcome.commit = true;
        }

        let hint = self
            .game_hint
            .map(str::to_string)
            .unwrap_or_else(|| target.profile.name.clone());
        render_mouse_aim_card(
            ui,
            pal,
            MouseAimCardContext {
                id_salt: self.id_salt,
                hint: &hint,
                pointer_down,
                profile: target.profile,
                outcome: &mut outcome,
            },
        );
        ui.gap(Gap::Item);
        render_action_bindings_section(
            ui,
            pal,
            BindingSectionContext {
                id_salt: self.id_salt,
                scope: &self.scope,
                profile: target.profile,
                rebind: target.rebind,
                outcome: &mut outcome,
            },
        );
        ui.gap(Gap::Group);
        render_hotkeys_section(
            ui,
            pal,
            BindingSectionContext {
                id_salt: self.id_salt,
                scope: &self.scope,
                profile: target.profile,
                rebind: target.rebind,
                outcome: &mut outcome,
            },
        );

        outcome
    }
}

const ACTION_QUICK_PICKS: &[&str] = &[
    "MouseLeft",
    "MouseRight",
    "MouseMiddle",
    "Mouse4",
    "Mouse5",
    "WheelUp",
    "WheelDown",
    "LShift",
    "RShift",
    "LCtrl",
    "RCtrl",
    "LAlt",
    "Space",
    "Tab",
    "Enter",
];

const HOTKEY_QUICK_PICKS: &[&str] = &[
    "Grave",
    "LAlt+F",
    "LAlt+Space",
    "LCtrl+Space",
    "LAlt+S",
    "LAlt+P",
    "LAlt+F5",
    "LAlt+F9",
    "LAlt+Backspace",
    "F1",
    "F2",
    "F3",
    "F4",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "Escape",
];

fn format_with_modifiers(mods: &egui::Modifiers, leaf: &str) -> String {
    let mut parts = Vec::new();
    if mods.ctrl {
        parts.push("LCtrl");
    }
    if mods.alt {
        parts.push("LAlt");
    }
    if mods.shift {
        parts.push("LShift");
    }
    parts.push(leaf);
    parts.join("+")
}

/// Checks `egui` events for single keys, standalone modifiers, or multi-key combos (e.g. `LAlt+F`).
fn poll_capture_for_scope(
    ctx: &egui::Context,
    rebind: &mut Option<KbmRebindState>,
    scope: &KbmRebindScope,
) -> Option<(KbmRebindTarget, usize, String)> {
    let state = rebind.as_mut()?;
    if &state.scope != scope {
        return None;
    }
    if state.armed_frame == 0 {
        state.armed_frame = 1;
        ctx.request_repaint();
        return None;
    }

    let events = ctx.input(|i| i.events.clone());
    let mut captured: Option<String> = None;
    let mut cancelled = false;

    for ev in &events {
        match ev {
            egui::Event::Key {
                key: egui::Key::Escape,
                pressed: true,
                modifiers,
                ..
            } => {
                if !modifiers.ctrl && !modifiers.alt && !modifiers.shift {
                    cancelled = true;
                } else {
                    captured = Some(format_with_modifiers(modifiers, "Escape"));
                }
                break;
            }
            egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } => {
                if let Some(name) = egui_key_to_binding_name(*key) {
                    captured = Some(format_with_modifiers(modifiers, name));
                    break;
                }
            }
            egui::Event::ModifiersChanged(mods) => {
                if mods.ctrl && !mods.alt && !mods.shift {
                    state.pending_solo_modifier = Some("LCtrl");
                } else if mods.alt && !mods.ctrl && !mods.shift {
                    state.pending_solo_modifier = Some("LAlt");
                } else if mods.shift && !mods.ctrl && !mods.alt {
                    state.pending_solo_modifier = Some("LShift");
                } else if !mods.ctrl
                    && !mods.alt
                    && !mods.shift
                    && let Some(solo) = state.pending_solo_modifier.take()
                {
                    captured = Some(solo.to_string());
                    break;
                } else {
                    state.pending_solo_modifier = None;
                }
            }
            egui::Event::PointerButton {
                button,
                pressed: true,
                modifiers,
                ..
            } => {
                let mbtn = match button {
                    egui::PointerButton::Primary => "MouseLeft",
                    egui::PointerButton::Secondary => "MouseRight",
                    egui::PointerButton::Middle => "MouseMiddle",
                    egui::PointerButton::Extra1 => "Mouse4",
                    egui::PointerButton::Extra2 => "Mouse5",
                };
                captured = Some(format_with_modifiers(modifiers, mbtn));
                break;
            }
            egui::Event::MouseWheel {
                delta, modifiers, ..
            } => {
                if delta.y > 0.05 {
                    captured = Some(format_with_modifiers(modifiers, "WheelUp"));
                    break;
                } else if delta.y < -0.05 {
                    captured = Some(format_with_modifiers(modifiers, "WheelDown"));
                    break;
                }
            }
            _ => {}
        }
    }

    if cancelled {
        *rebind = None;
        return None;
    }
    if let Some(binding) = captured {
        let target = state.target;
        let slot = state.slot;
        *rebind = None;
        return Some((target, slot, binding));
    }
    ctx.request_repaint();
    None
}

struct MouseAimCardContext<'a> {
    id_salt: &'a str,
    hint: &'a str,
    pointer_down: bool,
    profile: &'a mut KbmProfile,
    outcome: &'a mut KbmEditorOutcome,
}

fn render_mouse_aim_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    ctx: MouseAimCardContext<'_>,
) {
    let MouseAimCardContext {
        id_salt,
        hint,
        pointer_down,
        profile,
        outcome,
    } = ctx;
    let active_preset =
        resolve_aim_overhaul_preset(hint, profile.aiming_preset_id.as_deref());

    glass_frame_2(pal, ui.density()).show_card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            card_title(ui, pal, "Mouse aim, DPI & sensitivity");
            Badge::accent("Live 250 Hz").show(ui, pal);
            if profile.aiming_overhaul_enabled {
                Badge::accent("Aim overhaul on").show(ui, pal);
            }
        });
        ui.gap(Gap::Item);

        let aim_grid_salt = format!("{id_salt}_kbm_aim_grid");
        FormGrid::new(&aim_grid_salt)
            .label_width(LabelColumn::Standard)
            .max_width(ReadableWidth::Standard)
            .show(ui, pal, |grid| {
                grid.row("Mouse DPI", |ui| {
                    render_dpi_row(ui, pal, profile, pointer_down, outcome);
                });
                grid.row("Mouse sensitivity", |ui| {
                    render_sensitivity_row(ui, pal, profile, pointer_down, outcome);
                });
                grid.row("Anti-deadzone floor", |ui| {
                    render_deadzone_row(ui, pal, profile, pointer_down, outcome);
                });
            });

        if profile.aiming_overhaul_enabled {
            render_overhaul_dpi_summary(ui, pal, profile, active_preset, outcome);
        }

        ui.gap(Gap::Tight);
        ui.separator();
        ui.gap(Gap::Tight);
        render_aim_overhaul_controls(ui, pal, id_salt, profile, active_preset, outcome);
        ui.gap(Gap::Tight);
        render_mouse_behavior_toggles(ui, profile, outcome);
    });
}

fn render_dpi_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    profile: &mut KbmProfile,
    pointer_down: bool,
    outcome: &mut KbmEditorOutcome,
) {
    ui.horizontal_wrapped(|ui| {
        let mut dpi_i32 = profile.mouse_dpi.clamp(100, 32000) as i32;
        let resp = ui
            .add(
                egui::DragValue::new(&mut dpi_i32)
                    .range(100..=32000)
                    .speed(25.0)
                    .suffix(" DPI"),
            )
            .on_hover_text(
                "Set your physical mouse DPI so slow vs. fast hand speed maps to proportional camera rotation regardless of DPI.",
            );
        if resp.changed() {
            profile.mouse_dpi = dpi_i32.clamp(100, 32000) as u32;
            outcome.changed = true;
            if !pointer_down {
                outcome.commit = true;
            }
        }
        if resp.drag_stopped() {
            outcome.commit = true;
        }
        for dpi_preset in [400_u32, 800, 1600, 3200, 6400] {
            let selection = PillSelection::from(profile.mouse_dpi == dpi_preset);
            if SegmentedPill::new(&dpi_preset.to_string(), selection)
                .show(ui, pal)
                .clicked() {
                profile.mouse_dpi = dpi_preset;
                outcome.changed = true;
                outcome.commit = true;
            }
        }
    });
}

fn render_sensitivity_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    profile: &mut KbmProfile,
    pointer_down: bool,
    outcome: &mut KbmEditorOutcome,
) {
    ui.vertical(|ui| {
        ui.horizontal_wrapped(|ui| {
            let slider_w = 220.0_f32.min(ui.available_width().max(120.0));
            ui.spacing_mut().slider_width = slider_w;
            let resp = add_styled_slider(
                ui,
                pal,
                egui::Slider::new(&mut profile.mouse_sensitivity, 100.0..=65000.0)
                    .logarithmic(true)
                    .max_decimals(0)
                    .suffix("x"),
            );
            if resp.changed() {
                outcome.changed = true;
                if !pointer_down {
                    outcome.commit = true;
                }
            }
            if resp.drag_stopped() {
                outcome.commit = true;
            }
        });
        ui.horizontal_wrapped(|ui| {
            for (lbl, val) in [
                ("Low", 650.0_f32),
                ("Overhaul 1K", 1000.0_f32),
                ("Balanced", 1100.0_f32),
                ("High", 4000.0_f32),
                ("Ultra", 16000.0_f32),
                ("Max 65K", 65000.0_f32),
            ] {
                let selection = PillSelection::from(profile.mouse_sensitivity == val);
                if SegmentedPill::new(lbl, selection).show(ui, pal).clicked() {
                    profile.mouse_sensitivity = val;
                    outcome.changed = true;
                    outcome.commit = true;
                }
            }
        });
    });
}

fn render_deadzone_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    profile: &mut KbmProfile,
    pointer_down: bool,
    outcome: &mut KbmEditorOutcome,
) {
    let slider_w = 220.0_f32.min(ui.available_width().max(120.0));
    ui.spacing_mut().slider_width = slider_w;
    let mut dz_pct = profile.mouse_deadzone * 100.0;
    let resp = add_styled_slider(
        ui,
        pal,
        egui::Slider::new(&mut dz_pct, 0.0..=45.0)
            .step_by(1.0)
            .suffix("%"),
    )
    .on_hover_text(
        "Clears internal console analog stick deadzones so small mouse movements aim smoothly.",
    );
    if resp.changed() {
        profile.mouse_deadzone = (dz_pct / 100.0).clamp(0.0, 0.45);
        outcome.changed = true;
        if !pointer_down {
            outcome.commit = true;
        }
    }
    if resp.drag_stopped() {
        outcome.commit = true;
    }
}

fn render_overhaul_dpi_summary(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    profile: &mut KbmProfile,
    active_preset: &crate::kbm::mapping::GameAimOverhaulPreset,
    outcome: &mut KbmEditorOutcome,
) {
    let max_ips = (active_preset.reference_max_ips
        * (1000.0 / (profile.mouse_sensitivity as f64).max(1.0)))
    .max(0.1);
    let max_cms = max_ips * 2.54;
    ui.gap(Gap::Tight);
    ui.small(
        egui::RichText::new(format!(
            "Hand speed from 0 to {:.1} IPS ({:.0} cm/s) covers 0% to 100% turn speed at {} DPI.",
            max_ips, max_cms, profile.mouse_dpi
        ))
        .color(pal.text_2),
    );
    if profile.mouse_sensitivity > 3500.0 {
        ui.horizontal_wrapped(|ui| {
            ui.small(
                egui::RichText::new(
                    "Tip: High sensitivity (>3500x) compresses slow-vs-fast speed separation. Try Overhaul 1K (1000x).",
                )
                .color(pal.warn_fg),
            );
            if ActionButton::ghost("Use 1000x").compact().show(ui, pal).clicked() {
                profile.mouse_sensitivity = 1000.0;
                profile.mouse_deadzone = 0.14;
                outcome.changed = true;
                outcome.commit = true;
            }
        });
    }
}

fn render_aim_overhaul_controls(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    id_salt: &str,
    profile: &mut KbmProfile,
    active_preset: &crate::kbm::mapping::GameAimOverhaulPreset,
    outcome: &mut KbmEditorOutcome,
) {
    if ui
        .checkbox(
            &mut profile.aiming_overhaul_enabled,
            "Aim overhaul (counters built-in acceleration and crosshair lag)",
        )
        .on_hover_text(
            "Uses built-in game-specific inverse power curves and lead/brake pre-emphasis so slow vs. fast movement scales naturally and crosshair starts/stops crisply without manual calibration.",
        )
        .changed()
    {
        outcome.changed = true;
        outcome.commit = true;
    }

    if !profile.aiming_overhaul_enabled {
        return;
    }
    let grid_salt = format!("{id_salt}_kbm_aim_preset_grid");
    let grid = FormGrid::new(&grid_salt)
        .label_width(LabelColumn::Standard)
        .max_width(ReadableWidth::Standard);
    grid.show(ui, pal, |rows| {
        rows.row("Game profile", |ui| {
            let current_label = match profile.aiming_preset_id.as_deref() {
                None | Some("") | Some("auto") => {
                    format!("Auto-Match ({})", active_preset.title)
                }
                Some(_) => active_preset.title.to_string(),
            };
            combo_box((id_salt, "aim_overhaul_preset"))
                .selected_text(current_label)
                .show_ui(ui, |ui| {
                    let auto_selected = matches!(
                        profile.aiming_preset_id.as_deref(),
                        None | Some("") | Some("auto")
                    );
                    if ui
                        .selectable_label(auto_selected, "Auto-detect by game")
                        .clicked()
                    {
                        profile.aiming_preset_id = None;
                        outcome.changed = true;
                        outcome.commit = true;
                    }
                    for p in builtin_aim_overhaul_presets() {
                        let is_sel = profile.aiming_preset_id.as_deref() == Some(p.id);
                        if ui.selectable_label(is_sel, p.title).clicked() {
                            profile.aiming_preset_id = Some(p.id.to_string());
                            outcome.changed = true;
                            outcome.commit = true;
                        }
                    }
                });
        })
    });
    ui.small(
        egui::RichText::new(format!(
            "{} (γ={:.2} inverse curve, DZ {:.1}%/{:.1}%, lead +{:.0}%, stop-brake {:.0}%)",
            active_preset.engine_summary,
            active_preset.response_exponent,
            active_preset.internal_deadzone_x * 100.0,
            active_preset.internal_deadzone_y * 100.0,
            active_preset.lead_pre_emphasis * 100.0,
            active_preset.stop_brake_gain * 100.0,
        ))
        .color(pal.text_3),
    );
}

fn render_mouse_behavior_toggles(
    ui: &mut egui::Ui,
    profile: &mut KbmProfile,
    outcome: &mut KbmEditorOutcome,
) {
    ui.horizontal_wrapped(|ui| {
        if ui
            .checkbox(&mut profile.invert_y, "Invert mouse Y axis (pitch)")
            .changed()
        {
            outcome.changed = true;
            outcome.commit = true;
        }
        if ui
            .checkbox(
                &mut profile.auto_mouse_grab,
                "Auto-grab mouse cursor in RetroArch",
            )
            .changed()
        {
            outcome.changed = true;
            outcome.commit = true;
        }
    });
}

struct BindingSectionContext<'a> {
    id_salt: &'a str,
    scope: &'a KbmRebindScope,
    profile: &'a mut KbmProfile,
    rebind: &'a mut Option<KbmRebindState>,
    outcome: &'a mut KbmEditorOutcome,
}

fn render_action_bindings_section(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    ctx: BindingSectionContext<'_>,
) {
    let mut current_category = "";
    for &action in KbmAction::all() {
        let cat = action.category();
        if cat != current_category {
            if !current_category.is_empty() {
                ui.gap(Gap::Tight);
            }
            ui.strong(cat);
            current_category = cat;
        }
        let s0 = ctx.profile.binding(action, 0).to_string();
        let s1 = ctx.profile.binding(action, 1).to_string();
        if let Some((slot, val)) = render_binding_row(
            ui,
            pal,
            BindingRow {
                id_salt: ctx.id_salt,
                scope: ctx.scope,
                target: KbmRebindTarget::Action(action),
                key_id: action,
                label: action.label(),
                slot_values: [&s0, &s1],
                quick_picks: ACTION_QUICK_PICKS,
            },
            ctx.rebind,
        ) {
            ctx.profile.set_binding(action, slot, val);
            ctx.outcome.changed = true;
            ctx.outcome.commit = true;
        }
    }
}

fn render_hotkeys_section(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    ctx: BindingSectionContext<'_>,
) {
    glass_frame_2(pal, ui.density()).show_card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            card_title(ui, pal, "RetroArch hotkeys");
            if ctx.profile.capture_keyboard {
                Badge::accent("Key combos on").show(ui, pal);
            }
        });
        ui.small(
            egui::RichText::new(
                "Each hotkey is a normal RetroArch key binding: one key and/or one mouse button. \
                 SaveVault only reads your mouse; RetroArch handles the keys itself, so they work \
                 only while the game window has focus.",
            )
            .color(pal.text_3),
        );
        ui.gap(Gap::Tight);
        if ui
            .checkbox(
                &mut ctx.profile.capture_keyboard,
                "Read the keyboard for key combos (e.g. LAlt+F)",
            )
            .on_hover_text(
                "Off (recommended): hotkeys are single keys bound in RetroArch.\n\
                 On: the bridge also reads every keyboard while the game runs so hotkeys can be \
                 multi-key combos. This needs the optional keyboard line in the udev rule, which \
                 lets every program in your session read keystrokes, and combos then also fire \
                 while another window has focus.",
            )
            .changed()
        {
            ctx.outcome.changed = true;
            ctx.outcome.commit = true;
        }
        if ctx.profile.capture_keyboard {
            ui.small(
                egui::RichText::new(
                    "Keyboard capture is on: the bridge reads all keyboards while this game runs, \
                     even when another window is focused.",
                )
                .color(pal.warn_fg),
            );
        } else if ctx.profile.has_combo_hotkeys() {
            ui.small(
                egui::RichText::new(
                    "Some hotkeys below are key combos. They are inactive until keyboard capture \
                     is switched on; replace them with single keys to keep it off.",
                )
                .color(pal.warn_fg),
            );
        }
        ui.gap(Gap::Tight);

        let mut hk_category = "";
        for &hk in RetroArchHotkey::all() {
            let cat = hk.category();
            if cat != hk_category {
                if !hk_category.is_empty() {
                    ui.gap(Gap::Tight);
                }
                ui.strong(cat);
                hk_category = cat;
            }
            let s0 = ctx.profile.hotkey(hk, 0).to_string();
            let s1 = ctx.profile.hotkey(hk, 1).to_string();
            if let Some((slot, val)) = render_binding_row(
                ui,
                pal,
                BindingRow {
                    id_salt: ctx.id_salt,
                    scope: ctx.scope,
                    target: KbmRebindTarget::Hotkey(hk),
                    key_id: hk,
                    label: hk.label(),
                    slot_values: [&s0, &s1],
                    quick_picks: HOTKEY_QUICK_PICKS,
                },
                ctx.rebind,
            ) {
                ctx.profile.set_hotkey(hk, slot, val);
                ctx.outcome.changed = true;
                ctx.outcome.commit = true;
            }
        }
    });
}

/// One editable binding row: what it binds and the values in its two slots.
struct BindingRow<'a, K> {
    id_salt: &'a str,
    scope: &'a KbmRebindScope,
    target: KbmRebindTarget,
    key_id: K,
    label: &'a str,
    slot_values: [&'a str; 2],
    quick_picks: &'a [&'a str],
}

fn render_binding_row<K: Copy + std::hash::Hash + Eq + std::fmt::Debug>(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    row: BindingRow<'_, K>,
    rebind: &mut Option<KbmRebindState>,
) -> Option<(usize, String)> {
    let BindingRow {
        id_salt,
        scope,
        target,
        key_id,
        label,
        slot_values,
        quick_picks,
    } = row;
    let mut updated = None;
    let label = egui::RichText::new(label).color(pal.text_2);
    let mut slots = |ui: &mut egui::Ui| {
        for (slot, &current_val) in slot_values.iter().enumerate() {
            // A key and its picker stay together when the row wraps.
            ui.horizontal(|ui| {
            let is_capturing = rebind.as_ref().is_some_and(|r| {
                r.scope == *scope && r.target == target && r.slot == slot
            });
            let btn_text = if is_capturing {
                "Press key / combo... (Esc)".to_string()
            } else if current_val.is_empty() {
                if slot == 0 {
                    "Unbound".to_string()
                } else {
                    "+ Alternative".to_string()
                }
            } else {
                current_val.to_string()
            };

            let btn = egui::Button::new(
                egui::RichText::new(btn_text).small_mono().color(
                    if is_capturing {
                        pal.accent_contrast
                    } else if current_val.is_empty() {
                        pal.text_3
                    } else {
                        pal.text_1
                    },
                ),
            )
            .fill(if is_capturing {
                pal.accent
            } else {
                pal.glass_2
            })
            .stroke(egui::Stroke::new(
                1.0,
                if is_capturing {
                    pal.accent
                } else {
                    pal.border_strong
                },
            ))
            .min_size(egui::vec2(KEY_BUTTON_WIDTH, CONTROL_HEIGHT));

            if ui
                .add(btn)
                .on_hover_text(
                    "Click then press any key, mouse button, wheel, or modifier combo (e.g. LAlt+F)",
                )
                .clicked()
            {
                if is_capturing {
                    *rebind = None;
                } else {
                    *rebind = Some(KbmRebindState {
                        scope: scope.clone(),
                        target,
                        slot,
                        armed_frame: 0,
                        pending_solo_modifier: None,
                    });
                }
            }

            let picker =
                ActionButton::icon((id_salt, key_id, slot, "pick"), VectorIcon::ChevronDown)
                    .show(ui, pal)
                    .on_hover_text("Pick from a list");
            egui::Popup::menu(&picker).show(|ui| {
                ui.set_min_width(MENU_MIN_WIDTH);
                egui::ScrollArea::vertical().max_height(ScrollCap::Medium.points()).show(ui, |ui| {
                    if ui.selectable_label(current_val.is_empty(), "Not set").clicked() {
                        updated = Some((slot, String::new()));
                    }
                    for &pick in quick_picks {
                        if ui.selectable_label(current_val == pick, pick).clicked() {
                            updated = Some((slot, pick.to_string()));
                        }
                    }
                });
            });
            });
        }
    };
    // The shared label column beside the keys on a wide window; above them on a narrow one,
    // so a second key never drops into an empty half-row.
    if ui.available_width() >= FoldBelow::Form.points() {
        let label_width = LabelColumn::Standard.points();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(label_width, CONTROL_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(label_width);
                    ui.add(egui::Label::new(label).truncate());
                },
            );
            ui.horizontal_wrapped(|ui| slots(ui));
        });
    } else {
        ui.add(egui::Label::new(label).truncate());
        ui.horizontal_wrapped(|ui| slots(ui));
    }
    updated
}
