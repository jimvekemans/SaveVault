//! Temporary trials: put a snapshot into the game's save folder for a while, then go back to
//! exactly the saves that were live before.
//!
//! A trial never creates a snapshot of its own and never touches the cloud: while a game is in
//! a trial, `sync_games` leaves it alone (`SkipReason::TrialActive`). Everything a trial needs
//! lives on this PC under `<data dir>/trials/<game>/<trial id>/`:
//!
//! * `origin.zip`          the saves that were live before the trial (never pruned),
//! * `baseline.json`       hashes of the files the trial started with (change tracking only),
//! * `checkpoint-NN.zip`   the live files at a checkpoint (change tracking only),
//! * `checkpoint-NN.json`  what differs from the baseline at that checkpoint.

use crate::chunker::{normalize_rel_path, sha256_file};
use crate::files::{FileAccess, write_file_atomically};
use crate::git_ops::Revision;
use crate::live_files::gather_live_files;
use crate::models::{
    AppConfig, CommitInfo, FinishedTrial, GameEntry, GameId, GameSyncState,
    PRIMARY_ROOT_ID, RemoteMode, SaveRoot, TrialCheckpoint, TrialRevert, TrialSession,
};
use crate::overwrite::{
    Leftovers, LiveOverwrite, OverwriteReason, RecoveryNotice, RecoveryOutcome,
    RecoveryReport, RootContent, RunningGames, TrialRule,
};
use crate::profiles::{ProfileStart, create_profile, switch_profile};
use crate::safety::{
    ArchiveTrust, BackupInfo, extract_zip, read_backup_info, write_roots_zip,
};
use crate::sync_engine::{
    ConflictOverride, CrossProvider, SkipReason, SyncOptions, contents_of_extracted,
    extract_profile_at, live_state, root_filter_from, sync_games,
};
use crate::watcher::{ProcessLister, probes_for, running_games};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Checkpoints kept per trial; the oldest are dropped first.
pub const MAX_CHECKPOINTS: usize = 5;
/// Finished trials (with a change log) kept per game; the oldest are deleted first.
pub const MAX_FINISHED_TRIALS: usize = 5;

const ORIGIN_ZIP: &str = "origin.zip";
const BASELINE_JSON: &str = "baseline.json";
/// The trial as the config records it, written before any file changes. If SaveVault stops
/// before the config is saved, the trial is found again from this.
const SESSION_JSON: &str = "session.json";

/// How a trial ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialEnd {
    /// Go back to the saves that were live before the trial.
    Revert,
    /// Make the current files the player's saves (the next backup snapshots them).
    Keep,
}

/// Choices made when a trial starts.
#[derive(Debug, Clone)]
pub struct TrialOptions {
    pub revert: TrialRevert,
    pub track_changes: bool,
    /// Human readable description of the snapshot being used.
    pub source_label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrialEndReport {
    /// Files put in place (revert) or 0 (keep).
    pub files: usize,
    pub kept: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Added,
    Changed,
    Removed,
}

/// One file the game added, changed or removed during a trial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialChange {
    pub path: String,
    pub kind: ChangeKind,
    pub size_before: Option<u64>,
    pub size_after: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileSig {
    size: u64,
    sha256: String,
}

type FileMap = BTreeMap<String, FileSig>;

// ---- Locations ------------------------------------------------------------------------

/// Folder that holds every game's trials (next to the local repository clone).
pub fn trials_root(config: &AppConfig) -> PathBuf {
    config
        .local_repo_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| config.local_repo_path.clone())
        .join("trials")
}

fn game_trials_dir(config: &AppConfig, game: &GameEntry) -> PathBuf {
    trials_root(config).join(game.id.as_str().replace([':', '/', '\\'], "_"))
}

/// Folder of one trial of `game`.
pub fn trial_dir(config: &AppConfig, game: &GameEntry, trial_id: &str) -> PathBuf {
    game_trials_dir(config, game).join(trial_id)
}

fn checkpoint_zip(dir: &Path, n: u32) -> PathBuf {
    dir.join(format!("checkpoint-{n:02}.zip"))
}

fn checkpoint_json(dir: &Path, n: u32) -> PathBuf {
    dir.join(format!("checkpoint-{n:02}.json"))
}

// ---- Small helpers --------------------------------------------------------------------

fn game_index(config: &AppConfig, game_id: &GameId) -> Result<usize> {
    config
        .games
        .iter()
        .position(|g| g.id == game_id)
        .with_context(|| format!("Game '{game_id}' not found"))
}

/// Refuses actions that would replace the live files (or snapshot them) while a trial runs.
pub fn ensure_not_in_trial(game: &GameEntry) -> Result<()> {
    if let Some(trial) = &game.trial {
        bail!(
            "{} is temporarily using an older save. Revert or keep it first (it reverts {}).",
            game.name,
            trial.revert.display_name()
        );
    }
    Ok(())
}

/// One line describing a snapshot, stored with the trial and shown in the banner.
pub fn describe_commit(commit: &CommitInfo) -> String {
    match &commit.label {
        Some(label) => {
            format!("{} · {} ({})", commit.timestamp, label, commit.short_hash)
        }
        None => format!("{} ({})", commit.timestamp, commit.short_hash),
    }
}

