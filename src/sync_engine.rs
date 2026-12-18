//! Sync engine.
//!
//! The local git repository is a *mirror*: for every tracked game it holds a copy of the
//! live save files of each profile. A sync pass compares three things per game — the live
//! files, the mirror, and what both looked like after the previous pass — and then either
//! uploads (live → mirror → commit → push), downloads (mirror → live, after a safety
//! backup), does nothing, or reports a conflict. Nothing here ever deletes live saves without
//! first zipping them into the safety folder.

use crate::auth::{RepoEnsureResult, ensure_remote_repo_exists, remote_url_for_auth};
use crate::chunker::{
    ChunkManifest, LargeFilePolicy, Oversized, copy_or_split_file, normalize_rel_path,
    sha256_file, to_hex, validate_manifest_file_name,
};
use crate::detect::mods::scan_mod_fingerprint;
use crate::game_version::{
    SaveEvidence, VersionChange, attribute_live_saves, hashes_match,
    observe_installed_version_with_roots, pin_version_checkpoints, provider_roots_for,
    version_mismatch,
};
use crate::git_ops::{
    HistoryRewriteReport, HistoryScope, IntegrationKind, IntegrationOutcome,
    PROFILES_DIR, ROOTS_DIR, Revision, SNAPSHOT_META_FILE, TreeScope,
    commit_all_if_changed, compact_history, delete_snapshot_from_history,
    discard_uncommitted_under, extract_label_from_commit_message, extract_path_at,
    fetch_remote_with_url, git_command, has_origin_remote, head_commit,
    init_or_open_local_repo, integrate_remote, is_non_fast_forward_error,
    list_commits_for_path, list_commits_for_paths, list_tree, purge_path_from_history,
    push_to_remote_with_url, read_blobs_at, read_file_at, resolve_commit,
};
use crate::live_files::{UnreadablePath, gather_live_files};
use crate::models::GameId;
use crate::models::{
    AppConfig, CATALOG_VERSION, CatalogRoot, CommitInfo, ConflictInfo, ConflictPolicy,
    DetectionInfo, DetectionSource, GameEntry, GameVersion, LargeFileWarning, LogLevel,
    ModFingerprint, PRIMARY_ROOT_ID, Provider, RemoteMode, RepoGameCatalogEntry,
    RepoLayout, RepoMetadataManifest, RootKind, SaveRoot, SaveStateLabel, StoreState,
    SyncRate, VersionCheckpoint, VersionTracking,
};
use crate::overwrite::{
    InterruptedRule, Leftovers, LiveOverwrite, OverwriteError, OverwriteReason,
    OverwriteRefused, RootContent, RunningGames, StoredFile, StoredSource,
    gather_stored_files, is_restorable_name,
};
use crate::pattern::PathFilter;
use crate::safety::{delete_all_safety_backups, list_safety_backups};
use crate::tombstones::{Removed, Tombstone, game_is_removed, is_removed};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::SystemTime;
use tempfile::TempDir;
use walkdir::WalkDir;

/// Metadata filename stored at the root of the save repository for system reset re-instatement and labels.
pub const REPO_METADATA_FILE: &str = "sgm_repo_metadata.json";
const EMPTY_DIGEST: &str = "empty";

/// Summary of a synchronization run.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SyncOutcome {
    /// Games that were examined and are now in sync (uploaded, downloaded, or already equal).
    pub synced_games: usize,
    pub committed_sha: Option<String>,
    pub pushed_to_remote: bool,
    pub push_error: Option<String>,
    pub cross_provider_synced: Vec<String>,
    pub warnings: Vec<LargeFileWarning>,
    pub notes: Vec<String>,
    /// Ids of games whose live saves were copied into the repository.
    pub uploaded: Vec<GameId>,
    /// Ids of games whose live saves were replaced by newer saves from the repository.
    pub downloaded: Vec<GameId>,
    /// Ids of games that needed nothing.
    pub unchanged: Vec<GameId>,
    /// Ids of games where both sides changed and the user has to choose.
    pub conflicts: Vec<GameId>,
    /// `(game id, reason)` for games that were left out of this pass.
    pub skipped: Vec<(GameId, SkipReason)>,
    /// Games skipped before execution because `OnError` stopped the batch early.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_attempted: Vec<GameId>,
    /// Games that appeared from the cloud catalog during this pass.
    pub adopted_from_cloud: Vec<GameId>,
    /// The GitHub repository (`owner/name`) that was not uploaded to because it is public and
    /// the player did not confirm that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_repository: Option<String>,
    /// The pass was stopped on request (Ctrl-C) before it reached every game; what was done
    /// is saved and committed, and nothing was uploaded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
}

/// Why a game was left out of a sync pass. Serializes as its message, as before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    NotLocatedHere,
    GameRunning,
    SaveFolderIsInstallFolder,
    LocationUnavailable,
    NoSavesYet,
    RemovedFromCloud,
    StoreTurnedOff(Provider),
    /// The user switched off every save folder of the game (for example every Steam account).
    AllFoldersOff,
    SaveFailed(String),
    RestoreFailed(String),
    /// The files that newer saves would replace could not be backed up first, so nothing was
    /// changed.
    BackupFailed(String),
    /// A restore of this game was interrupted and could not be undone; its backups wait until
    /// the user restores a snapshot.
    RestoreInterrupted(String),
    /// The game is temporarily using an older save (see `trial`); nothing is backed up or
    /// replaced until that ends.
    TrialActive,
}

impl SkipReason {
    /// Failures the user has to look at (exit code 3 on the command line); the others resolve
    /// themselves or are expected.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self,
            SkipReason::SaveFailed(_)
                | SkipReason::RestoreFailed(_)
                | SkipReason::BackupFailed(_)
                | SkipReason::RestoreInterrupted(_)
        )
    }

    /// What a refused or failed overwrite of a game's saves means for that game.
    pub fn from_overwrite_error(err: &OverwriteError) -> SkipReason {
        match err {
            OverwriteError::Refused(refused) => SkipReason::from(refused),
            other => SkipReason::RestoreFailed(other.to_string()),
        }
    }
}

impl From<&OverwriteRefused> for SkipReason {
    fn from(refused: &OverwriteRefused) -> Self {
        match refused {
            OverwriteRefused::NotLocatedHere { .. } => SkipReason::NotLocatedHere,
            OverwriteRefused::GameRunning { .. } => SkipReason::GameRunning,
            OverwriteRefused::TrialActive { .. } => SkipReason::TrialActive,
            OverwriteRefused::LocationUnavailable { .. } => {
                SkipReason::LocationUnavailable
            }
            OverwriteRefused::BackupFailed { .. } => {
                SkipReason::BackupFailed(refused.to_string())
            }
            OverwriteRefused::RestoreInterrupted { message, .. } => {
                SkipReason::RestoreInterrupted(message.clone())
            }
        }
    }
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SkipReason::NotLocatedHere => {
                f.write_str("no save location on this PC yet")
            }
            SkipReason::GameRunning => f.write_str("game is running"),
            SkipReason::SaveFolderIsInstallFolder => {
                f.write_str("save folder is the install folder")
            }
            SkipReason::LocationUnavailable => {
                f.write_str("drive or folder not available")
            }
            SkipReason::NoSavesYet => f.write_str("no saves yet"),
            SkipReason::RemovedFromCloud => f.write_str("removed from the cloud"),
            SkipReason::AllFoldersOff => {
                f.write_str("every save folder is switched off")
            }
            SkipReason::StoreTurnedOff(provider) => {
                write!(
                    f,
                    "paused: {} is turned off in Settings",
                    provider.display_name()
                )
            }
            SkipReason::TrialActive => f.write_str(
                "temporarily using an older save; backups resume when the trial ends",
            ),
            SkipReason::SaveFailed(err) => write!(f, "could not be saved: {err}"),
            SkipReason::BackupFailed(why) => f.write_str(why),
            SkipReason::RestoreInterrupted(why) => f.write_str(why),
            SkipReason::RestoreFailed(err) => write!(
                f,
                "newer saves could not be restored here: {err}. Your previous files are in the safety backups folder if one was made"
            ),
        }
    }
}

impl serde::Serialize for SkipReason {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Summary of removing a tracked game from configuration (and optionally from the Git repository).
#[derive(Debug, Clone, Default)]
pub struct RemoveGameOutcome {
    pub game_id: GameId,
    pub game_name: String,
    pub repo_subpath: PathBuf,
    pub removed_from_git: bool,
    pub committed_sha: Option<String>,
    pub pushed_to_remote: bool,
    pub push_error: Option<String>,
}

// ---- Repository layout ----------------------------------------------------------------

pub fn repo_subpath_for_game(game: &GameEntry, layout: RepoLayout) -> PathBuf {
    match layout {
        RepoLayout::FolderPerProvider => {
            PathBuf::from(game.provider.slug()).join(&game.game_slug)
        }
        RepoLayout::FolderPerGame => PathBuf::from(&game.game_slug),
    }
}

/// Repository folder of one profile ("" = main profile, which lives at the game folder itself).
pub fn profile_base_dir(
    game: &GameEntry,
    layout: RepoLayout,
    profile_id: &str,
) -> PathBuf {
    let game_dir = repo_subpath_for_game(game, layout);
    if profile_id.is_empty() {
        game_dir
    } else {
        game_dir.join(PROFILES_DIR).join(profile_id)
    }
}

/// Repository folder that mirrors `root` for `profile_id`.
pub fn root_repo_dir(
    game: &GameEntry,
    layout: RepoLayout,
    profile_id: &str,
    root: &SaveRoot,
) -> PathBuf {
    let base = if root.shared_across_profiles {
        repo_subpath_for_game(game, layout)
    } else {
        profile_base_dir(game, layout, profile_id)
    };
    if root.id == PRIMARY_ROOT_ID {
        base
    } else {
        base.join(ROOTS_DIR).join(&root.id)
    }
}

/// Git pathspecs selecting the history of one profile.
pub fn profile_pathspecs(
    game: &GameEntry,
    layout: RepoLayout,
    profile_id: &str,
) -> Vec<PathBuf> {
    let game_dir = repo_subpath_for_game(game, layout);
    if profile_id.is_empty() {
        vec![
            game_dir.clone(),
            PathBuf::from(format!(
                ":(exclude){}/{PROFILES_DIR}",
                normalize_rel_path(&game_dir)
            )),
        ]
    } else {
        vec![game_dir.join(PROFILES_DIR).join(profile_id)]
    }
}

fn is_reserved_name(name: &str) -> bool {
    name == PROFILES_DIR || name == ROOTS_DIR || name == SNAPSHOT_META_FILE
}

fn first_component_reserved(rel: &Path) -> bool {
    rel.components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .is_some_and(is_reserved_name)
}

// ---- File collection ------------------------------------------------------------------

/// Lists all relative file paths (forward-slash normalized) inside `save_dir`.
pub fn list_all_save_files(save_dir: &Path) -> Vec<String> {
    if !save_dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(save_dir)
        .follow_links(true)
        .into_iter()
        .filter_entry(|e| e.file_name().to_str() != Some(".git"))
        .filter_map(|e| e.ok())
    {
        if entry.file_type().is_file()
            && let Ok(rel) = entry.path().strip_prefix(save_dir)
        {
            files.push(normalize_rel_path(rel));
        }
    }
    files.sort();
    files
}

/// The include / exclude rules of one save root: its own, the game's, the global ones, and the
/// files that are never save data.
pub fn root_filter_from(
    root: &SaveRoot,
    game_excludes: &[String],
    global_excludes: &[String],
) -> PathFilter {
    let mut excludes: Vec<&str> = root.exclude.iter().map(String::as_str).collect();
    excludes.extend(game_excludes.iter().map(String::as_str));
    excludes.extend(global_excludes.iter().map(String::as_str));
    excludes.extend(crate::pattern::BUILTIN_EXCLUDES);
    PathFilter::new(&root.include, &excludes)
}

/// The relative paths under `root.path` that belong to the backup. Places that could not be
/// read are left out of the list without a word, so use this only for listings that decide
/// nothing about storing or deleting files; those use [`gather_live_files`].
pub fn collect_root_files(
    root: &SaveRoot,
    game_excludes: &[String],
    global_excludes: &[String],
) -> Result<Vec<PathBuf>> {
    let filter = root_filter_from(root, game_excludes, global_excludes);
    Ok(gather_live_files(root, &filter).files)
}

// ---- Scheduling -----------------------------------------------------------------------

/// Returns IDs of all enabled games whose effective sync rate is `SyncRate::OnStartup`.
pub fn games_due_on_startup(config: &AppConfig) -> Vec<GameId> {
    if !config.sync_enabled {
        return Vec::new();
    }
    config
        .games
        .iter()
        .filter(|g| {
            g.enabled
                && g.effective_sync_rate(&config.global_sync_rate)
                    == SyncRate::OnStartup
        })
        .map(|g| g.id.clone())
        .collect()
}

/// Returns IDs of all enabled games on a periodic schedule whose interval has elapsed as of `now`.
pub fn games_due_periodic(config: &AppConfig, now: DateTime<Utc>) -> Vec<GameId> {
    if !config.sync_enabled {
        return Vec::new();
    }
    config
        .games
        .iter()
        .filter(|g| {
            if !g.enabled {
                return false;
            }
            match g.effective_sync_rate(&config.global_sync_rate) {
                SyncRate::EveryMinutes(mins) => match g.last_synced_at {
                    None => true,
                    Some(last) => {
                        now.signed_duration_since(last)
                            >= Duration::minutes(mins.max(1) as i64)
                    }
                },
                SyncRate::OnStartup | SyncRate::Manual => false,
            }
        })
        .map(|g| g.id.clone())
        .collect()
}

// ---- Fingerprints ---------------------------------------------------------------------

/// Which version of the fingerprint recipe [`live_state`] follows. It is part of the hash, so
/// a change to what is counted (here: files an ignore rule used to hide from the snapshot) makes
/// every game's recorded fingerprint differ once. [`LiveState::legacy_fingerprint`] lets a pass
/// tell that apart from the saves really changing.
const FINGERPRINT_FORMAT: u32 = 2;

/// Cheap description of a game's live save files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveState {
    pub fingerprint: String,
    /// What `fingerprint` was before it carried a format version (releases up to 1.0.0-rc.4).
    /// Games last synced by those releases have this recorded.
    pub legacy_fingerprint: String,
    pub files: usize,
    pub bytes: u64,
    pub newest: Option<SystemTime>,
    /// Places that could not be read. The files under them are missing from `files`, so
    /// `files == 0` must not be taken to mean the game has no saves.
    pub unreadable: Vec<UnreadablePath>,
}

impl LiveState {
    /// True when the live files are the ones a sync recorded as `recorded_fingerprint`, whether
    /// it wrote that in the current format or an older one.
    pub fn is_unchanged_since(&self, recorded_fingerprint: &str) -> bool {
        recorded_fingerprint == self.fingerprint
            || recorded_fingerprint == self.legacy_fingerprint
    }

    /// True when `recorded_fingerprint` is in an older format and the live files still match it.
    fn matches_an_older_format(&self, recorded_fingerprint: Option<&str>) -> bool {
        recorded_fingerprint.is_some_and(|recorded| {
            recorded == self.legacy_fingerprint && recorded != self.fingerprint
        })
    }
}

/// The two fingerprints of one pass over the live files, fed the same lines.
struct Fingerprints {
    current: Sha256,
    legacy: Sha256,
}

impl Fingerprints {
    fn begin(config: &AppConfig) -> Self {
        let settings = format!(
            "split={};threshold={};chunk={}\n",
            config.split_large_saves,
            config.lfs_warning_threshold_mb,
            config.chunk_size_mb
        );
        let mut current = Sha256::new();
        current.update(format!("format={FINGERPRINT_FORMAT}\n"));
        let mut legacy = Sha256::new();
        for hasher in [&mut current, &mut legacy] {
            hasher.update(&settings);
        }
        Fingerprints { current, legacy }
    }

    fn add(&mut self, line: &str) {
        self.current.update(line);
        self.legacy.update(line);
    }

    /// Only the current format knows about unreadable places.
    fn add_unreadable(&mut self, root_id: &str, place: &UnreadablePath) {
        self.current.update(format!(
            "unreadable={root_id}|{}\n",
            normalize_rel_path(&place.relative)
        ));
    }
}

/// Stat-based fingerprint of the live files of every active root, combined with the
/// settings that influence how they are mirrored (so changing those forces a re-upload).
pub fn live_state(config: &AppConfig, game: &GameEntry) -> LiveState {
    // Registry saves are noticed here only where that costs nothing (a Wine prefix whose
    // registry files changed on disk); the full export runs right before a snapshot.
    let _ = crate::registry::refresh_export(
        game,
        crate::registry::ExportEffort::OnlyIfCheap,
    );
    let mut fingerprints = Fingerprints::begin(config);
    let mut state = LiveState::default();
    for root in game.active_roots() {
        fingerprints.add(&format!(
            "root={}|{}|{:?}|{:?}|{}\n",
            root.id,
            root.path.display(),
            root.include,
            root.exclude,
            root.shared_across_profiles
        ));
        let live = gather_live_files(&root, &root_filter(config, game, &root));
        for rel in &live.files {
            let Ok(meta) = fs::metadata(root.path.join(rel)) else {
                continue;
            };
            let mtime = meta.modified().ok();
            let nanos = mtime
                .and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            fingerprints.add(&format!(
                "{}\0{}\0{}\n",
                normalize_rel_path(rel),
                meta.len(),
                nanos
            ));
            state.files += 1;
            state.bytes += meta.len();
            if let Some(m) = mtime {
                state.newest = Some(state.newest.map_or(m, |c| c.max(m)));
            }
        }
        for place in &live.unreadable {
            fingerprints.add_unreadable(&root.id, place);
        }
        state.unreadable.extend(live.unreadable);
    }
    state.fingerprint = to_hex(&fingerprints.current.finalize());
    state.legacy_fingerprint = to_hex(&fingerprints.legacy.finalize());
    state
}

/// Repository tree entries (`path -> blob hash`) used to compute mirror digests.
pub type TreeListing = BTreeMap<String, String>;

/// Name of the live file a repository entry belongs to (split files map to their original).
fn original_rel_name(rel: &str) -> &str {
    if let Some(i) = rel.find(".sgm_part.") {
        &rel[..i]
    } else {
        rel.strip_suffix(".sgm_manifest.json").unwrap_or(rel)
    }
}

/// Repository entries of one root that are in scope under `filter` (files that are excluded
/// today but were committed by an older version are ignored).
fn tree_entries_for_root<'a>(
    tree: &'a TreeListing,
    repo_dir: &Path,
    filter: &PathFilter,
) -> Vec<(&'a str, &'a str)> {
    let prefix = format!("{}/", normalize_rel_path(repo_dir));
    tree.range(prefix.clone()..)
        .take_while(|(p, _)| p.starts_with(&prefix))
        .filter_map(|(p, h)| {
            let rel = &p[prefix.len()..];
            let first = rel.split('/').next().unwrap_or("");
            if is_reserved_name(first) || !filter.accepts(original_rel_name(rel)) {
                None
            } else {
                Some((rel, h.as_str()))
            }
        })
        .collect()
}

/// Content digest of the repository copy of `profile_id`, plus its file count.
pub fn mirror_digest(
    tree: &TreeListing,
    config: &AppConfig,
    game: &GameEntry,
    profile_id: &str,
) -> (String, usize) {
    let mut hasher = Sha256::new();
    let mut count = 0usize;
    for root in game.active_roots() {
        let dir = root_repo_dir(game, config.repo_layout(), profile_id, &root);
        let filter = root_filter(config, game, &root);
        for (rel, hash) in tree_entries_for_root(tree, &dir, &filter) {
            hasher.update(format!("{}\0{rel}\0{hash}\n", root.id));
            count += 1;
        }
    }
    if count == 0 {
        (EMPTY_DIGEST.to_string(), 0)
    } else {
        (to_hex(&hasher.finalize()), count)
    }
}

fn current_tree(repo: &Path) -> TreeListing {
    if head_commit(repo).is_none() {
        return TreeListing::new();
    }
    list_tree(repo, "HEAD").into_iter().collect()
}

/// Computes git blob hashes for files without writing them to the object store.
fn hash_objects(repo: &Path, files: &[PathBuf]) -> Result<Vec<String>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut child = git_command()
        .arg("-C")
        .arg(repo)
        .args(["hash-object", "--no-filters", "--stdin-paths"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Failed to run git hash-object")?;
    // Feed the paths from another thread while this one reads the hashes. Writing them all
    // first deadlocks once the list and the answers no longer fit the pipe buffers (around a
    // thousand files): git stops reading because nobody takes its output.
    let mut stdin = child.stdin.take().context("git hash-object has no stdin")?;
    let paths: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
    let writer = std::thread::spawn(move || {
        for path in paths {
            if writeln!(stdin, "{path}").is_err() {
                break;
            }
        }
    });
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        bail!("git hash-object failed");
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .collect())
}

/// True when the live files are byte-for-byte what the repository already holds.
fn live_matches_mirror(
    config: &AppConfig,
    game: &GameEntry,
    tree: &TreeListing,
) -> bool {
    let repo = &config.local_repo_path;
    for root in game.active_roots() {
        let dir =
            root_repo_dir(game, config.repo_layout(), &game.active_profile, &root);
        let filter = root_filter(config, game, &root);
        let mirror: BTreeMap<&str, &str> = tree_entries_for_root(tree, &dir, &filter)
            .into_iter()
            .collect();
        let live = gather_live_files(&root, &filter);
        if !live.is_complete() {
            return false; // what cannot be read cannot be said to match
        }
        let mut expected_mirror_files = 0usize;
        let mut plain: Vec<(String, PathBuf)> = Vec::new();
        for rel in &live.files {
            let rel_str = normalize_rel_path(rel);
            let manifest_rel = format!("{rel_str}.sgm_manifest.json");
            if mirror.contains_key(manifest_rel.as_str()) {
                // Split file: compare against the manifest's whole-file hash.
                let manifest_path = repo.join(&dir).join(&manifest_rel);
                let Some(manifest) = fs::read_to_string(&manifest_path)
                    .ok()
                    .and_then(|raw| serde_json::from_str::<ChunkManifest>(&raw).ok())
                    .filter(|m| {
                        validate_manifest_file_name(&m.original_file_name).is_ok()
                    })
                else {
                    return false;
                };
                if sha256_file(&root.path.join(rel)).ok().as_deref()
                    != Some(manifest.full_sha256.as_str())
                {
                    return false;
                }
                expected_mirror_files += 1 + manifest.chunks.len();
            } else if mirror.contains_key(rel_str.as_str()) {
                plain.push((rel_str, root.path.join(rel)));
                expected_mirror_files += 1;
            } else {
                return false;
            }
        }
        if expected_mirror_files != mirror.len() {
            return false;
        }
        let paths: Vec<PathBuf> = plain.iter().map(|(_, p)| p.clone()).collect();
        let Ok(hashes) = hash_objects(repo, &paths) else {
            return false;
        };
        if hashes.len() != plain.len() {
            return false;
        }
        for ((rel, _), hash) in plain.iter().zip(hashes) {
            if mirror.get(rel.as_str()).copied() != Some(hash.as_str()) {
                return false;
            }
        }
    }
    true
}

