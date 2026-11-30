//! The command line: `save_game_manager --<command> ...`. Without a command the desktop app opens.

mod accounts;
mod git_check;
mod history;
mod import;
mod scan;
mod status;
mod sync;
mod trial;

use crate::app::StartWindow;
use crate::config::{default_config_path, load_config};
use crate::detect::db::{Refresh, SaveDb, default_db_dir, update_database};
use crate::models::{AppConfig, GameId};
use crate::watcher::{ProcessLister, probes_for, running_games};
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// What `main` does after the command line was handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    OpenDesktopApp(StartWindow),
    Exit(Exit),
}

/// How the process ends. The codes are documented under EXIT CODES in `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Success,
    Usage,
    /// It ran, but something needs you: a save conflict, a failed upload, or a game that could
    /// not be saved. Scripts can tell this apart from success and from errors.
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

pub const HELP: &str = "\
SaveVault - game save backup, sync, profiles and rollback

USAGE:
    save_game_manager [OPTIONS]

Without options the desktop app opens.

GENERAL:
    -h, --help                        Show this help
    -V, --version                     Show the version
        --minimized                   Open the desktop app minimized (used for autostart)
        --status                      Show settings and every tracked game with its state
        --check-git [URL]             Check that git works here (SaveVault ships its own in the
                                      release packages); with URL, also check reaching it

DETECTION:
        --scan                        Find installed games and their save locations, and track them
        --detect                      Same as --scan but only prints what it would do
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
        --json                        With --status, --sync*, --history, --restore, --wrap,
                                      --compact-history, --delete-snapshot, --delete-backup,
                                      --import-ludusavi, --trial-start, --trial-status,
                                      --trial-end: print JSON (progress goes to stderr)

HISTORY & PROFILES:
        --history <GAME>              List a game's snapshots
        --restore <GAME> <SNAPSHOT> [--force]
                                      Restore a snapshot (a safety zip of current files is kept);
                                      refused while the game is running unless --force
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
        --trial-start <GAME> <SNAPSHOT> [--revert manual|game|app] [--track]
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
                                      backups, detection database) instead of the default
                                      ~/.local/share/save_game_manager. For portable setups.

EXIT CODES:
    0   Success
    1   Error (the message says what failed: a setting, a path, git, the network)
    2   Unknown option
    3   It ran, but needs your attention: a save conflict, a failed upload, or a game that
        could not be saved
    --wrap ends with the wrapped game's own exit code (3 if the game exited with 0 but a sync
    needs your attention)";

/// Handles the command line. `args` excludes the program name.
pub fn run(args: Vec<String>) -> Result<Next> {
    let (args, output) = take_output_flag(args);
    let Some(command) = args.first().map(String::as_str) else {
        return Ok(Next::OpenDesktopApp(StartWindow::Normal));
    };
    // Held for the whole command by everything that writes the config or the repository.
    // (`--sync*` and `--wrap` take it themselves, the latter only around its two syncs.)
    let _lock = match command {
        "--scan" | "--protect" | "--label-steam-account" | "--steam-accounts" | "--restore"
        | "--delete-snapshot" | "--delete-backup" | "--new-profile" | "--switch-profile"
        | "--reinstate" | "--pull" | "--import-ludusavi" | "--compact-history"
        | "--trial-start" | "--trial-end" => Some(job_lock()?),
        _ => None,
    };
    let exit = match command {
        "--minimized" => return Ok(Next::OpenDesktopApp(StartWindow::Minimized)),
        "-h" | "--help" => print_help(),
        "-V" | "--version" => print_version(),
        "--print-udev-rule" => print_udev_rule(),
        "--status" => status::print_status(output)?,
        "--check-git" => git_check::run_check_git(&args)?,
        "--scan" => scan::run_scan(scan::RunMode::Apply)?,
        "--detect" => scan::run_scan(scan::RunMode::Preview)?,
        "--protect" => scan::run_protect(&args)?,
        "--label-steam-account" => accounts::run_label_steam_account(&args)?,
        "--steam-accounts" => accounts::run_steam_accounts(&args)?,
        "--launch" => scan::run_launch(&args)?,
        "--update-db" => scan::run_update_db()?,
        "--import-db" => scan::run_import_db(&args)?,
        "--sync-startup" => sync::run_sync(sync::Selection::DueOnStartup, output)?,
        "--sync-all" => sync::run_sync(sync::Selection::AllEnabled, output)?,
        "--sync" => sync::run_sync(sync::Selection::Matching(arg(&args, 1, "game")?), output)?,
        "--wrap" => sync::run_wrap(&args, output)?,
        "--pull" => sync::run_pull()?,
        "--reinstate" => import::run_reinstate(args.get(1).map(String::as_str))?,
        "--import-ludusavi" => import::run_import_ludusavi(&args, output)?,
        "--compact-history" => history::run_compact_history(&args, output)?,
        "--history" => history::print_history(&args, output)?,
        "--restore" => history::run_restore(&args, output)?,
        "--delete-snapshot" => history::run_delete_snapshot(&args, output)?,
        "--delete-backup" => history::run_delete_backup(&args, output)?,
        "--profiles" => history::print_profiles(&args)?,
        "--new-profile" => history::run_new_profile(&args)?,
        "--switch-profile" => history::run_switch_profile(&args)?,
        "--trial-start" => trial::run_trial_start(&args, output)?,
        "--trial-status" => trial::print_trial_status(&args, output)?,
        "--trial-end" => trial::run_trial_end(&args, output)?,
        unknown => {
            eprintln!("Unknown option: {unknown}\n");
            print_help();
            Exit::Usage
        }
    };
    Ok(Next::Exit(exit))
}

