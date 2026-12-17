//! What the window does about a running job, decided without any window: how a job that
//! panics is reported, and what asking to close the window means while a job runs.

use crate::instance::{JobLock, JobLockError, JobLockSpec};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

/// How a job's thread ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum JobEnd<R> {
    Finished(R),
    /// The job panicked. Nothing it did to its copy of the settings can be trusted.
    Panicked {
        message: String,
    },
}

/// Runs `work`, turning a panic into [`JobEnd::Panicked`] so the caller can report it and
/// release what it holds.
pub(super) fn run_catching<R>(work: impl FnOnce() -> R) -> JobEnd<R> {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(result) => JobEnd::Finished(result),
        Err(payload) => JobEnd::Panicked {
            message: crate::log::panic_message(payload.as_ref()),
        },
    }
}

/// What the status bar says while job `title` runs. A job that ends with nothing to report
/// is recognised by it, so "Looking for games..." does not stay up after the scan.
pub(super) fn progress_message(title: &str) -> String {
    format!("{title}...")
}

/// What to tell the player when job `title` panicked with `message`.
pub(super) fn crash_report(title: &str, message: &str) -> String {
    format!(
        "{title} stopped unexpectedly ({message}). Your own changes to the settings were kept, but nothing this job did was recorded in them. Details are in the Activity log; run it again, and report it if it keeps happening."
    )
}

/// Why a job was not started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum JobRefusal {
    /// This window is already running a job; there is one at a time.
    Busy { running: String },
    /// Another SaveVault window or command is working on the repository right now.
    OtherWindowBusy,
    /// The settings file is from a newer SaveVault; nothing may be saved.
    SettingsLocked { reason: String },
    /// No lock file can be made, so nothing could keep two jobs apart.
    LockUnavailable { reason: String },
    /// The repository folder holds somebody else's project; the message says what to do.
    RepositoryFolder { problem: String },
}

impl JobRefusal {
    /// What to tell the player, and write to the log.
    pub(super) fn message(&self, title: &str) -> String {
        match self {
            Self::Busy { running } => format!(
                "{title} was not started: {running} is still running. Start it again when that has finished."
            ),
            Self::OtherWindowBusy => format!(
                "{title} was not started: another SaveVault window or command is busy with the saves. Try again in a moment."
            ),
            Self::SettingsLocked { reason }
            | Self::LockUnavailable { reason }
            | Self::RepositoryFolder { problem: reason } => {
                format!("{title} was not started: {reason}")
            }
        }
    }

    /// True when asking again later can work; the others need the player to change
    /// something first.
    pub(super) fn is_temporary(&self) -> bool {
        matches!(self, Self::Busy { .. } | Self::OtherWindowBusy)
    }
}

/// What stands between the window and a new job, as far as the window knows it.
pub(super) struct JobGate<'a> {
    /// Title of the job this window is already running.
    pub running: Option<&'a str>,
    /// Why no job may run at all: the settings file is from a newer SaveVault.
    pub settings_locked: Option<&'a str>,
    pub lock: &'a JobLockSpec,
    pub repository: &'a Path,
}

/// Lets a job start: nothing else is running, the settings may be saved, no other window or
/// command holds the repository, and the repository folder is SaveVault's own. The lock
/// returned is the job's; it is released when it is dropped.
pub(super) fn open_job(gate: JobGate<'_>) -> Result<JobLock, JobRefusal> {
    if let Some(running) = gate.running {
        return Err(JobRefusal::Busy {
            running: running.to_string(),
        });
    }
    if let Some(reason) = gate.settings_locked {
        return Err(JobRefusal::SettingsLocked {
            reason: reason.to_string(),
        });
    }
    let lock = JobLock::try_acquire(gate.lock).map_err(|err| match err {
        JobLockError::Busy(_) => JobRefusal::OtherWindowBusy,
        other => JobRefusal::LockUnavailable {
            reason: other.to_string(),
        },
    })?;
    // Before anything in the folder is looked at: a git project somebody else made is not
    // ours to commit to, reset or clean.
    crate::repo_folder::check_folder(gate.repository).map_err(|refusal| {
        JobRefusal::RepositoryFolder {
            problem: refusal.to_string(),
        }
    })?;
    Ok(lock)
}

/// What to do with the local repository once GitHub has been asked about the remote one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RepoConnection {
    /// Link the local repository to this address. Done in the job, under the job lock: it
    /// writes the repository's git configuration.
    Connect { remote_url: String },
    /// A public repository the player has not accepted: not linked until they say so.
    AskAboutPublic { remote_url: String, repo: String },
    /// Nothing to link.
    Nothing,
}

