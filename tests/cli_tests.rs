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
