//! The command line: `save_game_manager --<command> ...`. Without a command the desktop app opens.

mod accounts;
mod git_check;
mod history;
mod import;
mod scan;
mod status;
mod sync;
mod trial;
mod version;

use crate::app::StartWindow;
use crate::config::{redact_url_credentials, secrets_path_for};
use crate::context::{
    AppContext, ConfigStore, LiveConfigStore, PreviewConfigStore, ResolvedAppPaths,
};
use crate::detect::db::{Refresh, SaveDb, update_database};
use crate::git_program::git_program;
use crate::log::{ColorChoice, LogFormat, LogSettings};
use crate::models::{AppConfig, AuthMethod, GameId};
use crate::sync_engine::OnError;
use crate::watcher::{ProcessLister, probes_for, running_games};
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::IsTerminal;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type CliResult<T> = std::result::Result<T, CliError>;

/// Typed CLI boundary error mapped deterministically to process exit codes.
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
pub enum CliError {
    #[error("{0}")]
    #[diagnostic(
        code(savevault::cli::usage),
        help(
            "Run `save_game_manager --help` or `save_game_manager help examples` for usage."
        )
    )]
    Usage(String),
    #[error("{0:#}")]
    #[diagnostic(code(savevault::cli::runtime))]
    Runtime(#[from] anyhow::Error),
    #[error("Interrupted by SIGINT")]
    #[diagnostic(code(savevault::cli::interrupted))]
    Interrupted,
}

impl CliError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::Runtime(_) => 1,
            Self::Interrupted => 130,
        }
    }
}

#[cfg(unix)]
static INTERRUPTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn handle_sigint(_sig: libc::c_int) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(unix)]
fn install_sigint_handler() {
    #[allow(unsafe_code)]
    // SAFETY: `handle_sigint` only performs an atomic store, which is async-signal-safe.
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_sigint as *const () as libc::sighandler_t,
        );
    }
}

#[cfg(not(unix))]
fn install_sigint_handler() {}

fn check_interrupted() -> CliResult<()> {
    #[cfg(unix)]
    if INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CliError::Interrupted);
    }
    Ok(())
}

/// What `main` does after the command line was handled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    OpenDesktopApp(StartWindow, ResolvedAppPaths),
    Exit(Exit),
}

/// How the process ends. The codes are documented under EXIT CODES in `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Success,
    Usage,
    /// It ran, but something needs you: a save conflict, a failed upload, a `--doctor`
    /// warning, or a game that could not be saved.
    NeedsAttention,
    /// `--wrap` passes on the wrapped game's own exit code.
    GameExitCode(i32),
}

impl Exit {
    pub fn code(self) -> i32 {
        match self {
            Exit::Success => 0,
            Exit::Usage => 2,
            Exit::NeedsAttention => 3,
            Exit::GameExitCode(code) => code,
        }
    }

    pub fn code_u8(self) -> u8 {
        match self {
            Exit::Success => 0,
            Exit::Usage => 2,
            Exit::NeedsAttention => 3,
            Exit::GameExitCode(code) => {
                if code == 0 {
                    0
                } else {
                    let byte = (code & 0xff) as u8;
                    if byte == 0 { 1 } else { byte }
                }
            }
        }
    }
}

/// `--json` prints one JSON document on stdout instead of text; progress goes to stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Text,
    Json,
}

