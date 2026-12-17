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
        // The lock files that keep two SaveVault jobs apart live here, not in the real one.
        .env("XDG_RUNTIME_DIR", tmp.join("runtime"))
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

/// A config with one game whose saves are in `<tmp>/saves`; the repository is `<tmp>/repo`.
fn config_with_one_game(tmp: &Path) -> std::path::PathBuf {
    use save_game_manager::models::{GameEntry, GameId, Provider};
    let saves = tmp.join("saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("slot.sav"), "1").unwrap();
    let mut cfg = default_config();
    cfg.local_repo_path = tmp.join("repo");
    cfg.games.push(GameEntry {
        id: GameId::new("steam:alpha"),
        name: "Alpha".into(),
        game_slug: "alpha".into(),
        provider: Provider::Steam,
        save_dir: saves,
        enabled: true,
        ..Default::default()
    });
    let cfg_path = tmp.join("config/config.json");
    save_config(&cfg_path, &cfg).unwrap();
    cfg_path
}

#[test]
fn a_git_lock_left_by_a_crashed_run_is_cleared_when_it_is_old_and_only_then() {
    let tmp = TempDir::new().unwrap();
    config_with_one_game(tmp.path());
    assert_eq!(run_sv(tmp.path(), &["--sync-all"]).status.code(), Some(0));
    let lock = tmp.path().join("repo/.git/index.lock");
    fs::write(tmp.path().join("saves/slot.sav"), "2").unwrap();
    fs::write(&lock, "").unwrap();

    let blocked = run_sv(tmp.path(), &["--sync-all"]);
    assert_ne!(blocked.status.code(), Some(0));
    assert!(lock.exists(), "a recent lock may belong to a running git");
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("index.lock"));

    let an_hour_ago =
        std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&lock)
        .unwrap()
        .set_modified(an_hour_ago)
        .unwrap();
    let cleared = run_sv(tmp.path(), &["--sync-all"]);

    assert_eq!(cleared.status.code(), Some(0), "{cleared:?}");
    assert!(!lock.exists());
    assert!(
        String::from_utf8_lossy(&cleared.stderr).contains("leftover git lock"),
        "{}",
        String::from_utf8_lossy(&cleared.stderr)
    );
}

#[cfg(unix)]
#[test]
fn status_shows_a_game_with_a_folder_it_cannot_read_as_incomplete() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    config_with_one_game(tmp.path());
    let chars = tmp.path().join("saves/chars");
    fs::create_dir_all(&chars).unwrap();
    fs::write(chars.join("hero.sav"), "hero").unwrap();
    assert_eq!(run_sv(tmp.path(), &["--sync-all"]).status.code(), Some(0));
    fs::set_permissions(&chars, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&chars).is_ok() {
        return; // running as root
    }

    let text = run_sv(tmp.path(), &["--status"]);
    let json = run_sv(tmp.path(), &["--status", "--json"]);
    fs::set_permissions(&chars, fs::Permissions::from_mode(0o755)).unwrap();

    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("Incomplete"), "{text}");
    assert!(text.contains("could not be read"), "{text}");
    assert!(text.contains("chars"), "{text}");
    let doc: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(doc["games"][0]["state"], "Incomplete");
    assert!(
        doc["games"][0]["unreadable"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("chars")
    );
}

#[test]
fn a_restore_that_stopped_halfway_is_put_back_before_the_next_command_runs() {
    use save_game_manager::config::load_config;
    use save_game_manager::overwrite::{
        Leftovers, LiveOverwrite, OverwriteReason, RootContent, RunningGames,
        StoredFile, StoredSource,
    };
    let tmp = TempDir::new().unwrap();
    let cfg_path = config_with_one_game(tmp.path());
    let cfg = load_config(&cfg_path).unwrap();
    let game = cfg.games[0].clone();
    let slot = tmp.path().join("saves/slot.sav");
    let nobody_running = std::collections::BTreeSet::new();
    let mut overwrite = LiveOverwrite::of(&game)
        .because(OverwriteReason::Restore)
        .while_running(RunningGames::Known(&nobody_running))
        .prepare(&cfg)
        .unwrap();
    overwrite
        .replace_with(
            &cfg,
            &[RootContent {
                root: game.primary_root(),
                files: vec![StoredFile {
                    rel: "slot.sav".into(),
                    source: StoredSource::Bytes(b"half restored".to_vec()),
                }],
                leftovers: Leftovers::Keep,
            }],
        )
        .unwrap();
    drop(overwrite); // SaveVault was killed before it could finish
    assert_eq!(fs::read_to_string(&slot).unwrap(), "half restored");

    let next = run_sv(tmp.path(), &["--sync-all"]);

    assert_eq!(next.status.code(), Some(0), "{next:?}");
    let stderr = String::from_utf8_lossy(&next.stderr);
    assert!(stderr.contains("was interrupted"), "{stderr}");
    assert_eq!(
        fs::read_to_string(&slot).unwrap(),
        "1",
        "put back as it was"
    );
    let again = run_sv(tmp.path(), &["--sync-all"]);
    assert!(!String::from_utf8_lossy(&again.stderr).contains("interrupted"));
}

