//! RetroArch integration: `retroarch.cfg`/core parsing, library scanning, Save States
//! discovery, KBM registry management, and launching.

pub mod cfg;
pub mod controls;
pub mod launch;
pub mod registry;
pub mod scan;

pub use cfg::{
    RetroArchConfig, action_retroarch_cfg_suffix, apply_kbm_profile_to_retroarch,
    core_search_directories, default_retroarch_config_dir, find_core_library,
    game_override_cfg_path, hotkey_retroarch_cfg_key, resolve_core_for_rom,
    resolve_core_for_rom_with_root,
};
pub use controls::{ControlsFailure, ControlsUpdate, update_retroarch_for_controls};
pub use launch::{
    BridgeLaunch, BridgeLifetime, BridgeSetup, check_bridge_setup,
    ensure_mkb_bridge_running, is_retroarch_executable_name, launch_retroarch_game,
    parse_bridge_check, split_command_words, udev_install_commands,
};
pub use registry::{
    KBM_PROFILES_FILENAME, KbmGameProfileEntry, KbmProfileRegistry, build_kbm_registry,
    default_kbm_profiles_path, kbm_profiles_path_for, load_kbm_profiles_registry,
    sync_kbm_registry_for_config, write_kbm_profiles_registry_at,
};
pub use scan::{
    detect_retroarch_roots, detect_retroarch_roots_on, ensure_playlist_item,
    list_retroarch_save_states, per_rom_save_includes, scan_retroarch_paths,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_config;
    use crate::models::{
        DetectionSource, GameEntry, KbmAction, KbmProfile, MouseKeyboardControls,
        Provider, RetroArchGameMeta, RetroArchHotkey, SyncSelectionMode,
    };
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    #[test]
    fn parses_retroarch_cfg_directories_and_sort_flags() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("ra");
        fs::create_dir_all(&ra).unwrap();
        fs::write(
            ra.join("retroarch.cfg"),
            concat!(
                "libretro_directory = \":/custom_cores\"\n",
                "savefile_directory = \":/my_saves\"\n",
                "savestate_directory = \":/my_states\"\n",
                "sort_savefiles_enable = \"false\"\n",
                "sort_savefiles_by_content_enable = \"false\"\n",
                "sort_savestates_enable = \"true\"\n",
                "sort_savestates_by_content_enable = \"true\"\n",
            ),
        )
        .unwrap();

        let cfg = RetroArchConfig::load(&ra);
        assert_eq!(cfg.libretro_directory, Some(ra.join("custom_cores")));
        let rom = tmp.path().join("roms/ps1/Metal Gear.cue");
        assert_eq!(
            cfg.saves_dir_for(&ra, "Beetle PSX", &rom),
            ra.join("my_saves")
        );
        assert_eq!(
            cfg.states_dir_for(&ra, "Beetle PSX", &rom),
            ra.join("my_states/Beetle PSX/ps1")
        );
    }

    #[test]
    fn scans_playlists_all_cores_without_misclassifying_generic_isos() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let rom_ps2 = tmp.path().join("ROMs/ps2");
        let rom_ps1 = tmp.path().join("ROMs/ps1");
        let rom_nds = tmp.path().join("ROMs/nds");
        fs::create_dir_all(ra.join("playlists")).unwrap();
        fs::create_dir_all(ra.join("config/ParaLLEl PS2")).unwrap();
        fs::create_dir_all(ra.join("states/ParaLLEl PS2")).unwrap();
        fs::create_dir_all(&rom_ps2).unwrap();
        fs::create_dir_all(&rom_ps1).unwrap();
        fs::create_dir_all(&rom_nds).unwrap();

        let black_iso = rom_ps2.join("Black (Europe) (En,Fr,De,Es,It).iso");
        let blacklist_iso = rom_ps1.join("Generic Game (USA).iso");
        let ps1_cue = rom_ps1.join("Castlevania (USA).cue");
        let nds_rom = rom_nds.join("Mario Kart DS (USA).nds");
        let nds_dup = rom_nds.join("Mario Kart DS (USA) (Rev 1).nds");
        for f in [&black_iso, &blacklist_iso, &ps1_cue, &nds_rom, &nds_dup] {
            fs::write(f, b"rom").unwrap();
        }
        fs::write(
            ra.join("states/ParaLLEl PS2/Black (Europe) (En,Fr,De,Es,It).state"),
            b"state0",
        )
        .unwrap();

        ensure_playlist_item(
            &ra.join("playlists/Sony - PlayStation 2.lpl"),
            &black_iso,
            "Black (Europe)",
            Path::new("/app/cores/pcsx2_libretro.so"),
            "Sony - PlayStation 2 (LRPS2)",
            None,
        )
        .unwrap();
        ensure_playlist_item(
            &ra.join("playlists/Sony - PlayStation.lpl"),
            &ps1_cue,
            "Castlevania",
            Path::new("/app/cores/mednafen_psx_libretro.so"),
            "Sony - PlayStation (Beetle PSX)",
            None,
        )
        .unwrap();

        let games = scan_retroarch_paths(&[ra.clone(), tmp.path().join("ROMs")]);
        // Non-PS2 loose `Generic Game (USA).iso` in /ps1/ is NOT assumed PS2; playlist PS1,
        // PS2 Black, and both NDS ROMs (even with identical clean name) are kept.
        assert_eq!(games.len(), 4);
        assert!(
            games.iter().any(|g| g.name == "Castlevania"
                && g.app_id.as_deref() == Some("Beetle PSX"))
        );

        let black = games.iter().find(|g| g.name == "Black (Europe)").unwrap();
        assert_eq!(black.provider, Provider::RetroArch);
        assert_eq!(
            black.detection.as_ref().unwrap().source,
            DetectionSource::Heuristic
        );
        // Never auto-enable KBM solely from game name "Black".
        assert!(!black.retroarch.as_ref().unwrap().kbm_enabled);
        assert_eq!(
            black.sync_selection,
            SyncSelectionMode::SelectedFiles(per_rom_save_includes(
                "Black (Europe) (En,Fr,De,Es,It)"
            ))
        );
        let states = list_retroarch_save_states(black);
        assert_eq!(states.len(), 1);
    }

    #[test]
    fn cfg_override_preserves_user_lines_and_restores_opt_axis_scale() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        fs::create_dir_all(ra.join("config/ParaLLEl PS2")).unwrap();
        let cfg_file = ra.join("config/ParaLLEl PS2/TestGame.cfg");
        let opt_file = ra.join("config/ParaLLEl PS2/TestGame.opt");
        fs::write(
            &cfg_file,
            "video_driver = \"vulkan\"\ninput_player1_turbo = \"h\"\n",
        )
        .unwrap();
        fs::write(&opt_file, "pcsx2_axis_scale1 = \"133%\"\n").unwrap();

        let mut profile = KbmProfile {
            mouse_sensitivity: 1650.0,
            aiming_overhaul_enabled: true,
            ..Default::default()
        };
        profile.set_binding(KbmAction::CrossB, 0, "F".to_string());
        profile.set_binding(KbmAction::DpadUp, 0, "PageUp".to_string());

        let mut game = GameEntry {
            id: "retroarch:testgame".into(),
            name: "TestGame".into(),
            game_slug: "testgame".into(),
            provider: Provider::RetroArch,
            library_root: Some(ra.clone()),
            save_dir: ra.join("saves/ParaLLEl PS2"),
            retroarch: Some(RetroArchGameMeta {
                rom_path: tmp.path().join("ROMs/ps2/TestGame.iso"),
                core_path: PathBuf::from("/usr/lib/libretro/pcsx2_libretro.so"),
                core_name: "ParaLLEl PS2".into(),
                kbm_enabled: true,
                kbm_profile: profile,
                ..Default::default()
            }),
            ..Default::default()
        };

        apply_kbm_profile_to_retroarch(&game).unwrap();
        let out = fs::read_to_string(&cfg_file).unwrap();
        assert!(out.contains("video_driver = \"vulkan\""));
        assert!(out.contains("input_player1_turbo = \"h\""));
        assert!(out.contains("# --- BEGIN SAVEVAULT KBM OVERRIDE ---"));
        assert!(out.contains("input_player1_b = \"f\""));
        assert!(out.contains("input_player1_up = \"pageup\""));

        let opt_overhauled = fs::read_to_string(&opt_file).unwrap();
        assert!(opt_overhauled.contains("pcsx2_axis_scale1 = \"100%\""));

        // Disable KBM: SaveVault block stripped, user `input_player1_turbo` preserved, .opt restored!
        game.retroarch.as_mut().unwrap().kbm_enabled = false;
        apply_kbm_profile_to_retroarch(&game).unwrap();
        let after = fs::read_to_string(&cfg_file).unwrap();
        assert!(after.contains("input_player1_turbo = \"h\""));
        assert!(!after.contains("BEGIN SAVEVAULT KBM OVERRIDE"));

        let opt_restored = fs::read_to_string(&opt_file).unwrap();
        assert!(opt_restored.contains("pcsx2_axis_scale1 = \"133%\""));
        assert!(!opt_restored.contains("savevault_prev_pcsx2_axis_scale1"));

        // When no user cfg existed and KBM is off, no empty file is created.
        fs::remove_file(&cfg_file).unwrap();
        assert!(apply_kbm_profile_to_retroarch(&game).unwrap().is_none());
        assert!(!cfg_file.exists());
    }

    fn kbm_test_game(ra: &std::path::Path, profile: KbmProfile) -> GameEntry {
        GameEntry {
            id: "retroarch:testgame".into(),
            name: "TestGame".into(),
            game_slug: "testgame".into(),
            provider: Provider::RetroArch,
            library_root: Some(ra.to_path_buf()),
            save_dir: ra.join("saves/ParaLLEl PS2"),
            retroarch: Some(RetroArchGameMeta {
                rom_path: ra.join("ROMs/ps2/TestGame.iso"),
                core_path: PathBuf::from("/usr/lib/libretro/pcsx2_libretro.so"),
                core_name: "ParaLLEl PS2".into(),
                kbm_enabled: true,
                kbm_profile: profile,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn count_key(cfg: &str, key: &str) -> usize {
        cfg.lines()
            .filter(|l| l.split_once('=').is_some_and(|(k, _)| k.trim() == key))
            .count()
    }

    #[test]
    fn default_override_binds_the_stick_and_keeps_every_key_native() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let cfg_file = ra.join("config/ParaLLEl PS2/TestGame.cfg");
        let game = kbm_test_game(&ra, KbmProfile::default());

        apply_kbm_profile_to_retroarch(&game).unwrap();
        let out = fs::read_to_string(&cfg_file).unwrap();

        // The virtual pad is preferred on port 1 and its right stick is bound explicitly, so
        // no autoconfig file has to exist on the user's machine.
        assert!(out.contains(
            "input_player1_reserved_device = \"5356:0001 SaveVault Mouse Look\""
        ));
        assert!(out.contains("input_player1_device_reservation_type = \"1\""));
        assert!(out.contains("input_player1_r_x_plus_axis = \"+2\""));
        assert!(out.contains("input_player1_r_y_minus_axis = \"-3\""));
        // Keys, mouse buttons and hotkeys are plain RetroArch bindings.
        assert!(out.contains("input_player1_l_y_minus = \"w\""));
        assert!(out.contains("input_player1_r_mbtn = \"1\""));
        assert!(out.contains("input_exit_emulator = \"escape\""));
        assert!(
            !out.contains("_btn = \"12\""),
            "no hotkey may go through the pad by default"
        );
        assert!(!KbmProfile::default().has_combo_hotkeys());

        // Re-applying an unchanged profile leaves the file byte-for-byte alone.
        apply_kbm_profile_to_retroarch(&game).unwrap();
        assert_eq!(fs::read_to_string(&cfg_file).unwrap(), out);
    }

    #[test]
    fn override_survives_retroarch_dropping_its_comment_fence() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let cfg_file = ra.join("config/ParaLLEl PS2/TestGame.cfg");
        fs::create_dir_all(cfg_file.parent().unwrap()).unwrap();
        fs::write(&cfg_file, "video_driver = \"vulkan\"\n").unwrap();
        let mut game = kbm_test_game(&ra, KbmProfile::default());
        apply_kbm_profile_to_retroarch(&game).unwrap();

        // RetroArch re-saves overrides without comments: the fence is gone, the settings stay.
        let unfenced: String = fs::read_to_string(&cfg_file)
            .unwrap()
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .map(|l| format!("{l}\n"))
            .collect();
        fs::write(&cfg_file, &unfenced).unwrap();

        // Changing a binding must replace the stale line, not add a second one.
        game.retroarch.as_mut().unwrap().kbm_profile.set_binding(
            KbmAction::CrossB,
            0,
            "T".to_string(),
        );
        apply_kbm_profile_to_retroarch(&game).unwrap();
        let reapplied = fs::read_to_string(&cfg_file).unwrap();
        assert_eq!(count_key(&reapplied, "input_player1_b"), 1);
        assert!(reapplied.contains("input_player1_b = \"t\""));
        assert_eq!(count_key(&reapplied, "input_player1_r_x_plus_axis"), 1);
        assert!(reapplied.contains("video_driver = \"vulkan\""));

        // Lose the fence again, then disable: exactly SaveVault's lines go, the user's stay.
        let unfenced: String = reapplied
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .map(|l| format!("{l}\n"))
            .collect();
        fs::write(
            &cfg_file,
            format!("{unfenced}input_player1_turbo = \"h\"\n"),
        )
        .unwrap();
        game.retroarch.as_mut().unwrap().kbm_enabled = false;
        apply_kbm_profile_to_retroarch(&game).unwrap();
        let after = fs::read_to_string(&cfg_file).unwrap();
        assert!(after.contains("video_driver = \"vulkan\""));
        assert!(after.contains("input_player1_turbo = \"h\""));
        assert!(!after.contains("input_player1_b ="));
        assert!(!after.contains("reserved_device"));
        assert!(!after.contains("_axis"));
    }

    #[test]
    fn a_game_cfg_that_cannot_be_read_is_left_alone_and_reported() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let cfg_file = ra.join("config/ParaLLEl PS2/TestGame.cfg");
        fs::create_dir_all(cfg_file.parent().unwrap()).unwrap();
        // A latin-1 byte in a comment: not UTF-8, but the player's own file.
        let own_settings = b"# caf\xe9 setup\nvideo_driver = \"vulkan\"\n";
        fs::write(&cfg_file, own_settings).unwrap();
        let game = kbm_test_game(&ra, KbmProfile::default());

        let err = apply_kbm_profile_to_retroarch(&game).unwrap_err();

        assert!(format!("{err:#}").contains("TestGame.cfg"), "{err:#}");
        assert_eq!(fs::read(&cfg_file).unwrap(), own_settings);
    }

    #[test]
    fn a_game_cfg_that_is_a_folder_is_reported_not_replaced() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let cfg_file = ra.join("config/ParaLLEl PS2/TestGame.cfg");
        fs::create_dir_all(&cfg_file).unwrap();
        let game = kbm_test_game(&ra, KbmProfile::default());

        assert!(apply_kbm_profile_to_retroarch(&game).is_err());

        assert!(cfg_file.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_game_cfg_that_is_a_link_stays_a_link_and_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let dotfiles = tmp.path().join("dotfiles/TestGame.cfg");
        fs::create_dir_all(dotfiles.parent().unwrap()).unwrap();
        fs::write(&dotfiles, "video_driver = \"vulkan\"\n").unwrap();
        fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o644)).unwrap();
        let cfg_file = ra.join("config/ParaLLEl PS2/TestGame.cfg");
        fs::create_dir_all(cfg_file.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&dotfiles, &cfg_file).unwrap();
        let game = kbm_test_game(&ra, KbmProfile::default());

        apply_kbm_profile_to_retroarch(&game).unwrap();

        assert!(cfg_file.is_symlink());
        let written = fs::read_to_string(&dotfiles).unwrap();
        assert!(written.contains("BEGIN SAVEVAULT KBM OVERRIDE"));
        assert!(written.contains("video_driver = \"vulkan\""));
        let mode = fs::metadata(&dotfiles).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }

    #[test]
    fn saves_next_to_the_rom_are_used_when_retroarch_is_told_to_keep_them_there() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("ra");
        fs::create_dir_all(&ra).unwrap();
        fs::write(
            ra.join("retroarch.cfg"),
            "savefiles_in_content_dir = \"true\"\nsavestates_in_content_dir = \"true\"\n",
        )
        .unwrap();
        let rom = tmp.path().join("roms/ps1/Metal Gear.cue");

        let cfg = RetroArchConfig::load(&ra);

        assert_eq!(
            cfg.saves_dir_for(&ra, "Beetle PSX", &rom),
            tmp.path().join("roms/ps1")
        );
        assert_eq!(
            cfg.states_dir_for(&ra, "Beetle PSX", &rom),
            tmp.path().join("roms/ps1")
        );
    }

    #[test]
    fn default_folders_are_a_second_look_when_the_settings_file_cannot_be_read() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let game = kbm_test_game(&ra, KbmProfile::default());
        let host = crate::context::HostDirs::under(&tmp.path().join("home"));

        fs::create_dir_all(&ra).unwrap();
        let without_settings = detect_retroarch_roots_on(&host, &game);
        assert_eq!(without_settings.info.confidence, 90);

        fs::create_dir(ra.join("retroarch.cfg")).unwrap();
        let unreadable = detect_retroarch_roots_on(&host, &game);
        assert!(unreadable.info.confidence < crate::detect::AUTO_ENABLE_CONFIDENCE);
        assert!(unreadable.info.reason.contains("could not be read"));
    }

    #[test]
    fn upgrading_keeps_combo_users_working_and_new_defaults_capture_free() {
        use crate::kbm::keys::{default_kbm_hotkeys, legacy_combo_default_hotkeys};
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("config.json");

        let mut old = crate::config::default_config();
        old.schema_version = 2;
        old.local_repo_path = tmp.path().join("repo");
        old.default_kbm_profile.hotkeys = legacy_combo_default_hotkeys();
        let mut combo_user = kbm_test_game(tmp.path(), KbmProfile::default());
        combo_user.retroarch.as_mut().unwrap().kbm_profile.hotkeys =
            legacy_combo_default_hotkeys();
        let mut plain_user = kbm_test_game(tmp.path(), KbmProfile::default());
        plain_user.id = "retroarch:plain".into();
        old.games = vec![combo_user, plain_user];
        // Written as raw JSON so loading goes through the real migration path.
        fs::write(&path, serde_json::to_string(&old).unwrap()).unwrap();

        let cfg = crate::config::load_config(&path).unwrap();
        assert_eq!(cfg.schema_version, crate::models::CONFIG_SCHEMA_VERSION);
        // A game that relied on combos keeps them (and so keeps keyboard capture)...
        let combo = cfg.games[0].retroarch.as_ref().unwrap();
        assert!(combo.kbm_profile.capture_keyboard);
        assert!(combo.kbm_profile.has_combo_hotkeys());
        // ...a game without combos is not opted in...
        assert!(
            !cfg.games[1]
                .retroarch
                .as_ref()
                .unwrap()
                .kbm_profile
                .capture_keyboard
        );
        // ...and an untouched default template stops asking for the keyboard.
        assert_eq!(cfg.default_kbm_profile.hotkeys, default_kbm_hotkeys());
        assert!(!cfg.default_kbm_profile.capture_keyboard);
    }

    #[test]
    fn bridge_check_report_is_turned_into_plain_setup_states() {
        assert_eq!(
            parse_bridge_check(
                "uinput=ok\nmice_readable=2\nmice_denied=0\nkeyboards_readable=0\nready=true\n"
            ),
            BridgeSetup::Ready {
                keyboards_readable: false
            }
        );
        assert_eq!(
            parse_bridge_check("uinput=ok\nmice_readable=1\nkeyboards_readable=3\n"),
            BridgeSetup::Ready {
                keyboards_readable: true
            }
        );
        assert!(matches!(
            parse_bridge_check("uinput=error: Permission denied (os error 13)\nmice_readable=1\n"),
            BridgeSetup::NeedsSetup(msg) if msg.contains("Permission denied")
        ));
        assert!(matches!(
            parse_bridge_check("uinput=ok\nmice_readable=0\nmice_denied=2\n"),
            BridgeSetup::NeedsSetup(msg) if msg.contains("mouse motion")
        ));
        assert!(matches!(
            parse_bridge_check(""),
            BridgeSetup::Unavailable(_)
        ));
    }

    #[test]
    fn shipped_udev_rule_never_grants_keyboards_by_default() {
        let active: Vec<&str> = crate::kbm::UDEV_RULE
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        assert_eq!(
            active.len(),
            2,
            "only uinput and mice are granted: {active:?}"
        );
        assert!(active[0].contains("KERNEL==\"uinput\""));
        assert!(active[1].contains("ENV{ID_INPUT_MOUSE}==\"1\""));
        assert!(active[1].contains("ENV{ID_INPUT_KEYBOARD}!=\"1\""));
    }

    #[test]
    fn split_command_words_and_executable_matching() {
        assert_eq!(
            split_command_words("flatpak run org.libretro.RetroArch"),
            vec!["flatpak", "run", "org.libretro.RetroArch"]
        );
        assert_eq!(
            split_command_words("\"/opt/Retro Arch/retroarch\" --verbose"),
            vec!["/opt/Retro Arch/retroarch", "--verbose"]
        );
        assert!(is_retroarch_executable_name("/usr/bin/retroarch"));
        assert!(is_retroarch_executable_name(
            "/home/u/Apps/RetroArch-Linux-x86_64.AppImage"
        ));
        assert!(is_retroarch_executable_name("retroarch.exe"));
        assert!(!is_retroarch_executable_name("retroarch-mkb-bridge"));
        assert!(!is_retroarch_executable_name(
            "/usr/local/bin/retroarch-mkb-bridge"
        ));
    }

    #[test]
    fn registry_respects_config_path_and_returns_empty_when_missing() {
        let tmp = TempDir::new().unwrap();
        let reg_path = tmp.path().join("retroarch_kbm_profiles.json");
        let missing = load_kbm_profiles_registry(&reg_path);
        assert!(missing.games.is_empty());

        let mut cfg = default_config();
        cfg.mouse_keyboard_controls = MouseKeyboardControls::On;
        let cfg_path = tmp.path().join("config.json");
        // No KBM games -> registry is not created unnecessarily.
        assert!(
            sync_kbm_registry_for_config(&cfg_path, &cfg)
                .unwrap()
                .is_none()
        );
        assert!(!reg_path.exists());

        cfg.default_kbm_profile.set_hotkey(
            RetroArchHotkey::FastForwardToggle,
            0,
            "LCtrl+Space".to_string(),
        );
        assert!(
            sync_kbm_registry_for_config(&cfg_path, &cfg)
                .unwrap()
                .is_some()
        );
        assert!(reg_path.is_file());
    }

    #[test]
    fn the_profile_file_is_never_written_while_the_controls_are_off() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = default_config();
        cfg.games = vec![kbm_test_game(tmp.path(), KbmProfile::default())];

        assert!(
            sync_kbm_registry_for_config(&cfg_path, &cfg)
                .unwrap()
                .is_none()
        );
        assert!(!kbm_profiles_path_for(&cfg_path).exists());
    }

    #[test]
    fn turning_the_controls_off_takes_savevaults_lines_out_and_on_puts_them_back() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let cfg_path = tmp.path().join("config.json");
        let cfg_file = ra.join("config/ParaLLEl PS2/TestGame.cfg");
        fs::create_dir_all(cfg_file.parent().unwrap()).unwrap();
        fs::write(&cfg_file, "video_shader_enable = \"true\"\n").unwrap();
        let mut cfg = default_config();
        cfg.games = vec![kbm_test_game(&ra, KbmProfile::default())];

        cfg.mouse_keyboard_controls = MouseKeyboardControls::On;
        let on = update_retroarch_for_controls(&cfg_path, &cfg);
        assert_eq!(on.games, 1);
        assert!(on.failures.is_empty());
        assert!(
            fs::read_to_string(&cfg_file)
                .unwrap()
                .contains("SaveVault Mouse Look")
        );
        assert!(kbm_profiles_path_for(&cfg_path).is_file());

        cfg.mouse_keyboard_controls = MouseKeyboardControls::Off;
        let off = update_retroarch_for_controls(&cfg_path, &cfg);
        assert!(off.failures.is_empty());
        assert_eq!(
            fs::read_to_string(&cfg_file).unwrap(),
            "video_shader_enable = \"true\"\n",
            "the player's own line stays, SaveVault's go"
        );
        assert!(!kbm_profiles_path_for(&cfg_path).exists());
        // The game keeps its choice for when the controls come back.
        assert!(cfg.games[0].retroarch.as_ref().unwrap().kbm_enabled);
    }

    #[cfg(unix)]
    #[test]
    fn launching_with_the_controls_off_leaves_retroarchs_files_alone() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("retroarch");
        let cfg_path = tmp.path().join("config.json");
        let mut game = kbm_test_game(&ra, KbmProfile::default());
        let meta = game.retroarch.as_mut().unwrap();
        meta.core_path = tmp.path().join("core.so");
        fs::create_dir_all(meta.rom_path.parent().unwrap()).unwrap();
        fs::write(&meta.rom_path, b"rom").unwrap();
        fs::write(&meta.core_path, b"core").unwrap();
        let mut cfg = default_config();
        cfg.retroarch_binary = "true".to_string();
        cfg.games = vec![game.clone()];

        launch_retroarch_game(
            &cfg_path,
            &cfg,
            &game,
            BridgeLaunch {
                helper: None,
                lifetime: BridgeLifetime::EndsWithRetroArch,
            },
        )
        .unwrap();

        assert!(
            !ra.join("config").exists(),
            "no override folder may be made"
        );
        assert!(!kbm_profiles_path_for(&cfg_path).exists());
    }

    #[test]
    fn upgrading_keeps_the_controls_on_only_for_setups_that_use_them() {
        let tmp = TempDir::new().unwrap();
        let load_at_schema_3 = |games: Vec<GameEntry>, name: &str| {
            let path = tmp.path().join(name);
            let mut old = default_config();
            old.schema_version = 3;
            old.local_repo_path = tmp.path().join("repo");
            old.games = games;
            fs::write(&path, serde_json::to_string(&old).unwrap()).unwrap();
            crate::config::load_config(&path)
                .unwrap()
                .mouse_keyboard_controls
        };

        let user = kbm_test_game(tmp.path(), KbmProfile::default());
        let mut gamepad_only = user.clone();
        gamepad_only.retroarch.as_mut().unwrap().kbm_enabled = false;

        assert_eq!(
            load_at_schema_3(vec![user], "a.json"),
            MouseKeyboardControls::On
        );
        assert_eq!(
            load_at_schema_3(vec![gamepad_only], "b.json"),
            MouseKeyboardControls::Off
        );
        assert_eq!(
            default_config().mouse_keyboard_controls,
            MouseKeyboardControls::Off
        );
    }
}