impl Output {
    fn progress(self, message: &str) {
        match self {
            Output::Text => println!("{message}"),
            Output::Json => eprintln!("{message}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GlobalFlags {
    output: Output,
    config_override: Option<PathBuf>,
    preview_file: Option<PathBuf>,
    color: ColorChoice,
    verbosity: u8,
    log_format: LogFormat,
    on_error: OnError,
}

impl Default for GlobalFlags {
    fn default() -> Self {
        Self {
            output: Output::Text,
            config_override: None,
            preview_file: None,
            color: ColorChoice::Auto,
            verbosity: 0,
            log_format: LogFormat::Pretty,
            on_error: OnError::Continue,
        }
    }
}

const TOPICS: &[(&str, &str)] = &[
    ("config", include_str!("topics/config.txt")),
    ("env", include_str!("topics/env.txt")),
    ("secrets", include_str!("topics/secrets.txt")),
    ("preview", include_str!("topics/preview.txt")),
    ("exit-codes", include_str!("topics/exit-codes.txt")),
    ("examples", include_str!("topics/examples.txt")),
    (
        "troubleshooting",
        include_str!("topics/troubleshooting.txt"),
    ),
];

pub const HELP: &str = "\
SaveVault - game save backup, sync, profiles and rollback

USAGE:
    save_game_manager [GLOBAL OPTIONS] [COMMAND]

Without options the desktop app opens.

GENERAL:
    -h, --help                        Show this help (use `<CMD> --help` for command details)
    -V, --version                     Show the version
        --minimized                   Open the desktop app minimized (used for autostart)
        --doctor                      Verify git runtime, config, 0600 secrets permissions, and paths
        --explain-config              Print resolved paths, settings, and redacted remote configuration
        --status                      Show settings and every tracked game with its state
        --check-git [URL]             Check that git works here (SaveVault ships its own in the
                                      release packages); with URL, also check reaching it
    help [TOPIC]                      List detailed help topics or print one topic

GLOBAL OPTIONS (must appear before `--` when using `--wrap`):
        --config <FILE>               Use an alternate config.json (overrides SAVEVAULT_CONFIG)
        --preview-file <FILE>         Write planned config changes to FILE without mutating config.json
        --on-error <POLICY>           Sync failure policy: continue (default), abort, or stop-after=N
    -v, --verbose                     Emit diagnostic tracing logs to stderr (repeatable)
        --log-format <pretty|json>    Console tracing format when verbose (default: pretty)
        --no-color                    Disable ANSI colors in diagnostics and logs
        --json                        Print machine-readable JSON on stdout (progress goes to stderr)

DETECTION:
        --scan                        Find installed games and their save locations, and track them
        --detect                      Same as --scan but only prints and writes a preview plan
        --protect <GAME_OR_PROVIDER>  Track matching scanned game(s) (e.g. 'retroarch' or 'elden')
        --label-steam-account <STEAM_ID> <LABEL>
                                      Set (or clear if empty) a global label for a Steam account ID
        --steam-accounts <GAME> <ID_OR_LABEL,...|all>
                                      Sync only the chosen Steam account(s) for a multi-account game
        --update-db                   Download / refresh the save location database now
        --import-db <manifest.yaml>   Build the save location database from a local manifest file

RETROARCH & CONTROLS:
        --launch <GAME>               Launch a RetroArch game directly with its KBM profile
        --print-udev-rule             Print the udev rule mouse look needs (install it once with sudo)

BACKUP & SYNC:
        --sync-all                    Snapshot (and cloud-sync) every tracked game, then exit
        --sync-startup                Run only the games scheduled for 'On Startup'
        --sync <GAME>                 Snapshot one game (id or part of its name)
        --pull                        Fetch the cloud catalog and list games saved on other PCs
        --reinstate [REPO_OR_PATH]    Rebuild games and saves from a repository after a reset

HISTORY SIZE:
        --compact-history <DAYS>      Fold snapshots older than DAYS into one starting snapshot
                                      (labelled snapshots are kept; a full copy is saved first)

MOVING FROM LUDUSAVI:
        --import-ludusavi <FOLDER>    List the games in a Ludusavi backup folder
        --import-ludusavi <FOLDER> <LUDUSAVI_GAME> [GAME]
                                      Lay that backup's newest saves over a tracked game's save
                                      folders (current files are zipped first, nothing is deleted)

AUTOMATION:
        --wrap <GAME> -- <command...> Bring the newest saves here, run the game, snapshot when it closes
                                      (Steam launch options: save_game_manager --wrap <GAME> -- %command%)

HISTORY & PROFILES:
        --history <GAME>              List a game's snapshots
        --versions <GAME> [--profile <PROFILE>]
                                      Show installed version, tracking mode, and version checkpoints
        --game-version <GAME> <auto|off|VERSION>
                                      Enable auto version tracking, turn it off, or set a manual version
        --restore <GAME> (<SNAPSHOT> | --last-on <VERSION>) [--force]
                                      Restore a snapshot or the last save on VERSION (a safety zip
                                      of current files is kept); refused while running unless --force
        --delete-snapshot <GAME> <SNAPSHOT> [--profile <PROFILE>]
                                      Permanently delete one snapshot from history (local and cloud);
                                      live save files on disk are not touched
        --delete-backup <GAME> [--remove]
                                      Permanently erase all backups of a game (git history, safety
                                      zips, trials, registry staging); with --remove also stop
                                      tracking the game. Live save files on disk are not touched
        --profiles <GAME>             List a game's save profiles
        --new-profile <GAME> <NAME>   Create an empty profile (a fresh character / playthrough)
        --switch-profile <GAME> <PROFILE>
                                      Swap the live saves to another profile

TEMPORARY TRIALS (use an older save for a while, then go back):
        --trial-start <GAME> (<SNAPSHOT> | --last-on <VERSION>) [--revert manual|game|app] [--track]
                                      Put a snapshot's saves in place temporarily. Your current
                                      saves are backed up first and the game is not backed up
                                      until the trial ends. --revert: go back only on request
                                      (manual, default), when the game closes (game; honoured by
                                      --wrap and the desktop app), or when the desktop app closes
                                      (app). --track records what the game changes (this PC only)
        --trial-status [GAME]         Show active trials and, when tracked, what changed
        --trial-end <GAME> [--keep] [--force]
                                      Go back to the saves from before the trial, or with --keep
                                      make the trial's files your saves; refused while the game
                                      is running unless --force

ENVIRONMENT:
    SAVEVAULT_DATA_DIR                Folder for SaveVault's own data (repository clone, safety
                                      backups, detection database, logs) instead of the default
                                      ~/.local/share/save_game_manager. For portable setups.
    SAVEVAULT_CONFIG                  Path to config.json (and sibling secrets.json) instead of
                                      the default ~/.config/save_game_manager/config.json.
    SAVEVAULT_SIZE=<WxH>              Initial GUI window size (e.g. 1220x820; minimum 560x480).
    SAVEVAULT_SCREENSHOT=<FILE.ppm>   Capture one GUI frame (read-only config) and exit.
    SAVEVAULT_THEME=dark|light        Theme override during SAVEVAULT_SCREENSHOT captures.
    SAVEVAULT_VIEW=<TAB>[:<SUB>]      Initial GUI tab/section for SAVEVAULT_SCREENSHOT captures.
    SAVEVAULT_SELECT=<GAME_ID>        Initial selected game for SAVEVAULT_SCREENSHOT captures.
    SAVEVAULT_ONBOARDING=1            Show onboarding in memory during SAVEVAULT_SCREENSHOT runs.
    NO_COLOR                          Non-empty disables ANSI colors in console diagnostics.

EXAMPLES:
    save_game_manager --doctor
    save_game_manager --explain-config --json
    save_game_manager --detect --preview-file /tmp/scan-plan.json
    save_game_manager --sync-all --on-error stop-after=2
    save_game_manager --wrap hades -- %command%

EXIT CODES:
    0   Success
    1   Runtime error (config parse error, path, git, or network failure)
    2   Usage error (unknown option, invalid flag value, or missing argument)
    3   Needs attention: a save conflict, failed upload, skipped game, `--doctor` warning,
        or stopped early under `--on-error`
    130 Interrupted by SIGINT
    --wrap ends with the wrapped game's own exit code (3 if the game exited with 0 but a sync
    needs your attention)";

/// Returns true when CLI diagnostic rendering should avoid ANSI styling.
pub fn should_use_plain_diagnostics(args: &[String]) -> bool {
    let separator = args.iter().position(|a| a == "--");
    let has_no_color_flag = args
        .iter()
        .take(separator.unwrap_or(args.len()))
        .any(|a| a == "--no-color");
    has_no_color_flag
        || !std::io::stderr().is_terminal()
        || std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

/// Handles the command line. `args` excludes the program name.
pub fn run(args: Vec<String>) -> CliResult<Next> {
    if !args.is_empty() && args.first().map(String::as_str) != Some("--minimized") {
        install_sigint_handler();
    }
    run_with_paths(args, ResolvedAppPaths::resolve_from_env())
}

fn run_with_paths(args: Vec<String>, base_paths: ResolvedAppPaths) -> CliResult<Next> {
    let (args, flags) = take_global_flags(args)?;
    let resolved = match &flags.config_override {
        Some(path) => base_paths.with_config_override(path.clone()),
        None => base_paths,
    };
    let Some(command) = args.first().map(String::as_str) else {
        return Ok(Next::OpenDesktopApp(StartWindow::Normal, resolved));
    };
    if command == "--minimized" && args.len() == 1 {
        return Ok(Next::OpenDesktopApp(StartWindow::Minimized, resolved));
    }

    if let Some(help_exit) = maybe_handle_help(&args)? {
        return Ok(Next::Exit(help_exit));
    }

    let _ = crate::log::init(LogSettings::for_cli(
        resolved.paths.log_dir.clone(),
        flags.log_format,
        flags.verbosity,
        flags.color,
    ));

    let is_detect = command == "--detect";
    let store: Arc<dyn ConfigStore> = match (&flags.preview_file, is_detect) {
        (Some(path), _) => Arc::new(PreviewConfigStore::new(path.clone())),
        (None, true) => Arc::new(PreviewConfigStore::new(
            resolved
                .paths
                .log_dir
                .join("preview")
                .join("detect.plan.json"),
        )),
        (None, false) => Arc::new(LiveConfigStore),
    };
    let ctx = AppContext::builder()
        .paths(resolved)
        .config_store(store)
        .build()
        .map_err(|e| CliError::Runtime(e.into()))?;

    // Held for the whole command by everything that writes the config or the repository.
    // (`--sync*` and `--wrap` take it themselves, the latter only around its two syncs.)
    let _lock = match command {
        "--scan"
        | "--protect"
        | "--label-steam-account"
        | "--steam-accounts"
        | "--restore"
        | "--delete-snapshot"
        | "--delete-backup"
        | "--new-profile"
        | "--switch-profile"
        | "--reinstate"
        | "--pull"
        | "--import-ludusavi"
        | "--compact-history"
        | "--game-version"
        | "--trial-start"
        | "--trial-end"
            if flags.preview_file.is_none() =>
        {
            Some(job_lock()?)
        }
        _ => None,
    };

    if flags.verbosity > 0 && command != "--version" && command != "-V" {
        tracing::debug!(command, "Executing SaveVault CLI command");
    }

    let result: CliResult<Exit> = match command {
        "--minimized" => Err(CliError::Usage(
            "--minimized does not accept extra arguments.".into(),
        )),
        "-V" | "--version" => Ok(print_version()),
        "--doctor" => run_doctor(&ctx, flags.output),
        "--explain-config" => run_explain_config(&ctx, flags.output),
        "--print-udev-rule" => Ok(print_udev_rule()),
        "--status" => status::print_status(&ctx, flags.output),
        "--check-git" => git_check::run_check_git(&args),
        "--scan" | "--detect" => scan::run_scan(&ctx),
        "--protect" => scan::run_protect(&ctx, &args),
        "--label-steam-account" => accounts::run_label_steam_account(&ctx, &args),
        "--steam-accounts" => accounts::run_steam_accounts(&ctx, &args),
        "--launch" => scan::run_launch(&ctx, &args),
        "--update-db" => scan::run_update_db(&ctx),
        "--import-db" => scan::run_import_db(&ctx, &args),
        "--sync-startup" => sync::run_sync(
            &ctx,
            sync::Selection::DueOnStartup,
            flags.output,
            flags.on_error,
        ),
        "--sync-all" => sync::run_sync(
            &ctx,
            sync::Selection::AllEnabled,
            flags.output,
            flags.on_error,
        ),
        "--sync" => match arg(&args, 1, "game") {
            Ok(game) => sync::run_sync(
                &ctx,
                sync::Selection::Matching(game),
                flags.output,
                flags.on_error,
            ),
            Err(err) => Err(err),
        },
        "--wrap" => sync::run_wrap(&ctx, &args, flags.output),
        "--pull" => sync::run_pull(&ctx),
        "--reinstate" => import::run_reinstate(&ctx, args.get(1).map(String::as_str)),
        "--import-ludusavi" => import::run_import_ludusavi(&ctx, &args, flags.output),
        "--compact-history" => history::run_compact_history(&ctx, &args, flags.output),
        "--history" => history::print_history(&ctx, &args, flags.output),
        "--versions" => version::print_versions(&ctx, &args, flags.output),
        "--game-version" => version::run_game_version(&ctx, &args, flags.output),
        "--restore" => history::run_restore(&ctx, &args, flags.output),
        "--delete-snapshot" => history::run_delete_snapshot(&ctx, &args, flags.output),
        "--delete-backup" => history::run_delete_backup(&ctx, &args, flags.output),
        "--profiles" => history::print_profiles(&ctx, &args),
        "--new-profile" => history::run_new_profile(&ctx, &args),
        "--switch-profile" => history::run_switch_profile(&ctx, &args),
        "--trial-start" => trial::run_trial_start(&ctx, &args, flags.output),
        "--trial-status" => trial::print_trial_status(&ctx, &args, flags.output),
        "--trial-end" => trial::run_trial_end(&ctx, &args, flags.output),
        unknown => Err(CliError::Usage(format!("Unknown option: {unknown}"))),
    };
    match result {
        Ok(exit) => Ok(Next::Exit(exit)),
        Err(err) => {
            if !matches!(err, CliError::Usage(_)) {
                crate::log::error("cli", &err.to_string());
            }
            Err(err)
        }
    }
}

fn take_global_flags(args: Vec<String>) -> CliResult<(Vec<String>, GlobalFlags)> {
    let separator = args.iter().position(|a| a == "--");
    let head_len = separator.unwrap_or(args.len());
    let mut flags = GlobalFlags::default();
    let mut rest = Vec::with_capacity(args.len());
    let mut i = 0;

    while i < head_len {
        let arg_val = &args[i];
        match arg_val.as_str() {
            "--json" => {
                flags.output = Output::Json;
                i += 1;
            }
            "--no-color" => {
                flags.color = ColorChoice::Never;
                i += 1;
            }
            "-v" | "--verbose" => {
                flags.verbosity = flags.verbosity.saturating_add(1);
                i += 1;
            }
            "--config" => {
                let val =
                    args.get(i + 1)
                        .filter(|_| i + 1 < head_len)
                        .ok_or_else(|| {
                            CliError::Usage("--config requires a file path.".into())
                        })?;
                if val.is_empty() {
                    return Err(CliError::Usage(
                        "--config file path cannot be empty.".into(),
                    ));
                }
                flags.config_override = Some(PathBuf::from(val));
                i += 2;
            }
            s if s.starts_with("--config=") => {
                let val = &s["--config=".len()..];
                if val.is_empty() {
                    return Err(CliError::Usage(
                        "--config file path cannot be empty.".into(),
                    ));
                }
                flags.config_override = Some(PathBuf::from(val));
                i += 1;
            }
            "--preview-file" => {
                let val =
                    args.get(i + 1)
                        .filter(|_| i + 1 < head_len)
                        .ok_or_else(|| {
                            CliError::Usage(
                                "--preview-file requires a file path.".into(),
                            )
                        })?;
                if val.is_empty() {
                    return Err(CliError::Usage(
                        "--preview-file path cannot be empty.".into(),
                    ));
                }
                flags.preview_file = Some(PathBuf::from(val));
                i += 2;
            }
            s if s.starts_with("--preview-file=") => {
                let val = &s["--preview-file=".len()..];
                if val.is_empty() {
                    return Err(CliError::Usage(
                        "--preview-file path cannot be empty.".into(),
                    ));
                }
                flags.preview_file = Some(PathBuf::from(val));
                i += 1;
            }
            "--log-format" => {
                let val =
                    args.get(i + 1)
                        .filter(|_| i + 1 < head_len)
                        .ok_or_else(|| {
                            CliError::Usage(
                                "--log-format requires 'pretty' or 'json'.".into(),
                            )
                        })?;
                flags.log_format = parse_log_format(val)?;
                i += 2;
            }
            s if s.starts_with("--log-format=") => {
                flags.log_format = parse_log_format(&s["--log-format=".len()..])?;
                i += 1;
            }
            "--on-error" => {
                let val =
                    args.get(i + 1)
                        .filter(|_| i + 1 < head_len)
                        .ok_or_else(|| {
                            CliError::Usage(
                                "--on-error requires continue, abort, or stop-after=N."
                                    .into(),
                            )
                        })?;
                flags.on_error = parse_on_error(val)?;
                i += 2;
            }
            s if s.starts_with("--on-error=") => {
                flags.on_error = parse_on_error(&s["--on-error=".len()..])?;
                i += 1;
            }
            _ => {
                rest.push(arg_val.clone());
                i += 1;
            }
        }
    }

    if let Some(sep) = separator {
        rest.extend(args.into_iter().skip(sep));
    }
    Ok((rest, flags))
}

fn parse_log_format(raw: &str) -> CliResult<LogFormat> {
    match raw {
        "pretty" => Ok(LogFormat::Pretty),
        "json" => Ok(LogFormat::Json),
        _ => Err(CliError::Usage(format!(
            "Invalid --log-format '{raw}': expected 'pretty' or 'json'."
        ))),
    }
}

fn parse_on_error(raw: &str) -> CliResult<OnError> {
    match raw {
        "continue" => Ok(OnError::Continue),
        "abort" => Ok(OnError::Abort),
        s if s.starts_with("stop-after=") => {
            let n = s["stop-after=".len()..]
                .parse::<usize>()
                .ok()
                .and_then(NonZeroUsize::new)
                .ok_or_else(|| {
                    CliError::Usage(
                        "--on-error stop-after=N requires an integer N >= 1.".into(),
                    )
                })?;
            Ok(OnError::StopAfterFailures(n))
        }
        _ => Err(CliError::Usage(format!(
            "Invalid --on-error '{raw}': expected continue, abort, or stop-after=N."
        ))),
    }
}

fn maybe_handle_help(args: &[String]) -> CliResult<Option<Exit>> {
    let separator = args.iter().position(|a| a == "--");
    let head = &args[..separator.unwrap_or(args.len())];

    if head.first().map(String::as_str) == Some("help") {
        if head.len() > 2 {
            return Err(CliError::Usage(format!(
                "Unexpected argument '{}'. Usage: save_game_manager help [TOPIC]",
                head[2]
            )));
        }
        match head.get(1).map(String::as_str) {
            None => {
                print!("{}", render_help_topics_index());
                return Ok(Some(Exit::Success));
            }
            Some("-h" | "--help") => {
                if let Some(doc) = command_help("help") {
                    println!("{doc}");
                }
                return Ok(Some(Exit::Success));
            }
            Some(topic) => {
                let text = help_topic(topic).ok_or_else(|| {
                    CliError::Usage(format!(
                        "Unknown help topic '{topic}'. Run `save_game_manager help` to list topics."
                    ))
                })?;
                print!("{text}");
                return Ok(Some(Exit::Success));
            }
        }
    }

    if head.iter().any(|a| a == "-h" || a == "--help") {
        let target = head
            .iter()
            .map(String::as_str)
            .find(|a| *a != "-h" && *a != "--help");
        match target {
            None => {
                return Ok(Some(print_help()));
            }
            Some(cmd) => {
                let doc = command_help(cmd)
                    .ok_or_else(|| CliError::Usage(format!("Unknown option: {cmd}")))?;
                println!("{doc}");
                return Ok(Some(Exit::Success));
            }
        }
    }

    Ok(None)
}

fn render_help_topics_index() -> String {
    let mut out =
        String::from("SaveVault Help Topics (`save_game_manager help <TOPIC>`):\n\n");
    for (name, body) in TOPICS {
        let first_line = body.lines().next().unwrap_or(name);
        out.push_str(&format!("  {name:<18} {first_line}\n"));
    }
    out
}

fn help_topic(name: &str) -> Option<&'static str> {
    TOPICS
        .iter()
        .find(|(topic, _)| *topic == name)
        .map(|(_, body)| *body)
}

fn command_help(cmd: &str) -> Option<&'static str> {
    match cmd {
        "-h" | "--help" => Some(HELP),
        "-V" | "--version" => Some(
            "Usage: save_game_manager --version\n\nPrint the SaveVault version string.",
        ),
        "--minimized" => Some(
            "Usage: save_game_manager --minimized\n\nLaunch the desktop app minimized (autostart).",
        ),
        "--doctor" => Some(
            "Usage: save_game_manager --doctor [--json]\n\nCheck git runtime, config & secrets readability, POSIX 0600 permissions, data directory, local repository, and detection database.\nReturns exit code 0 when healthy, 3 on actionable warnings, or 1 if config fails to load.",
        ),
        "--explain-config" => Some(
            "Usage: save_game_manager --explain-config [--json]\n\nPrint resolved config/data/log/db paths with source provenance, settings, and redacted remote configuration. Never prints PATs or passwords.",
        ),
        "--status" => Some(
            "Usage: save_game_manager --status [--json]\n\nPrint current settings, store libraries, and tracked games with live health.",
        ),
        "--check-git" => Some(
            "Usage: save_game_manager --check-git [URL]\n\nVerify bundled/system git commit+push+fetch round-trip in a temporary repo; with URL, test `git ls-remote` using redacted output.",
        ),
        "--scan" => Some(
            "Usage: save_game_manager --scan [--preview-file <FILE>]\n\nScan installed games across configured libraries and save updates (or write a dry-run plan if --preview-file is given).",
        ),
        "--detect" => Some(
            "Usage: save_game_manager --detect [--preview-file <FILE>]\n\nDry-run game detection: prints detected games and writes a JSON plan without mutating config.json or secrets.json.",
        ),
        "--protect" => Some(
            "Usage: save_game_manager --protect <GAME_OR_PROVIDER>\n\nTrack matching scanned game(s) (e.g. 'retroarch' or 'hades').",
        ),
        "--label-steam-account" => Some(
            "Usage: save_game_manager --label-steam-account <STEAM_ID> <LABEL>\n\nAssign a friendly label (or \"\" to clear) to a Steam3 ID or SteamID64.",
        ),
        "--steam-accounts" => Some(
            "Usage: save_game_manager --steam-accounts <GAME> <ID_OR_LABEL,...|all>\n\nChoose which Steam accounts are synced for a multi-account game.",
        ),
        "--launch" => Some(
            "Usage: save_game_manager --launch <GAME>\n\nLaunch a RetroArch game directly with its configured KBM bridge profile.",
        ),
        "--update-db" => Some(
            "Usage: save_game_manager --update-db\n\nDownload or refresh the save-location database.",
        ),
        "--import-db" => Some(
            "Usage: save_game_manager --import-db <manifest.yaml>\n\nBuild the local save-location database from a manifest file.",
        ),
        "--print-udev-rule" => Some(
            "Usage: save_game_manager --print-udev-rule\n\nPrint the udev rule required on Linux for /dev/uinput mouse-look access.",
        ),
        "--sync-all" => Some(
            "Usage: save_game_manager --sync-all [--json] [--on-error continue|abort|stop-after=N]\n\nSnapshot and sync all enabled games, respecting store pause settings.",
        ),
        "--sync-startup" => Some(
            "Usage: save_game_manager --sync-startup [--json] [--on-error continue|abort|stop-after=N]\n\nSync only games whose schedule is 'On Startup'.",
        ),
        "--sync" => Some(
            "Usage: save_game_manager --sync <GAME> [--json]\n\nSnapshot and sync one tracked game by ID or unique name match (ignores store pause).",
        ),
        "--wrap" => Some(
            "Usage: save_game_manager --wrap <GAME> [--json] -- <command...>\n\nSync before starting <command...>, wait for exit, settle active trials, and snapshot afterward. Forwards child exit code (or 3 if 0 with sync attention).",
        ),
        "--pull" => Some(
            "Usage: save_game_manager --pull\n\nFetch the cloud catalog and list games backed up from other machines.",
        ),
        "--reinstate" => Some(
            "Usage: save_game_manager --reinstate [REPO_OR_PATH]\n\nRebuild tracked games and restore saves from an existing SaveVault git repository.",
        ),
        "--import-ludusavi" => Some(
            "Usage: save_game_manager --import-ludusavi <FOLDER> [<LUDUSAVI_GAME> [GAME]] [--json]\n\nList or import backups from a Ludusavi backup directory.",
        ),
        "--compact-history" => Some(
            "Usage: save_game_manager --compact-history <DAYS> [--json]\n\nFold unlabelled snapshots older than DAYS into a starting commit (safety copy created first).",
        ),
        "--history" => Some(
            "Usage: save_game_manager --history <GAME> [--json]\n\nList recorded snapshots for a game's active profile.",
        ),
        "--versions" => Some(
            "Usage: save_game_manager --versions <GAME> [--profile <PROFILE>] [--json]\n\nShow installed version, version tracking mode, and saved checkpoints per version.",
        ),
        "--game-version" => Some(
            "Usage: save_game_manager --game-version <GAME> <auto|off|VERSION> [--json]\n\nSet per-game version tracking: auto (from launcher), off, or a manual version string.",
        ),
        "--restore" => Some(
            "Usage: save_game_manager --restore <GAME> (<SNAPSHOT> | --last-on <VERSION>) [--force] [--json]\n\nRestore a snapshot (or the last save recorded on VERSION) after taking a safety zip of current live files.",
        ),
        "--delete-snapshot" => Some(
            "Usage: save_game_manager --delete-snapshot <GAME> <SNAPSHOT> [--profile <PROFILE>] [--json]\n\nPermanently delete a snapshot commit from history without touching live save files.",
        ),
        "--delete-backup" => Some(
            "Usage: save_game_manager --delete-backup <GAME> [--remove] [--json]\n\nErase snapshots, safety zips, and trial records for a game (with --remove, also stop tracking it).",
        ),
        "--profiles" => Some(
            "Usage: save_game_manager --profiles <GAME>\n\nList save profiles for a game.",
        ),
        "--new-profile" => Some(
            "Usage: save_game_manager --new-profile <GAME> <NAME>\n\nCreate a new empty save profile for a game.",
        ),
        "--switch-profile" => Some(
            "Usage: save_game_manager --switch-profile <GAME> <PROFILE>\n\nSwap live saves to another profile.",
        ),
        "--trial-start" => Some(
            "Usage: save_game_manager --trial-start <GAME> (<SNAPSHOT> | --last-on <VERSION>) [--revert manual|game|app] [--track] [--json]\n\nTemporarily try an older snapshot (or the last save on VERSION) while keeping a safety backup to revert cleanly.",
        ),
        "--trial-status" => Some(
            "Usage: save_game_manager --trial-status [GAME] [--json]\n\nShow active temporary save trials.",
        ),
        "--trial-end" => Some(
            "Usage: save_game_manager --trial-end <GAME> [--keep] [--force] [--json]\n\nRevert to saves from before the trial, or keep the trial saves as a new snapshot with --keep.",
        ),
        "help" => Some(
            "Usage: save_game_manager help [TOPIC]\n\nShow help topic index or print a specific topic (config, env, secrets, preview, exit-codes, examples, troubleshooting).",
        ),
        _ => None,
    }
}

