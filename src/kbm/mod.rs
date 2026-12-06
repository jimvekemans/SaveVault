//! Cross-platform Keyboard & Mouse key definitions, profile models, and aim/combo mapping.
//!
//! Linux-specific `uinput` / `evdev` device code lives in `evdev.rs` and `bridge.rs`, which are
//! compiled only into the `retroarch-mkb-bridge` binary so the main library crate stays 100% safe.

pub mod keys;
pub mod mapping;

/// Name of the virtual right-stick device created by `retroarch-mkb-bridge`.
pub const VIRTUAL_DEVICE_NAME: &str = "SaveVault Mouse Look";
/// Identity on `BUS_VIRTUAL`. These are not USB ids and deliberately match no real controller.
pub const VIRTUAL_VENDOR_ID: u16 = 0x5356;
pub const VIRTUAL_PRODUCT_ID: u16 = 0x0001;
/// The udev rule users install once so the bridge may create its pad and read mouse motion.
pub const UDEV_RULE: &str = include_str!("../../assets/69-savevault-uinput.rules");
/// File name the udev rule is installed under in `/etc/udev/rules.d/`.
pub const UDEV_RULE_FILE: &str = "69-savevault-uinput.rules";

#[cfg(test)]
mod tests {
    use super::keys::*;
    use super::mapping::*;
    use eframe::egui::Key as EguiKey;

    #[test]
    fn unified_key_table_maps_every_ui_key_to_evdev_and_retroarch() {
        for key in [
            EguiKey::ArrowUp,
            EguiKey::ArrowDown,
            EguiKey::ArrowLeft,
            EguiKey::ArrowRight,
            EguiKey::Tab,
            EguiKey::Backspace,
            EguiKey::Enter,
            EguiKey::Space,
            EguiKey::Insert,
            EguiKey::Delete,
            EguiKey::Home,
            EguiKey::End,
            EguiKey::PageUp,
            EguiKey::PageDown,
            EguiKey::Comma,
            EguiKey::Backslash,
            EguiKey::Slash,
            EguiKey::OpenBracket,
            EguiKey::CloseBracket,
            EguiKey::Backtick,
            EguiKey::Minus,
            EguiKey::Period,
            EguiKey::Equals,
            EguiKey::Semicolon,
            EguiKey::Quote,
            EguiKey::A,
            EguiKey::Z,
            EguiKey::Num0,
            EguiKey::Num9,
            EguiKey::F1,
            EguiKey::F12,
        ] {
            let name = egui_key_to_binding_name(key)
                .unwrap_or_else(|| panic!("missing binding name for {key:?}"));
            assert!(
                binding_to_evdev_code(name).is_some(),
                "missing evdev code for {name}"
            );
            assert!(
                binding_to_retroarch_cfg(name).1.is_some(),
                "missing RetroArch cfg mapping for {name}"
            );
        }
    }

    #[test]
    fn combo_resolver_prioritizes_chords_and_suppresses_conflicts() {
        let mut p = KbmProfile::default();
        p.set_hotkey(RetroArchHotkey::FastForwardToggle, 0, "LAlt+F".to_string());
        p.set_hotkey(RetroArchHotkey::FastForwardHold, 0, "Grave".to_string());

        let mut resolver = ComboResolver::from_profile(&p);
        let lalt = binding_to_evdev_code("LAlt").unwrap();
        let f_key = binding_to_evdev_code("F").unwrap();
        let grave = binding_to_evdev_code("Grave").unwrap();

        let state_f = resolver.resolve(&[f_key].into_iter().collect());
        assert!(state_f.buttons[3]);
        assert!(!state_f.buttons[13]);

        let state_combo = resolver.resolve(&[lalt, f_key].into_iter().collect());
        assert!(state_combo.buttons[13]);
        assert!(!state_combo.buttons[3]);

        let state_post_release = resolver.resolve(&[f_key].into_iter().collect());
        assert!(!state_post_release.buttons[13]);
        assert!(!state_post_release.buttons[3]);

        let _ = resolver.resolve(&[grave].into_iter().collect());
        let state_grave = resolver.resolve(&[grave].into_iter().collect());
        assert!(state_grave.buttons[12]);

        let state_f_again = resolver.resolve(&[f_key].into_iter().collect());
        assert!(state_f_again.buttons[3]);
    }

