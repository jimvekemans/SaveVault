//! Save location detection.
//!
//! Combines four sources, best first:
//! 1. the save location database (PCGamingWiki via the Ludusavi manifest),
//! 2. Steam Cloud's `userdata` folder,
//! 3. a ranked scan of the game's prefix / install folder,
//! 4. watching which files change while the game runs (see `heuristics::learn_from_session`).
//!
//! Every result carries a confidence and a one-sentence reason so the UI can explain
//! itself and only auto-enable what it is sure about.

pub mod db;
pub mod heuristics;
pub mod mods;
pub mod template;
pub mod title;
pub mod version;

use crate::chunker::normalize_rel_path;
use crate::context::HostDirs;
use crate::models::{AccountSync, GameId};
use crate::models::{
    AppConfig, DetectionInfo, DetectionSource, GameEntry, ModSource, Platform,
    Provider, ProviderLibraryConfig, RootKind, SaveRoot, SyncSelectionMode,
};
use crate::pattern::PathFilter;
use crate::providers::{
    locate_tracked_game, older_game_id, scan_provider_libraries_on,
};
use crate::steam_accounts::{
    SteamAccountId, extract_steam_account, gather_known_steam_accounts,
    gather_steam_account_folders,
};
use db::{DbFile, DbGame, SaveDb};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use template::{PathContext, PathView, resolve_manifest_template, tokenize_path};
use walkdir::WalkDir;

/// Confidence at or above which a detected location is trusted without review.
pub const AUTO_ENABLE_CONFIDENCE: u8 = 60;
/// Files counted in one folder before the count stops.
const MEASURE_LIMIT: usize = 20_000;
/// Entries looked at in one folder before the walk stops, matching or not: a game's own
/// folder holds many files that are not saves.
const MEASURE_VISIT_LIMIT: usize = 400_000;
/// Confidence of a location the database names but the game has not created yet.
const EXPECTED_LOCATION_CONFIDENCE: u8 = 70;
/// A smart scan replaces such a location only when it is surer than the database.
const BEATS_EXPECTED_LOCATION: u8 = EXPECTED_LOCATION_CONFIDENCE + 1;
pub const LARGE_SECONDARY_ROOT_BYTES: u64 = 256 * 1024 * 1024;

/// Size / freshness of a tracked folder under its include patterns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootStats {
    pub exists: bool,
    pub files: usize,
    /// The walk gave up before the end: there are more files than counted.
    pub truncated: bool,
    pub bytes: u64,
    pub newest: Option<SystemTime>,
}

/// Counts the files a root would back up.
pub fn measure_root(path: &Path, include: &[String], exclude: &[String]) -> RootStats {
    let mut stats = RootStats {
        exists: path.is_dir(),
        ..Default::default()
    };
    if !stats.exists {
        return stats;
    }
    let mut excludes: Vec<&str> = exclude.iter().map(String::as_str).collect();
    excludes.extend(crate::pattern::BUILTIN_EXCLUDES);
    let filter = PathFilter::new(include, &excludes);
    let visited = WalkDir::new(path)
        .follow_links(true)
        .into_iter()
        .filter_map(|e| e.ok())
        .take(MEASURE_VISIT_LIMIT);
    for entry in visited {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(path) else {
            continue;
        };
        if !filter.accepts(&normalize_rel_path(rel)) {
            continue;
        }
        if stats.files >= MEASURE_LIMIT {
            stats.truncated = true;
            break;
        }
        stats.files += 1;
        if let Ok(meta) = entry.metadata() {
            stats.bytes += meta.len();
            if let Ok(m) = meta.modified() {
                stats.newest = Some(stats.newest.map_or(m, |c| c.max(m)));
            }
        }
    }
    stats
}

/// A folder detection proposes to track.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetectedRoot {
    pub kind: RootKind,
    pub id_hint: Option<String>,
    pub label_hint: Option<String>,
    pub path: PathBuf,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub template: Option<String>,
    pub stats: RootStats,
    pub steam_account_id: Option<SteamAccountId>,
}

/// Result of detecting one game's save locations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detection {
    /// Save folders, best first. Empty when nothing is known.
    pub saves: Vec<DetectedRoot>,
    /// Settings folders reported by the database.
    pub configs: Vec<DetectedRoot>,
    pub info: DetectionInfo,
    pub mod_sources: Vec<crate::models::ModSource>,
    /// Other plausible folders the user can pick from when confidence is low.
    pub alternatives: Vec<heuristics::Candidate>,
    /// Windows registry keys the database lists for this game.
    pub registry_keys: Vec<String>,
}

impl Detection {
    pub fn has_location(&self) -> bool {
        !self.saves.is_empty()
    }

    pub fn has_files(&self) -> bool {
        self.saves.iter().any(|r| r.stats.files > 0)
    }
}

/// Finds the database entry for a game using store ids first, then titles.
pub fn lookup_db_game<'a>(game: &GameEntry, db: &'a SaveDb) -> Option<&'a DbGame> {
    let numeric_id = game.app_id.as_deref().and_then(|s| s.parse::<u64>().ok());
    let by_id = match game.provider {
        Provider::Steam => numeric_id.and_then(|id| db.by_steam_id(id)),
        Provider::Gog => numeric_id.and_then(|id| db.by_gog_id(id)),
        Provider::Lutris => game.app_id.as_deref().and_then(|s| db.by_lutris_slug(s)),
        _ => None,
    };
    by_id
        .or_else(|| db.by_title(&game.name))
        .or_else(|| {
            game.install_dir
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .and_then(|n| db.by_install_dir_name(n))
        })
        // Last resort: a title that is nearly the same (never for a short or ambiguous one).
        .or_else(|| db.by_title_fuzzy(&game.name))
}

