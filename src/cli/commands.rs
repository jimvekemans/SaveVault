//! The table of commands: one row says what a command is called, what it accepts, whether it
//! takes the job lock, whether it may be previewed, whether it can print JSON, and what runs.
//! The parser, the usage checks, `<COMMAND> --help` and the dispatcher all read this table, so
//! they cannot disagree about a command.

use super::{
    CliError, CliResult, Exit, GlobalFlags, Output, accounts, git_check, history,
    import, plugins, print_udev_rule, print_version, run_doctor, run_explain_config,
    scan, status, storage, sync, trial, version,
};
use crate::context::AppContext;

/// Everything a command's `run` gets: the settings and paths, the command line (the command
/// itself at index 0) and the global options.
pub(super) struct Invocation<'a> {
    pub ctx: &'a AppContext,
    pub args: &'a [String],
    pub flags: &'a GlobalFlags,
}

impl Invocation<'_> {
    fn output(&self) -> Output {
        self.flags.output
    }

    /// True when the command line (up to `--`, which starts another program's) has `option`.
    pub(super) fn has_option(&self, option: &str) -> bool {
        self.args
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == option)
    }
}

/// One option of a command, besides the options every command takes (`--config`, `-v`,
/// `--no-color`, `--log-format`).
pub(super) struct FlagSpec {
    pub name: &'static str,
    pub takes: FlagValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlagValue {
    Nothing,
    One,
}

impl FlagSpec {
    const fn switch(name: &'static str) -> Self {
        Self {
            name,
            takes: FlagValue::Nothing,
        }
    }

    const fn with_value(name: &'static str) -> Self {
        Self {
            name,
            takes: FlagValue::One,
        }
    }
}

/// How many arguments that are not options a command takes, and what they are called.
pub(super) struct Positionals {
    pub names: &'static [&'static str],
    /// How many of `names` may be left out (counted from the end).
    pub optional: usize,
}

impl Positionals {
    const fn none() -> Self {
        Self {
            names: &[],
            optional: 0,
        }
    }

    const fn required(names: &'static [&'static str]) -> Self {
        Self { names, optional: 0 }
    }

    const fn up_to(names: &'static [&'static str], optional: usize) -> Self {
        Self { names, optional }
    }

    fn at_least(&self) -> usize {
        self.names.len() - self.optional
    }
}

/// Whether the dispatcher takes the job lock before the command runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lock {
    No,
    /// For the whole command, unless it only writes a preview plan.
    WholeCommand,
    /// The command takes it itself, around the steps that need it.
    TakenByCommand,
}

/// Whether `--preview-file` may be given. A command that refuses it changes real files, and
/// a preview that quietly did the real thing would be worse than none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Preview {
    Refused,
    WritesPlan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JsonOutput {
    No,
    Yes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FailurePolicy {
    NotApplicable,
    /// `--on-error continue|abort|stop-after=N`.
    Chosen,
}

/// What follows the options and arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trailing {
    Nothing,
    /// `-- <command...>`: another program's command line, never looked at here.
    ProgramAfterDashes,
}

pub(super) struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    /// The text of `<COMMAND> --help`.
    pub usage: &'static str,
    pub flags: &'static [FlagSpec],
    pub positionals: Positionals,
    pub trailing: Trailing,
    pub lock: Lock,
    pub preview: Preview,
    pub json: JsonOutput,
    pub on_error: FailurePolicy,
    pub run: fn(&Invocation<'_>) -> CliResult<Exit>,
}

impl CommandSpec {
    fn is_called(&self, word: &str) -> bool {
        self.name == word || self.aliases.contains(&word)
    }

    /// Checks `args` (the command at index 0, global options already taken out) and the
    /// global options given against what this command accepts.
    pub(super) fn check(&self, args: &[String], flags: &GlobalFlags) -> CliResult<()> {
        self.check_global_options(flags)?;
        let before_dashes = match (self.trailing, args.iter().position(|a| a == "--")) {
            (Trailing::ProgramAfterDashes, Some(at)) => &args[1..at],
            (Trailing::ProgramAfterDashes, None) => &args[1..],
            (Trailing::Nothing, _) => &args[1..],
        };
        let given = self.take_options(before_dashes)?;
        self.check_arguments(&given)
    }