    #[test]
    fn aim_preset_resolution_avoids_false_substring_matches() {
        assert_eq!(
            resolve_aim_overhaul_preset("Black (Europe)", None).id,
            "black_ps2"
        );
        assert_eq!(
            resolve_aim_overhaul_preset("Tom Clancy's Splinter Cell: Blacklist", None)
                .id,
            "console_fps_default"
        );
        assert_eq!(
            resolve_aim_overhaul_preset("Black & White", None).id,
            "console_fps_default"
        );
        assert_eq!(
            resolve_aim_overhaul_preset("Rayman Legends", None).id,
            "console_fps_default"
        );
        assert_eq!(
            resolve_aim_overhaul_preset("Friends: The One with All the Trivia", None)
                .id,
            "console_fps_default"
        );
        assert_eq!(
            resolve_aim_overhaul_preset("Metroid Prime Hunters (USA)", None).id,
            "nds_3ds_shooter"
        );
    }

    #[test]
    fn mouse_look_math_respects_sensitivity_deadzone_and_invert_y() {
        let p = KbmProfile {
            mouse_sensitivity: 1100.0,
            mouse_dpi: 800,
            mouse_deadzone: 0.14,
            invert_y: false,
            ..Default::default()
        };
        let mut st = MouseLookState::from_profile(&p);
        let (rx, ry) = st.compute_right_stick(12.0, -4.0);
        assert!(rx > 0 && ry < 0);

        let mut inv = MouseLookState::from_profile(&KbmProfile {
            invert_y: true,
            ..p
        });
        let (rx2, ry2) = inv.compute_right_stick(12.0, -4.0);
        assert_eq!(rx2, rx);
        assert_eq!(ry2, -ry);
    }

    #[test]
    fn mapper_comes_to_rest_and_late_ticks_do_not_read_as_speed_spikes() {
        for overhaul in [true, false] {
            let p = KbmProfile {
                aiming_overhaul_enabled: overhaul,
                aiming_preset_id: Some("black_ps2".to_string()),
                ..Default::default()
            };
            let mut st = MouseLookState::from_profile_for_game(&p, "Black (Europe)");
            for _ in 0..20 {
                st.compute_right_stick(20.0, 5.0);
            }
            assert!(
                !st.is_at_rest(),
                "moving mapper must keep ticking (overhaul={overhaul})"
            );

            // Feeding zeros must settle within a bounded time, after which more zero ticks
            // change nothing: that is what lets the bridge sleep while the mouse is still.
            let mut settled_after = None;
            for tick in 0..2000 {
                st.compute_right_stick(0.0, 0.0);
                if st.is_at_rest() {
                    settled_after = Some(tick);
                    break;
                }
            }
            assert!(
                settled_after.is_some(),
                "never came to rest (overhaul={overhaul})"
            );
            assert_eq!(st.compute_right_stick(0.0, 0.0), (0, 0));
            assert!(st.is_at_rest());
        }

        // An on-time tick is passed through untouched (calibration is preserved) ...
        let p = KbmProfile::default();
        let mut on_time = MouseLookState::from_profile(&p);
        let mut plain = MouseLookState::from_profile(&p);
        assert_eq!(
            on_time.compute_right_stick_timed(12.0, -4.0, NOMINAL_TICK_SECS),
            plain.compute_right_stick(12.0, -4.0)
        );
        // ... while a tick that ran twice as long with twice the counts is the same hand speed.
        let mut late = MouseLookState::from_profile(&p);
        let mut reference = MouseLookState::from_profile(&p);
        assert_eq!(
            late.compute_right_stick_timed(24.0, -8.0, NOMINAL_TICK_SECS * 2.0),
            reference.compute_right_stick(12.0, -4.0)
        );
    }