/// File name of a manifest a game (or a mod) ships in its own install folder to say where its
/// saves are. Same format as the main database; `<base>` means the install folder.
pub const SECONDARY_MANIFEST_FILE: &str = ".ludusavi.yaml";

/// A manifest a game ships lists a handful of folders; a larger file is not one.
const MAX_SHIPPED_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Loads the secondary manifest from `game`'s install folder, if it has one.
pub fn load_secondary_manifest(game: &GameEntry) -> Option<SaveDb> {
    let path = game.install_dir.as_deref()?.join(SECONDARY_MANIFEST_FILE);
    let raw = match crate::launchers::read_launcher_file_up_to(
        &path,
        MAX_SHIPPED_MANIFEST_BYTES,
    ) {
        Ok(raw) => raw?,
        Err(err) => {
            tracing::warn!("{err}; the manifest is ignored");
            return None;
        }
    };
    SaveDb::from_manifest_yaml(raw.as_bytes()).ok()
}

/// Whose word a manifest entry is. The save database is curated and downloaded; a manifest
/// in a game's install folder is whatever the game (or a mod) put there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManifestTrust {
    SaveDatabase,
    ShippedWithGame,
}

#[derive(Debug, Clone, Copy)]
struct ManifestEntry<'a> {
    game: &'a DbGame,
    trust: ManifestTrust,
}

/// The manifest entry to use for `game`: its own secondary manifest wins over the main database.
fn manifest_entry_for<'a>(
    game: &GameEntry,
    db: Option<&'a SaveDb>,
    secondary: Option<&'a SaveDb>,
) -> Option<ManifestEntry<'a>> {
    let shipped = secondary.and_then(|own| own.entry_for_single_game(&game.name));
    if let Some(entry) = shipped {
        return Some(ManifestEntry {
            game: entry,
            trust: ManifestTrust::ShippedWithGame,
        });
    }
    let entry = db.and_then(|d| lookup_db_game(game, d))?;
    Some(ManifestEntry {
        game: entry,
        trust: ManifestTrust::SaveDatabase,
    })
}

fn db_entry_for<'a>(
    game: &GameEntry,
    db: Option<&'a SaveDb>,
    secondary: Option<&'a SaveDb>,
) -> Option<&'a DbGame> {
    manifest_entry_for(game, db, secondary).map(|entry| entry.game)
}

fn store_matches(constraint: Option<&str>, provider: Provider) -> bool {
    match (constraint, provider.manifest_store()) {
        (None, _) => true,
        (Some(c), Some(p)) => c == p,
        // Unknown store (Lutris, standalone, …): anything but Microsoft Store layouts.
        (Some(c), None) => c != "microsoft",
    }
}

/// Which readings of a database path apply to this game.
fn applicable_views(
    file: &DbFile,
    provider: Provider,
    ctx: &PathContext,
) -> Vec<PathView> {
    let mut views = Vec::new();
    let windows_ok = ctx.has_windows_view();
    let native_os = match ctx.host {
        Platform::Linux => Some("linux"),
        Platform::MacOs => Some("mac"),
        Platform::Windows => None,
    };
    let mut consider = |os: Option<&str>| match os {
        None => {
            if windows_ok && !views.contains(&PathView::Windows) {
                views.push(PathView::Windows);
            }
            if native_os.is_some() && !views.contains(&PathView::Native) {
                views.push(PathView::Native);
            }
        }
        Some("windows") => {
            if windows_ok && !views.contains(&PathView::Windows) {
                views.push(PathView::Windows);
            }
        }
        Some("dos") => {
            if !views.contains(&PathView::Native) {
                views.push(PathView::Native);
            }
            if windows_ok && !views.contains(&PathView::Windows) {
                views.push(PathView::Windows);
            }
        }
        Some(os) => {
            if native_os == Some(os) && !views.contains(&PathView::Native) {
                views.push(PathView::Native);
            }
        }
    };
    if file.when.is_empty() {
        consider(None);
    } else {
        for w in &file.when {
            if store_matches(w.store.as_deref(), provider) {
                consider(w.os.as_deref());
            }
        }
    }
    views
}

