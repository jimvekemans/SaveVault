//! At the start of a job: deal with an overwrite that a crash left unfinished.
//!
//! Every job (a GUI job, a CLI command) takes the job lock first, so no overwrite of this
//! program is in flight while this runs.

use super::RunningGames;
use super::journal::{
    ConfigExpectation, Journal, RollBack, Waiting, file_stem_of, forget_leftovers_of,
    journal_folder, roll_back,
};
use crate::instance::JobLock;
use crate::models::{AppConfig, GameId, GameSyncState, InterruptedRestore};
use crate::sync_engine::mirror_digest;
use chrono::Utc;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// The files are as they were before the interrupted overwrite.
    PutBack,
    /// Files were changed since, so nothing was touched.
    LeftAsIs,
    /// Nothing could be done: the game is marked and waits for the user.
    NeedsAttention,
    /// The game is running or its drive is unplugged: the note stays, and the next job tries
    /// again. Said once.
    Waiting,
    /// A temporary trial that was started but never recorded is active again.
    TrialRestored,
    /// A profile switch that was never recorded was finished, because the player went on
    /// playing with the new profile's files.
    SwitchCompleted,
}

/// One thing to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryNotice {
    pub game: String,
    pub outcome: RecoveryOutcome,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub notices: Vec<RecoveryNotice>,
    /// The configuration was changed and has to be saved.
    pub config_changed: bool,
    /// Notes that are dealt with. They are removed by
    /// [`discard_settled_notes`](Self::discard_settled_notes), which the caller runs once
    /// the configuration is saved: a note that is gone before the mark it left in the
    /// configuration is on disk would lose the mark.
    settled_notes: Vec<PathBuf>,
}

impl RecoveryReport {
    pub(super) fn settle(&mut self, note: &Path) {
        self.settled_notes.push(note.to_path_buf());
    }

    /// Removes the notes this recovery dealt with. Call it after the configuration is saved.
    pub fn discard_settled_notes(&self) {
        for note in &self.settled_notes {
            Journal::discard(note);
        }
    }
}

/// Journals of overwrites that were not discarded, newest first.
pub fn pending_journals(config: &AppConfig) -> Vec<PathBuf> {
    notes_in_folder(&journal_folder(config))
}

fn notes_in_folder(folder: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    found.sort_by(|a, b| b.cmp(a));
    found
}

/// The notes of one game, newest first.
pub fn notes_of_game(config: &AppConfig, game_id: &GameId) -> Vec<(PathBuf, Journal)> {
    notes_in(&journal_folder(config), game_id)
}

/// The notes of one game kept in `folder`, newest first.
pub(super) fn notes_in(folder: &Path, game_id: &GameId) -> Vec<(PathBuf, Journal)> {
    let prefix = format!("{}__", file_stem_of(game_id));
    notes_in_folder(folder)
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .filter_map(|path| Journal::load(&path).ok().map(|note| (path, note)))
        .filter(|(_, note)| note.game_id == *game_id)
        .collect()
}

/// A note of an overwrite that never finished: until it is settled the files of the game may
/// be half old, half new.
pub fn unfinished_note_of(config: &AppConfig, game_id: &GameId) -> Option<Journal> {
    notes_of_game(config, game_id)
        .into_iter()
        .map(|(_, note)| note)
        .find(|note| note.awaiting.is_none())
}

/// Safety zips that a note may still need: they must outlive the notes.
pub fn zips_kept_by_notes(config: &AppConfig) -> BTreeSet<PathBuf> {
    pending_journals(config)
        .iter()
        .filter_map(|path| Journal::load(path).ok())
        .filter_map(|note| note.before.zip().map(Path::to_path_buf))
        .collect()
}

/// True when a job that was cut short left something for [`recover_interrupted`] to settle.
pub fn interrupted_work_pending(config: &AppConfig) -> bool {
    !pending_journals(config).is_empty() || crate::trial::has_unrecorded_trial(config)
}

/// What the notes settled so far have shown.
#[derive(Default)]
struct Settling {
    /// Games whose files were put back: they never really began a trial.
    put_back: BTreeSet<GameId>,
    /// Games whose newest finished overwrite is confirmed by the configuration: the older
    /// finished ones are behind it.
    confirmed: BTreeSet<GameId>,
}

/// Settles what an interrupted job left behind: puts back the files of an overwrite that was
/// cut short (unless the player changed them since), waits while the game is open or the drive
/// is away, marks a game that cannot be put back, and brings back a trial that was started but
/// never recorded. The caller saves the configuration when `config_changed`, then calls
/// [`RecoveryReport::discard_settled_notes`].
pub fn recover_interrupted(
    config: &mut AppConfig,
    _job_lock: &JobLock,
    running: RunningGames<'_>,
) -> RecoveryReport {
    let mut report = RecoveryReport::default();
    let mut settling = Settling::default();
    for path in pending_journals(config) {
        settle_journal(config, &path, running, &mut settling, &mut report);
    }
    crate::trial::adopt_unrecorded_trials(config, &settling.put_back, &mut report);
    report
}