    fn check_global_options(&self, flags: &GlobalFlags) -> CliResult<()> {
        let refuse = |option: &str, why: &str| {
            Err(CliError::Usage(format!(
                "{} does not take {option}: {why} See `{} --help`.",
                self.name, self.name
            )))
        };
        if flags.output == Output::Json && self.json == JsonOutput::No {
            return refuse("--json", "it prints no JSON.");
        }
        if flags.on_error_given && self.on_error == FailurePolicy::NotApplicable {
            return refuse("--on-error", "it does not run over several games.");
        }
        if flags.preview_file.is_some() && self.preview == Preview::Refused {
            return refuse(
                "--preview-file",
                "it has no preview and would really change your files. Nothing was changed.",
            );
        }
        Ok(())
    }

    /// Sorts `words` into the options this command takes and its arguments.
    fn take_options<'a>(&self, words: &'a [String]) -> CliResult<Given<'a>> {
        let mut given = Given::default();
        let mut index = 0;
        while index < words.len() {
            let word = words[index].as_str();
            if word == "--" {
                given
                    .arguments
                    .extend(words[index + 1..].iter().map(String::as_str));
                break;
            }
            index += 1;
            if !looks_like_option(word) {
                given.arguments.push(word);
                continue;
            }
            let Some(flag) = self.flags.iter().find(|f| f.name == word) else {
                return Err(self.unknown_option(word));
            };
            if flag.takes == FlagValue::One {
                if index >= words.len() {
                    return Err(CliError::Usage(format!(
                        "{} needs a value after {word}. See `{} --help`.",
                        self.name, self.name
                    )));
                }
                index += 1;
            }
            given.options.push(word);
        }
        Ok(given)
    }

    fn unknown_option(&self, word: &str) -> CliError {
        CliError::Usage(format!(
            "Unknown option for {}: {word}. See `{} --help`.",
            self.name, self.name
        ))
    }

    fn check_arguments(&self, given: &Given<'_>) -> CliResult<()> {
        let wanted = &self.positionals;
        if given.arguments.len() < wanted.at_least() {
            let missing = wanted.names[given.arguments.len()];
            return Err(CliError::Usage(format!(
                "Missing {missing} for {}. See `{} --help`.",
                self.name, self.name
            )));
        }
        if let Some(extra) = given.arguments.get(wanted.names.len()) {
            return Err(CliError::Usage(format!(
                "Unexpected argument for {}: {extra}. See `{} --help`.",
                self.name, self.name
            )));
        }
        Ok(())
    }
}

/// What a command line holds besides the command itself.
#[derive(Default)]
struct Given<'a> {
    options: Vec<&'a str>,
    arguments: Vec<&'a str>,
}

/// `--force`, `--keep`: a word of two dashes and more. A single dash and a letter is a short
/// option nobody here takes. `-1.5` and `-` are plain arguments.
fn looks_like_option(word: &str) -> bool {
    word.len() > 2 && word.starts_with("--")
        || word.len() > 1
            && word.starts_with('-')
            && !word.starts_with("--")
            && word[1..].starts_with(|c: char| c.is_ascii_alphabetic())
}

/// The command a command line starts with, if there is one by that name.
pub(super) fn find_command(word: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.is_called(word))
}

const GAME: &str = "<GAME>";
const PLUGIN: &str = "<PLUGIN>";
const FORCE: FlagSpec = FlagSpec::switch("--force");
const LAST_ON: FlagSpec = FlagSpec::with_value("--last-on");
const PROFILE: FlagSpec = FlagSpec::with_value("--profile");
const ALLOW_PUBLIC: FlagSpec = FlagSpec::switch("--allow-public-repo");