fn roots_from_db(
    entry: &DbGame,
    game: &GameEntry,
    ctx: &PathContext,
) -> (Vec<DetectedRoot>, Vec<DetectedRoot>) {
    // (path, kind) -> (includes, track_everything, template)
    let mut grouped: BTreeMap<(PathBuf, RootKind), (Vec<String>, bool, String)> =
        BTreeMap::new();
    for file in &entry.files {
        for view in applicable_views(file, game.provider, ctx) {
            for resolved in resolve_manifest_template(&file.path, ctx, view) {
                let kind = if file.save {
                    RootKind::Saves
                } else {
                    RootKind::Config
                };
                let slot = grouped
                    .entry((resolved.root.clone(), kind))
                    .or_insert_with(|| (Vec::new(), false, resolved.template.clone()));
                match resolved.include {
                    // "*" beneath the root is the same as the whole folder.
                    Some(inc) if inc != "*" && inc != "**" => {
                        if !slot.0.contains(&inc) {
                            slot.0.push(inc);
                        }
                    }
                    _ => slot.1 = true,
                }
            }
        }
    }

    let mut saves = Vec::new();
    let mut configs = Vec::new();
    for ((path, kind), (include, everything, template)) in grouped {
        let include = if everything { Vec::new() } else { include };
        let stats = measure_root(&path, &include, &[]);
        let root = DetectedRoot {
            kind,
            id_hint: None,
            label_hint: None,
            path,
            include,
            exclude: Vec::new(),
            template: Some(template),
            stats,
            steam_account_id: None,
        };
        match kind {
            RootKind::Saves => saves.push(root),
            _ => configs.push(root),
        }
    }

    // Drop save roots nested inside another whole-folder save root.
    let whole: Vec<PathBuf> = saves
        .iter()
        .filter(|r| r.include.is_empty())
        .map(|r| r.path.clone())
        .collect();
    saves.retain(|r| !whole.iter().any(|w| r.path != *w && r.path.starts_with(w)));

    // Settings roots: skip ones already covered by saves, and carve nested save folders out
    // of the ones that contain them.
    configs.retain(|c| {
        !saves
            .iter()
            .any(|s| s.include.is_empty() && c.path.starts_with(&s.path))
    });
    for c in &mut configs {
        for s in &saves {
            if s.path != c.path
                && let Ok(rel) = s.path.strip_prefix(&c.path)
            {
                c.exclude.push(normalize_rel_path(rel));
            }
        }
        if !c.exclude.is_empty() {
            c.stats = measure_root(&c.path, &c.include, &c.exclude);
        }
    }

    // Best save root first: has files, then most recently written.
    saves.sort_by(|a, b| {
        (b.stats.files > 0, b.stats.newest, b.stats.exists)
            .cmp(&(a.stats.files > 0, a.stats.newest, a.stats.exists))
            .then(a.path.cmp(&b.path))
    });
    (saves, configs)
}