/// Ids of games whose process is running right now.
pub fn running_ids(config: &AppConfig) -> BTreeSet<GameId> {
    running_games(&probes_for(&config.games), &ProcessLister::new().cmdlines())
}

fn is_running(config: &AppConfig, game_id: &GameId) -> bool {
    running_ids(config).contains(game_id)
}

/// Registry saves are exported into the staging folder right before they are read.
fn prepare_live(game: &GameEntry) {
    if crate::registry::is_active(game)
        && fs::create_dir_all(crate::registry::staging_dir(game)).is_ok()
    {
        let _ =
            crate::registry::refresh_export(game, crate::registry::ExportEffort::Full);
    }
}

fn existing_roots(game: &GameEntry) -> Vec<SaveRoot> {
    game.active_roots()
        .into_iter()
        .filter(|r| r.path.is_dir())
        .collect()
}

/// Hashes every live file of the game's active roots (key: path, prefixed with the folder's
/// label for folders other than the main save folder).
fn hash_live(config: &AppConfig, game: &GameEntry) -> Result<FileMap> {
    let mut map = FileMap::new();
    for root in existing_roots(game) {
        let prefix = if root.id == PRIMARY_ROOT_ID {
            String::new()
        } else {
            format!("{}: ", root.label)
        };
        let live = gather_live_files(
            &root,
            &root_filter_from(&root, &game.exclude_globs, &config.global_exclude_globs),
        );
        // A change log that skips a folder it cannot read would show its files as removed.
        if let Some(place) = live.unreadable.first() {
            bail!(
                "{} cannot be read ({}), so the trial cannot tell what changes in it. Check its permissions.",
                place.path.display(),
                place.reason
            );
        }
        for rel in live.files {
            let full = root.path.join(&rel);
            let Ok(meta) = fs::metadata(&full) else {
                continue;
            };
            let sha256 = sha256_file(&full)?;
            map.insert(
                format!("{prefix}{}", normalize_rel_path(&rel)),
                FileSig {
                    size: meta.len(),
                    sha256,
                },
            );
        }
    }
    Ok(map)
}

fn diff_maps(before: &FileMap, after: &FileMap) -> Vec<TrialChange> {
    let mut out = Vec::new();
    for (path, now) in after {
        match before.get(path) {
            None => out.push(TrialChange {
                path: path.clone(),
                kind: ChangeKind::Added,
                size_before: None,
                size_after: Some(now.size),
            }),
            Some(was) if was != now => out.push(TrialChange {
                path: path.clone(),
                kind: ChangeKind::Changed,
                size_before: Some(was.size),
                size_after: Some(now.size),
            }),
            Some(_) => {}
        }
    }
    for (path, was) in before {
        if !after.contains_key(path) {
            out.push(TrialChange {
                path: path.clone(),
                kind: ChangeKind::Removed,
                size_before: Some(was.size),
                size_after: None,
            });
        }
    }
    out
}

/// Ids of the save folders the trial captured, when that is known.
fn captured_root_ids(trial: &TrialSession, zip: &Path) -> Option<BTreeSet<String>> {
    trial
        .origin_roots
        .as_ref()
        .map(|ids| ids.iter().cloned().collect())
        .or_else(|| read_backup_info(zip).map(|info| info.roots.into_iter().collect()))
}

/// What the captured save folders held before the trial: every folder that existed then, empty
/// ones too. A folder that did not exist (a drive that was unplugged) or was added since is
/// left alone.
fn contents_before_trial(
    game: &GameEntry,
    captured: Option<&BTreeSet<String>>,
    extracted: &Path,
) -> Result<Vec<RootContent>> {
    game.active_roots()
        .into_iter()
        .filter(|root| captured.is_none_or(|ids| ids.contains(&root.id)))
        .map(|root| {
            let folder = extracted.join(&root.id);
            Ok(if folder.is_dir() {
                RootContent::from_loose_files(&root, &folder, Leftovers::Remove)?
            } else {
                RootContent::empty(&root, Leftovers::Remove)
            })
        })
        .collect()
}

fn backup_info(config: &AppConfig, game: &GameEntry, reason: &str) -> BackupInfo {
    BackupInfo {
        game_id: game.id.clone(),
        game_name: game.name.clone(),
        profile: game.active_profile.clone(),
        created_at: Utc::now(),
        reason: reason.to_string(),
        machine: config.machine_name.clone(),
        roots: Vec::new(),
    }
}

// ---- Start ----------------------------------------------------------------------------

/// Whether the files of a trial are hashed so its changes can be listed afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangeTracking {
    Record,
    Skip,
}

impl ChangeTracking {
    fn from_options(opts: &TrialOptions) -> Self {
        if opts.track_changes {
            ChangeTracking::Record
        } else {
            ChangeTracking::Skip
        }
    }
}

/// Makes the baseline a trial is compared with, once its snapshot is in place. Returns the
/// live fingerprint right after.
type RecordBaseline<'a> =
    dyn Fn(&AppConfig, &GameEntry, &Path, ChangeTracking) -> Result<String> + 'a;

fn record_baseline(
    config: &AppConfig,
    game: &GameEntry,
    dir: &Path,
    tracking: ChangeTracking,
) -> Result<String> {
    prepare_live(game);
    if tracking == ChangeTracking::Record {
        let baseline = hash_live(config, game)?;
        fs::write(dir.join(BASELINE_JSON), serde_json::to_string(&baseline)?)?;
    }
    Ok(live_state(config, game).fingerprint)
}