fn auth_kind_label(auth: &AuthMethod) -> &'static str {
    match auth {
        AuthMethod::ExistingSshKey { .. } => "existing_ssh_key",
        AuthMethod::NewSshKey { .. } => "new_ssh_key",
        AuthMethod::PersonalAccessToken { .. } => "personal_access_token",
    }
}

fn run_explain_config(ctx: &AppContext, output: Output) -> CliResult<Exit> {
    let resolved = ctx.resolved_paths();
    let config = ctx
        .config_store()
        .load_read_only(&resolved.paths.config_path)?;
    let sec_path = secrets_path_for(&resolved.paths.config_path);
    let redacted_remote = config.custom_remote().map(redact_url_credentials);
    let auth_kind = auth_kind_label(&config.auth);
    let has_credentials = config.auth.has_remote_credentials();
    let preview_artifact = ctx
        .config_store()
        .preview_artifact()
        .map(|p| p.display().to_string());
    let enabled_games = config.games.iter().filter(|g| g.enabled).count();

    if output == Output::Json {
        print_json(&serde_json::json!({
            "config_path": resolved.paths.config_path,
            "config_source": resolved.config_source.label(),
            "secrets_path": sec_path,
            "data_dir": resolved.paths.data_dir,
            "data_dir_source": resolved.data_dir_source.label(),
            "db_dir": resolved.paths.db_dir,
            "log_dir": resolved.paths.log_dir,
            "preview_artifact": preview_artifact,
            "machine_name": config.machine_name,
            "local_repo_path": config.local_repo_path,
            "sync_enabled": config.sync_enabled,
            "global_sync_rate": config.global_sync_rate.display_label(),
            "auth_kind": auth_kind,
            "github_username": config.auth.github_username(),
            "has_credentials": has_credentials,
            "custom_remote": redacted_remote,
            "tracked_games": config.games.len(),
            "enabled_games": enabled_games,
        }))?;
        return Ok(Exit::Success);
    }

    println!(
        "Config path:     {} ({})",
        resolved.paths.config_path.display(),
        resolved.config_source.label()
    );
    println!("Secrets path:    {}", sec_path.display());
    println!(
        "Data directory:  {} ({})",
        resolved.paths.data_dir.display(),
        resolved.data_dir_source.label()
    );
    println!("Database dir:    {}", resolved.paths.db_dir.display());
    println!("Log dir:         {}", resolved.paths.log_dir.display());
    if let Some(preview) = preview_artifact {
        println!("Preview plan:    {preview}");
    }
    println!("Machine name:    {}", config.machine_name);
    println!("Local repo:      {}", config.local_repo_path.display());
    println!(
        "Sync enabled:    {} ({})",
        config.sync_enabled,
        config.global_sync_rate.display_label()
    );
    println!(
        "Auth method:     {auth_kind} (github user: '{}', credentials present: {has_credentials})",
        config.auth.github_username()
    );
    println!(
        "Custom remote:   {}",
        redacted_remote.as_deref().unwrap_or("(none)")
    );
    println!(
        "Tracked games:   {} ({enabled_games} enabled)",
        config.games.len()
    );
    Ok(Exit::Success)
}