/// Steam Cloud folders (`userdata/<account>/<appid>/remote`) that hold files, one per account,
/// newest first.
fn steam_cloud_roots(game: &GameEntry, ctx: &PathContext) -> Vec<DetectedRoot> {
    if game.provider != Provider::Steam {
        return Vec::new();
    }
    let (Some(appid), Some(steam_folder)) =
        (game.app_id.as_deref(), ctx.library_root.as_deref())
    else {
        return Vec::new();
    };
    let mut found: Vec<DetectedRoot> = fs::read_dir(steam_folder.join("userdata"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|user| prepare_cloud_root(&user.path(), appid, ctx))
        .collect();
    found.sort_by(|a, b| {
        b.stats
            .newest
            .cmp(&a.stats.newest)
            .then_with(|| a.path.cmp(&b.path))
    });
    found
}

fn prepare_cloud_root(
    user_folder: &Path,
    appid: &str,
    ctx: &PathContext,
) -> Option<DetectedRoot> {
    let remote = user_folder.join(appid).join("remote");
    if !remote.is_dir() {
        return None;
    }
    let stats = measure_root(&remote, &[], &[]);
    if stats.files == 0 {
        return None;
    }
    let account = SteamAccountId::parse(&user_folder.file_name()?.to_string_lossy());
    Some(DetectedRoot {
        kind: RootKind::Saves,
        id_hint: account.as_ref().map(SteamAccountId::root_id),
        label_hint: account.as_ref().map(SteamAccountId::root_label),
        template: tokenize_path(&remote, ctx),
        path: remote,
        stats,
        steam_account_id: account,
        ..Default::default()
    })
}

/// For Steam games: one root per account where a save folder keeps a folder per account, and
/// every root that belongs to an account tagged with it.
fn split_saves_by_steam_account(
    game: &GameEntry,
    mut detection: Detection,
    ctx: &PathContext,
) -> Detection {
    if game.provider != Provider::Steam || detection.saves.is_empty() {
        return detection;
    }
    let known = gather_known_steam_accounts(ctx.library_root.as_deref());
    let mut saves: Vec<DetectedRoot> = std::mem::take(&mut detection.saves)
        .into_iter()
        .flat_map(|root| split_root_by_account(root, &known, ctx))
        .map(|root| tag_steam_account(root, &known))
        .collect();
    sort_by_recent_files(&mut saves);
    detection.saves = saves;
    detection
}

fn split_root_by_account(
    root: DetectedRoot,
    known: &BTreeSet<SteamAccountId>,
    ctx: &PathContext,
) -> Vec<DetectedRoot> {
    if !root.include.is_empty() {
        return vec![root];
    }
    let account_folders = gather_steam_account_folders(&root.path, known);
    if account_folders.is_empty() {
        return vec![root];
    }
    account_folders
        .into_iter()
        .map(|folder| DetectedRoot {
            kind: root.kind,
            id_hint: Some(folder.account.root_id()),
            label_hint: Some(folder.account.root_label()),
            template: tokenize_path(&folder.path, ctx),
            stats: measure_root(&folder.path, &[], &root.exclude),
            exclude: root.exclude.clone(),
            path: folder.path,
            include: Vec::new(),
            steam_account_id: Some(folder.account),
        })
        .collect()
}

fn tag_steam_account(
    mut root: DetectedRoot,
    known: &BTreeSet<SteamAccountId>,
) -> DetectedRoot {
    let account = root
        .steam_account_id
        .take()
        .or_else(|| extract_steam_account(&root.path, known));
    if let Some(account) = &account {
        root.id_hint.get_or_insert_with(|| account.root_id());
        root.label_hint.get_or_insert_with(|| account.root_label());
    }
    root.steam_account_id = account;
    root
}

/// Folders with files first, then the most recently changed.
fn sort_by_recent_files(saves: &mut [DetectedRoot]) {
    saves.sort_by(|a, b| {
        (b.stats.files > 0, b.stats.newest, b.stats.exists)
            .cmp(&(a.stats.files > 0, a.stats.newest, a.stats.exists))
            .then(a.path.cmp(&b.path))
    });
}

/// Detects where `game` keeps its saves, looking in the folders the system reports now.
pub fn detect_game(game: &GameEntry, db: Option<&SaveDb>) -> Detection {
    detect_game_on(&HostDirs::from_environment(), game, db)
}

/// Detects where `game` keeps its saves on the PC whose folders are `host`.
pub fn detect_game_on(
    host: &HostDirs,
    game: &GameEntry,
    db: Option<&SaveDb>,
) -> Detection {
    if game.provider == Provider::RetroArch && game.retroarch.is_some() {
        return crate::retroarch::detect_retroarch_roots_on(host, game);
    }
    let secondary = load_secondary_manifest(game);
    let mut det = detect_game_files(host, game, db, secondary.as_ref());
    let Some(entry) =
        db_entry_for(game, db, secondary.as_ref()).filter(|e| !e.registry.is_empty())
    else {
        return det;
    };
    det.registry_keys = entry.registry.clone();
    // A game with no save files at all, only registry keys: its exported keys are the saves.
    if det.saves.is_empty() {
        let mut probe = game.clone();
        probe.registry_keys = det.registry_keys.clone();
        if crate::registry::supported(&probe) {
            let staging = crate::registry::staging_dir(&probe);
            det.saves = vec![DetectedRoot {
                kind: RootKind::Saves,
                id_hint: None,
                label_hint: Some("Registry".to_string()),
                stats: measure_root(&staging, &[], &[]),
                path: staging,
                include: Vec::new(),
                exclude: Vec::new(),
                template: None,
                steam_account_id: None,
            }];
            det.info = DetectionInfo {
                source: DetectionSource::Database,
                confidence: 97,
                reason: format!(
                    "\"{}\" keeps its saves in the Windows registry; SaveVault exports those keys.",
                    entry.title
                ),
                database_title: Some(entry.title.clone()),
            };
        }
    }
    det
}

/// Save folders of `game` (everything except registry keys).
fn detect_game_files(
    host: &HostDirs,
    game: &GameEntry,
    db: Option<&SaveDb>,
    secondary: Option<&SaveDb>,
) -> Detection {
    let ctx = PathContext::for_game_on(host, game);
    let manifest = manifest_entry_for(game, db, secondary);
    let detection = choose_save_detection(game, manifest, &ctx);
    split_saves_by_steam_account(game, detection, &ctx)
}

/// Confidence of a folder a game's own manifest names outside the game: below
/// [`AUTO_ENABLE_CONFIDENCE`], so it is a suggestion the player confirms.
const SHIPPED_OUTSIDE_CONFIDENCE: u8 = 50;

/// What a manifest names, split into folders inside the game and folders outside it.
struct ConfinedRoots {
    saves: Vec<DetectedRoot>,
    configs: Vec<DetectedRoot>,
    outside_saves: Vec<DetectedRoot>,
}

/// Keeps what a game's own manifest names inside the game (its install folder or prefix).
/// Settings folders outside it are dropped.
fn keep_inside_game(
    saves: Vec<DetectedRoot>,
    configs: Vec<DetectedRoot>,
    ctx: &PathContext,
) -> ConfinedRoots {
    let (saves, outside_saves) = saves
        .into_iter()
        .partition(|root| ctx.is_inside_game(&root.path));
    ConfinedRoots {
        saves,
        configs: configs
            .into_iter()
            .filter(|root| ctx.is_inside_game(&root.path))
            .collect(),
        outside_saves,
    }
}

/// The first source that knows where the saves are, most trusted first.
fn choose_save_detection(
    game: &GameEntry,
    manifest: Option<ManifestEntry<'_>>,
    ctx: &PathContext,
) -> Detection {
    let db_entry = manifest.map(|m| m.game);
    let (db_saves, db_configs) = db_entry
        .map(|e| roots_from_db(e, game, ctx))
        .unwrap_or_default();
    let confined = match manifest {
        Some(m) if m.trust == ManifestTrust::ShippedWithGame => {
            keep_inside_game(db_saves, db_configs, ctx)
        }
        _ => ConfinedRoots {
            saves: db_saves,
            configs: db_configs,
            outside_saves: Vec::new(),
        },
    };
    let found = pick_save_detection(game, db_entry, &confined, ctx);
    offer_outside_folders(found, confined.outside_saves, db_entry)
}

/// Folders a game's own manifest names outside the game are never tracked on its say-so.
/// With nothing surer found they come back as one suggestion below the automatic-protection
/// confidence; otherwise they are only listed as alternatives.
fn offer_outside_folders(
    mut found: Detection,
    outside_saves: Vec<DetectedRoot>,
    db_entry: Option<&DbGame>,
) -> Detection {
    let mut outside: Vec<DetectedRoot> = outside_saves
        .into_iter()
        .filter(|root| root.stats.files > 0)
        .collect();
    if outside.is_empty() {
        return found;
    }
    let candidate = |root: &DetectedRoot| heuristics::Candidate {
        path: root.path.clone(),
        score: SHIPPED_OUTSIDE_CONFIDENCE,
        reason: "the game's own manifest names this folder, outside the game's folder"
            .to_string(),
    };
    if found.info.confidence < SHIPPED_OUTSIDE_CONFIDENCE {
        let suggested = outside.remove(0);
        found.info = DetectionInfo {
            source: DetectionSource::Database,
            confidence: SHIPPED_OUTSIDE_CONFIDENCE,
            reason: "This game's own manifest says its saves are in a folder outside the game's folder. Check it before turning protection on.".to_string(),
            database_title: db_entry.map(|e| e.title.clone()),
        };
        found.saves = vec![suggested];
        found.configs.clear();
    }
    let listed: Vec<heuristics::Candidate> = outside.iter().map(candidate).collect();
    found.alternatives.splice(0..0, listed);
    found
}

fn pick_save_detection(
    game: &GameEntry,
    db_entry: Option<&DbGame>,
    manifest_roots: &ConfinedRoots,
    ctx: &PathContext,
) -> Detection {
    let mod_sources = mods::suggest_mod_sources(game, ctx);
    let db_saves = manifest_roots.saves.clone();
    let db_configs = manifest_roots.configs.clone();

    // 1. Database, with real files on disk.
    if db_saves.iter().any(|r| r.stats.files > 0) {
        return prepare_database_detection(
            game,
            db_entry,
            db_saves,
            db_configs,
            mod_sources,
        );
    }

    // 2. Steam Cloud folders with files (one per Steam account).
    let clouds = steam_cloud_roots(game, ctx);
    if !clouds.is_empty() {
        return prepare_steam_cloud_detection(clouds, db_entry, mod_sources);
    }

    // 3. Smart scan; it must beat a location the database already names.
    let guesses = heuristics::guess_save_dirs(game, ctx);
    let smart_scan_needs = if db_saves.is_empty() {
        AUTO_ENABLE_CONFIDENCE
    } else {
        BEATS_EXPECTED_LOCATION
    };
    if guesses.first().is_some_and(|c| c.score >= smart_scan_needs) {
        return prepare_guess_detection(
            guesses,
            GuessCertainty::SmartScan,
            ctx,
            mod_sources,
        );
    }

    // 4. Database knows the location but the game has not written saves yet.
    if let Some(expected) = db_saves.into_iter().next() {
        return prepare_expected_detection(expected, guesses, db_entry, mod_sources);
    }

    // 5. A weak guess the user should confirm.
    if !guesses.is_empty() {
        return prepare_guess_detection(
            guesses,
            GuessCertainty::BestGuess,
            ctx,
            mod_sources,
        );
    }
    prepare_empty_detection(db_entry, mod_sources)
}

fn prepare_database_detection(
    game: &GameEntry,
    db_entry: Option<&DbGame>,
    db_saves: Vec<DetectedRoot>,
    db_configs: Vec<DetectedRoot>,
    mod_sources: Vec<ModSource>,
) -> Detection {
    let title = db_entry.map(|e| e.title.clone());
    let found: Vec<DetectedRoot> =
        db_saves.into_iter().filter(|r| r.stats.files > 0).collect();
    Detection {
        info: DetectionInfo {
            source: DetectionSource::Database,
            confidence: 97,
            reason: format!(
                "Matched \"{}\" in the save location database.",
                title.clone().unwrap_or_else(|| game.name.clone())
            ),
            database_title: title,
        },
        saves: found,
        configs: db_configs
            .into_iter()
            .filter(|r| r.stats.files > 0)
            .collect(),
        mod_sources,
        alternatives: Vec::new(),
        registry_keys: Vec::new(),
    }
}

fn prepare_steam_cloud_detection(
    clouds: Vec<DetectedRoot>,
    db_entry: Option<&DbGame>,
    mod_sources: Vec<ModSource>,
) -> Detection {
    let reason = if clouds.len() >= 2 {
        format!(
            "Found Steam Cloud save folders for {} Steam accounts.",
            clouds.len()
        )
    } else {
        "Found this game's Steam Cloud save folder.".to_string()
    };
    Detection {
        info: DetectionInfo {
            source: DetectionSource::SteamCloud,
            confidence: 85,
            reason,
            database_title: db_entry.map(|e| e.title.clone()),
        },
        saves: clouds,
        configs: Vec::new(),
        mod_sources,
        alternatives: Vec::new(),
        registry_keys: Vec::new(),
    }
}

/// How sure the smart scan is about its best candidate; only changes the wording.
#[derive(Debug, Clone, Copy)]
enum GuessCertainty {
    SmartScan,
    BestGuess,
}

/// Picks the first of `guesses` (which must not be empty); the next four become alternatives.
fn prepare_guess_detection(
    guesses: Vec<heuristics::Candidate>,
    certainty: GuessCertainty,
    ctx: &PathContext,
    mod_sources: Vec<ModSource>,
) -> Detection {
    let best = &guesses[0];
    let stats = measure_root(&best.path, &[], &[]);
    let reason = match certainty {
        GuessCertainty::SmartScan => format!("Smart scan: {}.", best.reason),
        GuessCertainty::BestGuess => {
            format!("Best guess, please check: {}.", best.reason)
        }
    };
    Detection {
        info: DetectionInfo {
            source: DetectionSource::Heuristic,
            confidence: best.score,
            reason,
            database_title: None,
        },
        saves: vec![DetectedRoot {
            kind: RootKind::Saves,
            id_hint: None,
            label_hint: None,
            template: tokenize_path(&best.path, ctx),
            path: best.path.clone(),
            include: Vec::new(),
            exclude: Vec::new(),
            stats,
            steam_account_id: None,
        }],
        configs: Vec::new(),
        mod_sources,
        alternatives: guesses.into_iter().skip(1).take(4).collect(),
        registry_keys: Vec::new(),
    }
}

fn prepare_expected_detection(
    expected: DetectedRoot,
    guesses: Vec<heuristics::Candidate>,
    db_entry: Option<&DbGame>,
    mod_sources: Vec<ModSource>,
) -> Detection {
    Detection {
        info: DetectionInfo {
            source: DetectionSource::Database,
            confidence: EXPECTED_LOCATION_CONFIDENCE,
            reason: "Save location is known; no saves have been written yet."
                .to_string(),
            database_title: db_entry.map(|e| e.title.clone()),
        },
        saves: vec![expected],
        configs: Vec::new(),
        mod_sources,
        alternatives: guesses.into_iter().take(4).collect(),
        registry_keys: Vec::new(),
    }
}

fn prepare_empty_detection(
    db_entry: Option<&DbGame>,
    mod_sources: Vec<ModSource>,
) -> Detection {
    Detection {
        info: DetectionInfo {
            source: DetectionSource::Heuristic,
            confidence: 0,
            reason: if db_entry.is_some() {
                "This game is known, but it has not been started on this PC yet. Play once and SaveVault picks it up."
                    .to_string()
            } else {
                "No saves found yet. Play once and SaveVault will learn where this game saves."
                    .to_string()
            },
            database_title: db_entry.map(|e| e.title.clone()),
        },
        mod_sources,
        ..Default::default()
    }
}

fn unique_root_id(existing: &[SaveRoot], base: &str) -> String {
    if !existing.iter().any(|r| r.id == base) && base != crate::models::PRIMARY_ROOT_ID
    {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|id| !existing.iter().any(|r| &r.id == id))
        .unwrap_or_else(|| base.to_string())
}

/// Whether settings folders found by detection are tracked from the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigRoots {
    Track,
    Skip,
}