fn settle_journal(
    config: &mut AppConfig,
    path: &Path,
    running: RunningGames<'_>,
    settling: &mut Settling,
    report: &mut RecoveryReport,
) {
    let journal = match Journal::load(path) {
        Ok(journal) => journal,
        Err(err) => {
            set_aside(path);
            report.notices.push(RecoveryNotice {
                game: String::new(),
                outcome: RecoveryOutcome::NeedsAttention,
                message: format!("{err}. It was set aside as {}.", aside_name(path)),
            });
            return;
        }
    };
    if finished_and_agreed(config, &journal, settling) {
        report.settle(path);
        return;
    }
    if is_running(running, &journal.game_id) {
        wait(config, path, journal, Waiting::ForGameToClose, report);
        return;
    }
    let outcome = roll_back(&journal);
    if matches!(outcome, RollBack::WaitingForFolders { .. }) {
        wait(config, path, journal, Waiting::ForDrive, report);
        return;
    }
    forget_leftovers_of(&journal);
    if let (RollBack::PlayerChangedFiles { .. }, Some(expected)) =
        (&outcome, &journal.awaiting)
    {
        let notice = finish_switch_played_on(config, &journal, expected);
        report.config_changed = true;
        report.notices.push(notice);
        report.settle(path);
        // Older finished notes of the game describe switches this one came after.
        settling.confirmed.insert(journal.game_id.clone());
        return;
    }
    if matches!(outcome, RollBack::Restored { .. }) {
        settling.put_back.insert(journal.game_id.clone());
    }
    let notice = notice_for(&journal, &outcome);
    if notice.outcome == RecoveryOutcome::NeedsAttention {
        mark_game(config, &journal, &notice.message);
        report.config_changed = true;
    }
    report.notices.push(notice);
    report.settle(path);
}

/// A finished switch whose settings were never saved, after which the files were changed: the
/// player went on playing with the new profile. Putting the old profile's files back would
/// throw that progress away, so the settings catch up with the files instead: the profile is
/// active, and the next sync saves what is on disk into it.
fn finish_switch_played_on(
    config: &mut AppConfig,
    journal: &Journal,
    expected: &ConfigExpectation,
) -> RecoveryNotice {
    let ConfigExpectation::ActiveProfile { profile_id } = expected;
    let Some(game) = config
        .games
        .iter()
        .find(|g| g.id == journal.game_id)
        .cloned()
    else {
        return switch_notice(journal, RecoveryOutcome::NeedsAttention, String::new());
    };
    let (from, to) = (
        game.profile_name(&game.active_profile),
        game.profile_name(profile_id),
    );
    if !game.profile_ids().contains(profile_id) {
        let message = format!(
            "The switch of {} to another profile was never recorded in the settings, its files were changed since, and that profile no longer exists. The files from before are in {}. Nothing of {} is backed up until you restore a snapshot of it.",
            game.name,
            zip_text(journal),
            game.name
        );
        mark_game(config, journal, &message);
        return switch_notice(journal, RecoveryOutcome::NeedsAttention, message);
    }
    let tree = crate::git_ops::list_tree(&config.local_repo_path, "HEAD")
        .into_iter()
        .collect();
    let (digest, _) = mirror_digest(&tree, config, &game, profile_id);
    if let Some(slot) = config.games.iter_mut().find(|g| g.id == game.id) {
        slot.active_profile = profile_id.clone();
        slot.active_save_label = None;
        // No recorded fingerprint: the files count as changed, so the next sync saves them
        // into this profile. The digest says its stored copy is what was seen last.
        slot.sync_state = GameSyncState {
            last_played_at: game.sync_state.last_played_at,
            mirror_digest: Some(digest),
            ..Default::default()
        };
        slot.last_sync_status = Some(format!("Switched to profile \"{to}\""));
    }
    let message = format!(
        "The switch of {} to profile \"{to}\" was never recorded in the settings, but you played on with its files, so the switch was completed: \"{to}\" is the active profile and the next backup saves your files into it. Profile \"{from}\" is unchanged in the repository; the files from before the switch are also in {}.",
        game.name,
        zip_text(journal)
    );
    switch_notice(journal, RecoveryOutcome::SwitchCompleted, message)
}

fn switch_notice(
    journal: &Journal,
    outcome: RecoveryOutcome,
    message: String,
) -> RecoveryNotice {
    RecoveryNotice {
        game: journal.game_name.clone(),
        outcome,
        message,
    }
}

/// A finished overwrite whose configuration was saved: nothing to do. An older one behind a
/// newer one that agrees is behind it too. A game that is gone has nothing left to keep right.
fn finished_and_agreed(
    config: &AppConfig,
    journal: &Journal,
    settling: &mut Settling,
) -> bool {
    let Some(expected) = &journal.awaiting else {
        return false;
    };
    if settling.confirmed.contains(&journal.game_id) {
        return true;
    }
    match config.games.iter().find(|game| game.id == journal.game_id) {
        None => true,
        Some(game) if expected.is_met_by(game) => {
            settling.confirmed.insert(journal.game_id.clone());
            true
        }
        Some(_) => false,
    }
}

