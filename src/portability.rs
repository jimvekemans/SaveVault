use crate::chunker::normalize_rel_path;
use crate::detect::{AUTO_ENABLE_CONFIDENCE, ConfigRoots, scan_installed_games};
use crate::git_ops::{
    check_out_head, checkout_path_at_commit, clone_without_checkout,
    init_or_open_local_repo, integrate_bundle, list_commits_for_path,
    mirror_remote_with_url, pull_from_remote_with_url,
};
use crate::models::GameId;
use crate::models::{
    AppConfig, AuthMethod, DetectionInfo, DetectionSource, GameEntry, Provider,
    RemoteMode, RepoGameCatalogEntry, RepoMetadataManifest, SaveStateLabel,
    SyncSelectionMode, VersionCheckpoint,
};
use crate::overwrite::{
    Leftovers, LiveOverwrite, OverwriteError, OverwriteReason, RootContent,
    RunningGames, StoredFile, StoredSource, gather_loose_files,
};
use crate::pattern::PathFilter;
use crate::providers::{ascii_game_slug, id_and_slug_for_title};
use crate::safety::{extract_archive, is_supported_archive};
use crate::sync_engine::{
    SkipReason, SyncOutcome, read_repo_metadata_manifest, sync_game_with_label,
};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use walkdir::WalkDir;

/// Summary of games, directory layout, and save state labels discovered in a repository.
#[derive(Debug, Clone)]
pub struct RepoInspection {
    pub repo_path: PathBuf,
    pub separate_folder_per_provider: bool,
    pub games: Vec<RepoGameCatalogEntry>,
    pub labels: Vec<SaveStateLabel>,
    pub categories: Vec<String>,
    pub version_checkpoints: Vec<VersionCheckpoint>,
}

/// Summary of a full post-reset structure re-instatement.
#[derive(Debug, Clone, Default)]
pub struct ReinstateOutcome {
    pub games_reinstated: usize,
    pub files_restored: usize,
    pub labels_restored: usize,
    pub game_ids: Vec<GameId>,
    /// Games that were left as they are, each with the reason: running, in a trial, on a
    /// drive that is not there, or a restore that failed (and was undone).
    pub skipped: Vec<(GameId, SkipReason)>,
}

/// Request to import a game's latest or historical save state from another accessible repository.
#[derive(Debug, Clone)]
pub struct ExternalImportRequest {
    pub source_game: RepoGameCatalogEntry,
    pub commit_hash: Option<String>,
    pub target_provider: Provider,
    pub target_save_dir: PathBuf,
    pub custom_label: Option<String>,
}

/// Request to import a save file, folder, or archive downloaded from online sources.
#[derive(Debug, Clone)]
pub struct OnlineSaveImportRequest {
    pub source_path: PathBuf,
    pub game_name: String,
    pub provider: Provider,
    pub target_save_dir: PathBuf,
    pub label: Option<String>,
    pub backup_existing_before_import: bool,
}