    #[test]
    fn hotkey_only_resolver_never_emits_in_game_actions() {
        let mut p = KbmProfile::default();
        p.set_hotkey(RetroArchHotkey::FastForwardToggle, 0, "LAlt+F".to_string());
        let mut resolver = ComboResolver::from_profile_hotkeys(&p);
        let lalt = binding_to_evdev_code("LAlt").unwrap();
        let f_key = binding_to_evdev_code("F").unwrap();
        let w_key = binding_to_evdev_code("W").unwrap();

        // F and W are in-game actions: RetroArch binds them natively, the bridge stays out.
        let state = resolver.resolve(&[f_key, w_key].into_iter().collect());
        assert!(state.buttons.iter().all(|b| !b));
        assert_eq!((state.lx, state.ly), (0, 0));

        let state = resolver.resolve(&[lalt, f_key].into_iter().collect());
        assert!(state.buttons[13]);
    }

    #[test]
    fn mouse_overhaul_proportional_speed_slow_vs_fast() {
        let p = KbmProfile {
            mouse_sensitivity: 1000.0,
            mouse_dpi: 800,
            mouse_deadzone: 0.14,
            aiming_overhaul_enabled: true,
            aiming_preset_id: Some("black_ps2".to_string()),
            ..Default::default()
        };

        let steady_rx = |dx: f64| -> i32 {
            let mut st = MouseLookState::from_profile_for_game(&p, "Black (Europe)");
            let mut last = 0;
            for _ in 0..4 {
                last = st.compute_right_stick(dx, 0.0).0;
            }
            last
        };

        let rx_slow = steady_rx(2.0);
        let rx_med = steady_rx(12.0);
        let rx_fast = steady_rx(35.0);
        assert!(
            rx_slow > 0 && rx_slow < rx_med && rx_med < rx_fast && rx_fast < 32767,
            "expected slow < med < fast < 32767, got {rx_slow}, {rx_med}, {rx_fast}"
        );
    }

    #[test]
    fn mouse_overhaul_dpi_normalization_invariance() {
        let mk_state = |dpi: u32| -> i32 {
            let p = KbmProfile {
                mouse_sensitivity: 1000.0,
                mouse_dpi: dpi,
                mouse_deadzone: 0.14,
                aiming_overhaul_enabled: true,
                aiming_preset_id: Some("black_ps2".to_string()),
                ..Default::default()
            };
            let mut st = MouseLookState::from_profile_for_game(&p, "Black (Europe)");
            let counts = 8.0 * (dpi as f64 / 800.0);
            st.compute_right_stick(counts, 0.0).0
        };

        let rx_800 = mk_state(800);
        let rx_1600 = mk_state(1600);
        let rx_3200 = mk_state(3200);
        assert_eq!(rx_800, rx_1600);
        assert_eq!(rx_1600, rx_3200);
    }

    #[test]
    fn mouse_overhaul_counters_viscous_start_and_stop() {
        let p = KbmProfile {
            mouse_sensitivity: 1000.0,
            mouse_dpi: 800,
            mouse_deadzone: 0.14,
            aiming_overhaul_enabled: true,
            aiming_preset_id: Some("black_ps2".to_string()),
            ..Default::default()
        };
        let mut st = MouseLookState::from_profile_for_game(&p, "Black (Europe)");

        let (rx_first, _) = st.compute_right_stick(10.0, 0.0);
        let (rx_steady, _) = st.compute_right_stick(10.0, 0.0);
        assert!(
            rx_first > rx_steady,
            "expected lead boost on initial step: first={rx_first}, steady={rx_steady}"
        );

        let _ = st.compute_right_stick(30.0, 0.0);
        let (rx_stop, _) = st.compute_right_stick(0.0, 0.0);
        let (rx_after, _) = st.compute_right_stick(0.0, 0.0);
        assert!(rx_stop <= 0, "expected <= 0 on stop tick, got {rx_stop}");
        assert_eq!(rx_after, 0, "expected exact 0 after stop tick");
    }