/// The private copy of what is live now, and where it is kept.
struct OriginCopy {
    id: String,
    dir: PathBuf,
    files: usize,
    roots: Vec<String>,
}

/// Puts the saves of `commit` into the game's folders for a while. The saves that are live
/// now are backed up first (a normal snapshot, plus a private zip used to revert).
/// Returns the number of files put in place.
///
/// The trial is recorded (in `config`, and in a file beside its private zip) before the first
/// file changes. If anything fails once the snapshot is in place, the saves from before are
/// put back and no trial is recorded.
pub fn start_trial(
    config: &mut AppConfig,
    game_id: &GameId,
    commit: &Revision,
    opts: TrialOptions,
) -> Result<usize> {
    start_trial_with(config, game_id, commit, opts, &record_baseline)
}

fn start_trial_with(
    config: &mut AppConfig,
    game_id: &GameId,
    commit: &Revision,
    opts: TrialOptions,
    baseline: &RecordBaseline<'_>,
) -> Result<usize> {
    let idx = game_index(config, game_id)?;
    sweep_ended_trials(config);
    let running = running_ids(config);
    check_trial_can_start(&config.games[idx], &running)?;
    let game = config.games[idx].clone();
    let (_extracted_tmp, extracted) =
        extract_profile_at(config, &game, &game.active_profile, commit.as_str())?;
    if extracted.is_empty() {
        bail!("That snapshot has no files for {}.", game.name);
    }
    back_up_live_saves_first(config, game_id)?;
    let game = config.games[idx].clone();
    let origin = keep_origin_copy(config, &game)?;
    let session = begin_session(commit, &opts, &origin);
    // On record, on disk and in `config`, before any save file changes.
    if let Err(err) = write_session(&origin.dir, &session) {
        discard_trial_folder(config, &game, &origin.dir);
        return Err(err);
    }
    config.games[idx].trial = Some(session.clone());
    let swap = SnapshotSwap {
        game: &game,
        extracted: &extracted,
        origin_dir: &origin.dir,
        tracking: ChangeTracking::from_options(&opts),
        running: RunningGames::Known(&running),
    };
    match swap.run(config, baseline) {
        Ok((restored, fingerprint)) => {
            let session = with_baseline(session, &fingerprint, &origin.dir);
            mark_trial_started(&mut config.games[idx], session);
            Ok(restored)
        }
        Err(err) => {
            config.games[idx].trial = None;
            discard_trial_folder(config, &game, &origin.dir);
            Err(err)
        }
    }
}

fn begin_session(
    commit: &Revision,
    opts: &TrialOptions,
    origin: &OriginCopy,
) -> TrialSession {
    TrialSession {
        id: origin.id.clone(),
        started_at: Utc::now(),
        source_commit: commit.as_str().to_string(),
        source_label: opts.source_label.clone(),
        revert: opts.revert,
        track_changes: opts.track_changes,
        game_ran: false,
        deferred: false,
        baseline_fingerprint: String::new(),
        origin_files: origin.files,
        origin_roots: Some(origin.roots.clone()),
        checkpoints: Vec::new(),
    }
}

/// The session once its snapshot is in place and its baseline is taken.
fn with_baseline(
    mut session: TrialSession,
    fingerprint: &str,
    dir: &Path,
) -> TrialSession {
    session.baseline_fingerprint = fingerprint.to_string();
    let _ = write_session(dir, &session);
    session
}

fn mark_trial_started(game: &mut GameEntry, session: TrialSession) {
    game.last_sync_status = Some(format!(
        "Trial: using {} (reverts {})",
        session.source_label,
        session.revert.display_name()
    ));
    game.trial = Some(session);
}

/// Removes the folder of a trial that never began.
fn discard_trial_folder(config: &AppConfig, game: &GameEntry, dir: &Path) {
    let _ = fs::remove_dir_all(dir);
    let _ = fs::remove_dir(game_trials_dir(config, game)); // only when empty
}

fn check_trial_can_start(game: &GameEntry, running: &BTreeSet<GameId>) -> Result<()> {
    ensure_not_in_trial(game)?;
    if let Some(interrupted) = &game.sync_state.interrupted_restore {
        bail!("{}", interrupted.message);
    }
    if game.is_placeholder() {
        bail!("{} has no save folder on this PC yet.", game.name);
    }
    if game.sync_state.conflict.is_some() {
        bail!(
            "Resolve the pending save conflict for {} before trying another save.",
            game.name
        );
    }
    if game.install_dir.as_deref() == Some(game.save_dir.as_path()) {
        bail!(
            "{}: the save folder points to the game's install folder; set a dedicated save folder first.",
            game.name
        );
    }
    if game.active_roots().is_empty() {
        bail!("Every save folder of {} is switched off.", game.name);
    }
    if running.contains(&game.id) {
        bail!("Close {} before trying another save.", game.name);
    }
    Ok(())
}