/// Every command, in the order `--help` lists them.
pub(super) const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "--version",
        aliases: &["-V"],
        usage: "Usage: save_game_manager --version\n\nPrint the SaveVault version string.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |_| Ok(print_version()),
    },
    CommandSpec {
        name: "--minimized",
        aliases: &[],
        usage: "Usage: save_game_manager --minimized\n\nLaunch the desktop app minimized (autostart).",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        // `run_with_paths` opens the window itself when this is the whole command line.
        run: |_| Ok(Exit::Success),
    },
    CommandSpec {
        name: "--doctor",
        aliases: &[],
        usage: "Usage: save_game_manager --doctor [--json]\n\nCheck git runtime, config & secrets readability, POSIX 0600 permissions, data directory, local repository (and that its folder is SaveVault's own, not a git project somebody else made), detection database, and that cloud sync has a usable sign-in.\nReturns exit code 0 when healthy, 3 on actionable warnings, or 1 if config fails to load.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| run_doctor(inv.ctx, inv.output()),
    },
    CommandSpec {
        name: "--explain-config",
        aliases: &[],
        usage: "Usage: save_game_manager --explain-config [--json]\n\nPrint resolved config/data/log/db paths with source provenance, settings, and redacted remote configuration. Never prints PATs or passwords.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| run_explain_config(inv.ctx, inv.output()),
    },
    CommandSpec {
        name: "--status",
        aliases: &[],
        usage: "Usage: save_game_manager --status [--json]\n\nPrint current settings, store libraries, and tracked games with live health.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| status::print_status(inv.ctx, inv.output()),
    },
    CommandSpec {
        name: "--check-git",
        aliases: &[],
        usage: "Usage: save_game_manager --check-git [URL]\n\nVerify bundled/system git commit+push+fetch round-trip in a temporary repo; with URL, test `git ls-remote` using redacted output.",
        flags: &[],
        positionals: Positionals::up_to(&["[URL]"], 1),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| git_check::run_check_git(inv.args),
    },
    CommandSpec {
        name: "--scan",
        aliases: &[],
        usage: "Usage: save_game_manager --scan [--preview-file <FILE>]\n\nScan installed games across configured libraries and save updates (or write a dry-run plan if --preview-file is given).",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::WritesPlan,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| scan::run_scan(inv.ctx),
    },
    CommandSpec {
        name: "--detect",
        aliases: &[],
        usage: "Usage: save_game_manager --detect [--preview-file <FILE>]\n\nDry-run game detection: prints detected games and writes a JSON plan without mutating config.json or secrets.json.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::WritesPlan,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| scan::run_scan(inv.ctx),
    },
    CommandSpec {
        name: "--protect",
        aliases: &[],
        usage: "Usage: save_game_manager --protect <GAME_OR_PROVIDER>\n\nTrack matching scanned game(s) (e.g. 'retroarch' or 'hades').",
        flags: &[],
        positionals: Positionals::required(&["<GAME_OR_PROVIDER>"]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| scan::run_protect(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--label-steam-account",
        aliases: &[],
        usage: "Usage: save_game_manager --label-steam-account <STEAM_ID> <LABEL>\n\nAssign a friendly label (or \"\" to clear) to a Steam3 ID or SteamID64.",
        flags: &[],
        positionals: Positionals::required(&["<STEAM_ID>", "<LABEL>"]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| accounts::run_label_steam_account(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--steam-accounts",
        aliases: &[],
        usage: "Usage: save_game_manager --steam-accounts <GAME> <ID_OR_LABEL,...|all>\n\nChoose which Steam accounts are synced for a multi-account game.",
        flags: &[],
        positionals: Positionals::required(&[GAME, "<ID_OR_LABEL,...|all>"]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| accounts::run_steam_accounts(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--launch",
        aliases: &[],
        usage: "Usage: save_game_manager --launch <GAME>\n\nLaunch a RetroArch game directly. With mouse & keyboard controls on (Settings > RetroArch),\nits KBM profile is written and the mouse-look bridge started; with them off, RetroArch's\nfiles are left as they are.",
        flags: &[],
        positionals: Positionals::required(&[GAME]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| scan::run_launch(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--update-db",
        aliases: &[],
        usage: "Usage: save_game_manager --update-db\n\nDownload or refresh the save-location database.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| scan::run_update_db(inv.ctx),
    },
    CommandSpec {
        name: "--import-db",
        aliases: &[],
        usage: "Usage: save_game_manager --import-db <manifest.yaml>\n\nBuild the local save-location database from a manifest file.",
        flags: &[],
        positionals: Positionals::required(&["<manifest.yaml>"]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| scan::run_import_db(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--print-udev-rule",
        aliases: &[],
        usage: "Usage: save_game_manager --print-udev-rule\n\nPrint the udev rule required on Linux for /dev/uinput mouse-look access.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |_| Ok(print_udev_rule()),
    },
    CommandSpec {
        name: "--plugins",
        aliases: &[],
        usage: "Usage: save_game_manager --plugins\n\nFetch the signed plugin list and show every plugin: installed or not, updates, and what each may do.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| plugins::run_list(inv.ctx),
    },
    CommandSpec {
        name: "--install-plugin",
        aliases: &[],
        usage: "Usage: save_game_manager --install-plugin <PLUGIN>\n\nInstall the newest release of a plugin (such as mouse-look) that runs here. Its files are kept only if they match the signed plugin list.",
        flags: &[],
        positionals: Positionals::required(&[PLUGIN]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| plugins::run_install(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--update-plugin",
        aliases: &[],
        usage: "Usage: save_game_manager --update-plugin <PLUGIN>\n\nUpdate one installed plugin to its newest release that runs here, apart from SaveVault and the other plugins.",
        flags: &[],
        positionals: Positionals::required(&[PLUGIN]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| plugins::run_update(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--remove-plugin",
        aliases: &[],
        usage: "Usage: save_game_manager --remove-plugin <PLUGIN>\n\nDelete a plugin and what it kept. A helper that came with SaveVault in a package stays.",
        flags: &[],
        positionals: Positionals::required(&[PLUGIN]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| plugins::run_remove(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--sync-all",
        aliases: &[],
        usage: "Usage: save_game_manager --sync-all [--json] [--on-error continue|abort|stop-after=N] [--allow-public-repo]\n\nSnapshot and sync all enabled games, respecting store pause settings. Ctrl-C stops after the game in progress and keeps what was done (exit 130). A public GitHub repository is not uploaded to unless --allow-public-repo is given (once; it is remembered).",
        flags: &[ALLOW_PUBLIC],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::TakenByCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::Chosen,
        run: |inv| sync::run_sync(inv, sync::Selection::AllEnabled),
    },
    CommandSpec {
        name: "--sync-startup",
        aliases: &[],
        usage: "Usage: save_game_manager --sync-startup [--json] [--on-error continue|abort|stop-after=N] [--allow-public-repo]\n\nSync only games whose schedule is 'On Startup'.",
        flags: &[ALLOW_PUBLIC],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::TakenByCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::Chosen,
        run: |inv| sync::run_sync(inv, sync::Selection::DueOnStartup),
    },
    CommandSpec {
        name: "--sync",
        aliases: &[],
        usage: "Usage: save_game_manager --sync <GAME> [--json] [--allow-public-repo]\n\nSnapshot and sync one tracked game by ID or unique name match (ignores store pause).",
        flags: &[ALLOW_PUBLIC],
        positionals: Positionals::required(&[GAME]),
        trailing: Trailing::Nothing,
        lock: Lock::TakenByCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::Chosen,
        run: sync::run_sync_one,
    },
    CommandSpec {
        name: "--wrap",
        aliases: &[],
        usage: "Usage: save_game_manager --wrap <GAME> [--json] [--allow-public-repo] -- <command...>\n\nSync before starting <command...>, wait for exit, settle active trials, and snapshot afterward. Forwards child exit code (or 3 if 0 with sync attention). A Ctrl-C that ends the game does not cancel the backup that follows.",
        flags: &[ALLOW_PUBLIC],
        positionals: Positionals::required(&[GAME]),
        trailing: Trailing::ProgramAfterDashes,
        lock: Lock::TakenByCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| sync::run_wrap(inv),
    },
    CommandSpec {
        name: "--pull",
        aliases: &[],
        usage: "Usage: save_game_manager --pull\n\nFetch the cloud catalog and list games backed up from other machines.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| sync::run_pull(inv.ctx),
    },
    CommandSpec {
        name: "--reinstate",
        aliases: &[],
        usage: "Usage: save_game_manager --reinstate [REPO_OR_PATH]\n\nRebuild tracked games and restore saves from an existing SaveVault git repository, or from a backup file (--storage-download).\nThe files it replaces are zipped into the safety backups first. A game that is running (or in a trial, or whose drive is missing) is skipped and listed; the exit code is then 3.",
        flags: &[],
        positionals: Positionals::up_to(&["[REPO_OR_PATH]"], 1),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| import::run_reinstate(inv.ctx, inv.args.get(1).map(String::as_str)),
    },
    CommandSpec {
        name: "--storage-connect",
        aliases: &[],
        usage: "Usage: save_game_manager --storage-connect <PROVIDER>\n\nConnect your own cloud storage for backups of the whole snapshot history. PROVIDER: google-drive.\nOpens your browser to sign in; SaveVault never sees your password and can only reach files it made itself. Ctrl-C cancels.",
        flags: &[],
        positionals: Positionals::required(&["<PROVIDER>"]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| storage::run_connect(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--storage-disconnect",
        aliases: &[],
        usage: "Usage: save_game_manager --storage-disconnect\n\nForget the connected cloud storage on this PC. The backups in it stay.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| storage::run_disconnect(inv.ctx),
    },
    CommandSpec {
        name: "--storage-backup",
        aliases: &[],
        usage: "Usage: save_game_manager --storage-backup [--force] [--json]\n\nPut a backup of the whole snapshot history (every game, profile and label) in your connected cloud storage, as one file. Skipped when nothing changed since the last one, unless --force is given. The oldest backups of this PC beyond the number to keep go to the trash of the storage.\nLive saves that were not snapshotted yet are not in it: run --sync-all first.",
        flags: &[FORCE],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::TakenByCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: storage::run_backup,
    },
    CommandSpec {
        name: "--storage-list",
        aliases: &[],
        usage: "Usage: save_game_manager --storage-list [--json]\n\nList the backups in your connected cloud storage, from every PC, newest first.",
        flags: &[],
        positionals: Positionals::none(),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| storage::print_backups(inv.ctx, inv.output()),
    },
    CommandSpec {
        name: "--storage-download",
        aliases: &[],
        usage: "Usage: save_game_manager --storage-download <BACKUP> <FILE>\n\nFetch a backup to FILE (which must not exist yet). BACKUP: a name from --storage-list, or latest.\nRestore from it with --reinstate <FILE>.",
        flags: &[],
        positionals: Positionals::required(&["<BACKUP>", "<FILE>"]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| storage::run_download(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--import-ludusavi",
        aliases: &[],
        usage: "Usage: save_game_manager --import-ludusavi <FOLDER> [<LUDUSAVI_GAME> [GAME]] [--json]\n\nList or import backups from a Ludusavi backup directory.",
        flags: &[],
        positionals: Positionals::up_to(
            &["<FOLDER>", "[<LUDUSAVI_GAME>]", "[GAME]"],
            2,
        ),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| import::run_import_ludusavi(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--compact-history",
        aliases: &[],
        usage: "Usage: save_game_manager --compact-history <DAYS> [--json]\n\nFold unlabelled snapshots older than DAYS into a starting commit (safety copy created first).",
        flags: &[],
        positionals: Positionals::required(&["<DAYS>"]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| history::run_compact_history(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--history",
        aliases: &[],
        usage: "Usage: save_game_manager --history <GAME> [--json]\n\nList recorded snapshots for a game's active profile.",
        flags: &[],
        positionals: Positionals::required(&[GAME]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| history::print_history(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--versions",
        aliases: &[],
        usage: "Usage: save_game_manager --versions <GAME> [--profile <PROFILE>] [--json]\n\nShow installed version, version tracking mode, and saved checkpoints per version.",
        flags: &[PROFILE],
        positionals: Positionals::required(&[GAME]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| version::print_versions(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--game-version",
        aliases: &[],
        usage: "Usage: save_game_manager --game-version <GAME> <auto|off|VERSION> [--json]\n\nSet per-game version tracking: auto (from launcher), off, or a manual version string.",
        flags: &[],
        positionals: Positionals::required(&[GAME, "<auto|off|VERSION>"]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| version::run_game_version(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--restore",
        aliases: &[],
        usage: "Usage: save_game_manager --restore <GAME> (<SNAPSHOT> | --last-on <VERSION>) [--force] [--json]\n\nRestore a snapshot (or the last save recorded on VERSION) after taking a safety zip of current live files.",
        flags: &[FORCE, LAST_ON],
        positionals: Positionals::up_to(&[GAME, "<SNAPSHOT>"], 1),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| history::run_restore(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--delete-snapshot",
        aliases: &[],
        usage: "Usage: save_game_manager --delete-snapshot <GAME> <SNAPSHOT> [--profile <PROFILE>] [--json]\n\nPermanently delete a snapshot commit from history without touching live save files.",
        flags: &[PROFILE],
        positionals: Positionals::required(&[GAME, "<SNAPSHOT>"]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| history::run_delete_snapshot(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--delete-backup",
        aliases: &[],
        usage: "Usage: save_game_manager --delete-backup <GAME> [--remove] [--json]\n\nErase snapshots, safety zips, and trial records for a game (with --remove, also stop tracking it).",
        flags: &[FlagSpec::switch("--remove")],
        positionals: Positionals::required(&[GAME]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| history::run_delete_backup(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--profiles",
        aliases: &[],
        usage: "Usage: save_game_manager --profiles <GAME>\n\nList save profiles for a game.",
        flags: &[],
        positionals: Positionals::required(&[GAME]),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| history::print_profiles(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--new-profile",
        aliases: &[],
        usage: "Usage: save_game_manager --new-profile <GAME> <NAME>\n\nCreate a new empty save profile for a game.",
        flags: &[],
        positionals: Positionals::required(&[GAME, "<NAME>"]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| history::run_new_profile(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--switch-profile",
        aliases: &[],
        usage: "Usage: save_game_manager --switch-profile <GAME> <PROFILE>\n\nSwap live saves to another profile.",
        flags: &[],
        positionals: Positionals::required(&[GAME, "<PROFILE>"]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::No,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| history::run_switch_profile(inv.ctx, inv.args),
    },
    CommandSpec {
        name: "--trial-start",
        aliases: &[],
        usage: "Usage: save_game_manager --trial-start <GAME> (<SNAPSHOT> | --last-on <VERSION>) [--revert manual|game|app] [--track] [--json]\n\nTemporarily try an older snapshot (or the last save on VERSION) while keeping a safety backup to revert cleanly.",
        flags: &[
            LAST_ON,
            FlagSpec::with_value("--revert"),
            FlagSpec::switch("--track"),
        ],
        positionals: Positionals::up_to(&[GAME, "<SNAPSHOT>"], 1),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| trial::run_trial_start(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--trial-status",
        aliases: &[],
        usage: "Usage: save_game_manager --trial-status [GAME] [--json]\n\nShow active temporary save trials.",
        flags: &[],
        positionals: Positionals::up_to(&["[GAME]"], 1),
        trailing: Trailing::Nothing,
        lock: Lock::No,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| trial::print_trial_status(inv.ctx, inv.args, inv.output()),
    },
    CommandSpec {
        name: "--trial-end",
        aliases: &[],
        usage: "Usage: save_game_manager --trial-end <GAME> [--keep] [--force] [--json]\n\nRevert to saves from before the trial, or keep the trial saves as a new snapshot with --keep.",
        flags: &[FlagSpec::switch("--keep"), FORCE],
        positionals: Positionals::required(&[GAME]),
        trailing: Trailing::Nothing,
        lock: Lock::WholeCommand,
        preview: Preview::Refused,
        json: JsonOutput::Yes,
        on_error: FailurePolicy::NotApplicable,
        run: |inv| trial::run_trial_end(inv.ctx, inv.args, inv.output()),
    },
];