/// Writes a detection into a game entry: primary save folder, extra save folders, optional
/// settings folders, and mod sources. Locations the user set by hand are left alone.
pub fn apply_detection(
    game: &mut GameEntry,
    det: &Detection,
    config_roots: ConfigRoots,
) {
    let manual = game
        .detection
        .as_ref()
        .is_some_and(|d| d.source == DetectionSource::Manual);
    if game.mod_sources.is_empty() {
        game.mod_sources = det.mod_sources.clone();
    }
    if !det.registry_keys.is_empty() {
        game.registry_keys = det.registry_keys.clone();
    }
    if manual {
        // The folder was chosen by hand; registry keys are still looked after next to it.
        crate::registry::ensure_registry_root(game);
        return;
    }
    let Some(primary) = det.saves.first() else {
        game.detection = Some(det.info.clone());
        return;
    };

    let mut previously_enabled: HashMap<PathBuf, bool> = game
        .extra_roots
        .iter()
        .map(|r| (r.path.clone(), r.enabled))
        .collect();
    if !game.save_dir.as_os_str().is_empty() {
        previously_enabled
            .entry(game.save_dir.clone())
            .or_insert(game.primary_root_enabled);
    }

    game.save_dir = primary.path.clone();
    game.save_dir_template = primary.template.clone();
    game.primary_steam_account_id = primary.steam_account_id.clone();
    game.primary_root_enabled = previously_enabled
        .get(&primary.path)
        .copied()
        .unwrap_or(true);
    game.sync_selection = if primary.include.is_empty() {
        SyncSelectionMode::EntireFolder
    } else {
        SyncSelectionMode::SelectedFiles(primary.include.clone())
    };
    game.detection = Some(det.info.clone());

    // Keep roots the user added themselves (no template, or user-labelled mod roots).
    let mut roots: Vec<SaveRoot> = game
        .extra_roots
        .iter()
        .filter(|r| r.kind == RootKind::Mods || r.template.is_none())
        .cloned()
        .collect();

    for extra in det.saves.iter().skip(1) {
        if roots
            .iter()
            .any(|r| r.path == extra.path && r.kind == RootKind::Saves)
        {
            continue;
        }
        let id = extra
            .id_hint
            .as_deref()
            .filter(|h| {
                *h != crate::models::PRIMARY_ROOT_ID
                    && !roots.iter().any(|r| r.id == *h)
            })
            .map(str::to_string)
            .unwrap_or_else(|| unique_root_id(&roots, "saves"));
        let label = extra.label_hint.clone().unwrap_or_else(|| {
            extra
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "More saves".to_string())
        });
        roots.push(SaveRoot {
            id,
            label,
            kind: RootKind::Saves,
            path: extra.path.clone(),
            include: extra.include.clone(),
            exclude: extra.exclude.clone(),
            // Very large secondary folders (replays, caches some games file under "saves")
            // are listed but left off until the user opts in.
            enabled: previously_enabled
                .get(&extra.path)
                .copied()
                .unwrap_or(extra.stats.bytes <= LARGE_SECONDARY_ROOT_BYTES),
            shared_across_profiles: false,
            template: extra.template.clone(),
            steam_account_id: extra.steam_account_id.clone(),
        });
    }
    for cfg in &det.configs {
        if roots
            .iter()
            .any(|r| r.path == cfg.path && r.kind == RootKind::Config)
        {
            continue;
        }
        let id = unique_root_id(&roots, "config");
        roots.push(SaveRoot {
            id,
            label: "Settings".to_string(),
            kind: RootKind::Config,
            path: cfg.path.clone(),
            include: cfg.include.clone(),
            exclude: cfg.exclude.clone(),
            enabled: previously_enabled
                .get(&cfg.path)
                .copied()
                .unwrap_or(config_roots == ConfigRoots::Track),
            // Graphics / key binding settings normally belong to the machine, not the character.
            shared_across_profiles: true,
            template: cfg.template.clone(),
            steam_account_id: None,
        });
    }
    game.extra_roots = roots;
    crate::registry::ensure_registry_root(game);
}