/// What is live now becomes the most recent save, so reverting loses nothing.
fn back_up_live_saves_first(config: &mut AppConfig, game_id: &GameId) -> Result<()> {
    let outcome = sync_games(
        config,
        std::slice::from_ref(game_id),
        SyncOptions {
            on_conflict: ConflictOverride::KeepLocal,
            ..Default::default()
        },
    )?;
    if let Some((_, reason)) = outcome.skipped.iter().find(|(id, reason)| {
        id == game_id
            && (reason.needs_attention() || *reason == SkipReason::GameRunning)
    }) {
        bail!("Your current saves could not be backed up first: {reason}.");
    }
    if outcome.conflicts.iter().any(|id| id == game_id) {
        let name = config
            .games
            .iter()
            .find(|g| g.id == game_id)
            .map(|g| g.name.clone());
        bail!(
            "Resolve the pending save conflict for {} before trying another save.",
            name.unwrap_or_default()
        );
    }
    Ok(())
}

/// A private copy of the live files (the safety backup folder is pruned, this is not).
fn keep_origin_copy(config: &AppConfig, game: &GameEntry) -> Result<OriginCopy> {
    prepare_live(game);
    let base_id = Utc::now().format("%Y%m%d-%H%M%S%3f").to_string();
    let mut id = base_id.clone();
    let mut suffix = 2u32;
    while trial_dir(config, game, &id).exists() {
        id = format!("{base_id}-{suffix}");
        suffix += 1;
    }
    let dir = trial_dir(config, game, &id);
    fs::create_dir_all(&dir)?;
    let roots = existing_roots(game);
    let files = write_roots_zip(
        &dir.join(ORIGIN_ZIP),
        &roots,
        &game.exclude_globs,
        &config.global_exclude_globs,
        &backup_info(config, game, "before temporary trial"),
    )
    .inspect_err(|_| {
        let _ = fs::remove_dir_all(&dir);
    })?;
    Ok(OriginCopy {
        id,
        dir,
        files,
        roots: roots.into_iter().map(|root| root.id).collect(),
    })
}

/// The snapshot that is about to replace what is live, and what it needs.
struct SnapshotSwap<'a> {
    game: &'a GameEntry,
    extracted: &'a [(SaveRoot, PathBuf)],
    origin_dir: &'a Path,
    tracking: ChangeTracking,
    running: RunningGames<'a>,
}

impl SnapshotSwap<'_> {
    /// Puts the snapshot in place, records the baseline and only then calls the trial begun.
    /// A failure at any point puts the saves from before back.
    fn run(
        &self,
        config: &AppConfig,
        baseline: &RecordBaseline<'_>,
    ) -> Result<(usize, String)> {
        let contents = contents_of_extracted(config, self.game, self.extracted)?;
        let mut overwrite = LiveOverwrite::of(self.game)
            .because(OverwriteReason::TrialStart)
            .while_running(self.running)
            .prepare(config)?;
        overwrite.replace_with(config, &contents)?;
        let fingerprint =
            match baseline(config, self.game, self.origin_dir, self.tracking) {
                Ok(fingerprint) => fingerprint,
                Err(err) => return Err(undo_swap(overwrite, err)),
            };
        let report = overwrite.finish()?;
        Ok((report.files_in_place, fingerprint))
    }
}

fn undo_swap(overwrite: LiveOverwrite, cause: anyhow::Error) -> anyhow::Error {
    match overwrite.roll_back() {
        Ok(()) => cause.context(
            "The trial could not be set up; your saves were put back as they were",
        ),
        Err(undo) => cause.context(format!(
            "The trial could not be set up, and putting your saves back failed: {undo}"
        )),
    }
}

/// Takes the record of a trial away. A record that is already gone is fine.
fn forget_session(dir: &Path) -> Result<()> {
    match fs::remove_file(dir.join(SESSION_JSON)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).context("The record of the trial could not be removed"),
    }
}

fn write_session(dir: &Path, session: &TrialSession) -> Result<()> {
    let json = serde_json::to_vec_pretty(session)?;
    write_file_atomically(&dir.join(SESSION_JSON), &json, FileAccess::OwnerOnly)?;
    Ok(())
}

// ---- Checkpoints ----------------------------------------------------------------------

fn checkpoint_inner(
    config: &AppConfig,
    game: &GameEntry,
    trial: &mut TrialSession,
    reason: &str,
) -> Result<()> {
    if !trial.track_changes {
        return Ok(());
    }
    let dir = trial_dir(config, game, &trial.id);
    let baseline: FileMap = fs::read_to_string(dir.join(BASELINE_JSON))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    prepare_live(game);
    let changes = diff_maps(&baseline, &hash_live(config, game)?);
    let n = trial.checkpoints.iter().map(|c| c.n).max().unwrap_or(0) + 1;
    if !changes.is_empty() {
        write_roots_zip(
            &checkpoint_zip(&dir, n),
            &existing_roots(game),
            &game.exclude_globs,
            &config.global_exclude_globs,
            &backup_info(config, game, &format!("trial checkpoint ({reason})")),
        )?;
    }
    fs::write(checkpoint_json(&dir, n), serde_json::to_string(&changes)?)?;
    let count = |kind| changes.iter().filter(|c| c.kind == kind).count() as u32;
    trial.checkpoints.push(TrialCheckpoint {
        n,
        at: Utc::now(),
        reason: reason.to_string(),
        added: count(ChangeKind::Added),
        changed: count(ChangeKind::Changed),
        removed: count(ChangeKind::Removed),
    });
    while trial.checkpoints.len() > MAX_CHECKPOINTS {
        let old = trial.checkpoints.remove(0);
        let _ = fs::remove_file(checkpoint_zip(&dir, old.n));
        let _ = fs::remove_file(checkpoint_json(&dir, old.n));
    }
    Ok(())
}