fn title_from_slug(slug: &str) -> String {
    slug.split('_')
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => {
                    first.to_uppercase().collect::<String>() + chars.as_str()
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn provider_from_slug(slug: &str) -> Option<Provider> {
    Provider::all().iter().copied().find(|p| p.slug() == slug)
}

/// Inspects a local save repository directory, reading `sgm_repo_metadata.json`, scanning
/// provider/game subfolders, and collecting commit labels.
pub fn inspect_repository(repo_path: &Path) -> Result<RepoInspection> {
    if !repo_path.is_dir() {
        bail!("Repository folder does not exist: {}", repo_path.display());
    }

    let manifest = read_repo_metadata_manifest(repo_path);
    let mut separate_folder_per_provider = manifest
        .as_ref()
        .map(|m| m.separate_folder_per_provider)
        .unwrap_or(true);

    let mut catalog = RepoCatalog::from_games(
        manifest
            .as_ref()
            .map(|m| m.games.clone())
            .unwrap_or_default(),
    );
    let mut labels: Vec<SaveStateLabel> = manifest
        .as_ref()
        .map(|m| m.save_state_labels.clone())
        .unwrap_or_default();

    // Also scan disk directories in case folders were added without updating metadata.
    let detected_provider_layout =
        gather_disk_games(repo_path, manifest.as_ref(), &mut catalog);

    if manifest.is_none() {
        separate_folder_per_provider = detected_provider_layout;
    }

    let mut games = catalog.games;
    gather_commit_labels(repo_path, &mut games, &mut labels);

    games.sort_by(|a, b| {
        a.game_slug
            .cmp(&b.game_slug)
            .then(a.provider.cmp(&b.provider))
    });

    let mut categories: Vec<String> = manifest
        .as_ref()
        .map(|m| m.categories.clone())
        .unwrap_or_default();
    for g in &games {
        categories.extend(g.categories.iter().cloned());
    }
    crate::models::deduplicate_and_sort_categories(&mut categories);

    let version_checkpoints = manifest
        .as_ref()
        .map(|m| m.version_checkpoints.clone())
        .unwrap_or_default();

    Ok(RepoInspection {
        repo_path: repo_path.to_path_buf(),
        separate_folder_per_provider,
        games,
        labels,
        categories,
        version_checkpoints,
    })
}

/// Games found so far, with their repository subpaths so a folder is never listed twice.
struct RepoCatalog {
    games: Vec<RepoGameCatalogEntry>,
    seen_subpaths: BTreeSet<String>,
}

impl RepoCatalog {
    fn from_games(games: Vec<RepoGameCatalogEntry>) -> Self {
        let seen_subpaths = games.iter().map(|g| g.repo_subpath.clone()).collect();
        Self {
            games,
            seen_subpaths,
        }
    }

    fn insert_game(&mut self, provider: Provider, slug: String, subpath: String) {
        if self.seen_subpaths.insert(subpath.clone()) {
            self.games.push(RepoGameCatalogEntry {
                id: GameId::for_slug(provider, &slug),
                name: title_from_slug(&slug),
                game_slug: slug,
                provider,
                app_id: None,
                repo_subpath: subpath,
                sync_selection: SyncSelectionMode::EntireFolder,
                ..Default::default()
            });
        }
    }
}

/// Adds game folders found on disk to `catalog`; returns whether any provider folder exists.
fn gather_disk_games(
    repo_path: &Path,
    manifest: Option<&RepoMetadataManifest>,
    catalog: &mut RepoCatalog,
) -> bool {
    let mut detected_provider_layout = false;
    if let Ok(top_entries) = fs::read_dir(repo_path) {
        for entry in top_entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if dir_name.starts_with('.') || dir_name.starts_with('@') {
                continue;
            }
            if let Some(provider) = provider_from_slug(dir_name) {
                detected_provider_layout = true;
                gather_provider_folder_games(&path, provider, catalog);
            } else if manifest.is_none() {
                // Flat `<game_slug>` layout
                let slug = ascii_game_slug(dir_name);
                let subpath = dir_name.to_string();
                catalog.insert_game(Provider::Steam, slug, subpath);
            }
        }
    }
    detected_provider_layout
}

fn gather_provider_folder_games(
    provider_dir: &Path,
    provider: Provider,
    catalog: &mut RepoCatalog,
) {
    if let Ok(sub_entries) = fs::read_dir(provider_dir) {
        for game_entry in sub_entries.flatten() {
            let gpath = game_entry.path();
            if !gpath.is_dir() {
                continue;
            }
            let slug = gpath
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            if slug.starts_with('.') || slug.starts_with('@') || slug.is_empty() {
                continue;
            }
            let subpath = format!("{}/{}", provider.slug(), slug);
            catalog.insert_game(provider, slug, subpath);
        }
    }
}

/// Collect commit message labels from git history if not already listed in metadata.
fn gather_commit_labels(
    repo_path: &Path,
    games: &mut [RepoGameCatalogEntry],
    labels: &mut Vec<SaveStateLabel>,
) {
    let mut known_label_keys: BTreeSet<(GameId, String)> = labels
        .iter()
        .map(|l| (l.game_id.clone(), l.commit_hash.clone()))
        .collect();

    for g in games {
        if let Ok(commits) =
            list_commits_for_path(repo_path, Path::new(&g.repo_subpath))
        {
            if g.active_save_label.is_none()
                && let Some(first) = commits.first()
                && let Some(lbl) = &first.label
            {
                g.active_save_label = Some(lbl.clone());
            }
            for c in commits {
                if let Some(lbl) = c.label
                    && known_label_keys.insert((g.id.clone(), c.commit_hash.clone()))
                {
                    labels.push(SaveStateLabel {
                        game_id: g.id.clone(),
                        commit_hash: c.commit_hash,
                        label: lbl,
                        created_at: Utc::now(),
                    });
                }
            }
        }
    }
}

fn clone_or_sync_source_into_local(
    source_url_or_path: &str,
    local_repo_path: &Path,
    auth: &AuthMethod,
) -> Result<()> {
    let src = source_url_or_path.trim();
    if src.is_empty() {
        return Ok(());
    }

    let src_path = Path::new(src);
    if src_path.exists() {
        if src_path.canonicalize().ok() == local_repo_path.canonicalize().ok() {
            return Ok(());
        }
        if src_path.join(".git").exists() {
            if !local_repo_path.join(".git").exists() {
                if let Some(parent) = local_repo_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                clone_without_checkout(src_path, local_repo_path).with_context(
                    || format!("Failed to clone {}", src_path.display()),
                )?;
                check_out_head(local_repo_path)?;
            } else {
                init_or_open_local_repo(local_repo_path, Some(src))?;
                pull_from_remote_with_url(local_repo_path, auth, Some(src))?;
            }
        } else if src_path.is_file() {
            init_or_open_local_repo(local_repo_path, None)?;
            integrate_bundle(local_repo_path, src_path, "import")?;
        } else {
            copy_dir_all(src_path, local_repo_path)?;
            init_or_open_local_repo(local_repo_path, None)?;
        }
    } else {
        // Remote URL (https://, git@, ssh://)
        init_or_open_local_repo(local_repo_path, Some(src))?;
        pull_from_remote_with_url(local_repo_path, auth, Some(src))?;
    }

    Ok(())
}

/// Where a re-instated game's saves go, and how that was decided.
struct ReinstateTarget {
    save_dir: PathBuf,
    how: TargetChoice,
}

enum TargetChoice {
    /// The game already has a save folder on this PC.
    AsTracked,
    /// Found next to the installed game, with enough certainty.
    Discovered(DetectionInfo),
    /// Nothing certain: SaveVault's own folder for restored saves.
    Fallback,
}

/// Save folders found for installed games, kept only where the scan was sure enough to write
/// into: a restore must not land in a folder that is a guess. A game is listed under its
/// slug and, when no other installed game shares it, the slug older versions gave its title
/// (a repository folder made then is still found).
fn gather_confident_locations(
    config: &AppConfig,
) -> HashMap<(Provider, String), (PathBuf, DetectionInfo)> {
    let sure: Vec<GameEntry> =
        scan_installed_games(&config.provider_libraries, None, ConfigRoots::Skip)
            .into_iter()
            .map(|(game, _)| game)
            .filter(|game| {
                let confident = game
                    .detection
                    .as_ref()
                    .is_some_and(|info| info.confidence >= AUTO_ENABLE_CONFIDENCE);
                confident && !game.is_placeholder()
            })
            .collect();
    let older_slug = |game: &GameEntry| (game.provider, ascii_game_slug(&game.name));
    let mut shared_older_slugs: HashMap<(Provider, String), usize> = HashMap::new();
    for game in &sure {
        *shared_older_slugs.entry(older_slug(game)).or_default() += 1;
    }
    let mut places = HashMap::new();
    for game in &sure {
        let Some(info) = game.detection.clone() else {
            continue;
        };
        let place = (game.save_dir.clone(), info);
        if shared_older_slugs[&older_slug(game)] == 1 {
            places.insert(older_slug(game), place.clone());
        }
        places.insert((game.provider, game.game_slug.clone()), place);
    }
    places
}

fn choose_target(
    config: &AppConfig,
    entry: &RepoGameCatalogEntry,
    places: &ReinstatePlaces<'_>,
) -> ReinstateTarget {
    let tracked = config
        .games
        .iter()
        .find(|g| g.id == entry.id)
        .filter(|g| !g.is_placeholder());
    if let Some(game) = tracked {
        return ReinstateTarget {
            save_dir: game.save_dir.clone(),
            how: TargetChoice::AsTracked,
        };
    }
    match places
        .discovered
        .get(&(entry.provider, entry.game_slug.clone()))
    {
        Some((save_dir, info)) => ReinstateTarget {
            save_dir: save_dir.clone(),
            how: TargetChoice::Discovered(info.clone()),
        },
        None => ReinstateTarget {
            save_dir: places
                .fallback_saves_root
                .join(entry.provider.slug())
                .join(&entry.game_slug),
            how: TargetChoice::Fallback,
        },
    }
}

/// The game as it will be once re-instated: the tracked entry, or a new one.
fn game_for_reinstate(
    config: &AppConfig,
    entry: &RepoGameCatalogEntry,
    target: &ReinstateTarget,
) -> GameEntry {
    let mut game = match config.games.iter().find(|g| g.id == entry.id) {
        Some(existing) => existing.clone(),
        None => GameEntry {
            id: entry.id.clone(),
            name: entry.name.clone(),
            game_slug: entry.game_slug.clone(),
            provider: entry.provider,
            app_id: entry.app_id.clone(),
            enabled: true,
            sync_across_providers: entry.sync_across_providers,
            active_save_label: entry.active_save_label.clone(),
            favorite: entry.favorite,
            version_tracking: entry.version_tracking,
            ..Default::default()
        },
    };
    let was_waiting = game.is_placeholder();
    game.save_dir = target.save_dir.clone();
    game.sync_selection = entry.sync_selection.clone();
    game.sync_across_providers = entry.sync_across_providers;
    if was_waiting {
        // A game known only from the cloud is a usable, protected game once located.
        game.enabled = true;
        game.detection = Some(match &target.how {
            TargetChoice::Discovered(info) => info.clone(),
            _ => DetectionInfo {
                source: DetectionSource::Manual,
                confidence: 100,
                reason: "Restored here from the repository.".to_string(),
                database_title: None,
            },
        });
    }
    game
}

/// Puts the repository copy of one game into its save folder, behind the safety rules. The
/// saves that are there are zipped first; nothing there is deleted.
fn restore_reinstated_game(
    config: &AppConfig,
    game: &GameEntry,
    repo_game_dir: &Path,
    running: RunningGames<'_>,
) -> Result<usize, OverwriteError> {
    let selection = match &game.sync_selection {
        SyncSelectionMode::EntireFolder => Vec::new(),
        SyncSelectionMode::SelectedFiles(list) => list.clone(),
    };
    let filter = PathFilter::new(&selection, &[] as &[&str]);
    let contents = [RootContent::from_repository(
        &game.primary_root(),
        repo_game_dir,
        &filter,
        Leftovers::Keep,
    )?];
    let report = LiveOverwrite::of(game)
        .because(OverwriteReason::RestoreAll)
        .while_running(running)
        .put_in_place(config, &contents)?;
    Ok(report.files_in_place)
}

/// What deciding where a restored game goes, and whether it may be written to, needs.
struct ReinstatePlaces<'a> {
    discovered: HashMap<(Provider, String), (PathBuf, DetectionInfo)>,
    fallback_saves_root: &'a Path,
    running: RunningGames<'a>,
}