/// `fallback_url` is the address built from the sign-in, used when the answer has none.
pub(super) fn plan_repo_connection(
    config: &crate::models::AppConfig,
    result: &crate::auth::RepoEnsureResult,
    fallback_url: Option<&str>,
) -> RepoConnection {
    use crate::auth::RepoEnsureResult;
    match result {
        RepoEnsureResult::AlreadyExists { remote_url }
        | RepoEnsureResult::CreatedPrivate { remote_url } => RepoConnection::Connect {
            remote_url: remote_url.clone(),
        },
        RepoEnsureResult::ExistsButPublic { remote_url, repo } => {
            let github = crate::remote_guard::GitHubRepo::from_slug(repo);
            if crate::remote_guard::is_confirmed_public(config, &github) {
                RepoConnection::Connect {
                    remote_url: remote_url.clone(),
                }
            } else {
                RepoConnection::AskAboutPublic {
                    remote_url: remote_url.clone(),
                    repo: repo.clone(),
                }
            }
        }
        RepoEnsureResult::NeedsPatOrManual { .. } => match fallback_url {
            Some(url) => RepoConnection::Connect {
                remote_url: url.to_string(),
            },
            None => RepoConnection::Nothing,
        },
    }
}

/// What became of queued work after its job was offered to the runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Queued {
    /// Back in the queue, to be tried again.
    Kept,
    /// Started, or refused for a reason waiting will not change (already reported).
    Gone,
}

/// `item` was taken out of `queue` at `index` and offered to the job runner, which refused it
/// with `refusal` (`None`: it started, or had nothing to do). Work that was only turned away
/// for a moment goes back where it was, so an after-play snapshot is not lost to a busy
/// lock.
pub(super) fn requeue_if_refused<T>(
    queue: &mut Vec<T>,
    index: usize,
    item: T,
    refusal: Option<&JobRefusal>,
) -> Queued {
    match refusal {
        Some(refusal) if refusal.is_temporary() => {
            queue.insert(index.min(queue.len()), item);
            Queued::Kept
        }
        _ => Queued::Gone,
    }
}

/// Engine functions that write to the repository (commit, rewrite, reset): they run in a job,
/// under the job lock, on the job's own copy of the settings.
#[cfg(test)]
const WRITES_TO_THE_REPOSITORY: &[&str] = &[
    "set_save_state_label",
    "rename_profile",
    "delete_profile",
    "create_profile",
    "switch_profile",
    "sync_games",
    "remove_game_entry",
    "purge_game_backups",
    "delete_snapshot",
    "rollback_game_to_commit",
    "resolve_conflict_keep_local",
    "resolve_conflict_use_cloud",
    "compact_snapshot_history_before",
    "import_game_from_external_repo",
    "reinstate_full_structure",
];

/// The calls in `source` that hand the window's own settings (`self.config`) to one of
/// `functions`. A job is given its copy (`cfg`) instead.
#[cfg(test)]
fn calls_with_the_windows_own_settings(
    source: &str,
    functions: &[&str],
) -> Vec<String> {
    let mut found = Vec::new();
    for name in functions {
        let call = format!("{name}(");
        for (at, _) in source.match_indices(&call) {
            let before = source[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let args = source[at + call.len()..].trim_start();
            if args.starts_with("&mut self.config") || args.starts_with("&self.config")
            {
                found.push((*name).to_string());
            }
        }
    }
    found
}

/// What a request to close the window means.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum CloseDecision {
    /// Nothing is running: the window may close.
    CloseNow,
    /// A job is running. Closing would kill it between two steps, so the window stays open,
    /// says what it waits for, and closes when the job has ended.
    WaitFor { job: String },
}

/// `running_job` is the title of the job in progress, if there is one.
pub(super) fn decide_close(running_job: Option<&str>) -> CloseDecision {
    match running_job {
        Some(job) => CloseDecision::WaitFor {
            job: job.to_string(),
        },
        None => CloseDecision::CloseNow,
    }
}