/// Whether the place a game's saves belong to exists on this machine right now (the game is
/// installed and its drive is connected), so that creating the save folder there is safe.
pub fn location_available(game: &GameEntry) -> bool {
    if game.is_placeholder() {
        return false;
    }
    if game.active_roots().iter().any(|r| r.path.exists()) {
        return true;
    }
    if game.save_dir.exists() {
        return true;
    }
    if let Some(prefix) = &game.prefix_dir {
        return prefix.exists();
    }
    if let Some(install) = &game.install_dir {
        return install.exists();
    }
    game.save_dir
        .ancestors()
        .skip(1)
        .take(3)
        .any(|a| !a.as_os_str().is_empty() && a.exists())
}

/// Plain-language state of a tracked game, cheap enough to compute for the whole list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameHealth {
    /// Saves match the latest snapshot.
    Protected,
    /// Saves changed since the last snapshot.
    ChangesPending,
    /// Never snapshotted yet.
    NeverBackedUp,
    /// The cloud and this machine disagree; the user has to choose.
    Conflict,
    /// Location is a low-confidence guess.
    NeedsReview,
    /// Location known, no save files yet.
    NoSavesYet,
    /// Known from the cloud catalog but not installed here.
    NotInstalled,
    /// Drive / prefix not present right now.
    Unavailable,
    /// Game is running; snapshot follows when it closes.
    Running,
    /// Tracking switched off by the user.
    Paused,
    /// The game's store is switched off in Settings.
    StorePaused,
    /// An older save is being used temporarily; backups wait until the trial ends.
    Trial,
    /// Some files or folders could not be read, so the backup is missing them. Their last
    /// saved copy was kept.
    Incomplete,
    /// A restore was cut short and could not be undone; the files may be a mix of old and new.
    /// Backups of the game wait until a snapshot is restored.
    RestoreInterrupted,
}

impl GameHealth {
    pub fn label(&self) -> &'static str {
        match self {
            GameHealth::Protected => "Protected",
            GameHealth::ChangesPending => "New progress",
            GameHealth::NeverBackedUp => "Not backed up yet",
            GameHealth::Conflict => "Needs your choice",
            GameHealth::NeedsReview => "Check location",
            GameHealth::NoSavesYet => "No saves yet",
            GameHealth::NotInstalled => "Not installed here",
            GameHealth::Unavailable => "Drive not connected",
            GameHealth::Running => "Playing now",
            GameHealth::Paused => "Paused",
            GameHealth::StorePaused => "Paused (store off)",
            GameHealth::Trial => "Trying an older save",
            GameHealth::Incomplete => "Incomplete",
            GameHealth::RestoreInterrupted => "Restore interrupted",
        }
    }

    pub fn explain(&self) -> &'static str {
        match self {
            GameHealth::Protected => "Your saves match the latest snapshot.",
            GameHealth::ChangesPending => "Saves changed since the last snapshot.",
            GameHealth::NeverBackedUp => "A first snapshot has not been taken yet.",
            GameHealth::Conflict => {
                "This PC and the cloud both have new saves. Pick which to keep."
            }
            GameHealth::NeedsReview => {
                "SaveVault is not sure this is the right folder."
            }
            GameHealth::NoSavesYet => "The game has not written any saves yet.",
            GameHealth::NotInstalled => {
                "Saved on another PC. Install the game here to get the saves."
            }
            GameHealth::Unavailable => {
                "The game's drive or folder is not available right now."
            }
            GameHealth::Running => "A snapshot is taken when you close the game.",
            GameHealth::Paused => "Not being backed up.",
            GameHealth::StorePaused => {
                "Its store is turned off in Settings; not backed up automatically."
            }
            GameHealth::Trial => {
                "An older save is in use temporarily. Backups wait until you revert or keep it."
            }
            GameHealth::Incomplete => {
                "Some files or folders could not be read, so they are not in the backup. The last saved copy of them was kept. Check their permissions."
            }
            GameHealth::RestoreInterrupted => {
                "A restore was cut short and could not be undone, so some files may be old and some new. Restore a snapshot to bring them back in step; backups of this game wait until then."
            }
        }
    }
}

/// Whether the game is running right now (from the process watcher).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    Running,
    NotRunning,
}

impl ProcessState {
    pub fn of(game_id: &GameId, running_ids: &BTreeSet<GameId>) -> Self {
        if running_ids.contains(game_id) {
            ProcessState::Running
        } else {
            ProcessState::NotRunning
        }
    }
}

/// Derives a game's health from the configuration and (optionally) a fresh live state.
/// What `game_health` needs besides the game itself.
#[derive(Debug, Clone, Copy)]
pub struct HealthInputs<'a> {
    pub process: ProcessState,
    pub store: StoreState,
    pub live: Option<&'a LiveState>,
}

pub fn game_health(game: &GameEntry, inputs: HealthInputs<'_>) -> GameHealth {
    let HealthInputs {
        process,
        store,
        live,
    } = inputs;
    if game.trial.is_some() {
        return GameHealth::Trial;
    }
    if game.sync_state.conflict.is_some() {
        return GameHealth::Conflict;
    }
    if game.sync_state.interrupted_restore.is_some() {
        return GameHealth::RestoreInterrupted;
    }
    if game.is_placeholder() {
        return if game
            .detection
            .as_ref()
            .is_some_and(|d| d.source == DetectionSource::Cloud)
        {
            GameHealth::NotInstalled
        } else {
            GameHealth::NoSavesYet
        };
    }
    if process == ProcessState::Running {
        return GameHealth::Running;
    }
    if store == StoreState::Off {
        return GameHealth::StorePaused;
    }
    if !game.save_dir.exists() && !location_available(game) {
        return GameHealth::Unavailable;
    }
    if game.detection.as_ref().is_some_and(|d| {
        d.source != DetectionSource::Manual
            && d.confidence < crate::detect::AUTO_ENABLE_CONFIDENCE
    }) && game.sync_state.mirror_digest.is_none()
    {
        return GameHealth::NeedsReview;
    }
    if !game.enabled {
        return GameHealth::Paused;
    }
    if live.is_some_and(|l| !l.unreadable.is_empty()) {
        return GameHealth::Incomplete;
    }
    match live {
        Some(l) if l.files == 0 => GameHealth::NoSavesYet,
        Some(l) => {
            if game
                .sync_state
                .live_fingerprint
                .as_deref()
                .is_some_and(|recorded| l.is_unchanged_since(recorded))
            {
                GameHealth::Protected
            } else if game.sync_state.live_fingerprint.is_none() {
                // No bookkeeping yet: either never snapshotted, or last handled by an older
                // version (the next check settles it).
                if game.last_synced_at.is_none() {
                    GameHealth::NeverBackedUp
                } else {
                    GameHealth::Protected
                }
            } else {
                GameHealth::ChangesPending
            }
        }
        None => {
            if game.last_synced_at.is_some() {
                GameHealth::Protected
            } else {
                GameHealth::NeverBackedUp
            }
        }
    }
}

// ---- Linked stores --------------------------------------------------------------------

/// What reconciling the copies of one game on different stores needs to know.
struct LinkedStoreContext<'a> {
    /// Copies on these stores neither give nor receive saves in this pass.
    paused_stores: &'a BTreeSet<Provider>,
    running: &'a BTreeSet<GameId>,
}

/// What reconciling did.
#[derive(Debug, Default)]
struct LinkedStoresOutcome {
    /// Display name of the store whose saves were copied to the others.
    copied_from: Option<String>,
    /// Copies that could not be brought in line, each on its own.
    skipped: Vec<(GameId, SkipReason)>,
}

/// Keeps the saves of the same game on several stores equal (when the user asked for that):
/// the copy with the newest save wins and the others are brought in line with it. A copy that
/// is running, paused, in a trial or in conflict neither gives nor receives. One copy that
/// cannot be updated is a skipped game of its own, never a failed pass.
fn reconcile_linked_stores(
    config: &AppConfig,
    game_slug: &str,
    context: &LinkedStoreContext<'_>,
) -> LinkedStoresOutcome {
    let mut outcome = LinkedStoresOutcome::default();
    // A copy that is being tried temporarily must not hand its files to the other stores.
    if config.games.iter().any(|g| {
        g.game_slug == game_slug && g.sync_across_providers && g.trial.is_some()
    }) {
        return outcome;
    }
    let linked = gather_linked_indices(config, game_slug, context);
    if linked.len() < 2 {
        return outcome;
    }
    let snapshots = gather_provider_snapshots(config, &linked);
    let Some(winner) = select_newest_snapshot(&snapshots) else {
        return outcome;
    };
    let source = prepare_cross_provider_source(config, winner);
    for &destination in &linked {
        if destination == source.index {
            continue;
        }
        match bring_copy_in_line(config, &source, destination, context) {
            Ok(CopyResult::Updated) => {
                outcome.copied_from = Some(source.provider_name.clone());
            }
            Ok(CopyResult::AlreadyInLine) => {}
            Err(err) => {
                if let Some(reason) = reason_to_leave_copy(&err) {
                    outcome
                        .skipped
                        .push((config.games[destination].id.clone(), reason));
                }
            }
        }
    }
    outcome
}

/// The skip a failed copy becomes. A copy that is not reachable right now is reported by the
/// pass itself, with the same reason, so it is not listed twice.
fn reason_to_leave_copy(err: &OverwriteError) -> Option<SkipReason> {
    match err {
        OverwriteError::Refused(
            OverwriteRefused::NotLocatedHere { .. }
            | OverwriteRefused::GameRunning { .. }
            | OverwriteRefused::TrialActive { .. }
            | OverwriteRefused::LocationUnavailable { .. }
            | OverwriteRefused::RestoreInterrupted { .. },
        ) => None,
        other => Some(SkipReason::from_overwrite_error(other)),
    }
}

struct ProviderSnapshot {
    index: usize,
    files: Vec<PathBuf>,
    latest_mtime: Option<SystemTime>,
    /// False when part of the folder could not be read: its files would look deleted to the
    /// stores that copy from it.
    complete: bool,
    /// The rules deciding which of its files count.
    filter: PathFilter,
}

/// The provider whose saves win the reconciliation and get copied to the others.
struct CrossProviderSource {
    index: usize,
    root: SaveRoot,
    provider_name: String,
    files: Vec<PathBuf>,
    normalized_files: BTreeSet<String>,
    filter: PathFilter,
}

enum CopyResult {
    Updated,
    AlreadyInLine,
}

/// Copies that take part: enabled, located, on a store that is not paused, not running and
/// not waiting for a decision about a conflict.
fn gather_linked_indices(
    config: &AppConfig,
    game_slug: &str,
    context: &LinkedStoreContext<'_>,
) -> Vec<usize> {
    config
        .games
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            g.enabled
                && g.game_slug == game_slug
                && g.sync_across_providers
                && !g.is_placeholder()
                && g.sync_state.conflict.is_none()
                && !context.running.contains(&g.id)
                && !context.paused_stores.contains(&g.provider)
        })
        .map(|(i, _)| i)
        .collect()
}

fn gather_provider_snapshots(
    config: &AppConfig,
    linked_indices: &[usize],
) -> Vec<ProviderSnapshot> {
    linked_indices
        .iter()
        .map(|&index| {
            let game = &config.games[index];
            let root = game.primary_root();
            let filter = root_filter(config, game, &root);
            let live = gather_live_files(&root, &filter);
            ProviderSnapshot {
                index,
                latest_mtime: gather_latest_mtime(&root.path, &live.files),
                complete: live.is_complete(),
                files: live.files,
                filter,
            }
        })
        .collect()
}

fn gather_latest_mtime(save_dir: &Path, files: &[PathBuf]) -> Option<SystemTime> {
    let mut latest: Option<SystemTime> = None;
    for rel in files {
        if let Ok(meta) = fs::metadata(save_dir.join(rel))
            && let Ok(mtime) = meta.modified()
        {
            latest = Some(match latest {
                Some(cur) if cur >= mtime => cur,
                _ => mtime,
            });
        }
    }
    latest
}

/// Pick the snapshot with existing files and the newest modification timestamp.
fn select_newest_snapshot(snapshots: &[ProviderSnapshot]) -> Option<&ProviderSnapshot> {
    snapshots
        .iter()
        .filter(|s| s.complete && !s.files.is_empty())
        .max_by(|a, b| a.latest_mtime.cmp(&b.latest_mtime))
}

fn prepare_cross_provider_source(
    config: &AppConfig,
    winner: &ProviderSnapshot,
) -> CrossProviderSource {
    let game = &config.games[winner.index];
    CrossProviderSource {
        index: winner.index,
        root: game.primary_root(),
        provider_name: game.provider.display_name().to_string(),
        normalized_files: winner.files.iter().map(|p| normalize_rel_path(p)).collect(),
        files: winner.files.clone(),
        filter: winner.filter.clone(),
    }
}

/// What the copy on `destination` should hold: every file of the winner that its own rules
/// accept. Only files the winner's rules accept too are removed when the winner lacks them.
fn linked_copy_content(
    source: &CrossProviderSource,
    destination: &GameEntry,
    destination_filter: &PathFilter,
) -> RootContent {
    let files = source
        .files
        .iter()
        .filter(|rel| destination_filter.accepts(&normalize_rel_path(rel)))
        .map(|rel| StoredFile {
            rel: rel.clone(),
            source: StoredSource::Copy(source.root.path.join(rel)),
        })
        .collect();
    RootContent {
        root: destination.primary_root(),
        files,
        leftovers: Leftovers::RemoveIfAccepted(source.filter.clone()),
    }
}

/// True when the copy differs from the winner: a file is missing or holds other content, or
/// a file the winner no longer has could be removed.
fn copy_differs(
    source: &CrossProviderSource,
    destination_root: &SaveRoot,
    content: &RootContent,
    destination_files: &[PathBuf],
) -> bool {
    let missing_or_changed = content.files.iter().any(|file| {
        let StoredSource::Copy(from) = &file.source else {
            return true;
        };
        let live = destination_root.path.join(&file.rel);
        !(fs::metadata(&live).is_ok_and(|m| m.is_file())
            && fs::metadata(from).map(|m| m.len()).ok()
                == fs::metadata(&live).map(|m| m.len()).ok()
            && sha256_file(from).ok() == sha256_file(&live).ok())
    });
    missing_or_changed
        || destination_files.iter().any(|rel| {
            let name = normalize_rel_path(rel);
            is_restorable_name(rel)
                && source.filter.accepts(&name)
                && !source.normalized_files.contains(&name)
        })
}

/// Brings the copy on one store in line with the winner, behind the usual safety rules.
fn bring_copy_in_line(
    config: &AppConfig,
    source: &CrossProviderSource,
    destination: usize,
    context: &LinkedStoreContext<'_>,
) -> Result<CopyResult, OverwriteError> {
    let game = &config.games[destination];
    let root = game.primary_root();
    let filter = root_filter(config, game, &root);
    let present = gather_live_files(&root, &filter);
    if !present.is_complete() {
        // What cannot be listed there could be stale, or about to be overwritten unseen.
        return Ok(CopyResult::AlreadyInLine);
    }
    let content = linked_copy_content(source, game, &filter);
    if !copy_differs(source, &root, &content, &present.files) {
        return Ok(CopyResult::AlreadyInLine);
    }
    let mut overwrite = LiveOverwrite::of(game)
        .because(OverwriteReason::LinkedStores)
        .while_running(RunningGames::Known(context.running))
        .prepare(config)?;
    overwrite.replace_with(config, std::slice::from_ref(&content))?;
    overwrite.finish()?;
    Ok(CopyResult::Updated)
}

// ---- Portable repository catalog ------------------------------------------------------

/// Builds the portable `RepoMetadataManifest` from the current `AppConfig`.
///
/// What was deleted (see [`crate::tombstones`]) is left out of the lists and named in
/// `removed`, so a PC that still has it can tell it from something new.
pub fn build_repo_metadata_manifest(config: &AppConfig) -> RepoMetadataManifest {
    let gone = &config.catalog_tombstones;
    let mut games: Vec<RepoGameCatalogEntry> = config
        .games
        .iter()
        .filter(|g| !is_removed_game_without_backups(config, g))
        .map(|g| RepoGameCatalogEntry {
            id: g.id.clone(),
            name: g.name.clone(),
            game_slug: g.game_slug.clone(),
            provider: g.provider,
            app_id: g.app_id.clone(),
            repo_subpath: normalize_rel_path(&repo_subpath_for_game(
                g,
                config.repo_layout(),
            )),
            sync_selection: g.sync_selection.clone(),
            sync_across_providers: g.sync_across_providers,
            // The label shown beside a game is this PC's own: it follows this PC's latest
            // snapshot. Written here, two PCs would swap it in the catalog on every pass.
            active_save_label: None,
            save_dir_template: g.save_dir_template.clone(),
            extra_roots: g
                .extra_roots
                .iter()
                .filter(|r| r.enabled)
                .map(|r| CatalogRoot {
                    id: r.id.clone(),
                    label: r.label.clone(),
                    kind: r.kind,
                    template: r.template.clone(),
                    include: r.include.clone(),
                    exclude: r.exclude.clone(),
                    shared_across_profiles: r.shared_across_profiles,
                })
                .collect(),
            exclude_globs: g.exclude_globs.clone(),
            profiles: g
                .profiles
                .iter()
                .filter(|p| !profile_is_removed(gone, &g.id, p))
                .cloned()
                .collect(),
            main_profile_name: g.main_profile_name.clone(),
            main_profile_renamed_at: g.main_profile_renamed_at,
            favorite: g.favorite,
            categories: g.categories.clone(),
            version_tracking: g.version_tracking,
        })
        .collect();
    // Stable order keeps the file identical across machines.
    games.sort_by(|a, b| a.id.cmp(&b.id));

    let mut labels: Vec<SaveStateLabel> = config
        .save_state_labels
        .iter()
        .filter(|l| !label_is_removed(gone, l))
        .cloned()
        .collect();
    labels.sort_by(|a, b| {
        (&a.game_id, &a.commit_hash, a.created_at).cmp(&(
            &b.game_id,
            &b.commit_hash,
            b.created_at,
        ))
    });

    let mut checkpoints: Vec<VersionCheckpoint> = config
        .version_checkpoints
        .iter()
        .filter(|cp| !checkpoint_is_removed(gone, cp))
        .cloned()
        .collect();
    checkpoints.sort_by(|a, b| {
        (
            &a.game_id,
            &a.profile_id,
            &a.version.key,
            &a.commit_hash,
            a.pinned_at,
        )
            .cmp(&(
                &b.game_id,
                &b.profile_id,
                &b.version.key,
                &b.commit_hash,
                b.pinned_at,
            ))
    });

    RepoMetadataManifest {
        version: CATALOG_VERSION,
        separate_folder_per_provider: config.separate_folder_per_provider,
        games,
        save_state_labels: labels,
        categories: config.all_categories(),
        version_checkpoints: checkpoints,
        removed: config.catalog_tombstones.clone(),
    }
}

/// A game that was removed together with its backups, and has none in the repository now
/// (it was not made again): this PC's entry for it is a leftover, not news.
fn is_removed_game_without_backups(config: &AppConfig, game: &GameEntry) -> bool {
    game_is_removed(&config.catalog_tombstones, &game.id)
        && !config
            .local_repo_path
            .join(repo_subpath_for_game(game, config.repo_layout()))
            .exists()
}

fn profile_is_removed(
    gone: &[Tombstone],
    game_id: &GameId,
    profile: &crate::models::SaveProfile,
) -> bool {
    is_removed(
        gone,
        &Removed::Profile {
            game_id: game_id.clone(),
            profile_id: profile.id.clone(),
        },
        profile.created_at,
    )
}

fn label_is_removed(gone: &[Tombstone], label: &SaveStateLabel) -> bool {
    is_removed(
        gone,
        &Removed::Label {
            game_id: label.game_id.clone(),
            commit_hash: label.commit_hash.clone(),
        },
        label.created_at,
    )
}

fn checkpoint_key(pin: &VersionCheckpoint) -> Removed {
    Removed::Checkpoint {
        game_id: pin.game_id.clone(),
        profile_id: pin.profile_id.clone(),
        version_key: pin.version.key.clone(),
        commit_hash: pin.commit_hash.clone(),
    }
}

fn checkpoint_is_removed(gone: &[Tombstone], pin: &VersionCheckpoint) -> bool {
    is_removed(gone, &checkpoint_key(pin), pin.pinned_at)
}

/// The catalog this PC writes: what its settings say, and every deletion the file in the
/// repository already lists, so writing it can never forget one this PC has not heard of.
fn catalog_to_write(config: &AppConfig) -> RepoMetadataManifest {
    let mut manifest = build_repo_metadata_manifest(config);
    if let Some(on_disk) = read_repo_metadata_manifest(&config.local_repo_path) {
        crate::tombstones::merge(&mut manifest.removed, &on_disk.removed, Utc::now());
    }
    manifest
}

/// True when the catalog file in the repository says what this PC's settings say. It is not
/// after a deletion another PC made, or after an older SaveVault rewrote the catalog without
/// the deletions this PC knows: the next pass writes it again.
fn catalog_is_current(config: &AppConfig) -> bool {
    let wanted = serde_json::to_string_pretty(&catalog_to_write(config));
    let path = config.local_repo_path.join(REPO_METADATA_FILE);
    match (wanted, fs::read_to_string(path)) {
        (Ok(wanted), Ok(on_disk)) => wanted == on_disk,
        (Ok(_), Err(_)) => config.games.is_empty(),
        (Err(_), _) => true,
    }
}