fn run_doctor(ctx: &AppContext, output: Output) -> CliResult<Exit> {
    let resolved = ctx.resolved_paths();
    let config = ctx
        .config_store()
        .load_read_only(&resolved.paths.config_path)?;
    let sec_path = secrets_path_for(&resolved.paths.config_path);
    let git = git_program();
    let git_ok = git.version().is_some();
    let config_exists = resolved.paths.config_path.is_file();
    let secrets_exists = sec_path.is_file();

    #[cfg(unix)]
    let secrets_mode_ok = if secrets_exists {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(&sec_path)
            .map(|m| (m.permissions().mode() & 0o077) == 0)
            .unwrap_or(false)
    } else {
        true
    };
    #[cfg(not(unix))]
    let secrets_mode_ok = true;

    let data_dir_exists = resolved.paths.data_dir.is_dir();
    let local_repo_initialized = config.local_repo_path.join(".git").exists();
    let db_games = load_db(ctx).map(|db| db.len());

    let mut warnings = Vec::new();
    if !git_ok {
        warnings.push(format!(
            "Git executable is unavailable ({}).",
            git.path.display()
        ));
    }
    if !secrets_mode_ok {
        warnings.push(format!(
            "Secrets file {} allows group or world access (expected 0600).",
            sec_path.display()
        ));
    }

    if output == Output::Json {
        print_json(&serde_json::json!({
            "healthy": warnings.is_empty(),
            "git_ok": git_ok,
            "git": git.describe(),
            "config_path": resolved.paths.config_path,
            "config_exists": config_exists,
            "secrets_path": sec_path,
            "secrets_exists": secrets_exists,
            "secrets_mode_owner_only": secrets_mode_ok,
            "data_dir": resolved.paths.data_dir,
            "data_dir_exists": data_dir_exists,
            "local_repo_path": config.local_repo_path,
            "local_repo_initialized": local_repo_initialized,
            "detection_db_games": db_games,
            "warnings": warnings,
        }))?;
    } else {
        println!(
            "Doctor report ({}):",
            if warnings.is_empty() {
                "healthy"
            } else {
                "needs attention"
            }
        );
        println!(
            "  git:        {} ({})",
            if git_ok { "ok" } else { "MISSING" },
            git.describe()
        );
        println!(
            "  config:     {} ({})",
            resolved.paths.config_path.display(),
            if config_exists {
                "present"
            } else {
                "defaults (not yet written)"
            }
        );
        println!(
            "  secrets:    {} ({}{})",
            sec_path.display(),
            if secrets_exists { "present" } else { "none" },
            if secrets_exists {
                if secrets_mode_ok {
                    ", 0600 ok"
                } else {
                    ", PERMISSIONS TOO BROAD"
                }
            } else {
                ""
            }
        );
        println!(
            "  data dir:   {} ({})",
            resolved.paths.data_dir.display(),
            if data_dir_exists {
                "present"
            } else {
                "will be created on write"
            }
        );
        println!(
            "  local repo: {} ({})",
            config.local_repo_path.display(),
            if local_repo_initialized {
                "git initialized"
            } else {
                "not yet initialized"
            }
        );
        println!(
            "  detect db:  {}",
            match db_games {
                Some(n) => format!("{n} games indexed"),
                None => "not downloaded yet".to_string(),
            }
        );
        for w in &warnings {
            println!("  WARNING:    {w}");
        }
    }

    Ok(if warnings.is_empty() {
        Exit::Success
    } else {
        Exit::NeedsAttention
    })
}