// ---- Command line checks ---------------------------------------------------------------

fn git_head(repo: &Path) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn stored_files(repo: &Path) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-tree", "-r", "--name-only", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn unknown_options_and_a_mistyped_config_exit_two() {
    let tmp = TempDir::new().unwrap();
    config_with_one_game(tmp.path());
    let missing = tmp.path().join("typo.json").display().to_string();

    for args in [
        vec!["--status", "--bogus"],
        vec!["--sync-all", "--force"],
        vec!["--status", "extra"],
        vec!["--sync"],
        vec!["--pull", "--json"],
        vec!["--config", &missing, "--status"],
    ] {
        let out = run_sv(tmp.path(), &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    }
    assert!(!Path::new(&missing).exists(), "a typo must not make a file");
}

#[test]
fn a_restore_or_delete_with_a_preview_file_is_refused_and_changes_nothing() {
    let tmp = TempDir::new().unwrap();
    config_with_one_game(tmp.path());
    assert_eq!(run_sv(tmp.path(), &["--sync-all"]).status.code(), Some(0));
    let slot = tmp.path().join("saves/slot.sav");
    fs::write(&slot, "newer").unwrap();
    assert_eq!(run_sv(tmp.path(), &["--sync-all"]).status.code(), Some(0));
    let history = run_sv(tmp.path(), &["--history", "alpha", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&history.stdout).unwrap();
    let oldest = doc["snapshots"].as_array().unwrap().last().unwrap()["commit_hash"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(&slot, "played since").unwrap();
    let head = git_head(&tmp.path().join("repo"));
    let plan = tmp.path().join("plan.json").display().to_string();

    for args in [
        vec!["--restore", "alpha", &oldest, "--preview-file", &plan],
        vec!["--delete-backup", "alpha", "--preview-file", &plan],
        vec![
            "--delete-snapshot",
            "alpha",
            &oldest,
            "--preview-file",
            &plan,
        ],
        vec!["--trial-start", "alpha", &oldest, "--preview-file", &plan],
    ] {
        let out = run_sv(tmp.path(), &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
    }

    assert_eq!(fs::read_to_string(&slot).unwrap(), "played since");
    assert_eq!(
        git_head(&tmp.path().join("repo")),
        head,
        "no commit was made"
    );
    assert!(!Path::new(&plan).exists());
    assert!(!tmp.path().join("data/safety_backups").exists());
}

#[test]
fn a_scan_may_still_be_previewed() {
    let tmp = TempDir::new().unwrap();
    config_with_one_game(tmp.path());
    let plan = tmp.path().join("plan.json");

    let out = run_sv(
        tmp.path(),
        &["--detect", "--preview-file", &plan.display().to_string()],
    );

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(plan.exists());
}

// ---- Closed stdout ---------------------------------------------------------------------

fn config_with_two_games(tmp: &Path) -> std::path::PathBuf {
    use save_game_manager::config::load_config;
    use save_game_manager::models::{GameEntry, GameId, Provider};
    let cfg_path = config_with_one_game(tmp);
    let mut cfg = load_config(&cfg_path).unwrap();
    let beta = tmp.join("beta_saves");
    fs::create_dir_all(&beta).unwrap();
    fs::write(beta.join("slot.sav"), "b").unwrap();
    cfg.games.push(GameEntry {
        id: GameId::new("steam:beta"),
        name: "Beta".into(),
        game_slug: "beta".into(),
        provider: Provider::Steam,
        save_dir: beta,
        enabled: true,
        ..Default::default()
    });
    save_config(&cfg_path, &cfg).unwrap();
    cfg_path
}

/// Runs the binary with its stdout already closed on the reading end.
fn run_sv_with_closed_stdout(tmp: &Path, args: &[&str]) -> Output {
    use std::process::Stdio;
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    Command::new(SV_BIN)
        .args(args)
        .env("HOME", tmp)
        .env("XDG_CONFIG_HOME", tmp.join("xdg_config"))
        .env("XDG_DATA_HOME", tmp.join("xdg_data"))
        .env("SAVEVAULT_DATA_DIR", tmp.join("data"))
        .env("SAVEVAULT_CONFIG", tmp.join("config/config.json"))
        .env("XDG_RUNTIME_DIR", tmp.join("runtime"))
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap()
}

#[test]
fn a_closed_stdout_does_not_stop_the_backup_or_change_its_exit_code() {
    let tmp = TempDir::new().unwrap();
    config_with_two_games(tmp.path());

    let out = run_sv_with_closed_stdout(tmp.path(), &["--sync-all"]);

    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let stored = stored_files(&tmp.path().join("repo"));
    assert!(stored.contains("steam/alpha/slot.sav"), "{stored}");
    assert!(stored.contains("steam/beta/slot.sav"), "{stored}");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("panicked"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_closed_stdout_keeps_the_exit_code_of_a_job_that_needs_attention() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = config_with_two_games(tmp.path());
    switch_cloud_sync_on_without_a_sign_in(&cfg_path);

    let out = run_sv_with_closed_stdout(tmp.path(), &["--sync-all"]);

    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(stored_files(&tmp.path().join("repo")).contains("steam/beta/slot.sav"));
}

// ---- Cloud sync without a sign-in ------------------------------------------------------

fn switch_cloud_sync_on_without_a_sign_in(cfg_path: &Path) {
    use save_game_manager::config::load_config;
    let mut cfg = load_config(cfg_path).unwrap();
    cfg.sync_enabled = true;
    cfg.custom_remote_url = None;
    cfg.auth = AuthMethod::PersonalAccessToken {
        token: Secret::default(),
        github_username: String::new(),
    };
    save_config(cfg_path, &cfg).unwrap();
}

#[test]
fn sync_switched_on_without_a_sign_in_exits_three_and_still_backs_up_locally() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = config_with_one_game(tmp.path());
    switch_cloud_sync_on_without_a_sign_in(&cfg_path);

    let out = run_sv(tmp.path(), &["--sync-all"]);

    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(said.contains("no usable sign-in"), "{said}");
    assert!(said.contains("no GitHub username"), "{said}");
    assert!(
        stored_files(&tmp.path().join("repo")).contains("steam/alpha/slot.sav"),
        "the local snapshot is still made"
    );
    let one_game = run_sv(tmp.path(), &["--sync", "alpha"]);
    assert_eq!(one_game.status.code(), Some(3), "{one_game:?}");
}

#[test]
fn doctor_names_a_missing_sign_in_and_is_quiet_when_sync_is_off() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = config_with_one_game(tmp.path());
    let healthy = run_sv(tmp.path(), &["--doctor"]);
    switch_cloud_sync_on_without_a_sign_in(&cfg_path);

    let text = run_sv(tmp.path(), &["--doctor"]);
    let json = run_sv(tmp.path(), &["--doctor", "--json"]);

    assert_eq!(healthy.status.code(), Some(0), "{healthy:?}");
    assert_eq!(text.status.code(), Some(3), "{text:?}");
    let report = String::from_utf8_lossy(&text.stdout);
    assert!(report.contains("no usable sign-in"), "{report}");
    let doc: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(doc["healthy"], false);
    assert!(
        doc["warnings"][0]
            .as_str()
            .unwrap()
            .contains("no GitHub username"),
        "{doc}"
    );
}

// ---- A settings file from a newer version ----------------------------------------------

#[test]
fn a_config_from_a_newer_version_is_refused_by_every_command_and_never_touched() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = config_with_one_game(tmp.path());
    let mut value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
    value["schema_version"] = serde_json::json!(99);
    value["setting_from_the_future"] = serde_json::json!(true);
    fs::write(&cfg_path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    let before = fs::read(&cfg_path).unwrap();

    for args in [
        &["--status"][..],
        &["--sync-all"],
        &["--scan"],
        &["--game-version", "alpha", "auto"],
        &["--doctor"],
    ] {
        let out = run_sv(tmp.path(), args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("newer SaveVault"), "{args:?}: {stderr}");
    }

    assert_eq!(fs::read(&cfg_path).unwrap(), before, "never written");
    let names: Vec<String> = fs::read_dir(cfg_path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != "config.json.lock")
        .collect();
    assert_eq!(names, ["config.json"], "no archive, no backup: {names:?}");
}

// ---- One lock for cron and the desktop -------------------------------------------------

#[test]
fn a_job_without_a_runtime_folder_waits_for_a_job_that_holds_the_lock_beside_the_repository()
 {
    use save_game_manager::config::load_config;
    use save_game_manager::instance::{JobLock, JobLockSpec};
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let tmp = TempDir::new().unwrap();
    let cfg_path = config_with_one_game(tmp.path());
    let repo = load_config(&cfg_path).unwrap().local_repo_path;
    // The desktop session keeps its older lock files somewhere else entirely.
    let desktop =
        JobLockSpec::with_older_folders(&repo, vec![tmp.path().join("run-user-1000")]);
    let held = JobLock::try_acquire(&desktop).unwrap();

    let mut cron_like = Command::new(SV_BIN)
        .args(["--protect", "nothing-matches-this"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", tmp.path())
        .env("SAVEVAULT_DATA_DIR", tmp.path().join("data"))
        .env("SAVEVAULT_CONFIG", &cfg_path)
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(cron_like.stderr.take().unwrap());
    let mut first_line = String::new();
    stderr.read_line(&mut first_line).unwrap();
    let still_waiting = cron_like.try_wait().unwrap().is_none();
    drop(held);
    let finished = wait_for_exit(&mut cron_like, std::time::Duration::from_secs(20));

    assert!(
        first_line.contains("Waiting for another SaveVault job"),
        "{first_line}"
    );
    assert!(still_waiting, "it must not run beside the other job");
    assert_eq!(finished, Some(0));
}

fn wait_for_exit(
    child: &mut std::process::Child,
    limit: std::time::Duration,
) -> Option<i32> {
    let started = std::time::Instant::now();
    while started.elapsed() < limit {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = child.kill();
    None
}

// ---- Ctrl-C ----------------------------------------------------------------------------

#[cfg(unix)]
mod ctrl_c {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Stdio};

    /// A game folder whose script writes progress, says it started, then plays for a while.
    fn game_script(tmp: &Path, ignore_ctrl_c: bool) -> std::path::PathBuf {
        let install = tmp.join("game_install");
        fs::create_dir_all(&install).unwrap();
        let script = install.join("run.sh");
        let trap = if ignore_ctrl_c { "trap '' INT\n" } else { "" };
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n{trap}echo progress > '{}'\necho up > '{}'\nsleep 60\n",
                tmp.join("saves/slot.sav").display(),
                tmp.join("started").display()
            ),
        )
        .unwrap();
        script
    }

    fn config_for_wrap(tmp: &Path) {
        use save_game_manager::config::load_config;
        let cfg_path = config_with_one_game(tmp);
        let mut cfg = load_config(&cfg_path).unwrap();
        cfg.games[0].install_dir = Some(tmp.join("game_install"));
        save_config(&cfg_path, &cfg).unwrap();
    }

    fn wrap(tmp: &Path, script: &Path) -> Child {
        Command::new(SV_BIN)
            .args(["--wrap", "alpha", "--", "sh"])
            .arg(script)
            .env("HOME", tmp)
            .env("XDG_CONFIG_HOME", tmp.join("xdg_config"))
            .env("XDG_DATA_HOME", tmp.join("xdg_data"))
            .env("SAVEVAULT_DATA_DIR", tmp.join("data"))
            .env("SAVEVAULT_CONFIG", tmp.join("config/config.json"))
            .env("XDG_RUNTIME_DIR", tmp.join("runtime"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0) // the terminal's Ctrl-C reaches the wrapper and the game
            .spawn()
            .unwrap()
    }

    fn wait_until_the_game_runs(tmp: &Path) {
        for _ in 0..400 {
            if tmp.join("started").exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the wrapped game never started");
    }

    fn signal(signal: &str, target: &str) {
        let status = Command::new("kill")
            .args([signal, "--", target])
            .status()
            .unwrap();
        assert!(status.success(), "kill {signal} {target}");
    }

    #[test]
    fn a_ctrl_c_that_ends_the_wrapped_game_does_not_cancel_the_backup_after_it() {
        let tmp = TempDir::new().unwrap();
        config_for_wrap(tmp.path());
        let script = game_script(tmp.path(), false);
        let mut wrapper = wrap(tmp.path(), &script);
        wait_until_the_game_runs(tmp.path());

        signal("-INT", &format!("-{}", wrapper.id()));
        let code = wait_for_exit(&mut wrapper, std::time::Duration::from_secs(60));

        assert_ne!(code, None, "the wrapper must end by itself");
        assert_ne!(
            code,
            Some(130),
            "the game's own ending is not an interrupted backup"
        );
        let stored = Command::new("git")
            .arg("-C")
            .arg(tmp.path().join("repo"))
            .args(["show", "HEAD:steam/alpha/slot.sav"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&stored.stdout).trim(),
            "progress",
            "the progress made before Ctrl-C was backed up"
        );
    }

    #[test]
    fn a_second_ctrl_c_stops_the_program_at_once() {
        let tmp = TempDir::new().unwrap();
        config_for_wrap(tmp.path());
        let script = game_script(tmp.path(), true);
        let mut wrapper = wrap(tmp.path(), &script);
        wait_until_the_game_runs(tmp.path());
        let wrapper_only = wrapper.id().to_string();

        signal("-INT", &wrapper_only);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let after_one = wrapper.try_wait().unwrap();
        signal("-INT", &wrapper_only);
        let code = wait_for_exit(&mut wrapper, std::time::Duration::from_secs(10));
        signal("-KILL", &format!("-{}", wrapper.id())); // the game that ignored Ctrl-C

        assert!(after_one.is_none(), "one Ctrl-C does not stop it");
        assert_eq!(code, Some(130));
    }
}