/// Writes `sgm_repo_metadata.json` inside `config.local_repo_path`.
pub fn write_repo_metadata_manifest(config: &AppConfig) -> Result<()> {
    fs::create_dir_all(&config.local_repo_path)?;
    let manifest = catalog_to_write(config);
    let json = serde_json::to_string_pretty(&manifest)?;
    let path = config.local_repo_path.join(REPO_METADATA_FILE);
    if fs::read_to_string(&path).ok().as_deref() != Some(json.as_str()) {
        crate::files::write_file_atomically(
            &path,
            json.as_bytes(),
            crate::files::FileAccess::KeepExisting,
        )?;
    }
    Ok(())
}

/// Reads `sgm_repo_metadata.json` from `repo_path` if present and valid.
pub fn read_repo_metadata_manifest(repo_path: &Path) -> Option<RepoMetadataManifest> {
    let path = repo_path.join(REPO_METADATA_FILE);
    let raw = fs::read_to_string(&path).ok()?;
    match serde_json::from_str(&raw) {
        Ok(manifest) => Some(manifest),
        Err(err) => {
            // Without the catalog, games saved on other PCs are not offered here; say why.
            crate::log::warn(
                "repo_catalog",
                &format!(
                    "The repository catalog {} could not be read: {err}",
                    path.display()
                ),
            );
            None
        }
    }
}

/// Merges a catalog written by another machine into the local configuration: unknown games
/// become placeholders (filled in once the game is found here), and labels / profiles are
/// unioned. What the other PC deleted is deleted here too, and a label edited later on either
/// PC wins. Returns the ids of newly added games.
pub fn adopt_catalog(
    config: &mut AppConfig,
    catalog: &RepoMetadataManifest,
) -> Vec<GameId> {
    crate::tombstones::merge(
        &mut config.catalog_tombstones,
        &catalog.removed,
        Utc::now(),
    );
    apply_tombstones(config);
    for cat in &catalog.categories {
        config.add_category(cat);
    }
    let mut added = Vec::new();
    for entry in &catalog.games {
        if let Some(existing) = config.games.iter_mut().find(|g| g.id == entry.id) {
            adopt_profiles(&config.catalog_tombstones, existing, entry);
            adopt_main_profile_name(existing, entry);
            if existing.save_dir_template.is_none() {
                existing.save_dir_template = entry.save_dir_template.clone();
            }
            continue;
        }
        if catalog_game_was_removed(config, entry) {
            continue;
        }
        let mut categories = entry.categories.clone();
        crate::models::deduplicate_and_sort_categories(&mut categories);
        for cat in &categories {
            config.add_category(cat);
        }
        let profiles = entry
            .profiles
            .iter()
            .filter(|p| !profile_is_removed(&config.catalog_tombstones, &entry.id, p))
            .cloned()
            .collect();
        config.games.push(GameEntry {
            id: entry.id.clone(),
            name: entry.name.clone(),
            game_slug: entry.game_slug.clone(),
            provider: entry.provider,
            app_id: entry.app_id.clone(),
            save_dir: PathBuf::new(),
            // Activated once the game is located on this machine.
            enabled: false,
            sync_selection: entry.sync_selection.clone(),
            sync_across_providers: entry.sync_across_providers,
            active_save_label: entry.active_save_label.clone(),
            save_dir_template: entry.save_dir_template.clone(),
            extra_roots: entry
                .extra_roots
                .iter()
                .map(|r| SaveRoot {
                    id: r.id.clone(),
                    label: r.label.clone(),
                    kind: r.kind,
                    path: PathBuf::new(),
                    include: r.include.clone(),
                    exclude: r.exclude.clone(),
                    enabled: true,
                    shared_across_profiles: r.shared_across_profiles,
                    template: r.template.clone(),
                    steam_account_id: None,
                })
                .collect(),
            exclude_globs: entry.exclude_globs.clone(),
            profiles,
            main_profile_name: entry.main_profile_name.clone(),
            main_profile_renamed_at: entry.main_profile_renamed_at,
            favorite: entry.favorite,
            categories,
            version_tracking: entry.version_tracking,
            detection: Some(DetectionInfo {
                source: DetectionSource::Cloud,
                confidence: 0,
                reason: "Saved on another PC. Install the game here, or choose a folder to restore into."
                    .to_string(),
                database_title: None,
            }),
            ..Default::default()
        });
        added.push(entry.id.clone());
    }
    adopt_labels(config, &catalog.save_state_labels);
    adopt_checkpoints(config, &catalog.version_checkpoints);
    added
}

/// A game the catalog lists that was removed together with its backups and has none in the
/// repository: another PC that still had it listed it again.
fn catalog_game_was_removed(config: &AppConfig, entry: &RepoGameCatalogEntry) -> bool {
    game_is_removed(&config.catalog_tombstones, &entry.id)
        && !config.local_repo_path.join(&entry.repo_subpath).exists()
}

/// Applies what is known to be deleted to what this PC holds. A profile that is active here
/// stays: its files are the game's live saves.
fn apply_tombstones(config: &mut AppConfig) {
    let gone = config.catalog_tombstones.clone();
    for game in &mut config.games {
        let active = game.active_profile.clone();
        let id = game.id.clone();
        game.profiles
            .retain(|p| p.id == active || !profile_is_removed(&gone, &id, p));
    }
    let backups_gone: Vec<GameId> = config
        .games
        .iter()
        .filter(|g| is_removed_game_without_backups(config, g))
        .map(|g| g.id.clone())
        .collect();
    config
        .save_state_labels
        .retain(|l| !label_is_removed(&gone, l) && !backups_gone.contains(&l.game_id));
    config.version_checkpoints.retain(|cp| {
        !checkpoint_is_removed(&gone, cp) && !backups_gone.contains(&cp.game_id)
    });
}

fn adopt_profiles(
    gone: &[Tombstone],
    existing: &mut GameEntry,
    entry: &RepoGameCatalogEntry,
) {
    for p in &entry.profiles {
        match existing.profiles.iter_mut().find(|q| q.id == p.id) {
            // Named on both PCs: the later name wins, here as on the other PC.
            Some(mine) if p.named_at() > mine.named_at() => {
                mine.name = p.name.clone();
                mine.renamed_at = p.renamed_at;
            }
            Some(_) => {}
            None if !profile_is_removed(gone, &existing.id, p) => {
                existing.profiles.push(p.clone());
            }
            None => {}
        }
    }
}

/// The main profile's name: the later of the two names wins; a name another PC set and this
/// one never did is taken.
fn adopt_main_profile_name(existing: &mut GameEntry, entry: &RepoGameCatalogEntry) {
    let theirs = entry.main_profile_name.is_some();
    let newer = entry.main_profile_renamed_at > existing.main_profile_renamed_at;
    if theirs && (existing.main_profile_name.is_none() || newer) {
        existing.main_profile_name = entry.main_profile_name.clone();
        existing.main_profile_renamed_at = entry.main_profile_renamed_at;
    }
}

/// Adds the labels this PC lacks. For one snapshot both PCs labelled (or one relabelled), the
/// later edit wins, and the game's shown label follows it.
fn adopt_labels(config: &mut AppConfig, labels: &[SaveStateLabel]) {
    for incoming in labels {
        if label_is_removed(&config.catalog_tombstones, incoming) {
            continue;
        }
        let known = config.save_state_labels.iter_mut().find(|l| {
            l.game_id == incoming.game_id && l.commit_hash == incoming.commit_hash
        });
        match known {
            None => config.save_state_labels.push(incoming.clone()),
            Some(known) if incoming.created_at > known.created_at => {
                let was = std::mem::replace(known, incoming.clone());
                follow_shown_label(config, &was, incoming);
            }
            Some(_) => {}
        }
    }
}

fn follow_shown_label(
    config: &mut AppConfig,
    was: &SaveStateLabel,
    now: &SaveStateLabel,
) {
    let shown = config.games.iter_mut().find(|g| {
        g.id == was.game_id
            && g.active_save_label.as_deref() == Some(was.label.as_str())
    });
    if let Some(game) = shown {
        game.active_save_label =
            Some(now.label.clone()).filter(|text| !text.trim().is_empty());
    }
}

fn adopt_checkpoints(config: &mut AppConfig, pins: &[VersionCheckpoint]) {
    let has_git = config.local_repo_path.join(".git").exists();
    let mut known: BTreeSet<(GameId, String, String, String)> = config
        .version_checkpoints
        .iter()
        .map(|cp| {
            (
                cp.game_id.clone(),
                cp.profile_id.clone(),
                cp.version.key.as_str().to_string(),
                cp.commit_hash.clone(),
            )
        })
        .collect();
    for cp in pins {
        if checkpoint_is_removed(&config.catalog_tombstones, cp) {
            continue;
        }
        if has_git && resolve_commit(&config.local_repo_path, &cp.commit_hash).is_none()
        {
            continue;
        }
        let key = (
            cp.game_id.clone(),
            cp.profile_id.clone(),
            cp.version.key.as_str().to_string(),
            cp.commit_hash.clone(),
        );
        if known.insert(key) {
            config.version_checkpoints.push(cp.clone());
        }
    }
}

/// Adopts the catalog this repository holds, and the cloud's too when a merge kept only this
/// PC's: after combining two histories the catalog file is this PC's own, so what the other
/// PC added or deleted there would be missed.
fn adopt_catalogs_of_both_sides(config: &mut AppConfig, repo: &Path) -> Vec<GameId> {
    let mut added = Vec::new();
    if let Some(theirs) = cloud_catalog(repo) {
        added.extend(adopt_catalog(config, &theirs));
    }
    if let Some(ours) = read_repo_metadata_manifest(repo) {
        added.extend(adopt_catalog(config, &ours));
    }
    added.sort();
    added.dedup();
    added
}

/// The catalog on the cloud's side of the last fetch, if the repository has one.
fn cloud_catalog(repo: &Path) -> Option<RepoMetadataManifest> {
    let branch = crate::git_ops::current_branch(repo).ok()?;
    let raw = read_file_at(
        repo,
        &format!("origin/{branch}"),
        Path::new(REPO_METADATA_FILE),
    )?;
    serde_json::from_slice(&raw).ok()
}

/// Labels, version pins and the conflict note that name one of this PC's snapshots follow it
/// when integrating copied the snapshot onto another history (see
/// [`IntegrationOutcome::remap`]).
fn follow_copied_snapshots(config: &mut AppConfig, integrated: &IntegrationOutcome) {
    if integrated.remap.is_empty() {
        return;
    }
    let renamed = |old: &str| integrated.remap.get(old).cloned();
    for label in &mut config.save_state_labels {
        if let Some(new) = renamed(&label.commit_hash) {
            label.commit_hash = new;
        }
    }
    for pin in &mut config.version_checkpoints {
        if let Some(new) = renamed(&pin.commit_hash) {
            pin.commit_hash = new;
        }
    }
    for game in &mut config.games {
        if let Some(conflict) = game.sync_state.conflict.as_mut()
            && let Some(new) = renamed(&conflict.cloud_commit)
        {
            conflict.cloud_commit = new;
        }
    }
}

// ---- Games sharing a save folder ------------------------------------------------------

/// Two or more games that would snapshot (and restore!) the same files.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SharedSaveFolder {
    pub folder: PathBuf,
    /// Names of the games tracking it, sorted.
    pub games: Vec<String>,
    /// The same games, by id.
    pub game_ids: Vec<GameId>,
}

impl SharedSaveFolder {
    /// Whether `game` is one of the games tracking this folder.
    pub fn involves(&self, game: &GameId) -> bool {
        self.game_ids.contains(game)
    }
}

/// Finds whole folders tracked by more than one game. Restoring one of those games would
/// roll the others back too, so the user should narrow each game down to its own files.
///
/// Folders limited to chosen files are left out (that is the fix), as is one game installed
/// from several stores when the user asked for those copies to share saves.
pub fn shared_save_folders(config: &AppConfig) -> Vec<SharedSaveFolder> {
    let mut by_folder: BTreeMap<PathBuf, Vec<&GameEntry>> = BTreeMap::new();
    for game in config
        .games
        .iter()
        .filter(|g| g.enabled && !g.is_placeholder())
    {
        for root in game.active_roots() {
            if !root.include.is_empty() || root.path.as_os_str().is_empty() {
                continue;
            }
            let folder = fs::canonicalize(&root.path).unwrap_or(root.path);
            let games = by_folder.entry(folder).or_default();
            if !games.iter().any(|g| g.id == game.id) {
                games.push(game);
            }
        }
    }
    by_folder
        .into_iter()
        .filter(|(_, games)| {
            games.len() > 1
                && !(games.iter().all(|g| g.sync_across_providers)
                    && games.iter().all(|g| g.game_slug == games[0].game_slug))
        })
        .map(|(folder, games)| {
            let mut names: Vec<String> = games
                .iter()
                .map(|g| format!("{} ({})", g.name, g.provider.display_name()))
                .collect();
            names.sort();
            SharedSaveFolder {
                folder,
                games: names,
                game_ids: games.iter().map(|g| g.id.clone()).collect(),
            }
        })
        .collect()
}

// ---- History compaction ---------------------------------------------------------------

/// Result of [`compact_snapshot_history`], in words a person can act on.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CompactionSummary {
    /// Snapshots folded into the first snapshot of the history.
    pub removed_snapshots: usize,
    pub kept_snapshots: usize,
    /// Full copy of the history as it was (restore with `git clone <file>`); delete it to
    /// actually free the space once you are sure.
    pub backup_file: PathBuf,
    pub repository_bytes_before: u64,
    pub repository_bytes_after: u64,
    /// `None` when no cloud copy is configured.
    pub uploaded: Option<bool>,
    pub upload_error: Option<String>,
}

fn dir_size(path: &Path) -> u64 {
    WalkDir::new(path)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

/// Where safety copies of the history are written before it is compacted.
pub fn history_backup_dir(config: &AppConfig) -> PathBuf {
    config
        .local_repo_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| config.local_repo_path.clone())
        .join("history_backups")
}

/// Folds snapshots older than `keep_days` into one starting snapshot so the repository stops
/// growing. Labelled snapshots are kept whatever their age, as is everything newer.
///
/// A complete copy of the history is written to [`history_backup_dir`] first. With a cloud copy,
/// the newest saves are fetched before and the compacted history is uploaded after; other PCs
/// switch to it on their next sync and keep any saves they had not uploaded yet.
/// Returns `None` when there is nothing old enough to fold.
pub fn compact_snapshot_history(
    config: &mut AppConfig,
    keep_days: u32,
    remote: RemoteMode,
) -> Result<Option<CompactionSummary>> {
    let cutoff = Utc::now() - chrono::Duration::days(i64::from(keep_days));
    compact_snapshot_history_before(config, cutoff, remote)
}

/// [`compact_snapshot_history`] with an exact point in time instead of a number of days.
pub fn compact_snapshot_history_before(
    config: &mut AppConfig,
    cutoff: chrono::DateTime<Utc>,
    remote: RemoteMode,
) -> Result<Option<CompactionSummary>> {
    let repo = config.local_repo_path.clone();
    if head_commit(&repo).is_none() {
        return Ok(None);
    }
    let remote_ready =
        remote.uses_remote() && config.remote_configured() && has_origin_remote(&repo);
    if remote_ready
        && fetch_remote_with_url(&repo, &config.auth, config.custom_remote())?
    {
        let integrated = integrate_remote(&repo, &config.machine_name)?;
        follow_copied_snapshots(config, &integrated);
        if !integrated.conflicts.is_empty() {
            bail!(
                "Some games have different new saves here and in the cloud. Choose which to keep for those first, then compact."
            );
        }
    }

    let labelled: Vec<String> = config
        .save_state_labels
        .iter()
        .map(|l| l.commit_hash.clone())
        .chain(
            config
                .version_checkpoints
                .iter()
                .map(|cp| cp.commit_hash.clone()),
        )
        .collect();
    let is_pinned = |hash: &str, message: &str| {
        labelled.iter().any(|l| hashes_match(hash, l))
            || extract_label_from_commit_message(message).is_some()
    };
    let before = dir_size(&repo.join(".git"));
    let Some(report) = compact_history(
        &repo,
        cutoff,
        &config.machine_name,
        &history_backup_dir(config),
        &is_pinned,
    )?
    else {
        return Ok(None);
    };

    // Snapshot ids changed: follow them wherever this PC remembers one.
    let renamed = |old: &str| -> Option<String> {
        if old.is_empty() {
            return None;
        }
        report
            .remap
            .iter()
            .find(|(from, _)| {
                !from.is_empty()
                    && (from.starts_with(old) || old.starts_with(from.as_str()))
            })
            .map(|(_, to)| to.clone())
    };
    let now = Utc::now();
    let mut removed = Vec::new();
    config.save_state_labels.retain_mut(|label| {
        let old = (label.game_id.clone(), label.commit_hash.clone());
        let kept = match renamed(&label.commit_hash) {
            Some(new) => {
                label.commit_hash = new;
                true
            }
            None => false,
        };
        if !kept || label.commit_hash != old.1 {
            removed.push(Removed::Label {
                game_id: old.0,
                commit_hash: old.1,
            });
        }
        kept
    });
    config.version_checkpoints.retain_mut(|cp| {
        let old = checkpoint_key(cp);
        let kept = match renamed(&cp.commit_hash) {
            Some(new) => {
                cp.commit_hash = new;
                true
            }
            None => false,
        };
        if !kept || checkpoint_key(cp) != old {
            removed.push(old);
        }
        kept
    });
    for item in removed {
        crate::tombstones::note_removed(&mut config.catalog_tombstones, item, now);
    }
    for game in &mut config.games {
        if let Some(conflict) = game.sync_state.conflict.as_mut()
            && let Some(new) = renamed(&conflict.cloud_commit)
        {
            conflict.cloud_commit = new;
        }
    }
    write_repo_metadata_manifest(config)?;
    commit_all_if_changed(
        &repo,
        &format!(
            "Update snapshot labels after compaction\n\nMachine: {}",
            config.machine_name
        ),
    )?;

    let (uploaded, upload_error) = if remote_ready {
        match push_to_remote_with_url(&repo, &config.auth, config.custom_remote()) {
            Ok(()) => (Some(true), None),
            Err(err) => (Some(false), Some(format!("{err:#}"))),
        }
    } else {
        (None, None)
    };
    Ok(Some(CompactionSummary {
        removed_snapshots: report.removed_snapshots,
        kept_snapshots: report.kept_snapshots,
        backup_file: report.backup_bundle,
        repository_bytes_before: before,
        repository_bytes_after: dir_size(&repo.join(".git")),
        uploaded,
        upload_error,
    }))
}

// ---- Labels ---------------------------------------------------------------------------

/// Resolves the user-assigned label for `(game_id, commit_hash)`, checking persisted metadata
/// first and falling back to `[Label: ...]` embedded in the git commit message.
pub fn label_for_commit(
    config: &AppConfig,
    game_id: &GameId,
    commit_hash: &Revision,
    commit_message: Option<&str>,
) -> Option<String> {
    let commit_hash = commit_hash.as_str();
    if let Some(entry) = config.save_state_labels.iter().rev().find(|l| {
        l.game_id == game_id
            && (l.commit_hash == commit_hash
                || l.commit_hash.starts_with(commit_hash)
                || commit_hash.starts_with(&l.commit_hash))
    }) {
        let trimmed = entry.label.trim();
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }

    commit_message.and_then(extract_label_from_commit_message)
}

/// The remote this configuration syncs with, if any.
pub fn remote_url_for(config: &AppConfig) -> Option<String> {
    if let Some(custom) = config.custom_remote() {
        return Some(custom.to_string());
    }
    if config.auth.has_remote_credentials() {
        remote_url_for_auth(
            config.auth.github_username(),
            &config.repo_name,
            &config.auth,
        )
    } else {
        None
    }
}

fn with_machine(config: &AppConfig, subject: &str) -> String {
    let machine = config.machine_name.trim();
    if machine.is_empty() {
        subject.to_string()
    } else {
        format!("{subject}\n\nMachine: {machine}")
    }
}

/// Assigns or clears a label for a specific `(game_id, commit_hash)` save state and persists it
/// into `sgm_repo_metadata.json` in the git repository. When the label cannot be committed,
/// `config` is left as it was.
pub fn set_save_state_label(
    config: &mut AppConfig,
    game_id: &GameId,
    commit_hash: &Revision,
    label: &str,
) -> Result<()> {
    let before = config.clone();
    let committed = apply_save_state_label(config, game_id, commit_hash, label);
    if committed.is_err() {
        *config = before;
    }
    committed
}

fn apply_save_state_label(
    config: &mut AppConfig,
    game_id: &GameId,
    commit_hash: &Revision,
    label: &str,
) -> Result<()> {
    let commit_hash = commit_hash.as_str();
    let idx = config
        .games
        .iter()
        .position(|g| g.id == game_id)
        .with_context(|| format!("Game '{game_id}' not found in configuration"))?;

    let trimmed = label.trim().to_string();
    if let Some(existing) = config
        .save_state_labels
        .iter_mut()
        .find(|l| l.game_id == game_id && l.commit_hash == commit_hash)
    {
        existing.label = trimmed.clone();
        existing.created_at = Utc::now();
    } else {
        config.save_state_labels.push(SaveStateLabel {
            game_id: game_id.clone(),
            commit_hash: commit_hash.to_string(),
            label: trimmed.clone(),
            created_at: Utc::now(),
        });
    }

    let subpath = repo_subpath_for_game(&config.games[idx], config.repo_layout());
    let latest_hash = list_commits_for_paths(&config.local_repo_path, &[subpath], 1)
        .ok()
        .and_then(|list| list.into_iter().next().map(|c| c.commit_hash));
    if latest_hash.as_deref() == Some(commit_hash) {
        config.games[idx].active_save_label = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.clone())
        };
    }

    init_or_open_local_repo(
        &config.local_repo_path,
        remote_url_for(config).as_deref(),
    )?;
    write_repo_metadata_manifest(config)?;
    let msg = if trimmed.is_empty() {
        format!("Clear save state label for {game_id}")
    } else {
        format!("Set save state label for {game_id}: {trimmed}")
    };
    commit_all_if_changed(&config.local_repo_path, &with_machine(config, &msg))?;
    Ok(())
}

// ---- Snapshot description -------------------------------------------------------------

/// Small description stored next to a profile's files so a snapshot remembers the mod
/// setup and game version it was made with.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SnapshotMeta {
    #[serde(default)]
    pub mods: Option<ModFingerprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_version: Option<GameVersion>,
}

