//! End-to-end CLI integration tests for `save_game_manager` and `retroarch-mkb-bridge`.

use save_game_manager::config::{default_config, save_config};
use save_game_manager::models::{AuthMethod, RemoteUrl, Secret};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const SV_BIN: &str = env!("CARGO_BIN_EXE_save_game_manager");
const BRIDGE_BIN: &str = env!("CARGO_BIN_EXE_retroarch-mkb-bridge");

fn run_sv(tmp: &Path, args: &[&str]) -> Output {
    let data_dir = tmp.join("data");
    let config_path = tmp.join("config/config.json");
    Command::new(SV_BIN)
        .args(args)
        .env("HOME", tmp)
        .env("XDG_CONFIG_HOME", tmp.join("xdg_config"))
        .env("XDG_DATA_HOME", tmp.join("xdg_data"))
        .env("SAVEVAULT_DATA_DIR", &data_dir)
        .env("SAVEVAULT_CONFIG", &config_path)
        .output()
        .expect("failed to execute save_game_manager")
}

#[test]
fn help_and_usage_exit_codes_for_savevault_cli() {
    let tmp = TempDir::new().unwrap();

    for ok_args in [
        &["--help"][..],
        &["help"][..],
        &["help", "secrets"][..],
        &["--status", "--help"][..],
    ] {
        let out = run_sv(tmp.path(), ok_args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {ok_args:?}, stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let help_out = run_sv(tmp.path(), &["help"]);
    let help_text = String::from_utf8_lossy(&help_out.stdout);
    for topic in [
        "config",
        "env",
        "secrets",
        "preview",
        "exit-codes",
        "examples",
        "troubleshooting",
    ] {
        assert!(help_text.contains(topic), "missing topic {topic} in `help`");
    }

    for usage_err_args in [
        &["--does-not-exist"][..],
        &["--sync"][..],
        &["--on-error", "stop-after=0", "--sync-all"][..],
        &["help", "bogus-topic"][..],
    ] {
        let out = run_sv(tmp.path(), usage_err_args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {usage_err_args:?}, stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn explain_config_never_leaks_pat_or_remote_credentials() {
    let tmp = TempDir::new().unwrap();
    let alt_cfg = tmp.path().join("custom/alt-config.json");

    let mut cfg = default_config();
    cfg.auth = AuthMethod::PersonalAccessToken {
        token: Secret::new("ghp_CLI_E2E_PAT_SECRET"),
        github_username: "octocat".to_string(),
    };
    cfg.custom_remote_url = Some(RemoteUrl::new(
        "https://alice:CLI_PASS_999@git.example.org/org/repo.git",
    ));
    save_config(&alt_cfg, &cfg).unwrap();

    let cfg_str = alt_cfg.to_string_lossy().to_string();
    for args in [
        vec!["--config", &cfg_str, "--explain-config"],
        vec!["--config", &cfg_str, "--explain-config", "--json"],
    ] {
        let out = run_sv(tmp.path(), &args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stdout.contains("ghp_CLI_E2E_PAT_SECRET"));
        assert!(!stderr.contains("ghp_CLI_E2E_PAT_SECRET"));
        assert!(!stdout.contains("CLI_PASS_999"));
        assert!(!stderr.contains("CLI_PASS_999"));
        assert!(stdout.contains("https://alice:***@git.example.org/org/repo.git"));
        assert!(stdout.contains("cli:--config"));
    }
}

#[test]
fn doctor_runs_cleanly_and_flags_broad_secrets_permissions() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config/config.json");
    let mut cfg = default_config();
    cfg.auth = AuthMethod::PersonalAccessToken {
        token: Secret::new("ghp_DOCTOR_SECRET_123"),
        github_username: "octocat".to_string(),
    };
    save_config(&cfg_path, &cfg).unwrap();

    let text_out = run_sv(tmp.path(), &["--doctor"]);
    assert_eq!(
        text_out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&text_out.stdout).contains("ghp_DOCTOR_SECRET_123")
    );

    let json_out = run_sv(tmp.path(), &["--doctor", "--json"]);
    assert_eq!(json_out.status.code(), Some(0));
    let doc: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(doc["healthy"], true);
    assert_eq!(doc["secrets_mode_owner_only"], true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let sec = save_game_manager::config::secrets_path_for(&cfg_path);
        fs::set_permissions(&sec, fs::Permissions::from_mode(0o644)).unwrap();

        let warn_out = run_sv(tmp.path(), &["--doctor", "--json"]);
        assert_eq!(warn_out.status.code(), Some(3));
        let warn_doc: serde_json::Value =
            serde_json::from_slice(&warn_out.stdout).unwrap();
        assert_eq!(warn_doc["healthy"], false);
        assert_eq!(warn_doc["secrets_mode_owner_only"], false);
    }
}

#[test]
fn detect_with_preview_file_writes_plan_without_mutating_config() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config/config.json");
    let mut cfg = default_config();
    cfg.auto_update_detection_db = false;
    for lib in &mut cfg.provider_libraries {
        lib.enabled = false;
        lib.library_paths.clear();
    }
    save_config(&cfg_path, &cfg).unwrap();
    let before_bytes = fs::read(&cfg_path).unwrap();

    let preview_path = tmp.path().join("out/preview-plan.json");
    let preview_str = preview_path.to_string_lossy().to_string();
    let out = run_sv(tmp.path(), &["--detect", "--preview-file", &preview_str]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(preview_path.is_file(), "expected preview file to exist");
    let plan: serde_json::Value =
        serde_json::from_slice(&fs::read(&preview_path).unwrap()).unwrap();
    assert_eq!(plan["mode"], "preview");

    let after_bytes = fs::read(&cfg_path).unwrap();
    assert_eq!(
        before_bytes, after_bytes,
        "--detect must not mutate config.json"
    );
}

#[test]
fn corrupt_config_and_secrets_fail_fast_with_exit_one_and_no_color_strips_ansi() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config/config.json");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(&cfg_path, b"{broken json").unwrap();

    let out = run_sv(tmp.path(), &["--no-color", "--status"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("\x1b["),
        "unexpected ANSI escape in stderr: {stderr}"
    );
}

#[test]
fn retroarch_bridge_help_and_usage_exit_codes() {
    let help_out = Command::new(BRIDGE_BIN).arg("--help").output().unwrap();
    assert_eq!(help_out.status.code(), Some(0));

    let missing_out = Command::new(BRIDGE_BIN)
        .arg("--ensure-playlist")
        .output()
        .unwrap();
    assert_eq!(missing_out.status.code(), Some(2));

    #[cfg(target_os = "linux")]
    {
        let bad_flag = format!("--{}", "unknown-bridge-flag");
        let unknown_out = Command::new(BRIDGE_BIN).arg(bad_flag).output().unwrap();
        assert_eq!(unknown_out.status.code(), Some(2));
    }
}

#[test]
fn check_git_failure_writes_scrubbed_owner_only_jsonl_log() {
    let tmp = TempDir::new().unwrap();
    let secret = "E2E_CHECK_GIT_SECRET_42";
    let out = run_sv(
        tmp.path(),
        &[
            "-v",
            "--check-git",
            &format!("http://alice:{secret}@127.0.0.1:1/repo.git"),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stdout.contains(secret));
    assert!(!stderr.contains(secret));

    let jsonl = tmp.path().join("data/logs/savevault.jsonl");
    assert!(
        jsonl.is_file(),
        "expected diagnostic log at {}",
        jsonl.display()
    );
    let contents = fs::read_to_string(&jsonl).unwrap();
    assert!(!contents.contains(secret), "{contents}");
    assert!(
        contents.contains("http://alice:***@127.0.0.1:1/repo.git"),
        "{contents}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&jsonl).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn game_version_auto_off_and_manual_round_trip() {
    use save_game_manager::config::load_config;
    use save_game_manager::models::{GameEntry, GameId, Provider, VersionTracking};

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config/config.json");
    let steam_root = tmp.path().join("steam");
    fs::create_dir_all(steam_root.join("steamapps/common/Alpha")).unwrap();
    fs::write(
        steam_root.join("steamapps/appmanifest_77.acf"),
        r#""AppState" { "appid" "77" "name" "Alpha" "installdir" "Alpha" "buildid" "9001" }"#,
    )
    .unwrap();
    let mut cfg = default_config();
    cfg.local_repo_path = tmp.path().join("repo");
    cfg.games.push(GameEntry {
        id: GameId::new("steam:alpha"),
        name: "Alpha".into(),
        game_slug: "alpha".into(),
        provider: Provider::Steam,
        app_id: Some("77".into()),
        install_dir: Some(steam_root.join("steamapps/common/Alpha")),
        library_root: Some(steam_root.clone()),
        save_dir: tmp.path().join("saves"),
        enabled: true,
        ..Default::default()
    });
    save_config(&cfg_path, &cfg).unwrap();

    let out_auto = run_sv(tmp.path(), &["--game-version", "alpha", "auto", "--json"]);
    assert_eq!(out_auto.status.code(), Some(0));
    let doc_auto: serde_json::Value = serde_json::from_slice(&out_auto.stdout).unwrap();
    assert_eq!(doc_auto["tracking"], "auto");
    assert_eq!(doc_auto["installed"]["key"], "9001");

    let out_manual = run_sv(
        tmp.path(),
        &["--game-version", "alpha", "0.7.2-ea", "--json"],
    );
    assert_eq!(out_manual.status.code(), Some(0));
    let doc_manual: serde_json::Value =
        serde_json::from_slice(&out_manual.stdout).unwrap();
    assert_eq!(doc_manual["tracking"], "manual");
    assert_eq!(doc_manual["manual_version"], "0.7.2-ea");
    assert_eq!(doc_manual["installed"]["key"], "0.7.2-ea");

    let out_off = run_sv(tmp.path(), &["--game-version", "alpha", "off", "--json"]);
    assert_eq!(out_off.status.code(), Some(0));
    let loaded = load_config(&cfg_path).unwrap();
    assert_eq!(loaded.games[0].version_tracking, VersionTracking::Off);
    assert_eq!(loaded.games[0].manual_version, None);
}

#[test]
fn versions_lists_installed_and_known_versions_as_json() {
    use save_game_manager::models::{GameEntry, GameId, Provider, VersionTracking};
    use save_game_manager::sync_engine::{SyncOptions, sync_games};

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config/config.json");
    let saves = tmp.path().join("saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("slot.sav"), "v1").unwrap();

    let mut cfg = default_config();
    cfg.local_repo_path = tmp.path().join("repo");
    cfg.games.push(GameEntry {
        id: GameId::new("other:beta_game"),
        name: "Beta Game".into(),
        game_slug: "beta_game".into(),
        provider: Provider::Other,
        save_dir: saves.clone(),
        enabled: true,
        version_tracking: VersionTracking::Manual,
        manual_version: Some("0.5.0".into()),
        ..Default::default()
    });
    let id = cfg.games[0].id.clone();
    sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default()).unwrap();
    cfg.games[0].manual_version = Some("0.6.0".into());
    sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default()).unwrap();
    save_config(&cfg_path, &cfg).unwrap();

    let out = run_sv(tmp.path(), &["--versions", "beta", "--json"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["tracking"], "manual");
    assert_eq!(doc["installed"]["name"], "0.6.0");
    let versions = doc["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0]["version"]["name"], "0.5.0");
    assert!(versions[0]["checkpoint_commit"].as_str().is_some());
}

#[test]
fn restore_last_on_unknown_version_exits_2_and_lists_known_versions() {
    use save_game_manager::models::{GameEntry, GameId, Provider, VersionTracking};
    use save_game_manager::sync_engine::{SyncOptions, sync_games};

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config/config.json");
    let saves = tmp.path().join("saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("slot.sav"), "v1").unwrap();

    let mut cfg = default_config();
    cfg.local_repo_path = tmp.path().join("repo");
    cfg.games.push(GameEntry {
        id: GameId::new("other:early_access"),
        name: "Early Access".into(),
        game_slug: "early_access".into(),
        provider: Provider::Other,
        save_dir: saves,
        enabled: true,
        version_tracking: VersionTracking::Manual,
        manual_version: Some("0.7.2".into()),
        ..Default::default()
    });
    let id = cfg.games[0].id.clone();
    sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default()).unwrap();
    save_config(&cfg_path, &cfg).unwrap();

    let out = run_sv(
        tmp.path(),
        &["--restore", "Early Access", "--last-on", "9.9.9"],
    );
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("0.7.2"),
        "expected known version 0.7.2 in stderr: {stderr}"
    );
}