/// Records what the game changed so far (no-op unless the trial tracks changes).
pub fn checkpoint_trial(
    config: &mut AppConfig,
    game_id: &GameId,
    reason: &str,
) -> Result<()> {
    let idx = game_index(config, game_id)?;
    let game = config.games[idx].clone();
    let Some(mut trial) = game.trial.clone() else {
        return Ok(());
    };
    checkpoint_inner(config, &game, &mut trial, reason)?;
    config.games[idx].trial = Some(trial);
    Ok(())
}

/// The files changed at checkpoint `n` of a trial (active or finished), compared with what the
/// trial started with.
pub fn trial_changes(
    config: &AppConfig,
    game: &GameEntry,
    trial_id: &str,
    n: u32,
) -> Vec<TrialChange> {
    let dir = trial_dir(config, game, trial_id);
    fs::read_to_string(checkpoint_json(&dir, n))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Whether checkpoint `n` holds files that can be put back.
pub fn checkpoint_has_files(
    config: &AppConfig,
    game: &GameEntry,
    trial_id: &str,
    n: u32,
) -> bool {
    checkpoint_zip(&trial_dir(config, game, trial_id), n).is_file()
}

/// True when the game's live files differ from what the trial started with.
pub fn changed_since_start(
    trial: &TrialSession,
    live: &crate::sync_engine::LiveState,
) -> bool {
    !live.is_unchanged_since(&trial.baseline_fingerprint)
}

// ---- End ------------------------------------------------------------------------------

/// Records a finished trial in the game's history. Its files are not touched here: until the
/// config that no longer lists the trial is saved, the private copy of the saves from before
/// may still be needed, so [`sweep_ended_trials`] removes what is left later.
fn finish_history(game: &mut GameEntry, trial: &TrialSession, outcome: &str) {
    if trial.track_changes && !trial.checkpoints.is_empty() {
        game.trial_history.insert(
            0,
            FinishedTrial {
                id: trial.id.clone(),
                started_at: trial.started_at,
                ended_at: Utc::now(),
                source_label: trial.source_label.clone(),
                outcome: outcome.to_string(),
                checkpoints: trial.checkpoints.clone(),
            },
        );
        game.trial_history.truncate(MAX_FINISHED_TRIALS);
    }
}

/// Removes what trials that are over leave in the data folder: their private copy of the saves
/// from before, and the whole folder of a trial that kept no change log. Call it once the
/// configuration that no longer lists those trials is saved; a job does at its start.
pub fn sweep_ended_trials(config: &AppConfig) {
    for game in &config.games {
        sweep_ended_trials_of(config, game);
    }
}

fn sweep_ended_trials_of(config: &AppConfig, game: &GameEntry) {
    let games_dir = game_trials_dir(config, game);
    for entry in fs::read_dir(&games_dir).into_iter().flatten().flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        if game.trial.as_ref().is_some_and(|trial| trial.id == id) {
            continue;
        }
        if game.trial_history.iter().any(|finished| finished.id == id) {
            for leftover in [ORIGIN_ZIP, BASELINE_JSON, SESSION_JSON] {
                let _ = fs::remove_file(entry.path().join(leftover));
            }
        } else {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    let _ = fs::remove_dir(&games_dir); // only when empty
}

/// Whether [`end_trial`] refuses to overwrite files while the game process is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningGuard {
    RefuseIfRunning,
    IgnoreRunning,
}

/// Whether [`settle_on_startup`] also finishes trials marked [`TrialRevert::WhenAppCloses`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleScope {
    GameCloseOnly,
    IncludeAppClose,
}

/// Ends the trial of `game_id`.
///
/// `Revert` puts the saves from before the trial back (the trial's files are first zipped to the
/// safety folder) and restores the sync bookkeeping so the next backup sees "nothing changed".
/// `Keep` turns the current files into the player's saves and snapshots them right away.
pub fn end_trial(
    config: &mut AppConfig,
    game_id: &GameId,
    end: TrialEnd,
    running_guard: RunningGuard,
    remote: RemoteMode,
) -> Result<TrialEndReport> {
    let running = match running_guard {
        RunningGuard::RefuseIfRunning => running_ids(config),
        RunningGuard::IgnoreRunning => BTreeSet::new(),
    };
    end_trial_with_running(config, game_id, end, running_guard, remote, &running)
}