/// Reads the snapshot description of `profile_id` as of `rev`.
pub fn read_snapshot_meta(
    config: &AppConfig,
    game: &GameEntry,
    profile_id: &str,
    rev: &Revision,
) -> Option<SnapshotMeta> {
    let rev = rev.as_str();
    let path = profile_base_dir(game, config.repo_layout(), profile_id)
        .join(SNAPSHOT_META_FILE);
    let raw = read_file_at(&config.local_repo_path, rev, &path)?;
    serde_json::from_slice(&raw).ok()
}

// ---- Mirroring ------------------------------------------------------------------------

/// Deletes the stored files of one root that the live folder no longer has. Whatever sits
/// under a place that could not be read is kept: it may well still be there.
fn remove_stale_repo_files(
    repo_dir: &Path,
    expected_rel_files: &BTreeSet<String>,
    unreadable: &[UnreadablePath],
) -> Result<()> {
    if !repo_dir.is_dir() {
        return Ok(());
    }
    let mut to_delete = Vec::new();
    for entry in WalkDir::new(repo_dir)
        .into_iter()
        .filter_entry(|e| {
            // Other profiles and extra roots live beneath the primary folder; never touch them.
            !(e.depth() == 1 && e.file_name().to_str().is_some_and(is_reserved_name))
        })
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry.path().strip_prefix(repo_dir)?;
        let norm = normalize_rel_path(rel);
        if !expected_rel_files.contains(&norm)
            && !unreadable.iter().any(|place| place.covers(&norm))
        {
            to_delete.push(entry.path().to_path_buf());
        }
    }
    for path in to_delete {
        fs::remove_file(&path)?;
    }
    prune_empty_dirs(repo_dir)?;
    Ok(())
}

fn prune_empty_dirs(root: &Path) -> Result<()> {
    let mut dirs: Vec<PathBuf> = WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_dir())
        .map(|e| e.path().to_path_buf())
        .collect();
    // Deepest first.
    dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for d in dirs {
        if fs::read_dir(&d)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false)
        {
            let _ = fs::remove_dir(&d);
        }
    }
    Ok(())
}

/// Copies one root's live files into its repository folder (splitting oversized files) and
/// removes repository files that no longer exist live. Returns the number of live files.
/// GitHub's hard per-file limit, and the largest size SaveVault lets a stored file reach.
const GITHUB_MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
const GITHUB_SAFE_FILE_BYTES: u64 = 95 * 1024 * 1024;

/// True when a file of `size` bytes has to be split regardless of the user's setting: the
/// repository goes (or may later go) to GitHub, which would reject it.
fn must_split_for_github(config: &AppConfig, size: u64) -> bool {
    !config.split_large_saves
        && config.custom_remote().is_none()
        && size >= GITHUB_MAX_FILE_BYTES
}

/// A warning about a file SaveVault deliberately left out of a snapshot.
fn skipped_file_warning(game: &GameEntry, path: &Path, why: &str) -> LargeFileWarning {
    LargeFileWarning {
        game_name: game.name.clone(),
        provider: game.provider,
        file_path: path.to_path_buf(),
        relative_path: path.to_string_lossy().into_owned(),
        size_bytes: 0,
        threshold_bytes: 0,
        split_applied: false,
        message: format!(
            "{} ({}): {} - {why}.",
            game.name,
            game.provider.display_name(),
            path.display()
        ),
    }
}

/// Symbolic links under `root` that lead nowhere (their target is missing), so there is
/// nothing to save for them.
fn broken_symlinks_under(root: &Path) -> Vec<PathBuf> {
    WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| e.file_name() != ".git")
        .filter_map(|e| e.ok())
        .filter(|e| e.path_is_symlink() && fs::metadata(e.path()).is_err())
        .map(|e| e.path().to_path_buf())
        .collect()
}

/// What copying one root into the repository produced.
struct MirroredRoot {
    /// Live files that were stored.
    files: usize,
    /// Repository paths of everything written for them: copies, chunk parts and manifests.
    stored: Vec<String>,
}

fn mirror_root(
    config: &AppConfig,
    game: &GameEntry,
    root: &SaveRoot,
    warnings: &mut Vec<LargeFileWarning>,
) -> Result<MirroredRoot> {
    // Links are followed; one whose target is gone has nothing to save. Say so rather than
    // let the folder look fully protected.
    let broken = broken_symlinks_under(&root.path);
    if let Some(first) = broken.first() {
        warnings.push(skipped_file_warning(
            game,
            first,
            &format!(
                "{} symbolic link(s) in this folder point to something that no longer exists and were skipped",
                broken.len()
            ),
        ));
    }
    let repo_rel =
        root_repo_dir(game, config.repo_layout(), &game.active_profile, root);
    let repo_dir = config.local_repo_path.join(&repo_rel);
    fs::create_dir_all(&repo_dir)?;
    let threshold_bytes = config.lfs_warning_threshold_mb.saturating_mul(1024 * 1024);
    let chunk_size_bytes = config.chunk_size_mb.max(1).saturating_mul(1024 * 1024);

    let live = gather_live_files(root, &root_filter(config, game, root));
    let selected = &live.files;
    let mut expected: BTreeSet<String> = BTreeSet::new();
    for rel in selected {
        let src_file = root.path.join(rel);
        let rel_parent = rel.parent().unwrap_or_else(|| Path::new(""));
        let dst_dir = repo_dir.join(rel_parent);
        let Some(file_name) = rel.file_name().and_then(|n| n.to_str()) else {
            // One oddly named file must not stop the whole game (or pass) from being saved.
            warnings.push(skipped_file_warning(
                game,
                &src_file,
                "its name is not valid UTF-8, so it was not backed up",
            ));
            continue;
        };
        if first_component_reserved(rel) {
            continue;
        }

        // GitHub refuses any file of 100 MB or more, and once such a file is in a snapshot every
        // later upload fails too. So it is split even when splitting is switched off.
        let size = fs::metadata(&src_file).map(|m| m.len()).unwrap_or(0);
        let forced = must_split_for_github(config, size);
        let policy = LargeFilePolicy {
            threshold_bytes: if forced {
                threshold_bytes.min(GITHUB_SAFE_FILE_BYTES)
            } else {
                threshold_bytes
            },
            chunk_size_bytes: chunk_size_bytes.min(GITHUB_SAFE_FILE_BYTES),
            oversized: if config.split_large_saves || forced {
                Oversized::Split
            } else {
                Oversized::CopyWithWarning
            },
        };
        let mut warn_opt = copy_or_split_file(&src_file, &dst_dir, file_name, policy)?;
        if forced && let Some(warn) = warn_opt.as_mut() {
            warn.message.push_str(
                " It was split although splitting is switched off, because GitHub rejects files of 100 MB or more.",
            );
        }

        let rel_norm = normalize_rel_path(rel);
        let parent_prefix = if rel_parent.as_os_str().is_empty() {
            String::new()
        } else {
            format!("{}/", normalize_rel_path(rel_parent))
        };
        match warn_opt {
            Some(mut warn) => {
                warn.game_name = game.name.clone();
                warn.provider = game.provider;
                warn.relative_path = rel_norm.clone();
                if warn.split_applied {
                    let manifest_rel =
                        format!("{parent_prefix}{file_name}.sgm_manifest.json");
                    if let Ok(raw) = fs::read_to_string(repo_dir.join(&manifest_rel))
                        && let Ok(manifest) =
                            serde_json::from_str::<ChunkManifest>(&raw)
                    {
                        for part in manifest.chunks {
                            expected.insert(format!(
                                "{parent_prefix}{}",
                                part.part_file_name
                            ));
                        }
                    }
                    expected.insert(manifest_rel);
                } else {
                    expected.insert(rel_norm);
                }
                warnings.push(warn);
            }
            None => {
                expected.insert(rel_norm);
            }
        }
    }
    remove_stale_repo_files(&repo_dir, &expected, &live.unreadable)?;
    let repo_prefix = normalize_rel_path(&repo_rel);
    let stored = expected
        .iter()
        .map(|rel| format!("{repo_prefix}/{rel}"))
        .collect();
    Ok(MirroredRoot {
        files: selected.len(),
        stored,
    })
}

fn write_snapshot_meta(
    config: &AppConfig,
    game: &GameEntry,
    game_version: Option<GameVersion>,
) -> Result<()> {
    let dir = config.local_repo_path.join(profile_base_dir(
        game,
        config.repo_layout(),
        &game.active_profile,
    ));
    let path = dir.join(SNAPSHOT_META_FILE);
    let mods = scan_mod_fingerprint(&game.mod_sources);
    if mods.is_some() || game_version.is_some() {
        fs::create_dir_all(&dir)?;
        let json = serde_json::to_string_pretty(&SnapshotMeta { mods, game_version })?;
        if fs::read_to_string(&path).ok().as_deref() != Some(json.as_str()) {
            fs::write(&path, json)?;
        }
    } else if path.exists() {
        let _ = fs::remove_file(&path);
    }
    Ok(())
}

/// Original (reassembled) relative paths present in a repository folder.
fn expected_restored_rel_paths(
    repo_dir: &Path,
    filter: &PathFilter,
) -> Result<BTreeSet<String>> {
    Ok(gather_stored_files(repo_dir, filter)?
        .iter()
        .map(|file| normalize_rel_path(&file.rel))
        .collect())
}

fn root_filter(config: &AppConfig, game: &GameEntry, root: &SaveRoot) -> PathFilter {
    root_filter_from(root, &game.exclude_globs, &config.global_exclude_globs)
}

/// What happens to a live save folder the profile has no copy of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MissingRoots {
    /// Empty it: a fresh profile starts from nothing.
    Clear,
    Keep,
}

/// What every active root of `game` should hold to match the repository copy of `profile_id`.
pub(crate) fn contents_of_profile(
    config: &AppConfig,
    game: &GameEntry,
    profile_id: &str,
    missing_roots: MissingRoots,
) -> Result<Vec<RootContent>, OverwriteError> {
    let mut contents = Vec::new();
    for root in game.active_roots() {
        let folder = config.local_repo_path.join(root_repo_dir(
            game,
            config.repo_layout(),
            profile_id,
            &root,
        ));
        if folder.is_dir() {
            let filter = root_filter(config, game, &root);
            contents.push(RootContent::from_repository(
                &root,
                &folder,
                &filter,
                Leftovers::Remove,
            )?);
        } else if missing_roots == MissingRoots::Clear && !root.shared_across_profiles {
            contents.push(RootContent::empty(&root, Leftovers::Remove));
        }
    }
    Ok(contents)
}

/// What every root of a snapshot extracted by [`extract_profile_at`] should hold.
pub(crate) fn contents_of_extracted(
    config: &AppConfig,
    game: &GameEntry,
    extracted: &[(SaveRoot, PathBuf)],
) -> Result<Vec<RootContent>, OverwriteError> {
    extracted
        .iter()
        .map(|(root, folder)| {
            let filter = root_filter(config, game, root);
            Ok(RootContent::from_repository(
                root,
                folder,
                &filter,
                Leftovers::Remove,
            )?)
        })
        .collect()
}

// ---- Sync -----------------------------------------------------------------------------

/// Progress callback invoked during sync operations.
pub type ProgressCallback<'a> = &'a dyn Fn(LogLevel, &str);

/// Asked before each game of a pass; `true` ends the pass there.
pub type StopRequest<'a> = &'a dyn Fn() -> bool;

fn emit_progress(progress: Option<ProgressCallback<'_>>, level: LogLevel, msg: &str) {
    if let Some(cb) = progress {
        cb(level, msg);
    }
}

/// Options for [`sync_games`].
/// Whether a sync pass leaves out games whose store is switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StorePause {
    /// Explicit actions on one game (restore, profile switch, a named `--sync`) and the
    /// bookkeeping syncs they run.
    #[default]
    Ignore,
    /// Automatic and bulk passes: startup, timed, after play, "Back up everything".
    Respect,
}

/// Lets one sync overrule `config.conflict_policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictOverride {
    #[default]
    FollowPolicy,
    /// Keep this machine's saves instead of asking (rollback, profile switch, "keep mine").
    KeepLocal,
}

/// Policy governing per-game failures during a batch [`sync_games`] pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnError {
    #[default]
    Continue,
    Abort,
    StopAfterFailures(std::num::NonZeroUsize),
}

#[derive(Default)]
pub struct SyncOptions<'a> {
    /// Save state label to attach to the resulting snapshot.
    pub label: Option<&'a str>,
    /// Push to (and first pull from) the configured remote.
    pub remote: RemoteMode,
    pub progress: Option<ProgressCallback<'a>>,
    /// Asked before each game. The games after a `true` are not attempted, what was done is
    /// committed, and nothing is uploaded (Ctrl-C on the command line).
    pub stop_requested: Option<StopRequest<'a>>,
    /// Ids of games that are currently running; they are left for later.
    pub running: BTreeSet<GameId>,
    pub on_conflict: ConflictOverride,
    pub store_pause: StorePause,
    /// Replaces the generated commit subject (used for "Rollback …" / "Switch profile …").
    pub subject_override: Option<String>,
    pub cross_provider: CrossProvider,
    /// Per-item failure policy for multi-game batches.
    pub on_error: OnError,
    /// Explicit snapshot version override (used on rollback so restored saves keep their origin version).
    pub version_override: Option<GameVersion>,
    /// What a game whose restore was cut short and not settled means for this pass.
    pub interrupted_restore: InterruptedRestorePolicy,
}

/// What a sync pass does about a game whose restore was interrupted (its files may be half
/// old, half new), a note of which the game carries or the data folder holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InterruptedRestorePolicy {
    /// Leave the game alone until a snapshot is restored.
    #[default]
    Wait,
    /// The player chose: what is on disk now is what counts. Only for an explicit choice (a
    /// restored snapshot, "keep this PC's saves"), never for a step that happens to keep
    /// local saves.
    TakeFilesAsTheyAre,
}

/// Whether a pass also brings the game's copies on other stores in line with each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrossProvider {
    #[default]
    Reconcile,
    /// After a rollback: every copy already holds the restored files.
    Skip,
}

/// Synchronizes a single game (and any cross-provider siblings if enabled) to the local git repo
/// and optionally pushes to GitHub.
pub fn sync_game_in_config(
    config: &mut AppConfig,
    game_id: &GameId,
    remote: RemoteMode,
) -> Result<SyncOutcome> {
    sync_games(
        config,
        std::slice::from_ref(game_id),
        SyncOptions {
            remote,
            ..Default::default()
        },
    )
}

/// Synchronizes a single game with an optional save state label attached to the resulting commit.
pub fn sync_game_with_label(
    config: &mut AppConfig,
    game_id: &GameId,
    label: Option<&str>,
    remote: RemoteMode,
) -> Result<SyncOutcome> {
    sync_games(
        config,
        std::slice::from_ref(game_id),
        SyncOptions {
            label: label.map(str::trim).filter(|s| !s.is_empty()),
            remote,
            ..Default::default()
        },
    )
}

/// Synchronizes the specified game IDs in one git commit & push batch.
pub fn sync_multiple_games(
    config: &mut AppConfig,
    game_ids: &[GameId],
    remote: RemoteMode,
) -> Result<SyncOutcome> {
    sync_games(
        config,
        game_ids,
        SyncOptions {
            remote,
            ..Default::default()
        },
    )
}