    #[test]
    fn mouse_overhaul_toggle_checkbox_switches_curves() {
        let base = KbmProfile {
            mouse_sensitivity: 1000.0,
            mouse_dpi: 800,
            mouse_deadzone: 0.14,
            aiming_overhaul_enabled: true,
            aiming_preset_id: Some("black_ps2".to_string()),
            ..Default::default()
        };
        let mut overhaul =
            MouseLookState::from_profile_for_game(&base, "Black (Europe)");
        assert_eq!(overhaul.preset.id, "black_ps2");
        let (rx_on, _) = overhaul.compute_right_stick(10.0, 0.0);

        let mut raw = MouseLookState::from_profile_for_game(
            &KbmProfile {
                aiming_overhaul_enabled: false,
                ..base
            },
            "Black (Europe)",
        );
        let (rx_off, _) = raw.compute_right_stick(10.0, 0.0);
        assert_ne!(rx_on, rx_off);
    }

    #[test]
    fn mouse_overhaul_conserves_total_turn_distance_on_fast_large_swipe() {
        let p = KbmProfile {
            mouse_sensitivity: 2500.0,
            mouse_dpi: 800,
            mouse_deadzone: 0.0,
            aiming_overhaul_enabled: true,
            aiming_preset_id: Some("black_ps2".to_string()),
            ..Default::default()
        };
        let preset = resolve_aim_overhaul_preset("Black (Europe)", Some("black_ps2"));
        let mut med_filt = 0.0_f64;
        let mut fast_filt = 0.0_f64;
        let simulated_turn = |u_filt: &mut f64, rx: i32| -> f64 {
            let u = (rx as f64) / 32767.0;
            *u_filt = 0.125 * u + 0.875 * *u_filt;
            let mag = u_filt.abs();
            if mag <= preset.internal_deadzone_x {
                0.0
            } else {
                let n = (mag - preset.internal_deadzone_x)
                    / (1.0 - preset.internal_deadzone_x);
                u_filt.signum() * n.powf(preset.response_exponent)
            }
        };

        // 1-count micro-movement stays calm (< 34% total stick / ~1.7% game speed, well below old 44% spike).
        let mut micro = MouseLookState::from_profile_for_game(&p, "Black (Europe)");
        let (rx_micro, _) = micro.compute_right_stick(1.0, 0.0);
        assert!(
            rx_micro < 11200,
            "expected micro 1-count nudge < 34% total stick (~2% active turn speed), got {rx_micro}"
        );

        // Compare 800 counts sent slowly/medium (16 counts/tick * 50 ticks) vs fast large swipe
        // (80 counts/tick * 10 ticks = 800 counts) through Black's 32ms low-pass stick filter.
        let mut med = MouseLookState::from_profile_for_game(&p, "Black (Europe)");
        let mut fast = MouseLookState::from_profile_for_game(&p, "Black (Europe)");
        let mut med_sum = 0.0;
        let mut fast_sum = 0.0;

        for _ in 0..50 {
            med_sum +=
                simulated_turn(&mut med_filt, med.compute_right_stick(16.0, 0.0).0);
        }
        for _ in 0..60 {
            med_sum +=
                simulated_turn(&mut med_filt, med.compute_right_stick(0.0, 0.0).0);
        }

        for _ in 0..10 {
            fast_sum +=
                simulated_turn(&mut fast_filt, fast.compute_right_stick(80.0, 0.0).0);
        }
        for _ in 0..120 {
            let rx = fast.compute_right_stick(0.0, 0.0).0;
            fast_sum += simulated_turn(&mut fast_filt, rx);
        }

        let ratio = fast_sum / med_sum.max(1e-6);
        assert!(
            (0.92..=1.08).contains(&ratio),
            "expected conserved 1:1 turn distance between fast & med (ratio={ratio:.3}, med={med_sum:.3}, fast={fast_sum:.3})"
        );
    }
}