/// What became of one game of the repository.
enum Reinstated {
    Restored { files: usize },
    Left(SkipReason),
    NotInRepository,
}

/// Re-instates the full game configuration, save state labels, and local save directories
/// from a repository after a system reset (or onto a fresh machine).
///
/// A game that is running, in a trial or not reachable is skipped and reported; the files a
/// restore replaces are zipped into the safety backups first. A game known only from the
/// cloud, or one whose location is only a guess, is restored into `fallback_saves_root`.
pub fn reinstate_full_structure(
    config: &mut AppConfig,
    source_repo_url_or_path: Option<&str>,
    fallback_saves_root: &Path,
    running: RunningGames<'_>,
) -> Result<ReinstateOutcome> {
    if let Some(src) = source_repo_url_or_path {
        clone_or_sync_source_into_local(src, &config.local_repo_path, &config.auth)?;
    }
    let inspection = inspect_repository(&config.local_repo_path)?;
    if let Some(catalog) = read_repo_metadata_manifest(&config.local_repo_path) {
        // What was deleted stays deleted when this PC writes the catalog next.
        crate::tombstones::merge(
            &mut config.catalog_tombstones,
            &catalog.removed,
            Utc::now(),
        );
    }
    config.separate_folder_per_provider = inspection.separate_folder_per_provider;
    for cat in &inspection.categories {
        config.add_category(cat);
    }
    let places = ReinstatePlaces {
        discovered: gather_confident_locations(config),
        fallback_saves_root,
        running,
    };
    let mut outcome = ReinstateOutcome::default();
    for entry in &inspection.games {
        match reinstate_game(config, entry, &places)? {
            Reinstated::Restored { files } => {
                outcome.files_restored += files;
                outcome.games_reinstated += 1;
                outcome.game_ids.push(entry.id.clone());
            }
            Reinstated::Left(reason) => {
                outcome.skipped.push((entry.id.clone(), reason))
            }
            Reinstated::NotInRepository => {}
        }
    }
    let (labels, checkpoints) = (inspection.labels, inspection.version_checkpoints);
    merge_reinstated_catalog(config, labels, checkpoints, &mut outcome);
    Ok(outcome)
}