/// Synchronizes the specified game IDs while streaming step-by-step progress log events.
pub fn sync_multiple_games_with_progress(
    config: &mut AppConfig,
    game_ids: &[GameId],
    label: Option<&str>,
    remote: RemoteMode,
    progress: Option<ProgressCallback<'_>>,
) -> Result<SyncOutcome> {
    sync_games(
        config,
        game_ids,
        SyncOptions {
            label: label.map(str::trim).filter(|s| !s.is_empty()),
            remote,
            progress,
            ..Default::default()
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Nothing,
    Upload,
    Download,
    Conflict,
    /// The game's folder disappeared from the cloud (removed on another machine).
    RemovedRemotely,
}

fn unit_for(config: &AppConfig, game: &GameEntry) -> String {
    normalize_rel_path(&profile_base_dir(
        game,
        config.repo_layout(),
        &game.active_profile,
    ))
}

fn decide_action(
    config: &AppConfig,
    game: &GameEntry,
    live: &LiveState,
    tree: &TreeListing,
    integration: &IntegrationOutcome,
    on_conflict: ConflictOverride,
) -> Action {
    let (mirror_now, mirror_files) =
        mirror_digest(tree, config, game, &game.active_profile);
    let state = &game.sync_state;
    let first_time = state.live_fingerprint.is_none() && state.mirror_digest.is_none();
    let live_changed = !state
        .live_fingerprint
        .as_deref()
        .is_some_and(|recorded| live.is_unchanged_since(recorded));
    // Recorded by a release whose fingerprint did not yet count the files an ignore rule hid
    // from the snapshot. The saves themselves are unchanged, so this is no reason to call
    // either side changed; the pass only checks once more that the snapshot holds them all.
    let recorded_by_older_format =
        live.matches_an_older_format(state.live_fingerprint.as_deref());
    let mirror_changed = state.mirror_digest.as_deref() != Some(mirror_now.as_str());
    let came_from_remote = integration.updated_units.contains(&unit_for(config, game));

    if live.files == 0 {
        if !live.unreadable.is_empty() {
            // Nothing could be listed, which is not the same as nothing being there: never
            // bring the stored copy back over saves that may still be on disk.
            return Action::Nothing;
        }
        if mirror_files > 0 {
            return Action::Download; // reinstall, new machine, wiped prefix: bring saves back
        }
        if !first_time && mirror_changed && came_from_remote {
            return Action::RemovedRemotely;
        }
        return Action::Nothing;
    }
    if mirror_files == 0 {
        if !first_time
            && came_from_remote
            && state
                .mirror_digest
                .as_deref()
                .is_some_and(|d| d != EMPTY_DIGEST)
        {
            return Action::RemovedRemotely;
        }
        return Action::Upload;
    }

    let matches_mirror = || live_matches_mirror(config, game, tree);
    let resolve = |ambiguous: bool| -> Action {
        if !ambiguous {
            return Action::Upload;
        }
        if matches_mirror() {
            return Action::Nothing;
        }
        if on_conflict == ConflictOverride::KeepLocal {
            return Action::Upload;
        }
        match config.conflict_policy {
            ConflictPolicy::Ask => Action::Conflict,
            ConflictPolicy::PreferLocal => Action::Upload,
            ConflictPolicy::PreferCloud => Action::Download,
        }
    };

    if first_time {
        // An upgrade from an older version or a first run: only a real "other side" (something
        // that just arrived from the remote) can make this a conflict.
        return resolve(came_from_remote);
    }
    match (live_changed, mirror_changed) {
        (false, false) if recorded_by_older_format && !matches_mirror() => {
            Action::Upload
        }
        (false, false) => Action::Nothing,
        (true, false) => Action::Upload,
        // Another game's snapshot committed the files an ignore rule used to hide from this
        // one: the repository "changed", but it only caught up with the live folder.
        (false, true) if recorded_by_older_format && matches_mirror() => {
            Action::Nothing
        }
        (false, true) => Action::Download,
        (true, true) => resolve(true),
    }
}

/// Runs one sync pass over `game_ids`.
pub fn sync_games(
    config: &mut AppConfig,
    game_ids: &[GameId],
    opts: SyncOptions<'_>,
) -> Result<SyncOutcome> {
    if game_ids.is_empty() {
        return Ok(SyncOutcome::default());
    }
    let mut pass = SyncPass::open(config, game_ids, &opts)?;
    let remote = pass.integrate_remote_history(config);
    let targets = pass.gather_targets(config, game_ids)?;
    pass.record_history_conflicts(config, &remote.integration);
    // A linked copy that could not be updated counts like any game that failed.
    let mut failures = pass
        .outcome
        .skipped
        .iter()
        .filter(|(_, reason)| reason.needs_attention())
        .count();
    let mut stopped = should_stop(opts.on_error, failures);
    for idx in 0..config.games.len() {
        let current_id = config.games[idx].id.clone();
        if !targets.contains(&current_id) {
            continue;
        }
        if !stopped && opts.stop_requested.is_some_and(|stop| stop()) {
            stopped = true;
            pass.outcome.interrupted = true;
        }
        if stopped {
            pass.outcome.not_attempted.push(current_id);
            continue;
        }
        let prev_skipped = pass.outcome.skipped.len();
        pass.sync_one_game(config, idx, &remote.integration);
        if pass.outcome.skipped[prev_skipped..]
            .iter()
            .any(|(_, reason)| reason.needs_attention())
        {
            failures += 1;
            stopped = should_stop(opts.on_error, failures);
        }
    }
    pass.commit_snapshot(config)?;
    pass.finalize_version_checkpoints(config)?;
    if pass.outcome.interrupted {
        pass.say(
            LogLevel::Info,
            "Stopped. What was done is kept on this PC; the next backup uploads it.",
        );
    } else {
        pass.push_if_reachable(config, &remote);
    }
    Ok(pass.outcome)
}

/// What the game says about a restore of it that was cut short and is not settled: its mark
/// in the settings, or a note in the data folder that the next job could not act on yet.
fn unsettled_restore_message(config: &AppConfig, game: &GameEntry) -> Option<String> {
    if let Some(marked) = &game.sync_state.interrupted_restore {
        return Some(marked.message.clone());
    }
    crate::overwrite::unfinished_note_of(config, &game.id).map(|_| {
        format!(
            "A restore of {} was interrupted and is not settled yet (the game is open, or its drive is away), so it is not backed up until it is.",
            game.name
        )
    })
}

/// Whether `OnError` says the batch ends after `failures` games failed.
fn should_stop(on_error: OnError, failures: usize) -> bool {
    match on_error {
        OnError::Continue => false,
        OnError::Abort => failures >= 1,
        OnError::StopAfterFailures(limit) => failures >= limit.get(),
    }
}

/// What step 1 of a sync pass learned about the remote.
struct RemoteStatus {
    /// Remote sync was asked for, is configured, and the repository has an `origin`.
    ready: bool,
    /// The fetch worked (false after a network or auth failure: the pass carries on locally).
    reachable: bool,
    integration: IntegrationOutcome,
}

/// A game whose live saves were copied into the repository working folder. Nothing about it is
/// recorded as synced until its snapshot exists.
struct PendingUpload {
    idx: usize,
    /// Live state captured before copying.
    live: LiveState,
    /// Version to record as having written the saves.
    version: Option<GameVersion>,
    /// Repository paths of every file copied for this game; each must be in the snapshot.
    stored: Vec<String>,
    /// Status text for the game once the snapshot exists.
    status: String,
}

/// State shared by the steps of one `sync_games` pass.
struct SyncPass<'a> {
    opts: &'a SyncOptions<'a>,
    progress: Option<ProgressCallback<'a>>,
    repo: PathBuf,
    layout: RepoLayout,
    tree: TreeListing,
    outcome: SyncOutcome,
    /// `<provider>/<slug>` of every game in this snapshot, for the commit subject.
    snapshot_names: Vec<String>,
    /// Games whose saves were copied into the repository and wait for the commit.
    pending_uploads: Vec<PendingUpload>,
    /// Games whose half-copied folder could not be removed again. Committing now would put
    /// that folder into a snapshot.
    unclean: Vec<String>,
    /// Games whose installed version changed during this pass and need prior checkpoints pinned.
    pending_version_pins: Vec<(GameId, GameVersion)>,
}

impl<'a> SyncPass<'a> {
    fn open(
        config: &AppConfig,
        game_ids: &[GameId],
        opts: &'a SyncOptions<'a>,
    ) -> Result<Self> {
        let repo = config.local_repo_path.clone();
        emit_progress(
            opts.progress,
            LogLevel::Info,
            &format!("Checking {} game(s)...", game_ids.len()),
        );
        init_or_open_local_repo(&repo, remote_url_for(config).as_deref())?;
        for id in game_ids {
            if !config.games.iter().any(|g| g.id == id) {
                bail!("Game with id '{id}' was not found in configuration.");
            }
        }
        Ok(SyncPass {
            opts,
            progress: opts.progress,
            layout: config.repo_layout(),
            tree: TreeListing::new(),
            repo,
            outcome: SyncOutcome::default(),
            snapshot_names: Vec::new(),
            pending_uploads: Vec::new(),
            unclean: Vec::new(),
            pending_version_pins: Vec::new(),
        })
    }

    fn say(&self, level: LogLevel, message: &str) {
        emit_progress(self.progress, level, message);
    }

    /// Step 1: bring in what other machines pushed.
    fn integrate_remote_history(&mut self, config: &mut AppConfig) -> RemoteStatus {
        let ready = self.opts.remote.uses_remote()
            && config.remote_configured()
            && has_origin_remote(&self.repo);
        let mut status = RemoteStatus {
            ready,
            reachable: ready,
            integration: IntegrationOutcome::default(),
        };
        if !ready {
            return status;
        }
        let fetched =
            fetch_remote_with_url(&self.repo, &config.auth, config.custom_remote())
                .and_then(|has_branch| {
                    if has_branch {
                        integrate_remote(&self.repo, &config.machine_name)
                    } else {
                        Ok(IntegrationOutcome::default())
                    }
                });
        match fetched {
            Ok(result) => {
                match result.kind {
                    IntegrationKind::FastForward | IntegrationKind::Merged => self.say(
                        LogLevel::Info,
                        &format!(
                            "Received newer saves for {} game folder(s) from the cloud.",
                            result.updated_units.len()
                        ),
                    ),
                    IntegrationKind::UpToDate | IntegrationKind::LocalAhead => {}
                }
                follow_copied_snapshots(config, &result);
                status.integration = result;
            }
            Err(err) => {
                status.reachable = false;
                let msg = format!(
                    "Could not reach the cloud repository, working locally: {err}"
                );
                self.say(LogLevel::Warning, &msg);
                self.outcome.push_error = Some(msg);
            }
        }
        self.outcome.adopted_from_cloud =
            adopt_catalogs_of_both_sides(config, &self.repo);
        status
    }

    /// Step 2: the games this pass covers, and the repository tree they are compared with.
    fn gather_targets(
        &mut self,
        config: &mut AppConfig,
        game_ids: &[GameId],
    ) -> Result<BTreeSet<GameId>> {
        let targets = match self.opts.cross_provider {
            CrossProvider::Reconcile => {
                self.expand_with_cross_provider_siblings(config, game_ids)?
            }
            CrossProvider::Skip => game_ids.iter().cloned().collect(),
        };
        self.tree = current_tree(&self.repo);
        Ok(targets)
    }

    /// Adds the same game on other stores (when it syncs across providers) and reconciles
    /// those copies.
    fn expand_with_cross_provider_siblings(
        &mut self,
        config: &mut AppConfig,
        game_ids: &[GameId],
    ) -> Result<BTreeSet<GameId>> {
        let mut target_slugs = BTreeSet::new();
        let mut target_ids: BTreeSet<GameId> = game_ids.iter().cloned().collect();
        for id in game_ids {
            if let Some(g) = config.games.iter().find(|g| g.id == id)
                && g.sync_across_providers
            {
                target_slugs.insert(g.game_slug.clone());
            }
        }
        for g in &config.games {
            if g.enabled
                && g.sync_across_providers
                && target_slugs.contains(&g.game_slug)
            {
                target_ids.insert(g.id.clone());
            }
        }
        let paused_stores = self.gather_paused_stores(config);
        let context = LinkedStoreContext {
            paused_stores: &paused_stores,
            running: &self.opts.running,
        };
        for slug in &target_slugs {
            let outcome = reconcile_linked_stores(config, slug, &context);
            if let Some(winner) = outcome.copied_from {
                self.outcome
                    .cross_provider_synced
                    .push(format!("{slug} (from {winner})"));
            }
            for (game_id, reason) in outcome.skipped {
                self.say(LogLevel::Error, &format!("{game_id}: {reason}"));
                self.outcome.skipped.push((game_id, reason));
            }
        }
        Ok(target_ids)
    }

    /// Stores whose games this pass leaves alone (none unless the pass respects the pause).
    fn gather_paused_stores(&self, config: &AppConfig) -> BTreeSet<Provider> {
        if self.opts.store_pause == StorePause::Ignore {
            return BTreeSet::new();
        }
        Provider::all()
            .iter()
            .copied()
            .filter(|provider| config.store_state(*provider) == StoreState::Off)
            .collect()
    }

    /// Git-level conflicts: both machines committed new saves for the same profile.
    fn record_history_conflicts(
        &mut self,
        config: &mut AppConfig,
        integration: &IntegrationOutcome,
    ) {
        for c in &integration.conflicts {
            let Some(game) = config
                .games
                .iter_mut()
                .find(|g| unit_matches(&c.unit, g, self.layout))
            else {
                continue;
            };
            let info = commit_summary(&self.repo, &c.their_commit);
            game.sync_state.conflict = Some(ConflictInfo {
                detected_at: Utc::now(),
                cloud_commit: c.their_commit.clone(),
                cloud_machine: info.as_ref().and_then(|i| i.machine.clone()),
                cloud_time: info.map(|i| i.timestamp),
            });
            self.outcome.conflicts.push(game.id.clone());
            self.say(
                LogLevel::Warning,
                &format!(
                    "{}: another PC also saved new progress. Kept this PC's saves; the other version is in the timeline.",
                    game.name
                ),
            );
        }
    }

    /// Step 3: decide and act for one game.
    fn sync_one_game(
        &mut self,
        config: &mut AppConfig,
        idx: usize,
        integration: &IntegrationOutcome,
    ) {
        let initial_tag = format!(
            "[{}] {}",
            config.games[idx].provider.display_name(),
            config.games[idx].name
        );
        if let Some(reason) = self.reason_to_skip(config, idx, &initial_tag) {
            let gid = config.games[idx].id.clone();
            self.outcome.skipped.push((gid, reason));
            return;
        }
        let provider_roots = provider_roots_for(config, config.games[idx].provider);
        if let VersionChange::Updated { from, to } =
            observe_installed_version_with_roots(
                &mut config.games[idx],
                &provider_roots,
                Utc::now(),
            )
        {
            let msg = format!(
                "{initial_tag}: updated {} → {}; keeping last {} save.",
                from.name, to.name, from.name
            );
            self.say(LogLevel::Info, &msg);
            self.outcome.notes.push(msg);
            self.pending_version_pins
                .push((config.games[idx].id.clone(), from));
        }
        let game = config.games[idx].clone();
        let tag = initial_tag;
        let live = live_state(config, &game);
        let mut action = decide_action(
            config,
            &game,
            &live,
            &self.tree,
            integration,
            self.opts.on_conflict,
        );
        // An unresolved earlier conflict keeps blocking automatic overwrites of live saves.
        if game.sync_state.conflict.is_some()
            && action == Action::Download
            && self.opts.on_conflict == ConflictOverride::FollowPolicy
        {
            action = Action::Conflict;
        }
        let unreadable = live.unreadable.clone();
        match action {
            Action::Nothing => self.keep_unchanged(config, idx, &game, &live, &tag),
            Action::Upload => self.upload_live_saves(config, idx, &game, live, &tag),
            Action::Download => self.restore_newer_saves(config, idx, &game, &tag),
            Action::Conflict => self.mark_conflict(config, idx, &game, &tag),
            Action::RemovedRemotely => self.pause_removed_game(config, idx, &tag),
        }
        self.warn_about_unreadable(&game, &unreadable, &tag);
    }

    /// Names every place that could not be read, so a backup that lacks files never passes as
    /// complete. Their last saved copy was kept (see [`mirror_root`]).
    fn warn_about_unreadable(
        &mut self,
        game: &GameEntry,
        unreadable: &[UnreadablePath],
        tag: &str,
    ) {
        for place in unreadable {
            let warning = skipped_file_warning(
                game,
                &place.path,
                &format!(
                    "could not be read ({}), so it is not backed up. Its last saved copy was kept",
                    place.reason
                ),
            );
            self.say(LogLevel::Warning, &format!("{tag}: {}", warning.message));
            self.outcome.warnings.push(warning);
        }
    }

    /// Checks that leave a game out of this pass. Also refreshes registry saves first, so the
    /// snapshot sees the registry as it is at this moment.
    fn reason_to_skip(
        &mut self,
        config: &mut AppConfig,
        idx: usize,
        tag: &str,
    ) -> Option<SkipReason> {
        let game = &config.games[idx];
        if game.is_placeholder() {
            config.games[idx].last_sync_status =
                Some("Waiting: not located on this PC yet".to_string());
            return Some(SkipReason::NotLocatedHere);
        }
        if let Some(trial) = &game.trial {
            let status = format!(
                "Trial: using {} (reverts {})",
                trial.source_label,
                trial.revert.display_name()
            );
            self.say(
                LogLevel::Info,
                &format!("{tag}: {}.", SkipReason::TrialActive),
            );
            config.games[idx].last_sync_status = Some(status);
            return Some(SkipReason::TrialActive);
        }
        if self.opts.interrupted_restore == InterruptedRestorePolicy::Wait
            && let Some(message) = unsettled_restore_message(config, &config.games[idx])
        {
            let reason = SkipReason::RestoreInterrupted(message);
            self.say(LogLevel::Warning, &format!("{tag}: {reason}"));
            config.games[idx].last_sync_status =
                Some("Waiting: a restore was interrupted".to_string());
            return Some(reason);
        }
        let store_off = config.store_state(game.provider) == StoreState::Off;
        if store_off && self.opts.store_pause == StorePause::Respect {
            let reason = SkipReason::StoreTurnedOff(game.provider);
            self.say(LogLevel::Info, &format!("{tag}: {reason}."));
            config.games[idx].last_sync_status = Some(format!(
                "Paused: {} is turned off",
                game.provider.display_name()
            ));
            return Some(reason);
        }
        if self.opts.running.contains(&game.id) {
            config.games[idx].last_sync_status =
                Some("Waiting: game is running".to_string());
            self.say(
                LogLevel::Info,
                &format!("{tag}: running, will snapshot when it closes."),
            );
            return Some(SkipReason::GameRunning);
        }
        if crate::registry::is_active(game)
            && let Err(err) = fs::create_dir_all(crate::registry::staging_dir(game))
                .map_err(anyhow::Error::from)
                .and_then(|()| {
                    crate::registry::refresh_export(
                        game,
                        crate::registry::ExportEffort::Full,
                    )
                    .map(|_| ())
                })
        {
            self.say(
                LogLevel::Warning,
                &format!("{tag}: registry saves could not be read: {err:#}"),
            );
        }
        if game.install_dir.as_deref() == Some(game.save_dir.as_path()) {
            let msg = format!(
                "{} ({}): skipped because save folder points to the game install directory ({}). Set a dedicated save subfolder first.",
                game.name,
                game.provider.display_name(),
                game.save_dir.display()
            );
            config.games[idx].last_sync_status =
                Some("Skipped: save folder points to install directory".to_string());
            self.say(LogLevel::Warning, &msg);
            self.outcome.notes.push(msg);
            return Some(SkipReason::SaveFolderIsInstallFolder);
        }
        if game.active_roots().is_empty() {
            config.games[idx].last_sync_status =
                Some("Skipped: every save folder is switched off".to_string());
            return Some(SkipReason::AllFoldersOff);
        }
        if !location_available(game) {
            let msg = format!(
                "{} ({}): save folder {} does not exist yet.",
                game.name,
                game.provider.display_name(),
                game.save_dir.display()
            );
            config.games[idx].last_sync_status = Some(format!(
                "Skipped: save folder missing ({})",
                game.save_dir.display()
            ));
            self.say(LogLevel::Info, &msg);
            self.outcome.notes.push(msg);
            return Some(SkipReason::LocationUnavailable);
        }
        None
    }

    fn synced_status(&self, live: &LiveState, files: usize) -> String {
        if !live.unreadable.is_empty() {
            return incomplete_status(&live.unreadable);
        }
        let count_text = crate::ui::plural(files, crate::ui::Noun::FILE);
        match self.opts.label {
            Some(label) => format!("Synced {count_text} [{label}]"),
            None => format!("Synced {count_text}"),
        }
    }

    fn keep_unchanged(
        &mut self,
        config: &mut AppConfig,
        idx: usize,
        game: &GameEntry,
        live: &LiveState,
        tag: &str,
    ) {
        let (digest, files) =
            mirror_digest(&self.tree, config, game, &game.active_profile);
        let synced_status = self.synced_status(live, live.files);
        let g = &mut config.games[idx];
        if live.files == 0 && files == 0 && live.unreadable.is_empty() {
            g.last_sync_status = Some("No saves yet".to_string());
            self.outcome
                .notes
                .push(format!("{tag}: no save files yet."));
            self.outcome
                .skipped
                .push((g.id.clone(), SkipReason::NoSavesYet));
            return;
        }
        g.sync_state.live_fingerprint = Some(live.fingerprint.clone());
        g.sync_state.mirror_digest = Some(digest);
        g.last_synced_at = Some(Utc::now());
        g.last_sync_status = Some(synced_status);
        if let Some(label) = self.opts.label {
            g.active_save_label = Some(label.to_string());
        }
        self.outcome.synced_games += 1;
        self.outcome.unchanged.push(g.id.clone());
        self.snapshot_names.push(format!(
            "{}/{}",
            game.provider.slug(),
            game.game_slug
        ));
    }

    fn upload_live_saves(
        &mut self,
        config: &mut AppConfig,
        idx: usize,
        game: &GameEntry,
        live: LiveState,
        tag: &str,
    ) {
        self.say(
            LogLevel::Info,
            &format!("{tag}: saving {} file(s)...", live.files),
        );
        let snapshot_version = if game.version_tracking == VersionTracking::Off {
            None
        } else if let Some(override_ver) = &self.opts.version_override {
            Some(override_ver.clone())
        } else {
            let evidence = live
                .newest
                .map(SaveEvidence::NewestSaveAt)
                .unwrap_or(SaveEvidence::Unknown);
            attribute_live_saves(&game.version_state, evidence).cloned()
        };
        let warnings = &mut self.outcome.warnings;
        let copied = (|| -> Result<(usize, Vec<String>)> {
            let (mut files, mut stored) = (0usize, Vec::new());
            for root in game.active_roots() {
                let mirrored = mirror_root(config, game, &root, warnings)?;
                files += mirrored.files;
                stored.extend(mirrored.stored);
            }
            write_snapshot_meta(config, game, snapshot_version.clone())?;
            Ok((files, stored))
        })();
        let (files, stored) = match copied {
            Ok(copied) => copied,
            Err(err) => {
                self.abandon_partial_copy(config, idx, game, &err);
                return;
            }
        };
        let status = self.synced_status(&live, files);
        self.outcome.synced_games += 1;
        self.outcome.uploaded.push(game.id.clone());
        self.snapshot_names.push(format!(
            "{}/{}",
            game.provider.slug(),
            game.game_slug
        ));
        self.pending_uploads.push(PendingUpload {
            idx,
            live,
            version: snapshot_version,
            stored,
            status,
        });
    }

    /// Undoes the partial copy of one game and carries on with the others. When even that
    /// fails the pass refuses to commit, so the half-copied folder cannot become a snapshot.
    fn abandon_partial_copy(
        &mut self,
        config: &mut AppConfig,
        idx: usize,
        game: &GameEntry,
        err: &anyhow::Error,
    ) {
        let mut reason = format!("{err:#}");
        if let Err(cleanup) = discard_uncommitted_under(
            &self.repo,
            &profile_pathspecs(game, self.layout, &game.active_profile),
        ) {
            reason.push_str(&format!(
                "; the half-copied folder could not be removed either: {cleanup:#}"
            ));
            self.unclean.push(game.name.clone());
        }
        let why = SkipReason::SaveFailed(reason.clone());
        self.say(LogLevel::Error, &format!("{}: {why}", tag_of(game)));
        config.games[idx].last_sync_status = Some(format!("Failed: {reason}"));
        self.outcome.skipped.push((game.id.clone(), why));
    }

    /// Replaces the live files with the repository copy, after zipping what is there.
    fn put_cloud_saves_in_place(
        &self,
        config: &AppConfig,
        game: &GameEntry,
        tag: &str,
    ) -> Result<usize, OverwriteError> {
        let contents = contents_of_profile(
            config,
            game,
            &game.active_profile,
            MissingRoots::Keep,
        )?;
        let report = LiveOverwrite::of(game)
            .because(OverwriteReason::CloudUpdate)
            .while_running(RunningGames::Known(&self.opts.running))
            .put_in_place(config, &contents)?;
        if let Some(zip) = &report.safety_zip {
            self.say(
                LogLevel::Info,
                &format!("{tag}: previous files kept in {}", zip.display()),
            );
        }
        Ok(report.files_in_place)
    }

    fn restore_newer_saves(
        &mut self,
        config: &mut AppConfig,
        idx: usize,
        game: &GameEntry,
        tag: &str,
    ) {
        let incoming_version = read_snapshot_meta(
            config,
            game,
            &game.active_profile,
            &Revision::new("HEAD"),
        )
        .and_then(|m| m.game_version);
        self.say(
            LogLevel::Info,
            &format!(
                "{tag}: newer saves found in the repository, restoring them here..."
            ),
        );
        let applied = self.put_cloud_saves_in_place(config, game, tag);
        let restored = match applied {
            Ok(restored) => restored,
            Err(err) => {
                let why = SkipReason::from_overwrite_error(&err);
                self.say(LogLevel::Error, &format!("{tag}: {why}"));
                config.games[idx].last_sync_status = Some(format!("Failed: {err}"));
                self.outcome.skipped.push((game.id.clone(), why));
                return;
            }
        };
        let new_live = live_state(config, game);
        let (digest, _) = mirror_digest(&self.tree, config, game, &game.active_profile);
        let mismatch = version_mismatch(
            incoming_version.as_ref(),
            game.version_state.installed.as_ref(),
        );
        let g = &mut config.games[idx];
        g.sync_state.live_fingerprint = Some(new_live.fingerprint);
        g.sync_state.mirror_digest = Some(digest);
        g.sync_state.conflict = None;
        if let Some(ver) = incoming_version {
            g.version_state.saves_written_by = Some(ver);
        }
        g.last_synced_at = Some(Utc::now());
        g.last_sync_status =
            Some(format!("Updated from the cloud ({restored} file(s))"));
        self.outcome.synced_games += 1;
        self.outcome.downloaded.push(g.id.clone());
        self.say(
            LogLevel::Success,
            &format!("{tag}: restored {restored} file(s) from the repository."),
        );
        if let Some(m) = mismatch {
            let warn_msg = format!(
                "{tag}: cloud saves were made on {}, {} is installed here; your previous saves are in Safety backups.",
                m.snapshot.name, m.installed.name
            );
            self.say(LogLevel::Warning, &warn_msg);
            self.outcome.notes.push(warn_msg);
        }
    }

    fn mark_conflict(
        &mut self,
        config: &mut AppConfig,
        idx: usize,
        game: &GameEntry,
        tag: &str,
    ) {
        let g = &mut config.games[idx];
        if g.sync_state.conflict.is_none() {
            let head = head_commit(&self.repo).unwrap_or_default();
            let info = list_commits_for_paths(
                &self.repo,
                &profile_pathspecs(game, self.layout, &game.active_profile),
                1,
            )
            .ok()
            .and_then(|l| l.into_iter().next());
            g.sync_state.conflict = Some(ConflictInfo {
                detected_at: Utc::now(),
                cloud_commit: info
                    .as_ref()
                    .map(|i| i.commit_hash.clone())
                    .unwrap_or(head),
                cloud_machine: info.as_ref().and_then(|i| i.machine.clone()),
                cloud_time: info.map(|i| i.timestamp),
            });
        }
        g.last_sync_status = Some(
            "Needs your choice: this PC and the cloud both have new saves".to_string(),
        );
        self.outcome.conflicts.push(g.id.clone());
        self.say(
            LogLevel::Warning,
            &format!("{tag}: this PC and the cloud both have new saves. Nothing was overwritten; choose which to keep."),
        );
    }

    fn pause_removed_game(&mut self, config: &mut AppConfig, idx: usize, tag: &str) {
        let g = &mut config.games[idx];
        g.enabled = false;
        g.sync_state.mirror_digest = Some(EMPTY_DIGEST.to_string());
        g.last_sync_status =
            Some("Paused: removed from the cloud on another PC".to_string());
        let msg = format!(
            "{tag}: its cloud folder was removed on another PC. Your local saves are untouched; tracking is paused."
        );
        self.say(LogLevel::Warning, &msg);
        self.outcome.notes.push(msg);
        self.outcome
            .skipped
            .push((g.id.clone(), SkipReason::RemovedFromCloud));
    }

    /// Step 4: commit what was uploaded (plus the catalog). A game counts as synced only once
    /// its snapshot exists and holds every file that was copied for it.
    fn commit_snapshot(&mut self, config: &mut AppConfig) -> Result<()> {
        if self.outcome.synced_games == 0
            && self.outcome.adopted_from_cloud.is_empty()
            && catalog_is_current(config)
        {
            return Ok(());
        }
        if let Err(err) = self.write_commit(config) {
            self.mark_pending_uploads_failed(config, &err);
            return Err(err);
        }
        self.reject_uploads_missing_from_commit(config);
        self.record_uploaded_games(config);
        if let Some(label) = self.opts.label {
            self.record_save_state_label(config, label)?;
        }
        Ok(())
    }

    fn write_commit(&mut self, config: &mut AppConfig) -> Result<()> {
        if !self.unclean.is_empty() {
            bail!(
                "Nothing was saved this time: the half-copied folder of {} could not be removed from the repository, and would end up in the snapshot.",
                self.unclean.join(", ")
            );
        }
        write_repo_metadata_manifest(config)?;
        let subject = self.commit_subject();
        self.outcome.committed_sha =
            commit_all_if_changed(&self.repo, &with_machine(config, &subject))?;
        if let Some(sha) = &self.outcome.committed_sha {
            let short = &sha[..sha.len().min(7)];
            self.say(LogLevel::Success, &format!("Snapshot saved ({short})."));
            self.tree = current_tree(&self.repo);
        } else {
            self.say(
                LogLevel::Info,
                "Everything is already up to date (no new snapshot needed).",
            );
        }
        Ok(())
    }

    /// The commit failed: the games stay as they were, with the reason as their status.
    fn mark_pending_uploads_failed(
        &mut self,
        config: &mut AppConfig,
        err: &anyhow::Error,
    ) {
        for upload in std::mem::take(&mut self.pending_uploads) {
            config.games[upload.idx].last_sync_status =
                Some(format!("Failed: {err:#}"));
        }
    }

    /// Checks that git really stored what was copied. A file a rule or a flag in the
    /// repository kept out of the snapshot would otherwise be reported as saved.
    fn reject_uploads_missing_from_commit(&mut self, config: &mut AppConfig) {
        for upload in std::mem::take(&mut self.pending_uploads) {
            let missing =
                find_files_missing_from_commit(&self.repo, &self.tree, &upload);
            let problem = match missing {
                Ok(missing) if missing.is_empty() => {
                    self.pending_uploads.push(upload);
                    continue;
                }
                Ok(missing) => format!(
                    "{} file(s) did not make it into the snapshot, for example {}",
                    missing.len(),
                    missing[0]
                ),
                Err(err) => format!("the snapshot could not be checked: {err:#}"),
            };
            let game = config.games[upload.idx].clone();
            let why = SkipReason::SaveFailed(problem.clone());
            self.say(LogLevel::Error, &format!("{}: {why}", tag_of(&game)));
            config.games[upload.idx].last_sync_status =
                Some(format!("Failed: {problem}"));
            self.outcome.uploaded.retain(|id| *id != game.id);
            self.outcome.synced_games = self.outcome.synced_games.saturating_sub(1);
            self.outcome.skipped.push((game.id, why));
        }
    }

    fn commit_subject(&self) -> String {
        let base = match &self.opts.subject_override {
            Some(subject) => subject.clone(),
            None if self.snapshot_names.is_empty() => "Update the catalog".to_string(),
            None if self.snapshot_names.len() == 1 => {
                format!("Sync {}", self.snapshot_names[0])
            }
            None => format!(
                "Sync {} game save folder(s): {}",
                self.snapshot_names.len(),
                self.snapshot_names.join(", ")
            ),
        };
        match self.opts.label {
            Some(label) => format!("{base} [Label: {label}]"),
            None => base,
        }
    }

    /// The snapshot exists: only now do the games read as synced.
    fn record_uploaded_games(&mut self, config: &mut AppConfig) {
        for upload in std::mem::take(&mut self.pending_uploads) {
            let game = config.games[upload.idx].clone();
            let (digest, _) =
                mirror_digest(&self.tree, config, &game, &game.active_profile);
            let g = &mut config.games[upload.idx];
            g.sync_state.live_fingerprint = Some(upload.live.fingerprint);
            g.sync_state.mirror_digest = Some(digest);
            // Uploading this machine's version settles any earlier conflict in its favour.
            if self.opts.on_conflict == ConflictOverride::KeepLocal {
                g.sync_state.conflict = None;
            }
            if self.opts.interrupted_restore
                == InterruptedRestorePolicy::TakeFilesAsTheyAre
            {
                g.sync_state.interrupted_restore = None;
            }
            if let Some(version) = upload.version {
                g.version_state.saves_written_by = Some(version);
            }
            if let Some(label) = self.opts.label {
                g.active_save_label = Some(label.to_string());
            }
            g.last_synced_at = Some(Utc::now());
            g.last_sync_status = Some(upload.status);
        }
    }

    fn record_save_state_label(
        &self,
        config: &mut AppConfig,
        label: &str,
    ) -> Result<()> {
        let labelled: Vec<GameId> = self
            .outcome
            .uploaded
            .iter()
            .chain(self.outcome.unchanged.iter())
            .cloned()
            .collect();
        let Some(sha) = self.outcome.committed_sha.clone() else {
            // Nothing new was committed: label each game's latest snapshot instead.
            for gid in &labelled {
                let Some(g) = config.games.iter().find(|g| g.id == gid) else {
                    continue;
                };
                let sub = repo_subpath_for_game(g, self.layout);
                if let Ok(commits) = list_commits_for_paths(&self.repo, &[sub], 1)
                    && let Some(latest) = commits.first()
                {
                    let latest_hash = latest.commit_hash.clone();
                    let _ = set_save_state_label(
                        config,
                        gid,
                        &Revision::new(latest_hash),
                        label,
                    );
                }
            }
            return Ok(());
        };
        for gid in &labelled {
            config.save_state_labels.push(SaveStateLabel {
                game_id: gid.clone(),
                commit_hash: sha.clone(),
                label: label.to_string(),
                created_at: Utc::now(),
            });
        }
        write_repo_metadata_manifest(config)?;
        commit_all_if_changed(
            &self.repo,
            &with_machine(
                config,
                &format!("Record save state label metadata: {label}"),
            ),
        )?;
        Ok(())
    }

    fn finalize_version_checkpoints(&mut self, config: &mut AppConfig) -> Result<()> {
        let pending = std::mem::take(&mut self.pending_version_pins);
        if pending.is_empty() {
            return Ok(());
        }
        let mut pinned_any = false;
        for (game_id, version) in pending {
            if !pin_version_checkpoints(config, &game_id, &version)?.is_empty() {
                pinned_any = true;
            }
        }
        if pinned_any {
            write_repo_metadata_manifest(config)?;
            if commit_all_if_changed(
                &self.repo,
                &with_machine(config, "Record version checkpoint(s)"),
            )?
            .is_some()
            {
                self.tree = current_tree(&self.repo);
            }
        }
        Ok(())
    }

    /// Step 5: push.
    fn push_if_reachable(&mut self, config: &mut AppConfig, remote: &RemoteStatus) {
        if remote.ready && remote.reachable {
            push_with_retry(config, self.progress, &mut self.outcome);
        } else if self.opts.remote.uses_remote() && !remote.ready {
            self.say(LogLevel::Info, "Saved on this PC only. Connect GitHub in Settings to also keep a cloud copy.");
        }
    }
}

/// `[Store] Game name`, how a game is named in the progress messages of a pass.
fn tag_of(game: &GameEntry) -> String {
    format!("[{}] {}", game.provider.display_name(), game.name)
}

/// Status text of a game whose backup lacks files it could not read.
fn incomplete_status(unreadable: &[UnreadablePath]) -> String {
    let name = |place: &UnreadablePath| {
        if place.relative.as_os_str().is_empty() {
            "the save folder".to_string()
        } else {
            normalize_rel_path(&place.relative)
        }
    };
    match unreadable {
        [only] => format!("Incomplete: {} could not be read", name(only)),
        [first, rest @ ..] => format!(
            "Incomplete: {} and {} more could not be read",
            name(first),
            rest.len()
        ),
        [] => "Incomplete".to_string(),
    }
}

/// Repository paths of `upload` that the snapshot lacks, or holds with other content than was
/// copied (git was told to leave them out, or to change them on the way in).
fn find_files_missing_from_commit(
    repo: &Path,
    tree: &TreeListing,
    upload: &PendingUpload,
) -> Result<Vec<String>> {
    let copies: Vec<PathBuf> = upload.stored.iter().map(PathBuf::from).collect();
    let hashes = hash_objects(repo, &copies)?;
    if hashes.len() != copies.len() {
        bail!("git hashed {} of {} files", hashes.len(), copies.len());
    }
    Ok(files_not_committed_as_copied(&upload.stored, &hashes, tree))
}

/// `stored[i]` was hashed as `hashes[i]` straight from the working folder; it is in the
/// snapshot only when the tree holds the same hash under that path.
fn files_not_committed_as_copied(
    stored: &[String],
    hashes: &[String],
    tree: &TreeListing,
) -> Vec<String> {
    stored
        .iter()
        .zip(hashes)
        .filter(|(path, hash)| tree.get(path.as_str()) != Some(*hash))
        .map(|(path, _)| path.clone())
        .collect()
}

/// Fetches the remote and merges its game catalog into the configuration without syncing
/// any game. Used on a fresh machine to discover what is in the cloud. Returns the ids of
/// games that were added as "not installed here yet".
pub fn pull_cloud_catalog(config: &mut AppConfig) -> Result<Vec<GameId>> {
    let repo = config.local_repo_path.clone();
    init_or_open_local_repo(&repo, remote_url_for(config).as_deref())?;
    if config.remote_configured()
        && has_origin_remote(&repo)
        && fetch_remote_with_url(&repo, &config.auth, config.custom_remote())?
    {
        let integrated = integrate_remote(&repo, &config.machine_name)?;
        follow_copied_snapshots(config, &integrated);
    }
    Ok(adopt_catalogs_of_both_sides(config, &repo))
}

fn unit_matches(unit: &str, game: &GameEntry, layout: RepoLayout) -> bool {
    normalize_rel_path(&profile_base_dir(game, layout, &game.active_profile)) == unit
}

fn commit_summary(repo: &Path, commit: &str) -> Option<CommitInfo> {
    let out = git_command()
        .arg("-C")
        .arg(repo)
        .args([
            "log",
            "-1",
            "--date=iso",
            "--pretty=format:%H%x1f%h%x1f%ad%x1f%at%x1f%s%x1f%b",
            commit,
        ])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let mut parts = text.splitn(6, '\x1f');
    let hash = parts.next()?.to_string();
    let short = parts.next()?.to_string();
    let ts = parts.next()?.to_string();
    let unix = parts.next()?.trim().parse().unwrap_or(0);
    let subject = parts.next()?.to_string();
    let body = parts.next().unwrap_or("");
    Some(CommitInfo {
        commit_hash: hash,
        short_hash: short,
        timestamp: ts,
        label: extract_label_from_commit_message(&subject),
        message: subject,
        changed_files: Vec::new(),
        machine: body
            .lines()
            .rev()
            .find_map(|l| l.trim().strip_prefix("Machine:"))
            .map(|m| m.trim().to_string()),
        unix_time: unix,
        size_bytes: None,
        game_version: None,
        checkpoint_of: None,
    })
}

fn push_with_retry(
    config: &mut AppConfig,
    progress: Option<ProgressCallback<'_>>,
    outcome: &mut SyncOutcome,
) {
    let repo = config.local_repo_path.clone();
    if head_commit(&repo).is_none() {
        return;
    }
    if config.custom_remote().is_none()
        && let Some(reason) = ensure_github_repo(config, progress, outcome)
    {
        outcome.push_error = Some(reason);
        return;
    }
    push_commits(config, progress, outcome);
}

/// Makes sure the GitHub repository exists. Returns a reason when pushing cannot proceed.
fn ensure_github_repo(
    config: &AppConfig,
    progress: Option<ProgressCallback<'_>>,
    outcome: &mut SyncOutcome,
) -> Option<String> {
    emit_progress(
        progress,
        LogLevel::Info,
        &format!(
            "Checking remote GitHub repository '{}/{}'...",
            config.auth.github_username(),
            config.repo_name
        ),
    );
    match ensure_remote_repo_exists(
        config.auth.github_username(),
        &config.repo_name,
        config.auth.pat_token(),
        &config.auth,
    ) {
        Ok(RepoEnsureResult::AlreadyExists { .. }) => None,
        Ok(RepoEnsureResult::ExistsButPublic { repo, .. }) => {
            let repo = crate::remote_guard::GitHubRepo::from_slug(&repo);
            if crate::remote_guard::is_confirmed_public(config, &repo) {
                return None;
            }
            let refusal = crate::remote_guard::public_repository_refusal(&repo);
            emit_progress(progress, LogLevel::Warning, &refusal);
            outcome.public_repository = Some(repo.to_string());
            Some(refusal)
        }
        Ok(RepoEnsureResult::CreatedPrivate { remote_url }) => {
            emit_progress(
                progress,
                LogLevel::Success,
                &format!("Created private GitHub repository: {remote_url}"),
            );
            outcome
                .notes
                .push(format!("Created private GitHub repository: {remote_url}"));
            None
        }
        Ok(RepoEnsureResult::NeedsPatOrManual { message, .. }) => {
            emit_progress(progress, LogLevel::Warning, &message);
            Some(message)
        }
        Err(err) => {
            let msg = err.to_string();
            emit_progress(progress, LogLevel::Error, &msg);
            Some(msg)
        }
    }
}

fn push_commits(
    config: &mut AppConfig,
    progress: Option<ProgressCallback<'_>>,
    outcome: &mut SyncOutcome,
) {
    let repo = config.local_repo_path.clone();
    emit_progress(
        progress,
        LogLevel::Info,
        "Uploading snapshots to the cloud...",
    );
    let mut result =
        push_to_remote_with_url(&repo, &config.auth, config.custom_remote());
    if let Err(err) = &result
        && is_non_fast_forward_error(&err.to_string())
    {
        // Another machine pushed in the meantime: take its changes and try once more.
        emit_progress(
            progress,
            LogLevel::Info,
            "The cloud changed while syncing; combining and retrying...",
        );
        result = retry_after_combining(config, &repo);
    }
    match result {
        Ok(()) => {
            emit_progress(progress, LogLevel::Success, "Cloud copy is up to date.");
            outcome.pushed_to_remote = true;
            outcome.push_error = None;
        }
        Err(err) => {
            let msg = err.to_string();
            emit_progress(
                progress,
                LogLevel::Error,
                &format!("Git push failed: {msg}"),
            );
            outcome.push_error = Some(msg);
        }
    }
}

/// Fetches what another PC pushed meanwhile, combines it with this history, and pushes again.
fn retry_after_combining(config: &mut AppConfig, repo: &Path) -> Result<()> {
    fetch_remote_with_url(repo, &config.auth, config.custom_remote())?;
    let integrated = integrate_remote(repo, &config.machine_name)?;
    follow_copied_snapshots(config, &integrated);
    push_to_remote_with_url(repo, &config.auth, config.custom_remote())
}

// ---- Restore --------------------------------------------------------------------------

/// What restoring a snapshot would change, shown before the user confirms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestorePreview {
    pub files_in_snapshot: usize,
    pub files_live: usize,
    pub will_add: Vec<String>,
    pub will_replace: Vec<String>,
    pub will_remove: Vec<String>,
    pub snapshot_mods: Option<ModFingerprint>,
    pub snapshot_version: Option<GameVersion>,
}