fn print_help() -> Exit {
    println!("SaveVault {}\n", env!("CARGO_PKG_VERSION"));
    println!("{HELP}");
    Exit::Success
}

fn print_version() -> Exit {
    println!("SaveVault {}", env!("CARGO_PKG_VERSION"));
    Exit::Success
}

fn print_udev_rule() -> Exit {
    print!("{}", crate::kbm::UDEV_RULE);
    Exit::Success
}

fn print_json(value: &serde_json::Value) -> Result<()> {
    let text = serde_json::to_string_pretty(value)
        .context("Could not turn the result into JSON")?;
    println!("{text}");
    Ok(())
}

fn arg<'a>(args: &'a [String], index: usize, what: &str) -> CliResult<&'a str> {
    args.get(index)
        .map(String::as_str)
        .ok_or_else(|| CliError::Usage(format!("Missing {what}. See --help.")))
}

fn load(ctx: &AppContext) -> Result<(PathBuf, AppConfig)> {
    let path = ctx.paths().config_path.clone();
    let config = ctx.config_store().load(&path)?;
    Ok((path, config))
}

fn load_db(ctx: &AppContext) -> Option<SaveDb> {
    SaveDb::load_from_dir(&ctx.paths().db_dir).ok().flatten()
}

fn ensure_db(ctx: &AppContext, config: &AppConfig) -> Option<SaveDb> {
    if config.auto_update_detection_db
        && let Err(err) = update_database(&ctx.paths().db_dir, Refresh::WhenStale)
    {
        eprintln!("Note: {err}");
    }
    let db = load_db(ctx);
    if db.is_none() {
        eprintln!(
            "Note: save location database not available; using Steam Cloud folders and smart scan only."
        );
    }
    db
}