/// True when `det` points somewhere else than what the game currently tracks, and is
/// trustworthy enough to suggest.
/// The player picked, kept or confirmed this game's folder themselves: scans do not suggest
/// another one.
pub fn folder_chosen_by_player(game: &GameEntry) -> bool {
    game.detection
        .as_ref()
        .is_some_and(|d| d.source == DetectionSource::Manual)
}

pub fn detection_differs(game: &GameEntry, det: &Detection) -> bool {
    let Some(primary) = det.saves.first() else {
        return false;
    };
    if det.info.confidence < AUTO_ENABLE_CONFIDENCE {
        return false;
    }
    let current_include: Vec<String> = match &game.sync_selection {
        SyncSelectionMode::EntireFolder => Vec::new(),
        SyncSelectionMode::SelectedFiles(l) => l.clone(),
    };
    if primary.path == game.save_dir {
        return primary.include != current_include;
    }
    // Already tracking one of the other known save folders: nothing to improve.
    !det.saves.iter().any(|r| r.path == game.save_dir)
}

/// Scans every enabled launcher and detects save locations for each installed game.
pub fn scan_installed_games(
    libraries: &[ProviderLibraryConfig],
    db: Option<&SaveDb>,
    config_roots: ConfigRoots,
) -> Vec<(GameEntry, Detection)> {
    scan_installed_games_on(&HostDirs::from_environment(), libraries, db, config_roots)
}