fn reinstate_game(
    config: &mut AppConfig,
    entry: &RepoGameCatalogEntry,
    places: &ReinstatePlaces<'_>,
) -> Result<Reinstated> {
    let repo_game_dir = config.local_repo_path.join(&entry.repo_subpath);
    if !repo_game_dir.is_dir() {
        return Ok(Reinstated::NotInRepository);
    }
    let target = choose_target(config, entry, places);
    if matches!(target.how, TargetChoice::Fallback) {
        // A folder SaveVault chose itself: making it is part of the job.
        fs::create_dir_all(&target.save_dir).with_context(|| {
            format!("Failed to create {}", target.save_dir.display())
        })?;
    }
    let game = game_for_reinstate(config, entry, &target);
    match restore_reinstated_game(config, &game, &repo_game_dir, places.running) {
        Ok(files) => {
            record_reinstated_game(config, entry, game, files);
            Ok(Reinstated::Restored { files })
        }
        Err(err) => Ok(Reinstated::Left(SkipReason::from_overwrite_error(&err))),
    }
}

/// Stores a re-instated game in the configuration: the entry that was restored into.
fn record_reinstated_game(
    config: &mut AppConfig,
    entry: &RepoGameCatalogEntry,
    mut game: GameEntry,
    restored: usize,
) {
    let mut entry_categories = entry.categories.clone();
    crate::models::deduplicate_and_sort_categories(&mut entry_categories);
    for cat in &entry_categories {
        config.add_category(cat);
    }
    game.last_synced_at = Some(Utc::now());
    game.last_sync_status = Some(format!("Re-instated {restored} file(s)"));
    match config.games.iter_mut().find(|g| g.id == entry.id) {
        Some(existing) => {
            let categories_unset =
                existing.categories.is_empty() && !entry_categories.is_empty();
            existing.save_dir = game.save_dir;
            existing.enabled = game.enabled;
            existing.detection = game.detection;
            existing.sync_selection = game.sync_selection;
            existing.sync_across_providers = game.sync_across_providers;
            if entry.active_save_label.is_some() {
                existing.active_save_label = entry.active_save_label.clone();
            }
            if categories_unset {
                existing.categories = entry_categories;
            }
            existing.last_synced_at = game.last_synced_at;
            existing.last_sync_status = game.last_sync_status;
        }
        None => {
            game.categories = entry_categories;
            config.games.push(game);
        }
    }
}