/// Removes `--json` (when it comes before a `--wrap` command separator).
fn take_output_flag(mut args: Vec<String>) -> (Vec<String>, Output) {
    let separator = args.iter().position(|a| a == "--");
    let json_flag = args
        .iter()
        .position(|a| a == "--json")
        .filter(|&pos| separator.is_none_or(|sep| pos < sep));
    match json_flag {
        Some(pos) => {
            args.remove(pos);
            (args, Output::Json)
        }
        None => (args, Output::Text),
    }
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
    let text = serde_json::to_string_pretty(value).context("Could not turn the result into JSON")?;
    println!("{text}");
    Ok(())
}

fn arg<'a>(args: &'a [String], index: usize, what: &str) -> Result<&'a str> {
    args.get(index)
        .map(String::as_str)
        .with_context(|| format!("Missing {what}. See --help."))
}

fn load() -> Result<(PathBuf, AppConfig)> {
    let path = default_config_path();
    let config = load_config(&path)?;
    Ok((path, config))
}

fn load_db() -> Option<SaveDb> {
    SaveDb::load_from_dir(&default_db_dir()).ok().flatten()
}

fn ensure_db(config: &AppConfig) -> Option<SaveDb> {
    if config.auto_update_detection_db
        && let Err(err) = update_database(&default_db_dir(), Refresh::WhenStale)
    {
        eprintln!("Note: {err}");
    }
    let db = load_db();
    if db.is_none() {
        eprintln!("Note: save location database not available; using Steam Cloud folders and smart scan only.");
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
            g.game_slug.contains(&wanted) || crate::providers::slugify_game_name(&g.name).contains(&wanted)
        })
        .collect();
    match hits.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => bail!("No tracked game matches '{needle}'. Run --status to list games."),
        many => bail!(
            "'{needle}' matches several games: {}",
            many.iter().map(|g| g.id.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Commands that change the config or the repository take the same lock as the desktop app, so
/// a CLI run (cron, a launcher wrapper) can never work on the repository at the same time.
fn job_lock() -> Result<File> {
    use crate::instance::{JOB, try_lock};
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut told = false;
    loop {
        if let Some(lock) = try_lock(JOB) {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            bail!("SaveVault is busy in another window or command. Try again when it has finished.");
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

    const COMMAND_SOURCES: [&str; 8] = [
        include_str!("mod.rs"),
        include_str!("accounts.rs"),
        include_str!("history.rs"),
        include_str!("import.rs"),
        include_str!("scan.rs"),
        include_str!("status.rs"),
        include_str!("sync.rs"),
        include_str!("trial.rs"),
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
        assert!(flags.contains("--wrap") && flags.contains("--force"), "{flags:?}");
        for flag in flags {
            assert!(HELP.contains(&flag), "{flag} is accepted but missing from --help");
        }
    }

    #[test]
    fn help_documents_environment_and_exit_codes() {
        assert!(HELP.contains("SAVEVAULT_DATA_DIR"));
        for exit in [Exit::Success, Exit::Usage, Exit::NeedsAttention] {
            assert!(HELP.contains(&format!("    {}   ", exit.code())), "exit code {exit:?}");
        }
    }

    #[test]
    fn json_flag_is_taken_only_before_the_wrap_separator() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (rest, output) = take_output_flag(args(&["--status", "--json"]));
        assert_eq!((rest, output), (args(&["--status"]), Output::Json));
        let wrapped = args(&["--wrap", "game", "--", "run", "--json"]);
        assert_eq!(take_output_flag(wrapped.clone()), (wrapped, Output::Text));
    }
}
