//! The command table seen from outside: what a command line is accepted or refused for, and
//! that every command line the repository documents still works.

use super::tests::DOCUMENTED_COMMANDS;
use super::*;
use std::collections::BTreeSet;

/// Checks `args` against the command table without running anything: what the parser would
/// accept. Opening the desktop app, help and the existence of `--config` are not looked at.
fn check_command_line(args: Vec<String>) -> CliResult<()> {
    let (args, flags) = take_global_flags(args)?;
    let Some(command) = args.first().map(String::as_str) else {
        return Ok(());
    };
    if (command == "--minimized" && args.len() == 1) || maybe_handle_help_quietly(&args)
    {
        return Ok(());
    }
    let spec = find_command(command)
        .ok_or_else(|| CliError::Usage(format!("Unknown option: {command}")))?;
    spec.check(&args, &flags)
}

/// True for the command lines `maybe_handle_help` answers with help text.
fn maybe_handle_help_quietly(args: &[String]) -> bool {
    let head = &args[..args.iter().position(|a| a == "--").unwrap_or(args.len())];
    head.first().map(String::as_str) == Some("help")
        || head.iter().any(|a| a == "-h" || a == "--help")
}

fn words(command_line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut current, mut quoted, mut started) = (String::new(), false, false);
    for ch in command_line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(current);
    }
    words
}

/// The arguments of every `save_game_manager ...` command line a document shows.
fn invocations_in(text: &str) -> Vec<Vec<String>> {
    text.lines()
        .filter_map(|line| {
            let after = line.split("save_game_manager ").nth(1)?;
            if !after.starts_with('-') && !after.starts_with("help") {
                return None;
            }
            let end = after.find(['`', '|', ')']).unwrap_or(after.len());
            Some(words(&after[..end]))
        })
        .collect()
}

/// Every command line the repository documents: README, requirements, the help text and
/// topics, and what the packaged files, the autostart entry and the workflows run.
fn documented_invocations() -> Vec<Vec<String>> {
    let mut documents = vec![
        include_str!("../../README.md"),
        include_str!("../../REQUIREMENTS.md"),
        HELP,
    ];
    documents.extend(TOPICS.iter().map(|(_, body)| *body));
    let mut found: Vec<Vec<String>> =
        documents.into_iter().flat_map(invocations_in).collect();
    let packaged: [&[&str]; 8] = [
        &[],              // the packaged .desktop file: `Exec=save_game_manager`
        &["--minimized"], // the start-at-login entry the app writes
        &["--version"],   // release smoke tests
        &["--check-git", "https://github.com/me/saves"],
        &["--print-udev-rule"], // the udev setup command the app shows
        &["--wrap", "hades", "--", "%command%"],
        &["--help"],
        &["--status", "--json"],
    ];
    found.extend(
        packaged
            .iter()
            .map(|args| args.iter().map(|a| a.to_string()).collect()),
    );
    found
}

#[test]
fn the_packaged_files_still_say_what_this_test_assumes() {
    // A Windows checkout may turn line endings into CRLF.
    let desktop = include_str!("../../scripts/build_appimage.sh").replace("\r\n", "\n");
    assert!(desktop.contains("\nExec=save_game_manager\n"));
    let autostart = include_str!("../autostart.rs");
    assert!(autostart.contains("Exec=\\\"{exe_str}\\\" --minimized"));
    let release = include_str!("../../.github/workflows/release.yml");
    assert!(release.contains("\"$appimage\" --version"));
    assert!(release.contains("--check-git https://github.com/"));
    let launch = include_str!("../retroarch/launch.rs");
    assert!(launch.contains("--print-udev-rule | sudo tee"));
}

#[test]
fn every_documented_command_line_is_still_accepted() {
    let found = documented_invocations();
    assert!(
        found.len() > 30,
        "found only {}: the extraction broke",
        found.len()
    );
    for args in found {
        let outcome = check_command_line(args.clone());
        assert!(
            outcome.is_ok(),
            "`save_game_manager {}` is documented but refused: {:?}",
            args.join(" "),
            outcome.err().map(|e| e.to_string())
        );
    }
}