fn end_trial_with_running(
    config: &mut AppConfig,
    game_id: &GameId,
    end: TrialEnd,
    running_guard: RunningGuard,
    remote: RemoteMode,
    running: &BTreeSet<GameId>,
) -> Result<TrialEndReport> {
    let idx = game_index(config, game_id)?;
    let mut game = config.games[idx].clone();
    let mut trial = game
        .trial
        .clone()
        .context("That game is not in a temporary trial.")?;
    if running_guard == RunningGuard::RefuseIfRunning && running.contains(game_id) {
        bail!("Close {} first.", game.name);
    }
    sweep_ended_trials_of(config, &game);
    let dir = trial_dir(config, &game, &trial.id);
    // The trial stops being the one on record; whatever fails below, the config still says it
    // is active until the caller saves it otherwise.
    forget_session(&dir)?;
    let mut report = TrialEndReport::default();
    let reason = match end {
        TrialEnd::Revert => "reverted",
        TrialEnd::Keep => "kept",
    };
    if let Err(err) = checkpoint_inner(config, &game, &mut trial, reason) {
        report
            .notes
            .push(format!("The change log could not be completed: {err:#}"));
    }

    match end {
        TrialEnd::Revert => {
            let running_games = match running_guard {
                RunningGuard::RefuseIfRunning => RunningGames::Known(running),
                RunningGuard::IgnoreRunning => RunningGames::CheckedByCaller,
            };
            let ended = EndingTrial {
                game: &mut game,
                trial: &trial,
                dir: &dir,
            };
            report.files = ended.revert(config, running_games)?;
            config.games[idx] = game;
        }
        TrialEnd::Keep => {
            finish_history(&mut game, &trial, "kept");
            game.trial = None;
            game.last_sync_status = Some("Kept the saves from the trial".to_string());
            config.games[idx] = game;
            report.kept = true;
            snapshot_kept_trial(config, game_id, &trial, remote)?;
        }
    }
    Ok(report)
}

/// A trial that is being reverted, and the game it belongs to.
struct EndingTrial<'a> {
    game: &'a mut GameEntry,
    trial: &'a TrialSession,
    dir: &'a Path,
}

impl EndingTrial<'_> {
    /// Makes every captured root equal to the saves in `origin.zip` (a root that had no files
    /// is emptied).
    fn put_back_origin(
        &self,
        config: &AppConfig,
        running: RunningGames<'_>,
    ) -> Result<usize> {
        let zip = self.dir.join(ORIGIN_ZIP);
        let tmp = TempDir::new()?;
        if zip.is_file() {
            extract_zip(&zip, tmp.path(), ArchiveTrust::of(config, &zip))?;
        } else if self.trial.origin_files > 0 {
            bail!(
                "The backup of the saves from before the trial ({}) is missing, so nothing was changed.",
                zip.display()
            );
        }
        let captured = captured_root_ids(self.trial, &zip);
        let contents = contents_before_trial(self.game, captured.as_ref(), tmp.path())?;
        let report = LiveOverwrite::of(self.game)
            .because(OverwriteReason::TrialEnd)
            .while_running(running)
            .during_trial(TrialRule::AllowWhileActive)
            .put_in_place(config, &contents)?;
        Ok(report.files_in_place)
    }

    /// Puts the saves from before back and moves the bookkeeping to match.
    fn revert(self, config: &AppConfig, running: RunningGames<'_>) -> Result<usize> {
        let files = self.put_back_origin(config, running)?;
        // The restored files have new modification times; the repository copy is exactly
        // what it was, so only the live side of the bookkeeping moves.
        let fingerprint = live_state(config, self.game).fingerprint;
        self.game.sync_state = GameSyncState {
            live_fingerprint: Some(fingerprint),
            ..self.game.sync_state.clone()
        };
        self.game.last_sync_status =
            Some("Reverted to the saves from before the trial".to_string());
        finish_history(self.game, self.trial, "reverted");
        self.game.trial = None;
        Ok(files)
    }
}