fn merge_reinstated_catalog(
    config: &mut AppConfig,
    labels: Vec<SaveStateLabel>,
    checkpoints: Vec<VersionCheckpoint>,
    outcome: &mut ReinstateOutcome,
) {
    let mut existing_label_keys: BTreeSet<(GameId, String)> = config
        .save_state_labels
        .iter()
        .map(|l| (l.game_id.clone(), l.commit_hash.clone()))
        .collect();
    for lbl in labels {
        if existing_label_keys.insert((lbl.game_id.clone(), lbl.commit_hash.clone())) {
            config.save_state_labels.push(lbl);
            outcome.labels_restored += 1;
        }
    }

    let mut existing_cp_keys: BTreeSet<(GameId, String, String, String)> = config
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
    for cp in checkpoints {
        let key = (
            cp.game_id.clone(),
            cp.profile_id.clone(),
            cp.version.key.as_str().to_string(),
            cp.commit_hash.clone(),
        );
        if existing_cp_keys.insert(key) {
            config.version_checkpoints.push(cp);
        }
    }
}

/// Ensures an accessible external repository (local path or remote URL) is ready to inspect on disk.
///
/// Every URL has a cache folder of its own inside `cache_dir`, an exact copy of that remote:
/// two repositories someone shared are never mixed, and an older state of the same one is not
/// merged with the new one.
pub fn prepare_external_repo(
    source_url_or_path: &str,
    cache_dir: &Path,
    auth: &AuthMethod,
) -> Result<PathBuf> {
    let src = source_url_or_path.trim();
    if src.is_empty() {
        bail!("External repository URL or folder path cannot be empty.");
    }
    let as_path = Path::new(src);
    if as_path.is_dir() {
        return Ok(as_path.to_path_buf());
    }
    let folder = cache_dir.join(cache_folder_name(src));
    init_or_open_local_repo(&folder, Some(src))?;
    mirror_remote_with_url(&folder, auth, Some(src))?;
    Ok(folder)
}