#[test]
fn every_command_in_the_table_has_help_and_is_documented_once() {
    let documented: BTreeSet<&str> = DOCUMENTED_COMMANDS
        .into_iter()
        .chain(["--trial-end"])
        .collect();
    for spec in commands::COMMANDS {
        assert!(
            documented.contains(spec.name),
            "{} is in the table but not in the documented list",
            spec.name
        );
        assert!(
            HELP.contains(spec.name),
            "{} missing from --help",
            spec.name
        );
        assert!(
            spec.usage
                .starts_with(&format!("Usage: save_game_manager {}", spec.name)),
            "{}: {}",
            spec.name,
            spec.usage
        );
    }
    let in_table: BTreeSet<&str> = commands::COMMANDS.iter().map(|c| c.name).collect();
    for name in documented {
        let built_in = ["--help", "help"].contains(&name);
        assert!(
            built_in || in_table.contains(name),
            "{name} has no table row"
        );
    }
}

fn refused(args: &[&str]) -> String {
    match check_command_line(args.iter().map(|a| a.to_string()).collect()) {
        Err(CliError::Usage(message)) => message,
        other => panic!("expected a usage error for {args:?}, got {other:?}"),
    }
}

#[test]
fn unknown_options_extra_and_missing_arguments_are_usage_errors() {
    assert!(refused(&["--status", "--bogus"]).contains("Unknown option for --status"));
    assert!(refused(&["--restore", "hades", "abc", "--froce"]).contains("--froce"));
    assert!(refused(&["--sync-all", "--force"]).contains("--force"));
    assert!(refused(&["--status", "extra"]).contains("Unexpected argument"));
    assert!(refused(&["--sync"]).contains("Missing <GAME>"));
    assert!(
        refused(&["--game-version", "hades"]).contains("Missing <auto|off|VERSION>")
    );
    assert!(refused(&["--restore", "hades", "a", "b"]).contains("Unexpected argument"));
    assert!(refused(&["--restore", "hades", "--last-on"]).contains("needs a value"));
    assert!(refused(&["--minimized", "now"]).contains("Unexpected argument"));
}

#[test]
fn a_global_option_a_command_does_not_take_is_a_usage_error() {
    assert!(refused(&["--pull", "--json"]).contains("--json"));
    assert!(refused(&["--status", "--on-error", "abort"]).contains("--on-error"));
    assert!(
        refused(&["--restore", "hades", "abc", "--preview-file", "/tmp/x"])
            .contains("Nothing was changed")
    );
    assert!(
        refused(&["--delete-backup", "hades", "--preview-file", "/tmp/x"])
            .contains("--preview-file")
    );
}

#[test]
fn options_every_command_takes_and_dashes_after_the_wrap_game_are_left_alone() {
    for args in [
        &["--status", "-v", "-v", "--no-color"][..],
        &["--scan", "--preview-file", "/tmp/plan.json"],
        &["--detect", "--preview-file=/tmp/plan.json"],
        &["--sync-all", "--on-error=stop-after=2", "--json"],
        &[
            "--wrap", "hades", "--json", "--", "game", "--bogus", "--force",
        ],
        &["--restore", "hades", "--force", "--last-on", "0.7.2"],
        &["--game-version", "hades", "-1.0"],
        &[
            "--trial-start",
            "hades",
            "abc",
            "--revert",
            "game",
            "--track",
        ],
        &["--history", "--", "--odd-name"],
    ] {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        assert!(check_command_line(args.clone()).is_ok(), "{args:?}");
    }
}

#[test]
fn a_config_flag_that_names_no_file_is_a_usage_error_but_an_existing_one_is_fine() {
    let tmp = tempfile::TempDir::new().unwrap();
    let missing = tmp.path().join("typo.json");
    let args = |path: &std::path::Path, command: &str| {
        vec![
            "--config".into(),
            path.display().to_string(),
            command.into(),
        ]
    };

    let refused = run_with_paths(
        args(&missing, "--status"),
        ResolvedAppPaths::resolve_from_env(),
    )
    .unwrap_err();

    assert_eq!(refused.exit_code(), 2);
    assert!(refused.to_string().contains("typo.json"), "{refused}");
    assert!(!missing.exists());
    std::fs::write(tmp.path().join("real.json"), "{}").unwrap();
    assert!(
        check_config_override(&GlobalFlags {
            config_override: Some(tmp.path().join("real.json")),
            ..Default::default()
        })
        .is_ok()
    );
}