/// Extracts the files of `profile_id` as they were at `commit` into a temporary folder,
/// one sub-folder per root id.
pub(crate) fn extract_profile_at(
    config: &AppConfig,
    game: &GameEntry,
    profile_id: &str,
    commit: &str,
) -> Result<(TempDir, Vec<(SaveRoot, PathBuf)>)> {
    let tmp = TempDir::new()?;
    let mut extracted = Vec::new();
    for root in game.active_roots() {
        let rel = root_repo_dir(game, config.repo_layout(), profile_id, &root);
        let dst = tmp.path().join(&root.id);
        if extract_path_at(&config.local_repo_path, commit, &rel, &dst)? {
            extracted.push((root, dst));
        }
    }
    Ok((tmp, extracted))
}

/// Compares a snapshot with the live files without changing anything.
pub fn preview_restore(
    config: &AppConfig,
    game_id: &GameId,
    commit: &Revision,
) -> Result<RestorePreview> {
    let commit = commit.as_str();
    let game = config
        .games
        .iter()
        .find(|g| g.id == game_id)
        .with_context(|| format!("Game '{game_id}' not found"))?;
    let (_tmp, extracted) =
        extract_profile_at(config, game, &game.active_profile, commit)?;
    let meta =
        read_snapshot_meta(config, game, &game.active_profile, &Revision::new(commit));
    let mut preview = RestorePreview {
        snapshot_mods: meta.as_ref().and_then(|m| m.mods.clone()),
        snapshot_version: meta.and_then(|m| m.game_version),
        ..Default::default()
    };
    for (root, dir) in &extracted {
        let filter = root_filter(config, game, root);
        let snap = expected_restored_rel_paths(dir, &filter)?;
        let live: BTreeSet<String> = gather_live_files(root, &filter)
            .files
            .iter()
            .map(|p| normalize_rel_path(p))
            .collect();
        preview.files_in_snapshot += snap.len();
        preview.files_live += live.len();
        let prefix = if root.id == PRIMARY_ROOT_ID {
            String::new()
        } else {
            format!("{}: ", root.label)
        };
        for f in &snap {
            if !live.contains(f) {
                preview.will_add.push(format!("{prefix}{f}"));
            } else {
                let snap_file = dir.join(f);
                let live_file = root.path.join(f);
                let same = if snap_file.is_file() {
                    fs::metadata(&snap_file).map(|m| m.len()).ok()
                        == fs::metadata(&live_file).map(|m| m.len()).ok()
                        && sha256_file(&snap_file).ok() == sha256_file(&live_file).ok()
                } else {
                    let manifest_path = dir.join(format!("{f}.sgm_manifest.json"));
                    fs::read_to_string(&manifest_path)
                        .ok()
                        .and_then(|raw| {
                            serde_json::from_str::<ChunkManifest>(&raw).ok()
                        })
                        .filter(|m| {
                            validate_manifest_file_name(&m.original_file_name).is_ok()
                        })
                        .is_some_and(|manifest| {
                            fs::metadata(&live_file).map(|m| m.len()).ok()
                                == Some(manifest.total_size)
                                && sha256_file(&live_file).ok().as_deref()
                                    == Some(manifest.full_sha256.as_str())
                        })
                };
                if !same {
                    preview.will_replace.push(format!("{prefix}{f}"));
                }
            }
        }
        for f in &live {
            if !snap.contains(f) {
                preview.will_remove.push(format!("{prefix}{f}"));
            }
        }
    }
    Ok(preview)
}

/// Rolls back `game_id` to `commit_hash`, restoring and reassembling save files into the game's
/// local save folder (and linked cross-provider siblings when enabled), then records the
/// restored state as a new snapshot. The files that were live before are zipped into the
/// safety folder first. Nothing is touched while the game (`running`) is on.
pub fn rollback_game_to_commit(
    config: &mut AppConfig,
    game_id: &GameId,
    commit_hash: &Revision,
    remote: RemoteMode,
    running: RunningGames<'_>,
) -> Result<usize> {
    let commit_hash = commit_hash.as_str();
    let idx = config
        .games
        .iter()
        .position(|g| g.id == game_id)
        .with_context(|| format!("Game '{game_id}' not found"))?;
    let target_game = config.games[idx].clone();
    crate::trial::ensure_not_in_trial(&target_game)?;
    if target_game.is_placeholder() {
        bail!("{} has no save folder on this PC yet.", target_game.name);
    }

    let (_tmp, extracted) = extract_profile_at(
        config,
        &target_game,
        &target_game.active_profile,
        commit_hash,
    )?;
    if extracted.is_empty() {
        bail!("That snapshot has no files for {}.", target_game.name);
    }

    let contents = contents_of_extracted(config, &target_game, &extracted)?;
    // A snapshot the player chose settles an interrupted restore of the same game.
    let restored = LiveOverwrite::of(&target_game)
        .because(OverwriteReason::Restore)
        .while_running(running)
        .over_interrupted_restore(InterruptedRule::Supersede)
        .put_in_place(config, &contents)?
        .files_in_place;

    let sync_ids = restore_linked_copies(config, &target_game, &extracted, running);
    let rolled_back = RolledBack {
        commit: commit_hash,
        files: restored,
        remote,
    };
    record_rolled_back_state(config, &target_game, &sync_ids, &rolled_back)?;
    Ok(restored)
}

/// A rollback that has put its files in place.
struct RolledBack<'a> {
    commit: &'a str,
    files: usize,
    remote: RemoteMode,
}

/// Records the restored state as the newest snapshot so the mirror and live files agree.
/// Cross-provider reconciliation is skipped on purpose: every sibling already holds the
/// restored files.
fn record_rolled_back_state(
    config: &mut AppConfig,
    target: &GameEntry,
    sync_ids: &[GameId],
    rolled_back: &RolledBack<'_>,
) -> Result<()> {
    let short = &rolled_back.commit[..rolled_back.commit.len().min(7)];
    let restored_version = read_snapshot_meta(
        config,
        target,
        &target.active_profile,
        &Revision::new(rolled_back.commit),
    )
    .and_then(|m| m.game_version);
    let outcome = sync_games(
        config,
        sync_ids,
        SyncOptions {
            remote: rolled_back.remote,
            on_conflict: ConflictOverride::KeepLocal,
            subject_override: Some(format!(
                "Rollback {}/{} to {short}",
                target.provider.slug(),
                target.game_slug,
            )),
            cross_provider: CrossProvider::Skip,
            version_override: restored_version.clone(),
            interrupted_restore: InterruptedRestorePolicy::TakeFilesAsTheyAre,
            ..Default::default()
        },
    )?;
    for id in sync_ids {
        // A game the pass could not record keeps the status that says why.
        if outcome.skipped.iter().any(|(skipped, _)| skipped == id) {
            continue;
        }
        let Some(g) = config.games.iter_mut().find(|g| g.id == *id) else {
            continue;
        };
        g.sync_state.conflict = None;
        g.sync_state.interrupted_restore = None;
        if let Some(ver) = &restored_version {
            g.version_state.saves_written_by = Some(ver.clone());
        }
        g.last_sync_status = Some(if *id == target.id {
            format!("Rolled back to {short} ({} files)", rolled_back.files)
        } else {
            format!(
                "Rolled back via {} to {short}",
                target.provider.display_name()
            )
        });
    }
    Ok(())
}