/// [`scan_installed_games`] on the PC whose folders are `host`.
pub fn scan_installed_games_on(
    host: &HostDirs,
    libraries: &[ProviderLibraryConfig],
    db: Option<&SaveDb>,
    config_roots: ConfigRoots,
) -> Vec<(GameEntry, Detection)> {
    scan_provider_libraries_on(host, libraries)
        .into_iter()
        .map(|mut game| {
            let legacy_dir = std::mem::take(&mut game.save_dir);
            let det = detect_game_on(host, &game, db);
            apply_detection(&mut game, &det, config_roots);
            if !det.has_location() {
                // Keep the launcher-level guess only when it really exists.
                if legacy_dir.is_dir() && game.install_dir.as_deref() != Some(legacy_dir.as_path()) {
                    game.save_dir = legacy_dir;
                    game.detection = Some(DetectionInfo {
                        source: DetectionSource::Heuristic,
                        confidence: 40,
                        reason: "Best guess from the launcher's folder layout, please check.".to_string(),
                        database_title: None,
                    });
                }
            }
            game.enabled = det.info.confidence >= AUTO_ENABLE_CONFIDENCE;
            (game, det)
        })
        .collect()
}

/// What a scan changed in the configuration.
#[derive(Debug, Clone, Default)]
pub struct ScanSummary {
    pub installed: usize,
    pub added: Vec<GameId>,
    /// Games that were waiting for a location (cloud placeholders, not-yet-played) and now have one.
    pub located: Vec<GameId>,
    /// Better locations for games that are already tracked (applied only on request).
    pub suggestions: HashMap<GameId, Detection>,
    pub needs_review: Vec<GameId>,
    /// Installed games that were found but not added (automatic tracking is off).
    pub untracked: Vec<GameEntry>,
    /// Installed games the player said not to offer again (`ignored_game_ids`): neither added
    /// nor offered. The Find games button may offer them anyway (`DeclinedGames::Offer`).
    pub declined: Vec<GameEntry>,
    /// Steam account folders newly attached to games that were already tracked.
    pub account_folders_added: Vec<AddedAccountFolder>,
}

/// One Steam account's save folder that a scan attached to an already-tracked game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedAccountFolder {
    pub game: GameId,
    pub account: SteamAccountId,
    pub path: PathBuf,
    /// `Off` when the folder is large enough that it starts switched off.
    pub sync: AccountSync,
}

/// Merges scan results into the configuration without overriding the user's choices.
pub fn merge_scan_results(
    config: &mut AppConfig,
    scanned: Vec<(GameEntry, Detection)>,
) -> ScanSummary {
    merge_scan_results_on(&HostDirs::from_environment(), config, scanned)
}