fn running_game_ids(config: &AppConfig) -> BTreeSet<GameId> {
    running_games(&probes_for(&config.games), &ProcessLister::new().cmdlines())
}

/// Resolves a user-supplied game reference (exact id, or a unique part of the name / id).
fn find_game_id(config: &AppConfig, needle: &str) -> Result<GameId> {
    if let Some(game) = config.games.iter().find(|g| g.id == needle) {
        return Ok(game.id.clone());
    }
    // Compare on slugs so symbols and capitalisation ("DARK SOULS™ III") do not matter.
    let wanted = crate::providers::slugify_game_name(needle);
    let hits: Vec<&crate::models::GameEntry> = config
        .games
        .iter()
        .filter(|g| {
            g.game_slug.contains(&wanted)
                || crate::providers::slugify_game_name(&g.name).contains(&wanted)
        })
        .collect();
    match hits.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => bail!("No tracked game matches '{needle}'. Run --status to list games."),
        many => bail!(
            "'{needle}' matches several games: {}",
            many.iter()
                .map(|g| g.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Commands that change the config or the repository take the same lock as the desktop app, so
/// a CLI run (cron, a launcher wrapper) can never work on the repository at the same time.
fn job_lock() -> CliResult<File> {
    use crate::instance::{JOB, try_lock};
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut told = false;
    loop {
        check_interrupted()?;
        if let Some(lock) = try_lock(JOB) {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            return Err(anyhow::anyhow!(
                "SaveVault is busy in another window or command. Try again when it has finished."
            )
            .into());
        }
        if !told {
            eprintln!("Waiting for another SaveVault job to finish...");
            told = true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND_SOURCES: [&str; 10] = [
        include_str!("mod.rs"),
        include_str!("accounts.rs"),
        include_str!("git_check.rs"),
        include_str!("history.rs"),
        include_str!("import.rs"),
        include_str!("scan.rs"),
        include_str!("status.rs"),
        include_str!("sync.rs"),
        include_str!("trial.rs"),
        include_str!("version.rs"),
    ];

    const DOCUMENTED_COMMANDS: [&str; 36] = [
        "--help",
        "--version",
        "--minimized",
        "--doctor",
        "--explain-config",
        "--status",
        "--check-git",
        "help",
        "--scan",
        "--detect",
        "--protect",
        "--label-steam-account",
        "--steam-accounts",
        "--launch",
        "--update-db",
        "--import-db",
        "--print-udev-rule",
        "--sync-all",
        "--sync-startup",
        "--sync",
        "--wrap",
        "--pull",
        "--reinstate",
        "--import-ludusavi",
        "--compact-history",
        "--history",
        "--versions",
        "--game-version",
        "--restore",
        "--delete-snapshot",
        "--delete-backup",
        "--profiles",
        "--new-profile",
        "--switch-profile",
        "--trial-start",
        "--trial-status",
    ];

    /// Every string literal in the command code that starts with a double dash, so a new
    /// option cannot ship undocumented.
    fn flags_in_source() -> BTreeSet<String> {
        COMMAND_SOURCES
            .iter()
            .flat_map(|source| source.split("\"--").skip(1))
            .map(|after| {
                after
                    .chars()
                    .take_while(|c| c.is_ascii_lowercase() || *c == '-')
                    .collect::<String>()
            })
            .filter(|name| !name.is_empty())
            .map(|name| format!("--{name}"))
            .collect()
    }

    #[test]
    fn every_flag_is_in_help() {
        let flags = flags_in_source();
        assert!(
            flags.contains("--wrap") && flags.contains("--force"),
            "{flags:?}"
        );
        for flag in flags {
            assert!(
                HELP.contains(&flag),
                "{flag} is accepted but missing from --help"
            );
        }
    }

    #[test]
    fn help_documents_environment_and_exit_codes() {
        for var in [
            "SAVEVAULT_DATA_DIR",
            "SAVEVAULT_CONFIG",
            "SAVEVAULT_SIZE",
            "SAVEVAULT_SCREENSHOT",
            "SAVEVAULT_THEME",
            "SAVEVAULT_VIEW",
            "SAVEVAULT_SELECT",
            "SAVEVAULT_ONBOARDING",
            "NO_COLOR",
        ] {
            assert!(HELP.contains(var), "{var} missing from HELP");
        }
        let env_topic = include_str!("topics/env.txt");
        for var in [
            "SAVEVAULT_DATA_DIR",
            "SAVEVAULT_CONFIG",
            "SAVEVAULT_SIZE",
            "SAVEVAULT_SCREENSHOT",
            "SAVEVAULT_THEME",
            "SAVEVAULT_VIEW",
            "SAVEVAULT_SELECT",
            "SAVEVAULT_ONBOARDING",
            "NO_COLOR",
        ] {
            assert!(env_topic.contains(var), "{var} missing from topics/env.txt");
        }
        for code in [0, 1, 2, 3, 130] {
            assert!(
                HELP.contains(&format!("    {code}")),
                "exit code {code} missing from HELP"
            );
        }
    }

    #[test]
    fn json_flag_is_taken_only_before_the_wrap_separator() {
        let args =
            |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (rest, flags) = take_global_flags(args(&["--status", "--json"])).unwrap();
        assert_eq!((rest, flags.output), (args(&["--status"]), Output::Json));
        let wrapped = args(&["--wrap", "game", "--", "run", "--json"]);
        let (wrapped_rest, wrapped_flags) = take_global_flags(wrapped.clone()).unwrap();
        assert_eq!(
            (wrapped_rest, wrapped_flags.output),
            (wrapped, Output::Text)
        );
    }

    #[test]
    fn level_two_help_renders_for_every_command_with_exit_code_zero() {
        let all_cmds: Vec<&str> = DOCUMENTED_COMMANDS
            .into_iter()
            .chain(["--trial-end"])
            .collect();
        for cmd in all_cmds {
            let args = vec![cmd.to_string(), "--help".to_string()];
            let outcome = run_with_paths(args, ResolvedAppPaths::resolve_from_env())
                .unwrap_or_else(|e| panic!("Level 2 help failed for {cmd}: {e}"));
            assert_eq!(outcome, Next::Exit(Exit::Success), "{cmd} --help");
            assert!(
                command_help(cmd).is_some_and(|text| !text.is_empty()),
                "missing command_help entry for {cmd}"
            );
        }
    }

    #[test]
    fn level_three_help_lists_and_renders_every_topic() {
        let list_out = run_with_paths(
            vec!["help".to_string()],
            ResolvedAppPaths::resolve_from_env(),
        )
        .unwrap();
        assert_eq!(list_out, Next::Exit(Exit::Success));
        let index = render_help_topics_index();
        for (topic, body) in TOPICS {
            assert!(index.contains(topic), "topic index missing {topic}");
            assert!(!body.trim().is_empty(), "topic {topic} is empty");
            let out = run_with_paths(
                vec!["help".to_string(), (*topic).to_string()],
                ResolvedAppPaths::resolve_from_env(),
            )
            .unwrap();
            assert_eq!(out, Next::Exit(Exit::Success), "topic {topic}");
        }
        let err = run_with_paths(
            vec!["help".to_string(), "nonexistent-topic".to_string()],
            ResolvedAppPaths::resolve_from_env(),
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn explain_config_redacts_pat_and_custom_remote_credentials() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = crate::config::default_config();
        cfg.auth = AuthMethod::PersonalAccessToken {
            token: crate::models::Secret::new("ghp_TOP_SECRET_PAT_VALUE"),
            github_username: "octocat".to_string(),
        };
        cfg.custom_remote_url = Some(crate::models::RemoteUrl::new(
            "https://alice:PRIVATE_PASS_88@git.example.org/org/repo.git",
        ));
        crate::config::save_config(&cfg_path, &cfg).unwrap();

        let paths = ResolvedAppPaths {
            paths: crate::context::AppPaths {
                config_path: cfg_path.clone(),
                data_dir: tmp.path().join("data"),
                db_dir: tmp.path().join("data/detection"),
                log_dir: tmp.path().join("data/logs"),
            },
            config_source: crate::context::PathSource::CliFlag,
            data_dir_source: crate::context::PathSource::Default,
        };
        let ctx = AppContext::builder()
            .paths(paths)
            .config_store(Arc::new(LiveConfigStore))
            .build()
            .unwrap();

        assert_eq!(
            run_explain_config(&ctx, Output::Json).unwrap(),
            Exit::Success
        );
        let serialized = serde_json::json!({
            "custom_remote": cfg.custom_remote().map(redact_url_credentials),
            "auth_kind": auth_kind_label(&cfg.auth),
        })
        .to_string();
        assert!(!serialized.contains("ghp_TOP_SECRET_PAT_VALUE"));
        assert!(!serialized.contains("PRIVATE_PASS_88"));
        assert!(serialized.contains("https://alice:***@git.example.org/org/repo.git"));
    }

    #[test]
    fn gui_launch_preserves_config_override_in_resolved_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let alt_cfg = tmp.path().join("custom.json");
        let base = ResolvedAppPaths::resolve_from_env();
        let outcome = run_with_paths(
            vec!["--config".into(), alt_cfg.display().to_string()],
            base,
        )
        .unwrap();
        match outcome {
            Next::OpenDesktopApp(StartWindow::Normal, resolved) => {
                assert_eq!(resolved.paths.config_path, alt_cfg);
                assert_eq!(resolved.config_source, crate::context::PathSource::CliFlag);
            }
            other => panic!("expected OpenDesktopApp, got {other:?}"),
        }
    }
}