/// What the top bar shows while the window waits to close.
pub(super) fn waiting_to_close_label(job: &str) -> String {
    format!("{job} (SaveVault closes when this is done)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_finishes_gives_its_result() {
        assert_eq!(run_catching(|| 7), JobEnd::Finished(7));
    }

    #[test]
    fn a_job_that_panics_is_caught_with_its_message() {
        let literal = run_catching(|| -> u8 { panic!("disk went away") });
        let formatted = run_catching(|| -> u8 { panic!("game {} broke", 3) });

        assert_eq!(
            literal,
            JobEnd::Panicked {
                message: "disk went away".into()
            }
        );
        assert_eq!(
            formatted,
            JobEnd::Panicked {
                message: "game 3 broke".into()
            }
        );
    }

    #[test]
    fn the_crash_report_names_the_job_and_says_the_players_edits_were_kept() {
        let text = crash_report("Backing up everything", "index out of bounds");

        assert!(text.starts_with("Backing up everything stopped unexpectedly"));
        assert!(text.contains("index out of bounds"));
        assert!(text.contains("kept"));
    }

    #[test]
    fn closing_waits_for_a_running_job_and_otherwise_closes_at_once() {
        assert_eq!(decide_close(None), CloseDecision::CloseNow);
        assert_eq!(
            decide_close(Some("Restoring snapshot abc1234")),
            CloseDecision::WaitFor {
                job: "Restoring snapshot abc1234".into()
            }
        );
    }

    #[test]
    fn the_top_bar_says_what_the_window_waits_for() {
        let label = waiting_to_close_label("Backing up everything");

        assert!(label.contains("Backing up everything"));
        assert!(label.contains("closes"));
    }

    #[test]
    fn a_job_turned_away_while_another_runs_says_which_one() {
        let refusal = JobRefusal::Busy {
            running: "Backing up everything".into(),
        };

        let text = refusal.message("Putting safety backup back");

        assert!(text.starts_with("Putting safety backup back was not started"));
        assert!(text.contains("Backing up everything is still running"));
    }

    #[test]
    fn every_refusal_names_the_job_that_was_not_started() {
        let refusals = [
            JobRefusal::OtherWindowBusy,
            JobRefusal::SettingsLocked {
                reason: "The settings file is from a newer SaveVault.".into(),
            },
            JobRefusal::LockUnavailable {
                reason: "SaveVault cannot create a lock file".into(),
            },
            JobRefusal::RepositoryFolder {
                problem: "That folder is somebody else's project.".into(),
            },
        ];

        for refusal in refusals {
            let text = refusal.message("Exporting saves");
            assert!(
                text.starts_with("Exporting saves was not started"),
                "{text}"
            );
            assert!(text.len() > "Exporting saves was not started".len() + 10);
        }
    }

    #[test]
    fn only_a_job_turned_away_for_a_moment_is_worth_asking_for_again() {
        assert!(JobRefusal::OtherWindowBusy.is_temporary());
        assert!(
            JobRefusal::Busy {
                running: "x".into()
            }
            .is_temporary()
        );
        assert!(!JobRefusal::SettingsLocked { reason: "x".into() }.is_temporary());
        assert!(!JobRefusal::LockUnavailable { reason: "x".into() }.is_temporary());
        assert!(
            !JobRefusal::RepositoryFolder {
                problem: "x".into()
            }
            .is_temporary()
        );
    }

    #[test]
    fn queued_work_refused_for_a_moment_goes_back_where_it_was() {
        let mut queue = vec!["first", "third"];

        let outcome = requeue_if_refused(
            &mut queue,
            1,
            "second",
            Some(&JobRefusal::OtherWindowBusy),
        );

        assert_eq!(outcome, Queued::Kept);
        assert_eq!(queue, ["first", "second", "third"]);
    }

    #[test]
    fn queued_work_that_started_or_was_refused_for_good_is_gone() {
        let mut queue = vec!["first"];
        let locked = JobRefusal::SettingsLocked { reason: "x".into() };

        assert_eq!(requeue_if_refused(&mut queue, 0, "a", None), Queued::Gone);
        assert_eq!(
            requeue_if_refused(&mut queue, 0, "b", Some(&locked)),
            Queued::Gone
        );
        assert_eq!(queue, ["first"]);
    }

    fn gate_in<'a>(
        lock: &'a JobLockSpec,
        repository: &'a Path,
        running: Option<&'a str>,
    ) -> JobGate<'a> {
        JobGate {
            running,
            settings_locked: None,
            lock,
            repository,
        }
    }

    fn lock_spec(tmp: &Path) -> JobLockSpec {
        JobLockSpec::with_older_folders(&tmp.join("data/repo"), vec![tmp.join("run")])
    }

    #[test]
    fn a_second_job_is_refused_with_the_name_of_the_one_running() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = lock_spec(tmp.path());

        let refused = open_job(gate_in(
            &spec,
            &tmp.path().join("data/repo"),
            Some("Backing up everything"),
        ));

        assert_eq!(
            refused.unwrap_err(),
            JobRefusal::Busy {
                running: "Backing up everything".into()
            }
        );
        assert!(
            !spec.is_held(),
            "nothing was locked for a job that did not start"
        );
    }

    #[test]
    fn a_settings_file_from_a_newer_version_refuses_every_job() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = lock_spec(tmp.path());
        let repository = tmp.path().join("data/repo");
        let gate = JobGate {
            settings_locked: Some("Made by a newer SaveVault."),
            ..gate_in(&spec, &repository, None)
        };

        let refused = open_job(gate);

        assert_eq!(
            refused.unwrap_err(),
            JobRefusal::SettingsLocked {
                reason: "Made by a newer SaveVault.".into()
            }
        );
    }

    #[test]
    fn another_window_working_on_the_repository_turns_the_job_away_for_a_moment() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = lock_spec(tmp.path());
        let _other_window = JobLock::try_acquire(&spec).unwrap();

        let refused = open_job(gate_in(&spec, &tmp.path().join("data/repo"), None));

        let refusal = refused.unwrap_err();
        assert_eq!(refusal, JobRefusal::OtherWindowBusy);
        assert!(refusal.is_temporary());
    }

    #[test]
    fn a_folder_of_other_files_is_refused_and_the_lock_let_go_again() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = lock_spec(tmp.path());
        let documents = tmp.path().join("documents");
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(documents.join("tax-return.pdf"), "private").unwrap();

        let refused = open_job(gate_in(&spec, &documents, None));

        assert!(
            matches!(refused, Err(JobRefusal::RepositoryFolder { .. })),
            "{refused:?}"
        );
        assert!(!spec.is_held(), "a refused job must not keep the lock");
    }

    #[test]
    fn a_job_that_may_start_holds_the_lock_until_it_is_dropped() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = lock_spec(tmp.path());

        let lock =
            open_job(gate_in(&spec, &tmp.path().join("data/repo"), None)).unwrap();

        assert!(spec.is_held());
        drop(lock);
        assert!(!spec.is_held());
    }

    #[test]
    fn a_call_that_gives_a_commit_the_windows_own_settings_is_found() {
        let before_the_fix = "match set_save_state_label(\n            &mut self.config,\n            id,\n            label,\n        ) {\n} match rename_profile(&mut self.config, id, pid, name) {";

        let found = calls_with_the_windows_own_settings(
            before_the_fix,
            WRITES_TO_THE_REPOSITORY,
        );

        assert_eq!(found, ["set_save_state_label", "rename_profile"]);
        assert!(
            calls_with_the_windows_own_settings(
                "set_save_state_label(cfg, &id, &rev, label)?; my_rename_profile(&mut self.config)",
                WRITES_TO_THE_REPOSITORY
            )
            .is_empty()
        );
    }

    fn rust_files_below(folder: &Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                rust_files_below(&path, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }

    #[test]
    fn the_window_never_commits_to_the_repository_outside_a_job() {
        let mut files = Vec::new();
        rust_files_below(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app"),
            &mut files,
        );
        assert!(files.len() > 10, "found the window's files");

        for file in files.iter().filter(|file| !file.ends_with("job_rules.rs")) {
            let source = std::fs::read_to_string(file).unwrap();

            let found =
                calls_with_the_windows_own_settings(&source, WRITES_TO_THE_REPOSITORY);

            assert!(found.is_empty(), "{}: {found:?}", file.display());
        }
    }

    fn ensure_result(kind: &str) -> crate::auth::RepoEnsureResult {
        use crate::auth::RepoEnsureResult as R;
        let remote_url = "git@github.com:me/saves.git".to_string();
        match kind {
            "exists" => R::AlreadyExists { remote_url },
            "created" => R::CreatedPrivate { remote_url },
            "public" => R::ExistsButPublic {
                remote_url,
                repo: "me/saves".into(),
            },
            _ => R::NeedsPatOrManual {
                remote_url,
                message: "Create it on github.com/new".into(),
            },
        }
    }

    #[test]
    fn a_private_repository_that_exists_or_was_made_is_linked_in_the_job() {
        let config = crate::config::default_config();
        let linked = RepoConnection::Connect {
            remote_url: "git@github.com:me/saves.git".into(),
        };

        for kind in ["exists", "created"] {
            assert_eq!(
                plan_repo_connection(&config, &ensure_result(kind), None),
                linked,
                "{kind}"
            );
        }
    }

    #[test]
    fn a_public_repository_is_not_linked_until_the_player_agreed() {
        let mut config = crate::config::default_config();

        let before = plan_repo_connection(&config, &ensure_result("public"), None);
        config.public_remote_confirmed = Some("me/saves".into());
        let after = plan_repo_connection(&config, &ensure_result("public"), None);

        assert!(
            matches!(before, RepoConnection::AskAboutPublic { .. }),
            "{before:?}"
        );
        assert!(matches!(after, RepoConnection::Connect { .. }), "{after:?}");
    }

    #[test]
    fn without_an_answer_from_github_the_address_from_the_sign_in_is_linked() {
        let config = crate::config::default_config();

        let with_url = plan_repo_connection(
            &config,
            &ensure_result("manual"),
            Some("git@github.com:me/other.git"),
        );
        let without = plan_repo_connection(&config, &ensure_result("manual"), None);

        assert_eq!(
            with_url,
            RepoConnection::Connect {
                remote_url: "git@github.com:me/other.git".into()
            }
        );
        assert_eq!(without, RepoConnection::Nothing);
    }
}