/// [`merge_scan_results`] on the PC whose folders are `host`.
pub fn merge_scan_results_on(
    host: &HostDirs,
    config: &mut AppConfig,
    scanned: Vec<(GameEntry, Detection)>,
) -> ScanSummary {
    let config_roots = config.config_roots();
    let mut summary = ScanSummary {
        installed: scanned.len(),
        ..Default::default()
    };
    for (mut found, det) in scanned {
        let tracked_at = locate_tracked_game(&config.games, &mut found);
        if let Some(existing) = tracked_at.map(|at| &mut config.games[at]) {
            // Refresh install facts; they are never user-edited.
            existing.install_dir = found.install_dir.clone();
            existing.prefix_dir = found.prefix_dir.clone();
            existing.library_root = found.library_root.clone();
            if existing.app_id.is_none() {
                existing.app_id = found.app_id.clone();
            }
            if existing.mod_sources.is_empty() {
                existing.mod_sources = found.mod_sources.clone();
            }
            // Games tracked before registry support existed pick their keys up on a rescan.
            if existing.registry_keys.is_empty() && !det.registry_keys.is_empty() {
                existing.registry_keys = det.registry_keys.clone();
                crate::registry::ensure_registry_root(existing);
            }
            if existing.retroarch.is_none() && found.retroarch.is_some() {
                existing.retroarch = found.retroarch.clone();
            }

            let was_placeholder = existing.is_placeholder();
            let waiting = was_placeholder
                || (!existing.save_dir.exists()
                    && existing
                        .detection
                        .as_ref()
                        .is_none_or(|d| d.source != DetectionSource::Manual));
            if waiting && det.has_location() {
                let folder_before = existing.save_dir.clone();
                let keep_profiles = (
                    existing.profiles.clone(),
                    existing.active_profile.clone(),
                    existing.main_profile_name.clone(),
                );
                // Cloud placeholders carry their own root templates: resolve those first so
                // files land exactly where the other machine had them.
                let ctx = PathContext::for_game_on(host, existing);
                let from_template = existing
                    .save_dir_template
                    .as_deref()
                    .and_then(|t| template::resolve_own_template(t, &ctx));
                if let Some(path) = from_template {
                    existing.save_dir = path;
                    existing.detection =
                        Some(if det.info.confidence >= AUTO_ENABLE_CONFIDENCE {
                            det.info.clone()
                        } else {
                            DetectionInfo {
                                source: DetectionSource::Cloud,
                                confidence: 80,
                                reason:
                                    "Same location your other PC uses for this game."
                                        .to_string(),
                                database_title: None,
                            }
                        });
                    if existing.mod_sources.is_empty() {
                        existing.mod_sources = det.mod_sources.clone();
                    }
                } else {
                    apply_detection(existing, &det, config_roots);
                }
                for root in &mut existing.extra_roots {
                    if root.path.as_os_str().is_empty()
                        && let Some(p) = root
                            .template
                            .as_deref()
                            .and_then(|t| template::resolve_own_template(t, &ctx))
                    {
                        root.path = p;
                    }
                }
                (
                    existing.profiles,
                    existing.active_profile,
                    existing.main_profile_name,
                ) = keep_profiles;
                // Only a game that had no folder at all is switched on; one the player
                // tracks and may have switched off keeps its switch.
                if was_placeholder
                    && existing
                        .detection
                        .as_ref()
                        .is_none_or(|d| d.confidence >= AUTO_ENABLE_CONFIDENCE)
                {
                    existing.enabled = true;
                }
                if was_placeholder || existing.save_dir != folder_before {
                    summary.located.push(existing.id.clone());
                }
            } else if detection_differs(existing, &det)
                && det.has_files()
                && !folder_chosen_by_player(existing)
            {
                summary.suggestions.insert(existing.id.clone(), det);
            } else {
                let added = merge_new_steam_account_roots(existing, &det);
                summary.account_folders_added.extend(added);
                if existing.detection.is_none() && det.has_location() {
                    // Same place the older version picked: record why we trust it.
                    existing.detection = Some(det.info.clone());
                    existing.save_dir_template = det.saves[0].template.clone();
                }
            }
            continue;
        }

        let older_id = older_game_id(found.provider, &found.name);
        if config.ignored_game_ids.contains(&found.id)
            || config.ignored_game_ids.contains(&older_id)
        {
            summary.declined.push(found);
            continue;
        }
        if !config.auto_track_new_games {
            summary.untracked.push(found);
            continue;
        }
        if found
            .detection
            .as_ref()
            .is_none_or(|d| d.confidence < AUTO_ENABLE_CONFIDENCE)
        {
            summary.needs_review.push(found.id.clone());
        }
        summary.added.push(found.id.clone());
        config.games.push(found);
    }
    summary
}

/// Attaches newly discovered Steam account folders to an already-tracked Steam game, keeping
/// the user's switches and manual choices. Returns what was added, for the scan summary.
fn merge_new_steam_account_roots(
    existing: &mut GameEntry,
    det: &Detection,
) -> Vec<AddedAccountFolder> {
    let chosen_by_hand = existing
        .detection
        .as_ref()
        .is_some_and(|d| d.source == DetectionSource::Manual);
    if existing.provider != Provider::Steam || chosen_by_hand {
        return Vec::new();
    }
    if existing.primary_steam_account_id.is_none()
        && let Some(primary) = det.saves.iter().find(|r| r.path == existing.save_dir)
    {
        existing.primary_steam_account_id = primary.steam_account_id.clone();
    }
    let mut added = Vec::new();
    for root in det.saves.iter().filter(|r| r.path != existing.save_dir) {
        let Some(account) = &root.steam_account_id else {
            continue;
        };
        if let Some(tracked) = existing
            .extra_roots
            .iter_mut()
            .find(|er| er.path == root.path)
        {
            tracked
                .steam_account_id
                .get_or_insert_with(|| account.clone());
            continue;
        }
        let new_root = prepare_account_root(existing, root, account);
        added.push(AddedAccountFolder {
            game: existing.id.clone(),
            account: account.clone(),
            path: new_root.path.clone(),
            sync: if new_root.enabled {
                AccountSync::On
            } else {
                AccountSync::Off
            },
        });
        existing.extra_roots.push(new_root);
    }
    added
}

/// A new save root for one account's folder. Folders over [`LARGE_SECONDARY_ROOT_BYTES`] start
/// switched off (the scan summary says so).
fn prepare_account_root(
    existing: &GameEntry,
    root: &DetectedRoot,
    account: &SteamAccountId,
) -> SaveRoot {
    let free_hint = root.id_hint.as_deref().filter(|hint| {
        *hint != crate::models::PRIMARY_ROOT_ID
            && !existing.extra_roots.iter().any(|x| x.id == *hint)
    });
    SaveRoot {
        id: free_hint
            .map(str::to_string)
            .unwrap_or_else(|| unique_root_id(&existing.extra_roots, "saves")),
        label: root
            .label_hint
            .clone()
            .unwrap_or_else(|| account.root_label()),
        kind: RootKind::Saves,
        path: root.path.clone(),
        include: root.include.clone(),
        exclude: root.exclude.clone(),
        enabled: root.stats.bytes <= LARGE_SECONDARY_ROOT_BYTES,
        shared_across_profiles: false,
        template: root.template.clone(),
        steam_account_id: Some(account.clone()),
    }
}