fn is_running(running: RunningGames<'_>, game_id: &GameId) -> bool {
    match running {
        RunningGames::Known(ids) => ids.contains(game_id),
        RunningGames::CheckedByCaller => false,
    }
}

/// Keeps the note for the next job and says why, once.
fn wait(
    config: &mut AppConfig,
    path: &Path,
    mut journal: Journal,
    waiting: Waiting,
    report: &mut RecoveryReport,
) {
    if journal.waiting_noticed == Some(waiting) {
        return;
    }
    journal.waiting_noticed = Some(waiting);
    let _ = journal.save(path);
    let message = waiting_message(&journal, waiting);
    if let Some(game) = config.games.iter_mut().find(|g| g.id == journal.game_id) {
        game.last_sync_status = Some(format!("Waiting: {message}"));
        report.config_changed = true;
    }
    report.notices.push(RecoveryNotice {
        game: journal.game_name,
        outcome: RecoveryOutcome::Waiting,
        message,
    });
}

fn waiting_message(journal: &Journal, waiting: Waiting) -> String {
    let what = describe(journal);
    let game = &journal.game_name;
    match waiting {
        Waiting::ForGameToClose => format!(
            "{what}. {game} is running, so its files are put back after it closes, and backups of it wait until then."
        ),
        Waiting::ForDrive => format!(
            "{what}, and its save folder is not there (is the drive plugged in?). Nothing was touched; the files are put back once the folder is, and backups of {game} wait until then."
        ),
    }
}

fn describe(journal: &Journal) -> String {
    let game = &journal.game_name;
    if journal.awaiting.is_some() {
        format!(
            "The {} of {game} was never recorded in the settings",
            journal.reason
        )
    } else {
        format!("The {} of {game} was interrupted", journal.reason)
    }
}

fn aside_name(path: &Path) -> String {
    format!(
        "{}.unreadable",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("note")
    )
}

fn set_aside(path: &Path) {
    let _ = fs::rename(path, path.with_file_name(aside_name(path)));
}

fn mark_game(config: &mut AppConfig, journal: &Journal, message: &str) {
    if let Some(game) = config.games.iter_mut().find(|g| g.id == journal.game_id) {
        game.sync_state.interrupted_restore = Some(InterruptedRestore {
            noticed_at: Utc::now(),
            message: message.to_string(),
        });
        game.last_sync_status = Some(format!("Needs attention: {message}"));
    }
}

fn notice_for(journal: &Journal, outcome: &RollBack) -> RecoveryNotice {
    let game = &journal.game_name;
    let what = describe(journal);
    let (kind, message) = match outcome {
        RollBack::Restored { files } => (
            RecoveryOutcome::PutBack,
            format!(
                "{what}. Its files ({files}) were put back as they were before, so nothing half-done is backed up."
            ),
        ),
        RollBack::PlayerChangedFiles { files } => (
            RecoveryOutcome::LeftAsIs,
            format!(
                "{what}, but {} of its files were changed since, so nothing was put back. The files from before are in {}.",
                files.len(),
                zip_text(journal)
            ),
        ),
        RollBack::PartlyPutBack { restored, no_copy } => (
            RecoveryOutcome::NeedsAttention,
            format!(
                "{what}. {restored} file(s) were put back; {} could not be, because no copy of what they were exists: {}. Restore a snapshot of {game} to bring them back in step; backups of {game} wait until then.",
                no_copy.len(),
                names(no_copy)
            ),
        ),
        RollBack::NoSafetyCopy => (
            RecoveryOutcome::NeedsAttention,
            format!(
                "{what} and no safety backup was made, so some files may be old and some new. Restore a snapshot of {game} to bring them back in step; backups of {game} wait until then."
            ),
        ),
        RollBack::Failed { reason } => (
            RecoveryOutcome::NeedsAttention,
            format!(
                "{what}, and putting its files back failed ({reason}). The files from before are in {}. Restore a snapshot of {game} to bring them back in step; backups of {game} wait until then.",
                zip_text(journal)
            ),
        ),
        RollBack::WaitingForFolders { .. } => unreachable_waiting(journal),
    };
    RecoveryNotice {
        game: game.clone(),
        outcome: kind,
        message,
    }
}

/// `settle_journal` hands waiting to `wait`; this keeps the match total.
fn unreachable_waiting(journal: &Journal) -> (RecoveryOutcome, String) {
    (
        RecoveryOutcome::Waiting,
        waiting_message(journal, Waiting::ForDrive),
    )
}

fn names(files: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut text = files
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if files.len() > SHOWN {
        text.push_str(&format!(" and {} more", files.len() - SHOWN));
    }
    text
}

fn zip_text(journal: &Journal) -> String {
    journal
        .before
        .zip()
        .map(|zip| zip.display().to_string())
        .unwrap_or_else(|| "no safety backup".to_string())
}
