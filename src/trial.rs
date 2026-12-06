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
use crate::git_ops::Revision;
use crate::models::{
    AppConfig, CommitInfo, FinishedTrial, GameEntry, GameId, GameSyncState,
    PRIMARY_ROOT_ID, RemoteMode, SaveRoot, TrialCheckpoint, TrialRevert, TrialSession,
};
use crate::profiles::{ProfileStart, create_profile, switch_profile};
use crate::safety::{
    BackupInfo, create_safety_backup, extract_zip_safely, write_roots_zip,
};
use crate::sync_engine::{
    ConflictOverride, CrossProvider, SyncOptions, collect_root_files,
    extract_profile_at, live_state, restore_root_from, sync_games,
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
        for rel in collect_root_files(
            &root,
            &game.exclude_globs,
            &config.global_exclude_globs,
        )? {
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

/// Makes every active root equal to the saves in `origin.zip` (a root that had no files is
/// emptied).
fn put_back_origin(
    config: &AppConfig,
    game: &GameEntry,
    trial: &TrialSession,
    dir: &Path,
) -> Result<usize> {
    let zip = dir.join(ORIGIN_ZIP);
    let tmp = TempDir::new()?;
    if zip.is_file() {
        extract_zip_safely(&zip, tmp.path())?;
    } else if trial.origin_files > 0 {
        bail!(
            "The backup of the saves from before the trial ({}) is missing, so nothing was changed.",
            zip.display()
        );
    }
    let mut files = 0usize;
    for root in game.active_roots() {
        let src = tmp.path().join(&root.id);
        fs::create_dir_all(&src)?;
        files += restore_root_from(config, game, &root, &src)?;
    }
    Ok(files)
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

/// Puts the saves of `commit` into the game's folders for a while. The saves that are live
/// now are backed up first (a normal snapshot, plus a private zip used to revert).
/// Returns the number of files put in place.
pub fn start_trial(
    config: &mut AppConfig,
    game_id: &GameId,
    commit: &Revision,
    opts: TrialOptions,
) -> Result<usize> {
    let idx = game_index(config, game_id)?;
    let game = config.games[idx].clone();
    ensure_not_in_trial(&game)?;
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
    if is_running(config, game_id) {
        bail!("Close {} before trying another save.", game.name);
    }

    let (_extracted_tmp, extracted) =
        extract_profile_at(config, &game, &game.active_profile, commit.as_str())?;
    if extracted.is_empty() {
        bail!("That snapshot has no files for {}.", game.name);
    }

    // 1. What is live now becomes the most recent save, so reverting loses nothing.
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
            && (reason.needs_attention()
                || *reason == crate::sync_engine::SkipReason::GameRunning)
    }) {
        bail!("Your current saves could not be backed up first: {reason}.");
    }
    if outcome.conflicts.iter().any(|id| id == game_id) {
        bail!(
            "Resolve the pending save conflict for {} before trying another save.",
            game.name
        );
    }
    let game = config.games[idx].clone();

    // 2. A private copy of the live files (the safety backup folder is pruned, this is not).
    prepare_live(&game);
    let base_id = Utc::now().format("%Y%m%d-%H%M%S%3f").to_string();
    let mut id = base_id.clone();
    let mut suffix = 2u32;
    while trial_dir(config, &game, &id).exists() {
        id = format!("{base_id}-{suffix}");
        suffix += 1;
    }
    let dir = trial_dir(config, &game, &id);
    fs::create_dir_all(&dir)?;
    let origin_files = write_roots_zip(
        &dir.join(ORIGIN_ZIP),
        &existing_roots(&game),
        &game.exclude_globs,
        &config.global_exclude_globs,
        &backup_info(config, &game, "before temporary trial"),
    )
    .inspect_err(|_| {
        let _ = fs::remove_dir_all(&dir);
    })?;

    // 3. Put the snapshot in place; on failure put the original back.
    let mut restored = 0usize;
    let mut apply_error = None;
    for (root, src) in &extracted {
        match restore_root_from(config, &game, root, src) {
            Ok(n) => restored += n,
            Err(err) => {
                apply_error = Some(err);
                break;
            }
        }
    }
    let provisional = TrialSession {
        id: id.clone(),
        started_at: Utc::now(),
        source_commit: commit.as_str().to_string(),
        source_label: opts.source_label.clone(),
        revert: opts.revert,
        track_changes: opts.track_changes,
        game_ran: false,
        deferred: false,
        baseline_fingerprint: String::new(),
        origin_files,
        checkpoints: Vec::new(),
    };
    if let Some(err) = apply_error {
        let undone = put_back_origin(config, &game, &provisional, &dir);
        let _ = fs::remove_dir_all(&dir);
        return Err(match undone {
            Ok(_) => err.context("Could not put that save in place; your saves were put back as they were"),
            Err(undo) => err.context(format!("Could not put that save in place, and putting yours back failed: {undo:#}")),
        });
    }

    // 4. Baseline for change tracking and for the "changed since the trial began" indicator.
    prepare_live(&game);
    if opts.track_changes {
        let baseline = hash_live(config, &game)?;
        fs::write(dir.join(BASELINE_JSON), serde_json::to_string(&baseline)?)?;
    }
    let mut trial = provisional;
    trial.baseline_fingerprint = live_state(config, &game).fingerprint;

    let slot = &mut config.games[idx];
    slot.last_sync_status = Some(format!(
        "Trial: using {} (reverts {})",
        trial.source_label,
        trial.revert.display_name()
    ));
    slot.trial = Some(trial);
    Ok(restored)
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
pub fn changed_since_start(trial: &TrialSession, live_fingerprint: &str) -> bool {
    trial.baseline_fingerprint != live_fingerprint
}

// ---- End ------------------------------------------------------------------------------

fn finish_history(
    config: &AppConfig,
    game: &mut GameEntry,
    trial: &TrialSession,
    outcome: &str,
) {
    let dir = trial_dir(config, game, &trial.id);
    let _ = fs::remove_file(dir.join(ORIGIN_ZIP));
    let _ = fs::remove_file(dir.join(BASELINE_JSON));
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
        while game.trial_history.len() > MAX_FINISHED_TRIALS {
            if let Some(old) = game.trial_history.pop() {
                let _ = fs::remove_dir_all(trial_dir(config, game, &old.id));
            }
        }
    } else {
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir(game_trials_dir(config, game)); // only when empty
    }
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
            create_safety_backup(config, &game, "before reverting trial")?;
            let dir = trial_dir(config, &game, &trial.id);
            report.files = put_back_origin(config, &game, &trial, &dir)?;
            // The restored files have new modification times; the repository copy is exactly
            // what it was, so only the live side of the bookkeeping moves.
            let fingerprint = live_state(config, &game).fingerprint;
            game.sync_state = GameSyncState {
                live_fingerprint: Some(fingerprint),
                ..game.sync_state.clone()
            };
            game.last_sync_status =
                Some("Reverted to the saves from before the trial".to_string());
            finish_history(config, &mut game, &trial, "reverted");
            game.trial = None;
            config.games[idx] = game;
        }
        TrialEnd::Keep => {
            finish_history(config, &mut game, &trial, "kept");
            game.trial = None;
            game.last_sync_status = Some("Kept the saves from the trial".to_string());
            config.games[idx] = game;
            report.kept = true;
            sync_games(
                config,
                std::slice::from_ref(game_id),
                SyncOptions {
                    remote,
                    on_conflict: ConflictOverride::KeepLocal,
                    subject_override: Some(format!(
                        "Kept trial of {}",
                        trial.source_label
                    )),
                    ..Default::default()
                },
            )?;
        }
    }
    Ok(report)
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
    extract_zip_safely(&zip, tmp.path())?;
    create_safety_backup(config, &game, "before putting back a trial result")?;
    let mut files = 0usize;
    for root in game.active_roots() {
        let src = tmp.path().join(&root.id);
        if src.is_dir() {
            files += restore_root_from(config, &game, &root, &src)?;
        }
    }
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
    switch_profile(config, game_id, &profile, remote)?;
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
}