/// A folder name for the cache of one URL: the same URL always gets the same folder, and
/// no two URLs share one.
fn cache_folder_name(url: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(url.as_bytes());
    let hex: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("url-{hex}")
}

/// The game a shared save is imported into: the tracked one pointed at the chosen folder, or
/// a new one.
fn game_to_import_into(
    config: &AppConfig,
    req: &ExternalImportRequest,
    target_id: &GameId,
) -> GameEntry {
    match config.games.iter().find(|g| g.id == *target_id) {
        Some(existing) => GameEntry {
            save_dir: req.target_save_dir.clone(),
            enabled: true,
            ..existing.clone()
        },
        None => GameEntry {
            id: target_id.clone(),
            name: req.source_game.name.clone(),
            game_slug: req.source_game.game_slug.clone(),
            provider: req.target_provider,
            app_id: req.source_game.app_id.clone(),
            save_dir: req.target_save_dir.clone(),
            enabled: true,
            ..Default::default()
        },
    }
}

/// Lays a shared repository's save folder over the game's save folder, behind the safety rules.
fn put_shared_saves_in_place(
    config: &AppConfig,
    game: &GameEntry,
    source_game_dir: &Path,
    running: RunningGames<'_>,
) -> Result<()> {
    fs::create_dir_all(&game.save_dir).with_context(|| {
        format!(
            "Failed to create target save directory {}",
            game.save_dir.display()
        )
    })?;
    let everything = PathFilter::new(&[] as &[&str], &[] as &[&str]);
    let contents = [RootContent::from_repository(
        &game.primary_root(),
        source_game_dir,
        &everything,
        Leftovers::Keep,
    )?];
    LiveOverwrite::of(game)
        .because(OverwriteReason::Import)
        .while_running(running)
        .put_in_place(config, &contents)?;
    Ok(())
}

/// The folder of the shared repository that holds the game's saves: as they are now, or checked
/// out from the commit asked for into a folder that is removed when it is dropped.
fn stage_shared_game_folder(
    external_repo_path: &Path,
    req: &ExternalImportRequest,
) -> Result<(Option<TempDir>, PathBuf)> {
    let Some(commit_hash) = req.commit_hash.as_deref() else {
        return Ok((None, external_repo_path.join(&req.source_game.repo_subpath)));
    };
    let tmp = TempDir::new()?;
    if external_repo_path.join(".git").exists() {
        clone_without_checkout(external_repo_path, tmp.path())
            .context("Failed to stage external repository")?;
        checkout_path_at_commit(
            tmp.path(),
            commit_hash,
            Path::new(&req.source_game.repo_subpath),
        )?;
    } else {
        copy_dir_all(external_repo_path, tmp.path())?;
    }
    let dir = tmp.path().join(&req.source_game.repo_subpath);
    Ok((Some(tmp), dir))
}

/// Imports a game's latest or historical commit save state from an external/shared repository
/// into the current user's save directory and own sync repository.
pub fn import_game_from_external_repo(
    config: &mut AppConfig,
    external_repo_path: &Path,
    req: &ExternalImportRequest,
    remote: RemoteMode,
    running: RunningGames<'_>,
) -> Result<SyncOutcome> {
    let (temp_holder, source_game_dir) =
        stage_shared_game_folder(external_repo_path, req)?;
    if !source_game_dir.is_dir() {
        bail!(
            "Game save directory '{}' not found in external repository",
            source_game_dir.display()
        );
    }

    let target_id = GameId::for_slug(req.target_provider, &req.source_game.game_slug);
    let game = game_to_import_into(config, req, &target_id);
    put_shared_saves_in_place(config, &game, &source_game_dir, running)?;
    drop(temp_holder);

    if let Some(existing) = config.games.iter_mut().find(|g| g.id == target_id) {
        existing.save_dir = req.target_save_dir.clone();
        existing.enabled = true;
    } else {
        config.games.push(game);
    }

    let resolved_label = req
        .custom_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| req.source_game.active_save_label.clone())
        .unwrap_or_else(|| "Imported from shared repo".to_string());

    sync_game_with_label(config, &target_id, Some(&resolved_label), remote)
}