/// Makes the files of a kept trial the newest snapshot.
fn snapshot_kept_trial(
    config: &mut AppConfig,
    game_id: &GameId,
    trial: &TrialSession,
    remote: RemoteMode,
) -> Result<()> {
    sync_games(
        config,
        std::slice::from_ref(game_id),
        SyncOptions {
            remote,
            on_conflict: ConflictOverride::KeepLocal,
            subject_override: Some(format!("Kept trial of {}", trial.source_label)),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// Finishes trials that should already be over: SaveVault was closed (or crashed) since they
/// began, or their game closed while SaveVault was off.
///
/// Use [`SettleScope::GameCloseOnly`] when another SaveVault window is open (it may still be
/// the one a "when SaveVault closes" trial belongs to). Games in `running` are left alone.
pub fn settle_on_startup(
    config: &mut AppConfig,
    running: &BTreeSet<GameId>,
    scope: SettleScope,
) -> Vec<(GameId, Result<TrialEndReport>)> {
    let include_app_mode = scope == SettleScope::IncludeAppClose;
    let due: Vec<GameId> = config
        .games
        .iter()
        .filter_map(|g| g.trial.as_ref().map(|t| (g, t)))
        .filter(|(g, t)| {
            if running.contains(&g.id) {
                return false;
            }
            match t.revert {
                TrialRevert::Manual => false,
                TrialRevert::WhenGameCloses => t.game_ran,
                TrialRevert::WhenAppCloses => t.deferred || include_app_mode,
            }
        })
        .map(|(g, _)| g.id.clone())
        .collect();
    due.into_iter()
        .map(|id| {
            let result = end_trial_with_running(
                config,
                &id,
                TrialEnd::Revert,
                RunningGuard::IgnoreRunning,
                RemoteMode::LocalOnly,
                running,
            );
            (id, result)
        })
        .collect()
}

// ---- After a trial --------------------------------------------------------------------

/// Puts the files of checkpoint `n` of a finished trial back into the game's folders (the
/// current files are zipped to the safety folder first). The next backup snapshots them.
pub fn apply_checkpoint(
    config: &mut AppConfig,
    game_id: &GameId,
    trial_id: &str,
    n: u32,
) -> Result<usize> {
    let idx = game_index(config, game_id)?;
    let game = config.games[idx].clone();
    ensure_not_in_trial(&game)?;
    if is_running(config, game_id) {
        bail!("Close {} first.", game.name);
    }
    let zip = checkpoint_zip(&trial_dir(config, &game, trial_id), n);
    if !zip.is_file() {
        bail!("That checkpoint has no saved files.");
    }
    let tmp = TempDir::new()?;
    extract_zip(&zip, tmp.path(), ArchiveTrust::of(config, &zip))?;
    let contents = game
        .active_roots()
        .into_iter()
        .filter(|root| tmp.path().join(&root.id).is_dir())
        .map(|root| {
            let folder = tmp.path().join(&root.id);
            RootContent::from_loose_files(&root, &folder, Leftovers::Remove)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let files = LiveOverwrite::of(&game)
        .because(OverwriteReason::TrialResult)
        .while_running(RunningGames::Known(&running_ids(config)))
        .put_in_place(config, &contents)?
        .files_in_place;
    config.games[idx].last_sync_status =
        Some("Put back the result of a trial".to_string());
    Ok(files)
}

/// Saves checkpoint `n` of a finished trial as a new profile and switches to it.
pub fn checkpoint_to_new_profile(
    config: &mut AppConfig,
    game_id: &GameId,
    trial_id: &str,
    n: u32,
    name: &str,
    remote: RemoteMode,
) -> Result<usize> {
    let idx = game_index(config, game_id)?;
    ensure_not_in_trial(&config.games[idx])?;
    let source_label = config.games[idx]
        .trial_history
        .iter()
        .find(|t| t.id == trial_id)
        .map(|t| t.source_label.clone())
        .unwrap_or_default();
    if !checkpoint_has_files(config, &config.games[idx].clone(), trial_id, n) {
        bail!("That checkpoint has no saved files.");
    }
    let profile = create_profile(
        config,
        game_id,
        name,
        &format!("Result of a trial of {source_label}"),
        ProfileStart::Empty,
    )?;
    let running = running_ids(config);
    switch_profile(
        config,
        game_id,
        &profile,
        remote,
        RunningGames::Known(&running),
    )?;
    let files = apply_checkpoint(config, game_id, trial_id, n)?;
    sync_games(
        config,
        std::slice::from_ref(game_id),
        SyncOptions {
            remote,
            on_conflict: ConflictOverride::KeepLocal,
            subject_override: Some(format!(
                "Trial result saved as profile \"{}\"",
                name.trim()
            )),
            cross_provider: CrossProvider::Skip,
            ..Default::default()
        },
    )?;
    Ok(files)
}

/// Deletes a finished trial and its files.
pub fn delete_finished_trial(
    config: &mut AppConfig,
    game_id: &GameId,
    trial_id: &str,
) -> Result<()> {
    let idx = game_index(config, game_id)?;
    let game = config.games[idx].clone();
    let _ = fs::remove_dir_all(trial_dir(config, &game, trial_id));
    config.games[idx].trial_history.retain(|t| t.id != trial_id);
    Ok(())
}

/// Deletes every finished trial and its local folder for `game_id`. Refuses if a trial is active.
pub fn delete_all_trials_for_game(
    config: &mut AppConfig,
    game_id: &GameId,
) -> Result<usize> {
    let idx = game_index(config, game_id)?;
    let game = config.games[idx].clone();
    ensure_not_in_trial(&game)?;
    let dir = game_trials_dir(config, &game);
    if dir.exists() {
        fs::remove_dir_all(&dir).with_context(|| {
            format!("Failed to remove trial folder {}", dir.display())
        })?;
    }
    let cleared = config.games[idx].trial_history.len();
    config.games[idx].trial_history.clear();
    Ok(cleared)
}

/// Brings back a trial whose record reached the disk but whose config never did: SaveVault
/// stopped between putting the snapshot in place and saving the config, and the next backup
/// would have uploaded the older save as the current one. Games whose overwrite was put back
/// (`rolled_back`) never really began a trial. Then the leftovers of trials that are over are
/// removed.
pub fn adopt_unrecorded_trials(
    config: &mut AppConfig,
    rolled_back: &BTreeSet<GameId>,
    report: &mut RecoveryReport,
) {
    for idx in 0..config.games.len() {
        let game = config.games[idx].clone();
        if game.trial.is_some() || rolled_back.contains(&game.id) {
            continue;
        }
        let Some(session) = newest_unrecorded_session(config, &game) else {
            continue;
        };
        let slot = &mut config.games[idx];
        slot.last_sync_status = Some(format!(
            "Trial: using {} (reverts {})",
            session.source_label,
            session.revert.display_name()
        ));
        report.notices.push(RecoveryNotice {
            game: game.name.clone(),
            outcome: RecoveryOutcome::TrialRestored,
            message: format!(
                "A temporary trial of {} had been started but was never recorded, because SaveVault stopped. It is active again: revert it or keep it.",
                game.name
            ),
        });
        report.config_changed = true;
        slot.trial = Some(session);
    }
    sweep_ended_trials(config);
}

/// True when some game has a trial on disk that its config does not list.
pub fn has_unrecorded_trial(config: &AppConfig) -> bool {
    config.games.iter().any(|game| {
        game.trial.is_none() && newest_unrecorded_session(config, game).is_some()
    })
}

fn newest_unrecorded_session(
    config: &AppConfig,
    game: &GameEntry,
) -> Option<TrialSession> {
    fs::read_dir(game_trials_dir(config, game))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let raw = fs::read(entry.path().join(SESSION_JSON)).ok()?;
            let session: TrialSession = serde_json::from_slice(&raw).ok()?;
            (entry.file_name().to_string_lossy() == session.id).then_some(session)
        })
        .max_by_key(|session| session.started_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Provider;
    use tempfile::TempDir;

    #[test]
    fn end_trial_refuses_running_game_under_refuse_if_running_guard() {
        let tmp = TempDir::new().unwrap();
        let mut cfg = crate::config::default_config();
        cfg.local_repo_path = tmp.path().join("repo");
        let id = GameId::new("steam:running_game");
        cfg.games.push(GameEntry {
            id: id.clone(),
            name: "Running Game".to_string(),
            game_slug: "running_game".to_string(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("saves"),
            trial: Some(TrialSession {
                id: "t1".into(),
                started_at: Utc::now(),
                source_commit: "abc".into(),
                source_label: "snap".into(),
                revert: TrialRevert::Manual,
                track_changes: false,
                game_ran: false,
                deferred: false,
                baseline_fingerprint: String::new(),
                origin_files: 1,
                origin_roots: None,
                checkpoints: Vec::new(),
            }),
            ..Default::default()
        });
        let running: BTreeSet<GameId> = [id.clone()].into();
        let err = end_trial_with_running(
            &mut cfg,
            &id,
            TrialEnd::Revert,
            RunningGuard::RefuseIfRunning,
            RemoteMode::LocalOnly,
            &running,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Close Running Game first"), "{err}");
    }

    fn config_with_two_saves(tmp: &Path) -> (AppConfig, PathBuf, Revision) {
        let mut cfg = crate::config::default_config();
        cfg.local_repo_path = tmp.join("data/repo");
        let saves = tmp.join("saves");
        cfg.games.push(GameEntry {
            id: GameId::new("steam:g"),
            name: "G".into(),
            game_slug: "g".into(),
            provider: Provider::Steam,
            save_dir: saves.clone(),
            enabled: true,
            ..Default::default()
        });
        let id = GameId::new("steam:g");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot.sav"), "v1").unwrap();
        sync_games(&mut cfg, std::slice::from_ref(&id), SyncOptions::default())
            .unwrap();
        let first = crate::sync_engine::list_snapshots(&cfg, &id, "", 5).unwrap()[0]
            .commit_hash
            .clone();
        fs::write(saves.join("slot.sav"), "v2 unsaved").unwrap();
        (cfg, saves, Revision::new(first))
    }

    fn manual_trial() -> TrialOptions {
        TrialOptions {
            revert: TrialRevert::Manual,
            track_changes: true,
            source_label: "v1".into(),
        }
    }

    #[test]
    fn a_trial_whose_baseline_cannot_be_recorded_puts_the_saves_back_and_is_not_recorded()
     {
        let tmp = TempDir::new().unwrap();
        let (mut cfg, saves, first) = config_with_two_saves(tmp.path());
        let id = GameId::new("steam:g");
        let disk_full: &RecordBaseline<'_> = &|_, _, _, _| bail!("the disk is full");

        let result = start_trial_with(&mut cfg, &id, &first, manual_trial(), disk_full);

        let message = format!("{:#}", result.unwrap_err());
        assert!(message.contains("put back as they were"), "{message}");
        assert_eq!(
            fs::read_to_string(saves.join("slot.sav")).unwrap(),
            "v2 unsaved"
        );
        assert!(cfg.games[0].trial.is_none(), "no trial is on record");
        assert!(!trials_root(&cfg).join("steam_g").exists());
        assert!(crate::overwrite::pending_journals(&cfg).is_empty());
    }

    #[test]
    fn the_trial_is_on_record_before_the_first_file_changes() {
        let tmp = TempDir::new().unwrap();
        let (mut cfg, saves, first) = config_with_two_saves(tmp.path());
        let id = GameId::new("steam:g");
        let looking_in_between: &RecordBaseline<'_> = &|_, _, dir, _| {
            // The snapshot is in place and the trial's record is already on disk.
            let recorded = fs::read_to_string(dir.join(SESSION_JSON))?;
            assert!(recorded.contains("\"source_label\": \"v1\""), "{recorded}");
            assert_eq!(fs::read_to_string(saves.join("slot.sav"))?, "v1");
            Ok("fingerprint".to_string())
        };

        start_trial_with(&mut cfg, &id, &first, manual_trial(), looking_in_between)
            .unwrap();

        let trial = cfg.games[0].trial.as_ref().unwrap();
        assert_eq!(trial.baseline_fingerprint, "fingerprint");
        assert_eq!(
            trial.origin_roots.as_deref(),
            Some(&["saves".to_string()][..])
        );
    }
}