/// Puts the restored files into the copies of the game on other stores too, when it is
/// linked across stores. Returns the games to record a snapshot for: the target first, then
/// every copy that now holds the restored files. A copy that is left out because it takes no
/// part (its save folder is switched off, the snapshot has no such folder) is not touched and
/// not claimed; one that cannot be restored is left as it is, and says so in its status.
fn restore_linked_copies(
    config: &mut AppConfig,
    target: &GameEntry,
    extracted: &[(SaveRoot, PathBuf)],
    running: RunningGames<'_>,
) -> Vec<GameId> {
    let mut restored_ids = vec![target.id.clone()];
    if !target.sync_across_providers {
        return restored_ids;
    }
    let primary_folder = extracted
        .iter()
        .find(|(root, _)| root.id == PRIMARY_ROOT_ID)
        .map(|(_, folder)| folder.clone());
    let siblings: Vec<GameEntry> = config
        .games
        .iter()
        .filter(|g| {
            g.id != target.id
                && g.enabled
                && g.game_slug == target.game_slug
                && g.sync_across_providers
                && !g.is_placeholder()
        })
        .cloned()
        .collect();
    for sibling in siblings {
        let Some(folder) = primary_folder
            .as_deref()
            .filter(|_| sibling.primary_root_enabled)
        else {
            tracing::info!(game = %sibling.name, "A linked copy takes no part in the restore");
            continue;
        };
        match restore_one_linked_copy(config, &sibling, folder, running) {
            Ok(()) => restored_ids.push(sibling.id.clone()),
            Err(err) => {
                tracing::warn!(game = %sibling.name, "{err}");
                if let Some(slot) = config.games.iter_mut().find(|g| g.id == sibling.id)
                {
                    slot.last_sync_status =
                        Some(format!("Not restored together with the others: {err}"));
                }
            }
        }
    }
    restored_ids
}

fn restore_one_linked_copy(
    config: &AppConfig,
    sibling: &GameEntry,
    folder: &Path,
    running: RunningGames<'_>,
) -> Result<(), OverwriteError> {
    let root = sibling.primary_root();
    let filter = root_filter(config, sibling, &root);
    let contents = [RootContent::from_repository(
        &root,
        folder,
        &filter,
        Leftovers::Remove,
    )?];
    LiveOverwrite::of(sibling)
        .because(OverwriteReason::Restore)
        .while_running(running)
        .over_interrupted_restore(InterruptedRule::Supersede)
        .put_in_place(config, &contents)?;
    Ok(())
}

/// Resolves a pending conflict by taking the cloud version (live files are zipped first).
pub fn resolve_conflict_use_cloud(
    config: &mut AppConfig,
    game_id: &GameId,
    remote: RemoteMode,
    running: RunningGames<'_>,
) -> Result<usize> {
    let commit = config
        .games
        .iter()
        .find(|g| g.id == game_id)
        .and_then(|g| g.sync_state.conflict.as_ref())
        .map(|c| c.cloud_commit.clone())
        .with_context(|| "This game has no pending conflict.".to_string())?;
    rollback_game_to_commit(config, game_id, &Revision::new(commit), remote, running)
}

/// Resolves a pending conflict by keeping this machine's saves (they become the newest snapshot).
pub fn resolve_conflict_keep_local(
    config: &mut AppConfig,
    game_id: &GameId,
    remote: RemoteMode,
) -> Result<SyncOutcome> {
    let out = sync_games(
        config,
        std::slice::from_ref(game_id),
        SyncOptions {
            remote,
            on_conflict: ConflictOverride::KeepLocal,
            interrupted_restore: InterruptedRestorePolicy::TakeFilesAsTheyAre,
            ..Default::default()
        },
    )?;
    let recorded = !out.skipped.iter().any(|(id, _)| id == game_id);
    if let Some(g) = config.games.iter_mut().find(|g| g.id == game_id) {
        g.sync_state.conflict = None;
        if recorded {
            g.sync_state.interrupted_restore = None;
        }
    }
    Ok(out)
}

/// Loads the snapshot timeline of a game's profile, newest first, with labels resolved.
pub fn list_snapshots(
    config: &AppConfig,
    game_id: &GameId,
    profile_id: &str,
    limit: usize,
) -> Result<Vec<CommitInfo>> {
    let game = config
        .games
        .iter()
        .find(|g| g.id == game_id)
        .with_context(|| format!("Game '{game_id}' not found"))?;
    let specs = profile_pathspecs(game, config.repo_layout(), profile_id);
    let mut list = list_commits_for_paths(&config.local_repo_path, &specs, limit)?;
    for c in &mut list {
        c.label = label_for_commit(
            config,
            game_id,
            &Revision::new(&c.commit_hash),
            Some(&c.message),
        );
    }
    let needs_versions = game.version_tracking != VersionTracking::Off
        || config
            .version_checkpoints
            .iter()
            .any(|cp| cp.game_id == *game_id && cp.profile_id == profile_id);
    if needs_versions && !list.is_empty() {
        let meta_rel = profile_base_dir(game, config.repo_layout(), profile_id)
            .join(SNAPSHOT_META_FILE);
        let meta_rel_str = normalize_rel_path(&meta_rel);
        let specs: Vec<String> = list
            .iter()
            .map(|c| format!("{}:{meta_rel_str}", c.commit_hash))
            .collect();
        if let Ok(blobs) = read_blobs_at(&config.local_repo_path, &specs) {
            for (c, blob) in list.iter_mut().zip(blobs) {
                if let Some(raw) = blob
                    && let Ok(meta) = serde_json::from_slice::<SnapshotMeta>(&raw)
                {
                    c.game_version = meta.game_version;
                }
            }
        }
        for c in &mut list {
            if let Some(cp) = config.version_checkpoints.iter().find(|cp| {
                cp.game_id == *game_id
                    && cp.profile_id == profile_id
                    && hashes_match(&cp.commit_hash, &c.commit_hash)
            }) {
                c.checkpoint_of = Some(cp.version.key.clone());
            }
        }
    }
    Ok(list)
}

// ---- Removal --------------------------------------------------------------------------

/// What happens to a removed game's folder in the save repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotFolder {
    Keep,
    Delete,
}

/// Removes `game_id` from `config.games` and optionally removes its save folder from the Git
/// repository (`<local_repo_path>/<repo_subpath>`), updates `sgm_repo_metadata.json`, commits the
/// removal, and pushes to the remote in `RemoteMode::PushAndPull`.
///
/// Local game save files in `game.save_dir` are never modified or deleted.
pub fn remove_game_entry(
    config: &mut AppConfig,
    game_id: &GameId,
    snapshot_folder: SnapshotFolder,
    remote: RemoteMode,
) -> Result<RemoveGameOutcome> {
    let idx = config
        .games
        .iter()
        .position(|g| g.id == game_id)
        .with_context(|| format!("Game '{game_id}' not found"))?;
    crate::trial::ensure_not_in_trial(&config.games[idx])?;
    let removed_game = config.games.remove(idx);
    let subpath = repo_subpath_for_game(&removed_game, config.repo_layout());

    if snapshot_folder == SnapshotFolder::Keep {
        return Ok(RemoveGameOutcome {
            game_id: removed_game.id,
            game_name: removed_game.name,
            repo_subpath: subpath,
            removed_from_git: false,
            committed_sha: None,
            pushed_to_remote: false,
            push_error: None,
        });
    }

    config.save_state_labels.retain(|l| l.game_id != game_id);
    config
        .version_checkpoints
        .retain(|cp| cp.game_id != game_id);
    crate::tombstones::note_removed(
        &mut config.catalog_tombstones,
        Removed::Game {
            game_id: game_id.clone(),
        },
        Utc::now(),
    );

    // Only delete the repo subfolder if no remaining tracked game maps to the exact same subpath.
    let subpath_shared_by_remaining = config
        .games
        .iter()
        .any(|g| repo_subpath_for_game(g, config.repo_layout()) == subpath);

    let repo_game_dir = config.local_repo_path.join(&subpath);
    let mut deleted_dir = false;
    if !subpath_shared_by_remaining && repo_game_dir.exists() {
        fs::remove_dir_all(&repo_game_dir).with_context(|| {
            format!(
                "Failed to remove game folder {} from git repository",
                repo_game_dir.display()
            )
        })?;
        deleted_dir = true;
        if config.separate_folder_per_provider
            && let Some(parent) = repo_game_dir.parent()
            && parent != config.local_repo_path
            && fs::read_dir(parent)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
        {
            let _ = fs::remove_dir(parent);
        }
    }

    let mut committed_sha = None;
    let mut pushed_to_remote = false;
    let mut push_error = None;

    if config.local_repo_path.join(".git").exists() {
        if deleted_dir || config.local_repo_path.join(REPO_METADATA_FILE).exists() {
            write_repo_metadata_manifest(config)?;
        }
        let msg = format!(
            "Remove {}/{} from save repository",
            removed_game.provider.slug(),
            removed_game.game_slug
        );
        committed_sha = commit_all_if_changed(
            &config.local_repo_path,
            &with_machine(config, &msg),
        )?;

        if committed_sha.is_some()
            && remote.uses_remote()
            && config.remote_configured()
            && has_origin_remote(&config.local_repo_path)
        {
            match push_to_remote_with_url(
                &config.local_repo_path,
                &config.auth,
                config.custom_remote(),
            ) {
                Ok(()) => pushed_to_remote = true,
                Err(err) => push_error = Some(err.to_string()),
            }
        }
    }

    Ok(RemoveGameOutcome {
        game_id: removed_game.id,
        game_name: removed_game.name,
        repo_subpath: subpath,
        removed_from_git: true,
        committed_sha,
        pushed_to_remote,
        push_error,
    })
}

// ---- Full deletion of snapshots and game backups --------------------------------------

fn fetch_for_history_rewrite(
    config: &mut AppConfig,
    remote: RemoteMode,
) -> Result<bool> {
    let repo = config.local_repo_path.clone();
    let remote_ready =
        remote.uses_remote() && config.remote_configured() && has_origin_remote(&repo);
    if remote_ready
        && fetch_remote_with_url(&repo, &config.auth, config.custom_remote())?
    {
        let integrated = integrate_remote(&repo, &config.machine_name)?;
        follow_copied_snapshots(config, &integrated);
        if !integrated.conflicts.is_empty() {
            bail!(
                "Some games have different new saves here and in the cloud. Choose which to keep for those first, then try again."
            );
        }
    }
    Ok(remote_ready)
}

fn lookup_remapped(
    map: &std::collections::HashMap<String, String>,
    old: &str,
) -> Option<String> {
    map.iter()
        .find(|(from, _)| {
            !from.is_empty()
                && !old.is_empty()
                && (from.starts_with(old) || old.starts_with(from.as_str()))
        })
        .map(|(_, to)| to.clone())
}

/// Follows a history rewrite wherever this PC remembers a snapshot: labels and version pins
/// get the new id, those whose snapshot is gone are dropped. What no longer exists under its
/// old id is noted as removed, so the other PCs drop it too instead of bringing it back.
fn remap_after_rewrite(
    config: &mut AppConfig,
    report: &HistoryRewriteReport,
    drop_label: impl Fn(&SaveStateLabel) -> bool,
    drop_checkpoint: impl Fn(&VersionCheckpoint) -> bool,
) {
    let now = Utc::now();
    let mut removed = Vec::new();
    config.save_state_labels.retain_mut(|label| {
        let old = label.clone();
        let kept = !drop_label(label)
            && match lookup_remapped(&report.emitted_remap, &label.commit_hash) {
                Some(new) => {
                    label.commit_hash = new;
                    true
                }
                None => false,
            };
        if !kept || label.commit_hash != old.commit_hash {
            removed.push(Removed::Label {
                game_id: old.game_id,
                commit_hash: old.commit_hash,
            });
        }
        kept
    });
    config.version_checkpoints.retain_mut(|cp| {
        let old = cp.clone();
        let kept = !drop_checkpoint(cp)
            && match lookup_remapped(&report.emitted_remap, &cp.commit_hash) {
                Some(new) => {
                    cp.commit_hash = new;
                    true
                }
                None => false,
            };
        if !kept || cp.commit_hash != old.commit_hash {
            removed.push(checkpoint_key(&old));
        }
        kept
    });
    for item in removed {
        crate::tombstones::note_removed(&mut config.catalog_tombstones, item, now);
    }
    for game in &mut config.games {
        if let Some(conflict) = game.sync_state.conflict.as_mut() {
            match lookup_remapped(&report.parent_remap, &conflict.cloud_commit) {
                Some(new) => conflict.cloud_commit = new,
                None => game.sync_state.conflict = None,
            }
        }
        if let Some(trial) = game.trial.as_mut()
            && let Some(new) =
                lookup_remapped(&report.parent_remap, &trial.source_commit)
        {
            trial.source_commit = new;
        }
    }
}

/// Drops every label and version pin of a game whose backups are gone, and notes each as
/// removed so the other PCs drop theirs.
fn forget_snapshot_notes_of(config: &mut AppConfig, game_id: &GameId) {
    let now = Utc::now();
    let labels = config
        .save_state_labels
        .iter()
        .filter(|l| l.game_id == game_id)
        .map(|l| Removed::Label {
            game_id: l.game_id.clone(),
            commit_hash: l.commit_hash.clone(),
        });
    let pins = config
        .version_checkpoints
        .iter()
        .filter(|cp| cp.game_id == game_id)
        .map(checkpoint_key);
    let removed: Vec<Removed> = labels.chain(pins).collect();
    for item in removed {
        crate::tombstones::note_removed(&mut config.catalog_tombstones, item, now);
    }
    config.save_state_labels.retain(|l| l.game_id != game_id);
    config
        .version_checkpoints
        .retain(|cp| cp.game_id != game_id);
}

/// Summary of permanently deleting one snapshot from history.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DeleteSnapshotOutcome {
    pub game_id: GameId,
    pub profile_id: String,
    pub deleted_commit: String,
    pub remaining_snapshots: usize,
    pub repository_bytes_before: u64,
    pub repository_bytes_after: u64,
    /// `None` when no cloud copy is configured.
    pub uploaded: Option<bool>,
    pub upload_error: Option<String>,
}

/// Permanently removes a single snapshot (`commit_hash`) for `(game_id, profile_id)` from
/// SaveVault's git history (and pushes the rewritten history when `remote` is enabled).
///
/// Local live save files in the game's save folder are never modified or deleted.
pub fn delete_snapshot(
    config: &mut AppConfig,
    game_id: &GameId,
    profile_id: &str,
    commit_hash: &Revision,
    remote: RemoteMode,
) -> Result<DeleteSnapshotOutcome> {
    let game = config
        .games
        .iter()
        .find(|g| g.id == game_id)
        .cloned()
        .with_context(|| format!("Game '{game_id}' not found"))?;
    crate::trial::ensure_not_in_trial(&game)?;
    if !game.profile_ids().iter().any(|p| p == profile_id) {
        bail!("Profile '{profile_id}' not found for {}.", game.name);
    }

    let repo = config.local_repo_path.clone();
    if !repo.join(".git").exists() {
        bail!("No snapshots exist yet for {}.", game.name);
    }
    let remote_ready = fetch_for_history_rewrite(config, remote)?;
    if head_commit(&repo).is_none() {
        bail!("No snapshots exist yet for {}.", game.name);
    }

    let full_hash = resolve_commit(&repo, commit_hash.as_str()).with_context(|| {
        format!(
            "Snapshot '{}' does not exist in this repository.",
            commit_hash.as_str()
        )
    })?;

    let layout = config.repo_layout();
    let subpath = repo_subpath_for_game(&game, layout);
    let scope = HistoryScope::Profile {
        game_dir: subpath.clone(),
        profile_id: profile_id.to_string(),
    };
    let bytes_before = dir_size(&repo.join(".git"));
    let report =
        delete_snapshot_from_history(&repo, &full_hash, &scope, &config.machine_name)?;

    remap_after_rewrite(
        config,
        &report,
        |l| {
            l.game_id == game_id
                && !l.commit_hash.is_empty()
                && (l.commit_hash.starts_with(&full_hash)
                    || full_hash.starts_with(&l.commit_hash))
        },
        |cp| {
            cp.game_id == game_id
                && cp.profile_id == profile_id
                && hashes_match(&cp.commit_hash, &full_hash)
        },
    );

    let tree = current_tree(&repo);
    let target_specs = profile_pathspecs(&game, layout, profile_id);
    let remaining_snapshots =
        list_commits_for_paths(&repo, &target_specs, 100_000)?.len();

    for i in 0..config.games.len() {
        let g = &config.games[i];
        if repo_subpath_for_game(g, layout) != subpath || g.active_profile != profile_id
        {
            continue;
        }
        let specs = profile_pathspecs(g, layout, profile_id);
        let newest = list_commits_for_paths(&repo, &specs, 1)?.into_iter().next();
        match newest {
            None => {
                let g_mut = &mut config.games[i];
                g_mut.sync_state.live_fingerprint = None;
                g_mut.sync_state.mirror_digest = None;
                g_mut.last_synced_at = None;
                g_mut.active_save_label = None;
                g_mut.last_sync_status =
                    Some("Snapshot deleted (no snapshots left)".to_string());
            }
            Some(latest) => {
                let new_label = label_for_commit(
                    config,
                    &g.id,
                    &Revision::new(&latest.commit_hash),
                    Some(&latest.message),
                );
                let (new_digest, _) =
                    mirror_digest(&tree, config, g, &g.active_profile);
                let matches_live =
                    !g.is_placeholder() && live_matches_mirror(config, g, &tree);
                let new_live_fp = if matches_live {
                    Some(live_state(config, g).fingerprint)
                } else {
                    // Mark live saves as differing from the new (older) mirror so the next sync
                    // preserves live saves instead of rolling them back.
                    Some(String::new())
                };
                let g_mut = &mut config.games[i];
                g_mut.active_save_label = new_label;
                if g_mut.sync_state.mirror_digest.as_deref()
                    != Some(new_digest.as_str())
                {
                    g_mut.sync_state.mirror_digest = Some(new_digest);
                    g_mut.sync_state.live_fingerprint = new_live_fp;
                    g_mut.last_sync_status =
                        Some("Latest snapshot deleted".to_string());
                }
            }
        }
    }

    write_repo_metadata_manifest(config)?;
    let short = &full_hash[..full_hash.len().min(7)];
    commit_all_if_changed(
        &repo,
        &with_machine(
            config,
            &format!(
                "Update catalog after deleting snapshot {short} for {}",
                game.name
            ),
        ),
    )?;

    let (uploaded, upload_error) = if remote_ready {
        match push_to_remote_with_url(&repo, &config.auth, config.custom_remote()) {
            Ok(()) => (Some(true), None),
            Err(err) => (Some(false), Some(format!("{err:#}"))),
        }
    } else {
        (None, None)
    };

    Ok(DeleteSnapshotOutcome {
        game_id: game_id.clone(),
        profile_id: profile_id.to_string(),
        deleted_commit: full_hash,
        remaining_snapshots,
        repository_bytes_before: bytes_before,
        repository_bytes_after: dir_size(&repo.join(".git")),
        uploaded,
        upload_error,
    })
}

/// Whether a purged game remains tracked in configuration or is removed too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameTracking {
    /// Keep the game in `config.games` so the user can start fresh backups later.
    KeepTracked,
    /// Also stop tracking the game and add it to `ignored_game_ids`.
    RemoveGame,
}

/// Summary of purging all SaveVault backups for a game.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PurgeGameOutcome {
    pub game_id: GameId,
    pub game_name: String,
    pub repo_subpath: PathBuf,
    pub purged_from_git: bool,
    pub safety_backups_deleted: usize,
    pub trials_deleted: usize,
    pub registry_staging_deleted: bool,
    pub removed_from_config: bool,
    pub repository_bytes_before: u64,
    pub repository_bytes_after: u64,
    /// `None` when no cloud copy is configured.
    pub uploaded: Option<bool>,
    pub upload_error: Option<String>,
}