/// Lays an online save (a file, a folder or an archive) over the game's save folder, behind
/// the safety rules. An archive is unpacked next to the data folder first, bounded like any
/// archive from elsewhere.
fn put_online_save_in_place(
    config: &AppConfig,
    game: &GameEntry,
    req: &OnlineSaveImportRequest,
    running: RunningGames<'_>,
) -> Result<()> {
    fs::create_dir_all(&req.target_save_dir).with_context(|| {
        format!(
            "Failed to create target save directory {}",
            req.target_save_dir.display()
        )
    })?;
    let unpacked = TempDir::new()?;
    let root = game.primary_root();
    let files = if req.source_path.is_dir() {
        let everything = PathFilter::new(&[] as &[&str], &[] as &[&str]);
        let content = RootContent::from_repository(
            &root,
            &req.source_path,
            &everything,
            Leftovers::Keep,
        )?;
        content.files
    } else if is_supported_archive(&req.source_path) {
        extract_archive(&req.source_path, unpacked.path())?;
        gather_loose_files(unpacked.path())?
    } else {
        let file_name = req
            .source_path
            .file_name()
            .context("Invalid online save filename")?;
        vec![StoredFile {
            rel: PathBuf::from(file_name),
            source: StoredSource::Copy(req.source_path.clone()),
        }]
    };
    let contents = [RootContent {
        root,
        files,
        leftovers: Leftovers::Keep,
    }];
    LiveOverwrite::of(game)
        .because(OverwriteReason::Import)
        .while_running(running)
        .put_in_place(config, &contents)?;
    Ok(())
}

/// Points the game at the folder the save is imported into, adding it when it is new.
fn register_online_game(
    config: &mut AppConfig,
    req: &OnlineSaveImportRequest,
    game_id: &GameId,
    (name, slug): (&str, String),
) {
    if let Some(existing) = config.games.iter_mut().find(|g| g.id == *game_id) {
        existing.save_dir = req.target_save_dir.clone();
        existing.enabled = true;
        return;
    }
    config.games.push(GameEntry {
        id: game_id.clone(),
        name: name.to_string(),
        game_slug: slug,
        provider: req.provider,
        save_dir: req.target_save_dir.clone(),
        enabled: true,
        ..Default::default()
    });
}

/// Imports a save file, folder, or archive from an online source into a game's local save
/// directory, optionally committing a pre-import backup first, then syncing with a label.
pub fn import_online_save(
    config: &mut AppConfig,
    req: &OnlineSaveImportRequest,
    remote: RemoteMode,
    running: RunningGames<'_>,
) -> Result<SyncOutcome> {
    if !req.source_path.exists() {
        bail!(
            "Online save source does not exist: {}",
            req.source_path.display()
        );
    }
    let clean_name = req.game_name.trim();
    if clean_name.is_empty() {
        bail!("Game title is required when importing an online save.");
    }

    let (game_id, slug) =
        id_and_slug_for_title(&config.games, req.provider, clean_name);
    register_online_game(config, req, &game_id, (clean_name, slug));

    // Create a snapshot of any existing local saves before overwriting.
    if req.backup_existing_before_import && dir_has_any_file(&req.target_save_dir) {
        sync_game_with_label(
            config,
            &game_id,
            Some("Pre-import backup"),
            RemoteMode::LocalOnly,
        )?;
    }
    let game = config
        .games
        .iter()
        .find(|g| g.id == game_id)
        .cloned()
        .context("game vanished")?;
    put_online_save_in_place(config, &game, req, running)?;

    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Online Import");

    sync_game_with_label(config, &game_id, Some(label), remote)
}

fn dir_has_any_file(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .any(|e| e.file_type().is_file())
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in WalkDir::new(src)
        .into_iter()
        .filter_entry(|e| e.file_name().to_str() != Some(".git"))
        .filter_map(|e| e.ok())
    {
        let rel = entry.path().strip_prefix(src)?;
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Helper to build a relative preview string for repository entries.
pub fn format_repo_entry_summary(entry: &RepoGameCatalogEntry) -> String {
    let lbl = entry
        .active_save_label
        .as_deref()
        .map(|s| format!(" [{s}]"))
        .unwrap_or_default();
    format!(
        "[{}] {} ({}){}",
        entry.provider.display_name(),
        entry.name,
        normalize_rel_path(Path::new(&entry.repo_subpath)),
        lbl
    )
}