/// Permanently deletes all SaveVault backups for `game_id`: its entire git history (all
/// profiles and roots), all safety backup zips, all finished trials, and any local registry
/// staging folder, pushing the rewritten history when `remote` is enabled.
///
/// Local live save files in `game.save_dir` / `extra_roots` and the real Windows / Wine
/// registry are never modified or deleted.
pub fn purge_game_backups(
    config: &mut AppConfig,
    game_id: &GameId,
    tracking: GameTracking,
    remote: RemoteMode,
) -> Result<PurgeGameOutcome> {
    let game = config
        .games
        .iter()
        .find(|g| g.id == game_id)
        .cloned()
        .with_context(|| format!("Game '{game_id}' not found"))?;
    crate::trial::ensure_not_in_trial(&game)?;

    let layout = config.repo_layout();
    let subpath = repo_subpath_for_game(&game, layout);
    let shared: Vec<String> = config
        .games
        .iter()
        .filter(|g| g.id != game_id && repo_subpath_for_game(g, layout) == subpath)
        .map(|g| format!("{} ({})", g.name, g.id))
        .collect();
    if !shared.is_empty() {
        bail!(
            "Cannot delete all backups of {} because its repository folder ({}) is shared with: {}. Enable \"Make a separate folder in the repo per provider\" in Settings or remove the shared game first.",
            game.name,
            subpath.display(),
            shared.join(", ")
        );
    }

    let repo = config.local_repo_path.clone();
    let has_git = repo.join(".git").exists();
    let remote_ready = if has_git {
        fetch_for_history_rewrite(config, remote)?
    } else {
        false
    };
    let bytes_before = if has_git {
        dir_size(&repo.join(".git"))
    } else {
        0
    };
    let mut purged_from_git = false;

    if has_git && head_commit(&repo).is_some() {
        let scope = HistoryScope::Subtree(subpath.clone());
        if let Some(report) =
            purge_path_from_history(&repo, &scope, &config.machine_name)?
        {
            purged_from_git = true;
            remap_after_rewrite(
                config,
                &report,
                |l| l.game_id == game_id,
                |cp| cp.game_id == game_id,
            );
        } else {
            forget_snapshot_notes_of(config, game_id);
        }
    } else {
        forget_snapshot_notes_of(config, game_id);
    }

    let repo_game_dir = repo.join(&subpath);
    if repo_game_dir.exists() {
        fs::remove_dir_all(&repo_game_dir).with_context(|| {
            format!(
                "Failed to remove backup folder {} from git repository",
                repo_game_dir.display()
            )
        })?;
        if config.separate_folder_per_provider
            && let Some(parent) = repo_game_dir.parent()
            && parent != repo
            && fs::read_dir(parent)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
        {
            let _ = fs::remove_dir(parent);
        }
    }

    let safety_backups_deleted = delete_all_safety_backups(config, &game)?;
    let trials_deleted = crate::trial::delete_all_trials_for_game(config, game_id)?;
    let registry_staging_deleted = if !game.registry_keys.is_empty() {
        crate::registry::delete_staging_dir(&game)?
    } else {
        false
    };

    let now = Utc::now();
    let removed_from_config = match tracking {
        GameTracking::RemoveGame => {
            crate::tombstones::note_removed(
                &mut config.catalog_tombstones,
                Removed::Game {
                    game_id: game_id.clone(),
                },
                now,
            );
            config.games.retain(|g| g.id != game_id);
            if !config.ignored_game_ids.contains(game_id) {
                config.ignored_game_ids.push(game_id.clone());
            }
            true
        }
        GameTracking::KeepTracked => {
            for profile in &game.profiles {
                crate::tombstones::note_removed(
                    &mut config.catalog_tombstones,
                    Removed::Profile {
                        game_id: game_id.clone(),
                        profile_id: profile.id.clone(),
                    },
                    now,
                );
            }
            if let Some(g) = config.games.iter_mut().find(|g| g.id == game_id) {
                g.profiles.clear();
                g.active_profile.clear();
                g.main_profile_name = None;
                g.sync_state = crate::models::GameSyncState::default();
                g.last_synced_at = None;
                g.active_save_label = None;
                g.last_sync_status = Some("All backups deleted".to_string());
            }
            false
        }
    };

    if has_git && (purged_from_git || repo.join(REPO_METADATA_FILE).exists()) {
        write_repo_metadata_manifest(config)?;
        let msg = format!(
            "Update catalog after purging {}/{}",
            game.provider.slug(),
            game.game_slug
        );
        commit_all_if_changed(&repo, &with_machine(config, &msg))?;
    }

    let (uploaded, upload_error) = if remote_ready && head_commit(&repo).is_some() {
        match push_to_remote_with_url(&repo, &config.auth, config.custom_remote()) {
            Ok(()) => (Some(true), None),
            Err(err) => (Some(false), Some(format!("{err:#}"))),
        }
    } else {
        (None, None)
    };

    let bytes_after = if has_git {
        dir_size(&repo.join(".git"))
    } else {
        0
    };
    Ok(PurgeGameOutcome {
        game_id: game.id,
        game_name: game.name,
        repo_subpath: subpath,
        purged_from_git,
        safety_backups_deleted,
        trials_deleted,
        registry_staging_deleted,
        removed_from_config,
        repository_bytes_before: bytes_before,
        repository_bytes_after: bytes_after,
        uploaded,
        upload_error,
    })
}

/// Kept for callers that only know a single repository sub-path.
pub fn list_commits_for_game_path(
    repo: &Path,
    subpath: &Path,
) -> Result<Vec<CommitInfo>> {
    list_commits_for_path(repo, subpath)
}

/// Kind of root, re-exported for UI code that builds roots.
pub fn default_label_for_kind(kind: RootKind) -> &'static str {
    kind.display_name()
}

/// Computes total uncompressed save size (`bytes`) stored at each commit in `commits` for one
/// game and profile.
pub fn compute_snapshot_sizes(
    config: &AppConfig,
    game_id: &GameId,
    profile_id: &str,
    commits: &[CommitInfo],
) -> HashMap<String, u64> {
    let Some(game) = config.games.iter().find(|g| g.id == game_id) else {
        return HashMap::new();
    };
    let game_dir = repo_subpath_for_game(game, config.repo_layout());
    let (subpath, scope) = if profile_id.is_empty() {
        (game_dir, TreeScope::ExcludeProfiles)
    } else {
        (
            game_dir.join(PROFILES_DIR).join(profile_id),
            TreeScope::WholeSubtree,
        )
    };
    let hashes: Vec<String> = commits.iter().map(|c| c.commit_hash.clone()).collect();
    crate::git_ops::tree_sizes_for_commits(
        &config.local_repo_path,
        &hashes,
        &subpath,
        scope,
    )
}

/// Formats a byte count into a compact human-readable string (`B`, `KB`, `MB`, `GB`).
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Vault backup footprint of one game: compressed git history + safety backup zips.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameStorageStats {
    pub snapshot_bytes: u64,
    pub snapshot_raw_bytes: u64,
    pub snapshot_count: usize,
    pub safety_bytes: u64,
    pub safety_count: usize,
}

impl GameStorageStats {
    pub fn vault_bytes(&self) -> u64 {
        self.snapshot_bytes.saturating_add(self.safety_bytes)
    }
}

/// Computes per-game git snapshot footprint and safety backup zip totals for all configured games.
pub fn compute_game_storage_stats(
    config: &AppConfig,
) -> HashMap<GameId, GameStorageStats> {
    let layout = config.repo_layout();
    let game_prefixes: Vec<(&GameEntry, String)> = config
        .games
        .iter()
        .map(|g| {
            let prefix = normalize_rel_path(&repo_subpath_for_game(g, layout))
                .trim_end_matches('/')
                .to_string();
            (g, prefix)
        })
        .collect();
    let prefixes: Vec<String> = game_prefixes.iter().map(|(_, p)| p.clone()).collect();
    let history =
        crate::git_ops::history_stats_by_prefix(&config.local_repo_path, &prefixes)
            .unwrap_or_default();

    let mut out = HashMap::with_capacity(config.games.len());
    for (game, prefix) in game_prefixes {
        let hist = history.get(&prefix).cloned().unwrap_or_default();
        let backups = list_safety_backups(config, game);
        let safety_count = backups.len();
        let safety_bytes = backups.iter().map(|b| b.bytes).sum();
        out.insert(
            game.id.clone(),
            GameStorageStats {
                snapshot_bytes: hist.disk_bytes,
                snapshot_raw_bytes: hist.raw_bytes,
                snapshot_count: hist.commit_count,
                safety_bytes,
                safety_count,
            },
        );
    }
    out
}

#[cfg(test)]
mod pipe_tests {
    use super::*;

    #[test]
    fn oversized_files_are_split_for_github_even_when_splitting_is_off() {
        let mut cfg = crate::config::default_config();
        cfg.split_large_saves = false;
        cfg.custom_remote_url = None;
        assert!(!must_split_for_github(&cfg, GITHUB_MAX_FILE_BYTES - 1));
        assert!(must_split_for_github(&cfg, GITHUB_MAX_FILE_BYTES));
        // The user's own setting already covers it.
        cfg.split_large_saves = true;
        assert!(!must_split_for_github(&cfg, GITHUB_MAX_FILE_BYTES * 3));
        // A self-hosted remote has no such limit; the user's choice stands.
        cfg.split_large_saves = false;
        cfg.custom_remote_url =
            Some(crate::models::RemoteUrl::new("/mnt/nas/saves.git"));
        assert!(!must_split_for_github(&cfg, GITHUB_MAX_FILE_BYTES * 3));
    }

    fn place(relative: &str) -> UnreadablePath {
        UnreadablePath {
            path: PathBuf::from("/saves").join(relative),
            relative: PathBuf::from(relative),
            reason: "Permission denied".to_string(),
        }
    }

    #[test]
    fn the_status_of_an_incomplete_game_names_what_could_not_be_read() {
        assert_eq!(
            incomplete_status(&[place("chars")]),
            "Incomplete: chars could not be read"
        );
        assert_eq!(
            incomplete_status(&[place("chars"), place("slots"), place("mods")]),
            "Incomplete: chars and 2 more could not be read"
        );
        assert_eq!(
            incomplete_status(&[place("")]),
            "Incomplete: the save folder could not be read"
        );
    }

    #[test]
    fn a_stored_file_is_committed_only_when_the_tree_holds_the_copied_content() {
        let tree: TreeListing = [
            ("steam/g/a.sav".to_string(), "aaa".to_string()),
            ("steam/g/b.sav".to_string(), "old".to_string()),
        ]
        .into();
        let stored = ["steam/g/a.sav", "steam/g/b.sav", "steam/g/c.sav"]
            .map(String::from)
            .to_vec();
        let hashes = ["aaa", "new", "ccc"].map(String::from).to_vec();

        let missing = files_not_committed_as_copied(&stored, &hashes, &tree);

        assert_eq!(missing, vec!["steam/g/b.sav", "steam/g/c.sav"]);
    }

    fn game_with_recorded(live_fingerprint: &str, mirror_digest: &str) -> GameEntry {
        GameEntry {
            id: GameId::new("steam:g"),
            game_slug: "g".to_string(),
            save_dir: PathBuf::from("/saves"),
            enabled: true,
            sync_state: crate::models::GameSyncState {
                live_fingerprint: Some(live_fingerprint.to_string()),
                mirror_digest: Some(mirror_digest.to_string()),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_save_folder_that_could_not_be_read_never_triggers_a_download() {
        let cfg = crate::config::default_config();
        let game = game_with_recorded("recorded", "recorded");
        let stored = repo_subpath_for_game(&game, cfg.repo_layout()).join("slot1.sav");
        let tree: TreeListing =
            [(normalize_rel_path(&stored), "abc".to_string())].into();
        let unreadable_everywhere = LiveState {
            fingerprint: "now".to_string(),
            unreadable: vec![place("")],
            ..Default::default()
        };
        let empty_for_real = LiveState {
            fingerprint: "now".to_string(),
            ..Default::default()
        };
        let decide = |live: &LiveState| {
            decide_action(
                &cfg,
                &game,
                live,
                &tree,
                &IntegrationOutcome::default(),
                ConflictOverride::FollowPolicy,
            )
        };

        assert_eq!(decide(&unreadable_everywhere), Action::Nothing);
        assert_eq!(decide(&empty_for_real), Action::Download, "a wiped prefix");
    }

    /// Hashing thousands of files used to deadlock: every path was written to git before any
    /// answer was read, and both pipes filled up.
    #[test]
    fn hashing_thousands_of_files_does_not_deadlock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        let dir = tmp
            .path()
            .join("saves_with_a_long_folder_name_to_fill_the_pipe_sooner");
        fs::create_dir_all(&dir).unwrap();
        let files: Vec<PathBuf> = (0..6000)
            .map(|i| {
                let path =
                    dir.join(format!("region_{i:05}_with_a_fairly_long_file_name.dat"));
                fs::write(&path, i.to_string()).unwrap();
                path
            })
            .collect();
        let hashes = hash_objects(&repo, &files).unwrap();
        assert_eq!(hashes.len(), files.len());
        assert!(hashes.iter().all(|h| h.len() == 40));
        // Same content gives the same blob id; different content does not.
        assert_ne!(hashes[0], hashes[1]);
    }

    #[test]
    fn rollback_preserves_sync_across_providers_in_repo_metadata() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = crate::config::default_config();
        cfg.local_repo_path = tmp.path().join("repo");
        let steam_dir = tmp.path().join("steam_saves");
        let gog_dir = tmp.path().join("gog_saves");
        fs::create_dir_all(&steam_dir).unwrap();
        fs::create_dir_all(&gog_dir).unwrap();
        fs::write(steam_dir.join("slot.sav"), b"v1").unwrap();

        let mk_game = |provider: Provider, dir: PathBuf| GameEntry {
            id: GameId::for_slug(provider, "shared_quest"),
            name: "Shared Quest".into(),
            game_slug: "shared_quest".into(),
            provider,
            save_dir: dir,
            sync_across_providers: true,
            ..Default::default()
        };
        cfg.games.push(mk_game(Provider::Steam, steam_dir.clone()));
        cfg.games.push(mk_game(Provider::Gog, gog_dir.clone()));

        let id = GameId::new("steam:shared_quest");
        sync_game_in_config(&mut cfg, &id, RemoteMode::LocalOnly).unwrap();
        let first = list_snapshots(&cfg, &id, "", 10).unwrap()[0]
            .commit_hash
            .clone();

        fs::write(steam_dir.join("slot.sav"), b"v2").unwrap();
        sync_game_in_config(&mut cfg, &id, RemoteMode::LocalOnly).unwrap();

        rollback_game_to_commit(
            &mut cfg,
            &id,
            &Revision::new(first),
            RemoteMode::LocalOnly,
            RunningGames::Known(&BTreeSet::new()),
        )
        .unwrap();
        assert_eq!(fs::read(steam_dir.join("slot.sav")).unwrap(), b"v1");
        let manifest = read_repo_metadata_manifest(&cfg.local_repo_path).unwrap();
        assert!(manifest.games.iter().all(|g| g.sync_across_providers));
    }

    #[test]
    fn preview_restore_recognizes_unchanged_split_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = crate::config::default_config();
        cfg.local_repo_path = tmp.path().join("repo");
        cfg.split_large_saves = true;
        cfg.lfs_warning_threshold_mb = 1;
        cfg.chunk_size_mb = 1;
        let save_dir = tmp.path().join("saves");
        fs::create_dir_all(&save_dir).unwrap();
        let big = vec![0x42u8; 2 * 1024 * 1024];
        fs::write(save_dir.join("huge.sav"), &big).unwrap();

        let id = GameId::new("steam:big_game");
        cfg.games.push(GameEntry {
            id: id.clone(),
            name: "Big Game".into(),
            game_slug: "big_game".into(),
            provider: Provider::Steam,
            save_dir: save_dir.clone(),
            ..Default::default()
        });
        sync_game_in_config(&mut cfg, &id, RemoteMode::LocalOnly).unwrap();
        let snap = list_snapshots(&cfg, &id, "", 10).unwrap()[0]
            .commit_hash
            .clone();

        let preview = preview_restore(&cfg, &id, &Revision::new(snap)).unwrap();
        assert!(preview.will_replace.is_empty(), "{preview:?}");
        assert!(preview.will_add.is_empty());
        assert!(preview.will_remove.is_empty());
    }

    #[test]
    fn restore_root_files_leaves_live_files_intact_if_chunk_fails() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = crate::config::default_config();
        cfg.local_repo_path = tmp.path().join("data/repo");
        let save_dir = tmp.path().join("saves");
        let repo_dir = tmp.path().join("snap");
        fs::create_dir_all(&save_dir).unwrap();
        fs::create_dir_all(&repo_dir).unwrap();
        fs::write(save_dir.join("live_only.sav"), b"keep me").unwrap();

        let bad_manifest = ChunkManifest {
            original_file_name: "broken.sav".into(),
            total_size: 4,
            full_sha256: "00".repeat(32),
            chunk_size: 1024,
            chunks: vec![crate::chunker::ChunkPartInfo {
                part_file_name: "broken.sav.sgm_part.000".into(),
                index: 0,
                size: 4,
                sha256: "00".repeat(32),
            }],
        };
        fs::write(
            repo_dir.join("broken.sav.sgm_manifest.json"),
            serde_json::to_string(&bad_manifest).unwrap(),
        )
        .unwrap();

        let game = GameEntry {
            id: GameId::new("steam:test"),
            name: "Test".into(),
            game_slug: "test".into(),
            provider: Provider::Steam,
            save_dir: save_dir.clone(),
            ..Default::default()
        };
        let contents = [RootContent::from_repository(
            &game.primary_root(),
            &repo_dir,
            &root_filter(&cfg, &game, &game.primary_root()),
            Leftovers::Remove,
        )
        .unwrap()];
        assert!(
            LiveOverwrite::of(&game)
                .because(OverwriteReason::Restore)
                .while_running(RunningGames::Known(&BTreeSet::new()))
                .put_in_place(&cfg, &contents)
                .is_err()
        );
        assert_eq!(
            fs::read(save_dir.join("live_only.sav")).unwrap(),
            b"keep me"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sync_games_stops_early_under_on_error_stop_after_failures() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = crate::config::default_config();
        cfg.local_repo_path = tmp.path().join("repo");

        let make_game = |slug: &str, dir: &Path| GameEntry {
            id: GameId::new(format!("steam:{slug}")),
            name: slug.to_string(),
            game_slug: slug.to_string(),
            provider: Provider::Steam,
            save_dir: dir.to_path_buf(),
            enabled: true,
            ..Default::default()
        };

        let d1 = tmp.path().join("g1");
        let d2 = tmp.path().join("g2");
        let d3 = tmp.path().join("g3");
        for d in [&d1, &d2, &d3] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(d1.join("a.sav"), b"1").unwrap();
        fs::write(d2.join("b.sav"), b"2").unwrap();
        fs::write(d3.join("c.sav"), b"3").unwrap();
        fs::set_permissions(d2.join("b.sav"), fs::Permissions::from_mode(0o000))
            .unwrap();
        if fs::read(d2.join("b.sav")).is_ok() {
            // Running as root bypasses mode 0o000; skip gracefully.
            return;
        }

        cfg.games.push(make_game("first", &d1));
        cfg.games.push(make_game("second", &d2));
        cfg.games.push(make_game("third", &d3));

        let ids: Vec<GameId> = cfg.games.iter().map(|g| g.id.clone()).collect();
        let out = sync_games(
            &mut cfg,
            &ids,
            SyncOptions {
                on_error: OnError::StopAfterFailures(
                    std::num::NonZeroUsize::new(1).unwrap(),
                ),
                ..Default::default()
            },
        )
        .unwrap();

        let _ =
            fs::set_permissions(d2.join("b.sav"), fs::Permissions::from_mode(0o644));
        assert_eq!(out.uploaded, vec![GameId::new("steam:first")]);
        assert_eq!(out.skipped.len(), 1);
        assert_eq!(out.skipped[0].0, GameId::new("steam:second"));
        assert_eq!(out.not_attempted, vec![GameId::new("steam:third")]);
    }

    #[test]
    fn repo_catalog_preserves_favorites_and_categories_across_adopt_and_reinstate() {
        let tmp = tempfile::TempDir::new().unwrap();
        let save_a = tmp.path().join("saves_a");
        let save_b = tmp.path().join("saves_b");
        fs::create_dir_all(&save_a).unwrap();
        fs::create_dir_all(&save_b).unwrap();
        fs::write(save_a.join("slot1.sav"), b"hero").unwrap();
        fs::write(save_b.join("slot2.sav"), b"mage").unwrap();

        let mut source_cfg = crate::config::default_config();
        source_cfg.local_repo_path = tmp.path().join("repo");
        source_cfg.games.push(GameEntry {
            id: GameId::new("steam:elden_ring"),
            name: "Elden Ring".into(),
            game_slug: "elden_ring".into(),
            provider: Provider::Steam,
            save_dir: save_a,
            enabled: true,
            favorite: true,
            categories: vec!["RPG".into(), "Soulslike".into()],
            ..Default::default()
        });
        source_cfg.games.push(GameEntry {
            id: GameId::new("steam:hades"),
            name: "Hades".into(),
            game_slug: "hades".into(),
            provider: Provider::Steam,
            save_dir: save_b,
            enabled: true,
            favorite: false,
            categories: vec!["Roguelike".into()],
            ..Default::default()
        });
        source_cfg.add_category("Co-op");
        source_cfg.add_category("RPG");
        source_cfg.add_category("Roguelike");
        source_cfg.add_category("Soulslike");

        let ids: Vec<GameId> = source_cfg.games.iter().map(|g| g.id.clone()).collect();
        sync_games(&mut source_cfg, &ids, SyncOptions::default()).unwrap();

        let manifest = build_repo_metadata_manifest(&source_cfg);
        assert_eq!(
            manifest.categories,
            vec!["Co-op", "Roguelike", "RPG", "Soulslike"]
        );
        let er_meta = manifest
            .games
            .iter()
            .find(|g| g.id == "steam:elden_ring")
            .unwrap();
        assert!(er_meta.favorite);
        assert_eq!(er_meta.categories, vec!["RPG", "Soulslike"]);

        // Second PC already has Hades with local un-starred state & different categories.
        let mut pc2 = crate::config::default_config();
        pc2.local_repo_path = tmp.path().join("pc2_repo");
        pc2.games.push(GameEntry {
            id: GameId::new("steam:hades"),
            name: "Hades".into(),
            game_slug: "hades".into(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("pc2_hades"),
            enabled: true,
            favorite: false,
            categories: vec!["Action".into()],
            ..Default::default()
        });
        let added = adopt_catalog(&mut pc2, &manifest);
        assert_eq!(added, vec![GameId::new("steam:elden_ring")]);
        // Existing game keeps its local categories untouched.
        let pc2_hades = pc2.games.iter().find(|g| g.id == "steam:hades").unwrap();
        assert_eq!(pc2_hades.categories, vec!["Action"]);
        // Newly adopted placeholder receives favorite & categories from the catalog.
        let pc2_er = pc2
            .games
            .iter()
            .find(|g| g.id == "steam:elden_ring")
            .unwrap();
        assert!(pc2_er.favorite);
        assert_eq!(pc2_er.categories, vec!["RPG", "Soulslike"]);
        assert!(pc2.categories.contains(&"Co-op".to_string()));

        // Fresh reinstatement from the repository restores favorites & categories.
        let mut reinstated = crate::config::default_config();
        reinstated.local_repo_path = source_cfg.local_repo_path.clone();
        reinstated.provider_libraries.clear();
        let fallback_root = tmp.path().join("restored");
        let outcome = crate::portability::reinstate_full_structure(
            &mut reinstated,
            None,
            &fallback_root,
            RunningGames::Known(&BTreeSet::new()),
        )
        .unwrap();
        assert_eq!(outcome.games_reinstated, 2);
        assert_eq!(
            reinstated.categories,
            vec!["Co-op", "Roguelike", "RPG", "Soulslike"]
        );
        let reinstated_er = reinstated
            .games
            .iter()
            .find(|g| g.id == "steam:elden_ring")
            .unwrap();
        assert!(reinstated_er.favorite);
        assert_eq!(reinstated_er.categories, vec!["RPG", "Soulslike"]);
    }
}
