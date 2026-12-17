use crate::launchers::{WindowsDrive, gather_windows_drives};
use crate::models::GameId;
use crate::models::{
    GameEntry, Platform, Provider, ProviderLibraryConfig, SyncSelectionMode,
};
use crate::vdf::parse_vdf;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Normalizes a game title into a lowercase snake_case identifier for folder layout and cross-provider matching.
pub fn slugify_game_name(name: &str) -> String {
    let mut cleaned = name.trim().to_lowercase();
    for suffix in [
        " - enhanced edition",
        " (enhanced edition)",
        " enhanced edition",
        " - definitive edition",
        " (definitive edition)",
        " definitive edition",
        " - game of the year edition",
        " - goty edition",
        " - goty",
    ] {
        if let Some(stripped) = cleaned.strip_suffix(suffix) {
            cleaned = stripped.trim().to_string();
        }
    }

    let mut slug = String::with_capacity(cleaned.len());
    let mut prev_underscore = false;
    for ch in cleaned.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_underscore = false;
        } else if !prev_underscore && !slug.is_empty() {
            slug.push('_');
            prev_underscore = true;
        }
    }
    while slug.ends_with('_') {
        slug.pop();
    }
    if !slug.is_empty() {
        return slug;
    }
    // A title with no ASCII letters or digits (many Japanese, Chinese, Korean and Cyrillic
    // names) must still get a slug of its own: a shared "unnamed_game" would make every such
    // game collide on the same id and the same folder in the repository.
    if name.trim().is_empty() {
        return "unnamed_game".to_string();
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(name.trim().to_lowercase().as_bytes());
    let hex: String = digest.iter().take(5).map(|b| format!("{b:02x}")).collect();
    format!("game_{hex}")
}

/// Returns platform-specific default game library paths for the requested provider.
pub fn default_library_paths(
    provider: Provider,
    platform: Platform,
    home: &Path,
) -> Vec<PathBuf> {
    match (provider, platform) {
        (Provider::Steam, Platform::Linux) => vec![
            home.join(".local/share/Steam"),
            home.join(".steam/steam"),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ],
        (Provider::Steam, Platform::Windows) => vec![
            PathBuf::from(r"C:\Program Files (x86)\Steam"),
            PathBuf::from(r"C:\Steam"),
        ],
        (Provider::Steam, Platform::MacOs) => {
            vec![home.join("Library/Application Support/Steam")]
        }
        (Provider::Gog, Platform::Linux) => vec![
            home.join("GOG Games"),
            home.join(".config/heroic/gog_store"),
            home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic/gog_store"),
        ],
        (Provider::Gog, Platform::Windows) => vec![
            PathBuf::from(r"C:\Program Files (x86)\GOG Galaxy\Games"),
            PathBuf::from(r"C:\GOG Games"),
        ],
        (Provider::Gog, Platform::MacOs) => {
            vec![PathBuf::from("/Applications/GOG.com"), home.join("Applications")]
        }
        (Provider::EpicGames, Platform::Linux) => vec![
            home.join("Games/Heroic"),
            home.join(".config/heroic/legendaryConfig/legendary"),
            home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic/legendaryConfig/legendary"),
            home.join(".config/legendary"),
        ],
        (Provider::EpicGames, Platform::Windows) => vec![
            PathBuf::from(r"C:\Program Files\Epic Games"),
            PathBuf::from(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests"),
            home.join("AppData/Local/com.epicgames.eglv2"),
        ],
        (Provider::EpicGames, Platform::MacOs) => vec![
            PathBuf::from("/Users/Shared/Epic Games"),
            home.join("Library/Application Support/Epic/EpicGamesLauncher/Data/Manifests"),
        ],
        (Provider::Amazon, Platform::Linux) => vec![
            home.join(".config/heroic/nile_store"),
            home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic/nile_store"),
        ],
        (Provider::Amazon, Platform::MacOs) => {
            vec![home.join("Library/Application Support/heroic/nile_store")]
        }
        (Provider::Amazon, Platform::Windows) => vec![PathBuf::from(r"C:\Amazon Games\Library")],
        (Provider::Lutris, Platform::Linux) => vec![
            home.join(".config/lutris/games"),
            home.join(".local/share/lutris/games"),
            home.join(".var/app/net.lutris.Lutris/config/lutris/games"),
            home.join(".var/app/net.lutris.Lutris/data/lutris/games"),
        ],
        (Provider::Bottles, Platform::Linux) => vec![
            home.join(".local/share/bottles/bottles"),
            home.join(".var/app/com.usebottles.bottles/data/bottles/bottles"),
        ],
        (Provider::RetroArch, Platform::Linux) => vec![
            home.join(".config/retroarch"),
            home.join(".var/app/org.libretro.RetroArch/config/retroarch"),
        ],
        (Provider::RetroArch, Platform::MacOs) => vec![
            home.join("Library/Application Support/RetroArch"),
        ],
        (Provider::Ea, Platform::Windows) => vec![
            PathBuf::from(r"C:\Program Files\EA Games"),
            PathBuf::from(r"C:\Program Files (x86)\Origin Games"),
        ],
        (Provider::Ubisoft, Platform::Windows) => {
            vec![PathBuf::from(r"C:\Program Files (x86)\Ubisoft\Ubisoft Game Launcher")]
        }
        (Provider::Microsoft, Platform::Windows) => vec![PathBuf::from(r"C:\XboxGames")],
        (Provider::Rockstar, Platform::Windows) => vec![PathBuf::from(r"C:\Program Files\Rockstar Games")],
        (Provider::BattleNet, Platform::Windows) => vec![PathBuf::from(r"C:\ProgramData\Battle.net")],
        (Provider::BattleNet, Platform::MacOs) => vec![PathBuf::from("/Users/Shared/Battle.net")],
        (Provider::Humble, Platform::Windows) => vec![home.join("AppData/Roaming/Humble App")],
        (Provider::Humble, Platform::MacOs) => vec![home.join("Library/Application Support/Humble App")],
        // Inside Wine these are found through the prefixes Lutris, Bottles, Heroic and Faugus use.
        (Provider::Rockstar, _) | (Provider::BattleNet | Provider::Humble, Platform::Linux) => Vec::new(),
        // On Linux and macOS these launchers only run inside Wine (found through Lutris,
        // Bottles or Heroic); a folder can still be added by hand.
        (Provider::Ea | Provider::Ubisoft | Provider::Microsoft, _) => Vec::new(),
        (Provider::RetroArch, Platform::Windows) => vec![
            PathBuf::from(r"C:\RetroArch-Win64"),
        ],
        (Provider::Other, Platform::Linux) => {
            let mut paths = vec![
                home.join(".config/heroic/sideload_apps"),
                home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic/sideload_apps"),
            ];
            paths.extend(faugus_library_paths(home));
            paths
        }
        (Provider::Other, Platform::MacOs) => {
            vec![home.join("Library/Application Support/heroic/sideload_apps")]
        }
        (Provider::Lutris | Provider::Bottles, _) | (Provider::Other, Platform::Windows) => Vec::new(),
    }
}

/// Builds default provider library configurations for the host platform.
pub fn default_provider_libraries(
    platform: Platform,
    home: &Path,
) -> Vec<ProviderLibraryConfig> {
    Provider::all()
        .iter()
        .map(|&provider| ProviderLibraryConfig {
            provider,
            library_paths: default_library_paths(provider, platform, home),
            enabled: true,
        })
        .collect()
}

/// Scans all enabled provider library paths and returns discovered game entries.
pub fn scan_provider_libraries(libraries: &[ProviderLibraryConfig]) -> Vec<GameEntry> {
    let enabled: Vec<&ProviderLibraryConfig> =
        libraries.iter().filter(|l| l.enabled).collect();
    let mut found = FoundGames::default();
    for library in enabled
        .iter()
        .filter(|l| !is_windows_only_launcher(l.provider))
    {
        found.add_launcher_games(gather_launcher_games(library));
    }
    // Non-Steam shortcuts live in Steam's own files, so they follow the Steam library toggle
    // but are listed under "Other".
    if let Some(steam) = enabled.iter().find(|l| l.provider == Provider::Steam) {
        found.add_games(scan_steam_shortcuts(&steam.library_paths));
    }
    // Windows-only launchers are looked for in the Wine prefixes the launchers above found.
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let drives = gather_windows_drives(Platform::current(), &found.games, &home);
    for library in enabled
        .iter()
        .filter(|l| is_windows_only_launcher(l.provider))
    {
        found.add_launcher_games(gather_windows_launcher_games(library, &drives));
    }
    found.drop_launcher_apps_with_found_games();
    found.into_sorted()
}

fn is_windows_only_launcher(provider: Provider) -> bool {
    matches!(
        provider,
        Provider::Rockstar | Provider::BattleNet | Provider::Humble
    )
}

fn gather_launcher_games(library: &ProviderLibraryConfig) -> Vec<GameEntry> {
    let paths = &library.library_paths;
    match library.provider {
        Provider::Steam => scan_steam_paths(paths),
        Provider::Gog => scan_gog_paths(paths),
        Provider::EpicGames => scan_epic_paths(paths),
        Provider::Amazon => scan_amazon_paths(paths),
        Provider::Lutris => scan_lutris_paths(paths),
        Provider::Bottles => scan_bottles_paths(paths),
        Provider::RetroArch => crate::retroarch::scan_retroarch_paths(paths),
        Provider::Ea => scan_ea_paths(paths),
        Provider::Ubisoft => scan_ubisoft_paths(paths),
        Provider::Microsoft => scan_microsoft_paths(paths),
        Provider::Other => scan_sideload_paths(paths),
        Provider::Rockstar | Provider::BattleNet | Provider::Humble => Vec::new(),
    }
}

fn gather_windows_launcher_games(
    library: &ProviderLibraryConfig,
    drives: &[WindowsDrive],
) -> Vec<GameEntry> {
    let paths = &library.library_paths;
    match library.provider {
        Provider::Rockstar => {
            crate::launchers::rockstar::gather_rockstar_games(drives, paths)
        }
        Provider::BattleNet => {
            crate::launchers::battlenet::gather_battlenet_games(drives, paths)
        }
        Provider::Humble => {
            crate::launchers::humble::gather_humble_games(drives, paths)
        }
        _ => Vec::new(),
    }
}

/// Slugs other launchers give the Windows-only launcher apps themselves.
const LAUNCHER_APP_SLUGS: [&str; 6] = [
    "battle_net",
    "blizzard_battle_net",
    "battlenet",
    "rockstar_games_launcher",
    "humble_app",
    "humble",
];

/// Games found so far in one scan; the first launcher to report an id keeps it.
#[derive(Default)]
struct FoundGames {
    games: Vec<GameEntry>,
    seen_ids: BTreeSet<GameId>,
}

impl FoundGames {
    fn add_launcher_games(&mut self, entries: Vec<GameEntry>) {
        // A launcher's own bookkeeping folders are not games, whichever folder was scanned.
        let games = entries
            .into_iter()
            .filter(|entry| {
                !entry
                    .install_dir
                    .as_deref()
                    .is_some_and(is_launcher_metadata_dir)
            })
            .collect();
        self.add_games(games);
    }

    fn add_games(&mut self, entries: Vec<GameEntry>) {
        for entry in entries {
            if self.seen_ids.insert(entry.id.clone()) {
                self.games.push(entry);
            }
        }
    }

    /// An entry another launcher made for the Battle.net, Rockstar or Humble app itself (Lutris
    /// lists "Battle.net" as a game) is left out once the games inside that prefix were found.
    fn drop_launcher_apps_with_found_games(&mut self) {
        let prefixes_with_launcher_games: BTreeSet<PathBuf> = self
            .games
            .iter()
            .filter(|game| is_windows_only_launcher(game.provider))
            .filter_map(|game| game.prefix_dir.clone())
            .collect();
        self.games.retain(|game| {
            let is_launcher_app = LAUNCHER_APP_SLUGS.contains(&game.game_slug.as_str());
            let games_found_inside = game
                .prefix_dir
                .as_ref()
                .is_some_and(|prefix| prefixes_with_launcher_games.contains(prefix));
            !(is_launcher_app
                && games_found_inside
                && !is_windows_only_launcher(game.provider))
        });
    }

    fn into_sorted(mut self) -> Vec<GameEntry> {
        self.games.sort_by(|a, b| {
            a.game_slug
                .cmp(&b.game_slug)
                .then(a.provider.cmp(&b.provider))
        });
        self.games
    }
}

/// Merges newly discovered games into an existing list without overwriting user customizations.
/// Also flags multi-provider matches when a newly added slug exists on another provider.
pub fn merge_discovered_games(
    existing: &mut Vec<GameEntry>,
    discovered: Vec<GameEntry>,
) -> usize {
    let mut added = 0;
    for entry in discovered {
        if !existing.iter().any(|g| g.id == entry.id) {
            existing.push(entry);
            added += 1;
        }
    }
    added
}

/// Returns a sorted map of `game_slug -> providers` for games present on two or more providers.
pub fn find_multi_provider_groups(
    games: &[GameEntry],
) -> BTreeMap<String, Vec<Provider>> {
    let mut grouped: BTreeMap<String, BTreeSet<Provider>> = BTreeMap::new();
    for game in games {
        grouped
            .entry(game.game_slug.clone())
            .or_default()
            .insert(game.provider);
    }

    grouped
        .into_iter()
        .filter_map(|(slug, providers)| {
            if providers.len() >= 2 {
                Some((slug, providers.into_iter().collect()))
            } else {
                None
            }
        })
        .collect()
}

pub(crate) fn make_game_entry(
    provider: Provider,
    name: String,
    app_id: Option<String>,
    install_dir: Option<PathBuf>,
    save_dir: PathBuf,
) -> GameEntry {
    let game_slug = slugify_game_name(&name);
    let id = GameId::for_slug(provider, &game_slug);
    GameEntry {
        id,
        name,
        game_slug,
        provider,
        app_id,
        install_dir,
        save_dir,
        enabled: true,
        sync_selection: SyncSelectionMode::EntireFolder,
        ..Default::default()
    }
}

/// Returns the folder containing `drive_c` for a Wine / Proton prefix path, if it is one.
pub fn normalize_prefix_dir(prefix: &Path) -> Option<PathBuf> {
    [prefix.join("pfx"), prefix.to_path_buf()]
        .into_iter()
        .find(|p| p.join("drive_c").is_dir())
}

/// Reads Heroic's per-game settings to find the Wine prefix configured for `app_id`.
pub fn heroic_wine_prefix(app_id: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(cfg) = dirs::config_dir() {
        candidates.push(
            cfg.join("heroic/GamesConfig")
                .join(format!("{app_id}.json")),
        );
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(
            home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic/GamesConfig")
                .join(format!("{app_id}.json")),
        );
    }
    for cfg_path in candidates {
        let Ok(raw) = fs::read_to_string(&cfg_path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(prefix) = json
            .get(app_id)
            .and_then(|v| v.get("winePrefix"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            && let Some(norm) = normalize_prefix_dir(Path::new(prefix))
        {
            return Some(norm);
        }
    }
    None
}

fn resolve_save_dir_candidates(candidates: Vec<PathBuf>, fallback: PathBuf) -> PathBuf {
    for candidate in candidates {
        if candidate.is_dir() {
            return candidate;
        }
    }
    fallback
}

fn scan_steam_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    let mut all_roots = Vec::new();
    let mut seen_roots = BTreeSet::new();

    for path in paths {
        if !path.exists() {
            continue;
        }
        if seen_roots.insert(path.clone()) {
            all_roots.push(path.clone());
        }
        for vdf_rel in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
            let vdf_path = path.join(vdf_rel);
            if let Ok(content) = fs::read_to_string(&vdf_path) {
                for extra_root in parse_steam_libraryfolders_vdf(&content) {
                    if extra_root.exists() && seen_roots.insert(extra_root.clone()) {
                        all_roots.push(extra_root);
                    }
                }
            }
        }
    }

    for root in &all_roots {
        let steamapps =
            if root.file_name().and_then(|n| n.to_str()) == Some("steamapps") {
                root.clone()
            } else {
                root.join("steamapps")
            };

        let mut found_manifest = false;
        if let Ok(entries) = fs::read_dir(&steamapps) {
            for entry in entries.flatten() {
                let path = entry.path();
                let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if fname.starts_with("appmanifest_")
                    && fname.ends_with(".acf")
                    && let Ok(content) = fs::read_to_string(&path)
                    && let Some(SteamAppManifest {
                        appid,
                        name,
                        installdir,
                        ..
                    }) = parse_steam_acf(&content)
                {
                    found_manifest = true;
                    if is_steam_runtime_or_tool(&name) {
                        continue;
                    }
                    let install_path = steamapps.join("common").join(&installdir);
                    let save_dir = resolve_steam_save_dir(
                        &all_roots,
                        &steamapps,
                        &appid,
                        &name,
                        &install_path,
                    );
                    let mut entry = make_game_entry(
                        Provider::Steam,
                        name,
                        Some(appid.clone()),
                        Some(install_path),
                        save_dir,
                    );
                    entry.prefix_dir = all_roots
                        .iter()
                        .map(|r| steamapps_dir_of(r))
                        .chain(std::iter::once(steamapps.clone()))
                        .find_map(|sa| {
                            normalize_prefix_dir(&sa.join("compatdata").join(&appid))
                        });
                    entry.library_root = steam_userdata_root(&all_roots)
                        .or_else(|| steamapps.parent().map(Path::to_path_buf));
                    results.push(entry);
                }
            }
        }

        if !found_manifest && !steamapps.exists() {
            scan_direct_subdirectories(Provider::Steam, root, &mut results);
        }
    }

    results
}

fn steamapps_dir_of(root: &Path) -> PathBuf {
    if root.file_name().and_then(|n| n.to_str()) == Some("steamapps") {
        root.to_path_buf()
    } else {
        root.join("steamapps")
    }
}

/// The Steam root that holds `userdata` (games on secondary drives still keep it there).
fn steam_userdata_root(all_roots: &[PathBuf]) -> Option<PathBuf> {
    all_roots
        .iter()
        .find(|r| r.join("userdata").is_dir())
        .cloned()
}

fn is_steam_runtime_or_tool(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains("steamworks common redistributables")
        || lower.starts_with("proton ")
        || lower.starts_with("proton-")
        || lower == "proton"
        || lower.starts_with("steam linux runtime")
        || lower.starts_with("steamvr")
        || lower.contains("dedicated server")
        || lower.ends_with(" sdk")
        || lower.starts_with("steam controller")
}

fn is_proton_boilerplate_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "microsoft"
            | "temp"
            | "packages"
            | "connecteddevicesplatform"
            | "comms"
            | "d3dscache"
            | "nvidia"
            | "dxvk"
            | "easyanticheat"
            | "steam"
            | "cache"
            | "programs"
            | "unrealengine"
            | "crashreportclient"
            | "cef_cache"
            | "fontconfig"
            | "pip"
            | "desktop"
            | "music"
            | "pictures"
            | "videos"
            | "downloads"
            | "templates"
            | "favorites"
            | "links"
            | "contacts"
            | "searches"
            | "start menu"
            | "my games"
            | "my music"
            | "my pictures"
            | "my videos"
            | "redengine"
            | "mod.io"
            | "public"
            | "application data"
            | "local settings"
    )
}

pub(crate) fn refine_discovered_save_dir(candidate: PathBuf) -> PathBuf {
    refine_discovered_save_dir_depth(candidate, 0)
}

fn refine_discovered_save_dir_depth(candidate: PathBuf, depth: usize) -> PathBuf {
    // Prefer focused save subdirectories so transient caches/demos aren't synced.
    let rl_savedata = candidate.join("TAGame").join("SaveData");
    if rl_savedata.is_dir() {
        return rl_savedata;
    }
    let ue_saves = candidate.join("Saved").join("SaveGames");
    if ue_saves.is_dir() {
        return ue_saves;
    }
    if depth >= crate::detect::heuristics::MAX_REFINE_DEPTH {
        return candidate;
    }
    // If wrapper vendor folder has no direct files and one non-numeric subfolder (e.g. Rockstar Games/Red Dead Redemption 2).
    if let Ok(entries) = fs::read_dir(&candidate) {
        let mut has_files = false;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            let fname = entry.file_name();
            let name = fname.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
                continue;
            }
            if p.is_file() {
                has_files = true;
            } else if p.is_dir() && !is_proton_boilerplate_dir(&name) {
                subdirs.push(p);
            }
        }
        if !has_files
            && subdirs.len() == 1
            && let Some(only) = subdirs.into_iter().next()
            && only
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.chars().all(|c| c.is_ascii_digit()))
        {
            return refine_discovered_save_dir_depth(only, depth + 1);
        }
    }
    candidate
}

fn scan_proton_prefix_save_dirs(compat_user: &Path) -> Option<PathBuf> {
    if !compat_user.is_dir() {
        return None;
    }
    let roots = [
        compat_user.join("Saved Games"),
        compat_user.join("Documents").join("My Games"),
        compat_user.join("Documents"),
        compat_user.join("AppData").join("Roaming"),
        compat_user.join("AppData").join("Local"),
        compat_user.join("AppData").join("LocalLow"),
    ];
    for container in roots {
        let Ok(entries) = fs::read_dir(&container) else {
            continue;
        };
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if !path.is_dir() {
                    return None;
                }
                let name = path.file_name().and_then(|n| n.to_str())?;
                if name.starts_with('.') || is_proton_boilerplate_dir(name) {
                    return None;
                }
                if fs::read_dir(&path).ok()?.next().is_some() {
                    Some(refine_discovered_save_dir(path))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort();
        if let Some(found) = candidates.into_iter().next() {
            return Some(found);
        }
    }
    None
}

fn resolve_steam_save_dir(
    all_roots: &[PathBuf],
    steamapps: &Path,
    appid: &str,
    game_name: &str,
    install_path: &Path,
) -> PathBuf {
    let compat_user = steamapps
        .join("compatdata")
        .join(appid)
        .join("pfx/drive_c/users/steamuser");

    let exact_candidates = [
        compat_user.join("Saved Games").join(game_name),
        compat_user.join("Documents/My Games").join(game_name),
        compat_user.join("Documents").join(game_name),
        compat_user.join("AppData/Local").join(game_name),
        compat_user.join("AppData/Roaming").join(game_name),
        compat_user.join("AppData/LocalLow").join(game_name),
    ];
    for cand in exact_candidates {
        if cand.is_dir() {
            return refine_discovered_save_dir(cand);
        }
    }

    // Check Steam Cloud userdata/<uid>/<appid>/remote across ALL library roots
    // (games installed on a secondary drive still store userdata under the main Steam root).
    let mut userdata_parents: Vec<PathBuf> = all_roots.to_vec();
    if let Some(parent) = steamapps.parent()
        && !userdata_parents.iter().any(|p| p == parent)
    {
        userdata_parents.push(parent.to_path_buf());
    }
    for root in userdata_parents {
        let userdata_dir = root.join("userdata");
        if let Ok(users) = fs::read_dir(&userdata_dir) {
            for user_entry in users.flatten() {
                let remote = user_entry.path().join(appid).join("remote");
                if remote.is_dir() {
                    return remote;
                }
            }
        }
    }

    // Scan dedicated Proton prefix user folders for studio/game-named save folders.
    if let Some(prefix_found) = scan_proton_prefix_save_dirs(&compat_user) {
        return prefix_found;
    }

    let install_candidates = vec![
        install_path.join("saves"),
        install_path.join("Saves"),
        install_path.join("SaveGames"),
    ];

    let fallback = if compat_user.exists() {
        compat_user.join("Saved Games").join(game_name)
    } else {
        install_path.join("saves")
    };

    resolve_save_dir_candidates(install_candidates, fallback)
}

/// The library folders listed in Steam's `libraryfolders.vdf` (every `"path"` value).
pub fn parse_steam_libraryfolders_vdf(content: &str) -> Vec<PathBuf> {
    parse_vdf(content)
        .gather_texts("path")
        .into_iter()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// What a Steam `appmanifest_<id>.acf` says about one installed game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamAppManifest {
    pub appid: String,
    pub name: String,
    pub installdir: String,
    pub build_id: Option<String>,
    pub beta_key: Option<String>,
    pub last_updated: Option<i64>,
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn parse_steam_acf(content: &str) -> Option<SteamAppManifest> {
    let root = parse_vdf(content);
    let app = root.block("AppState").unwrap_or(&root);
    let user_config = app.block("UserConfig");
    Some(SteamAppManifest {
        appid: app.text("appid")?.to_string(),
        name: app.text("name")?.to_string(),
        installdir: app.text("installdir")?.to_string(),
        build_id: non_empty_trimmed(app.text("buildid")),
        beta_key: user_config.and_then(|uc| non_empty_trimmed(uc.text("BetaKey"))),
        last_updated: app
            .text("LastUpdated")
            .and_then(|s| s.trim().parse::<i64>().ok()),
    })
}

fn scan_gog_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();

    for root in paths {
        if !root.exists() {
            continue;
        }

        // Check Heroic GOG installed.json if present.
        let heroic_installed = root.join("installed.json");
        if heroic_installed.is_file()
            && let Ok(content) = fs::read_to_string(&heroic_installed)
        {
            for mut entry in parse_heroic_gog_installed(&content) {
                entry.library_root.get_or_insert_with(|| root.clone());
                results.push(entry);
            }
        }

        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let subdir = entry.path();
                if !subdir.is_dir() {
                    continue;
                }
                let dir_name = subdir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                if dir_name.starts_with('.') {
                    continue;
                }

                if let Some((name, game_id)) = find_gog_info_in_dir(&subdir) {
                    let save_dir = resolve_generic_save_dir(&subdir);
                    results.push(make_game_entry(
                        Provider::Gog,
                        name,
                        game_id,
                        Some(subdir),
                        save_dir,
                    ));
                } else if has_any_game_like_content(&subdir) {
                    let save_dir = resolve_generic_save_dir(&subdir);
                    results.push(make_game_entry(
                        Provider::Gog,
                        dir_name,
                        None,
                        Some(subdir),
                        save_dir,
                    ));
                }
            }
        }
    }

    results
}

fn find_gog_info_in_dir(dir: &Path) -> Option<(String, Option<String>)> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname.starts_with("goggame-")
            && fname.ends_with(".info")
            && let Ok(content) = fs::read_to_string(&path)
            && let Ok(json) = serde_json::from_str::<Value>(&content)
        {
            let name = json.get("name").and_then(|v| v.as_str())?.to_string();
            let game_id = json.get("gameId").and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            });
            return Some((name, game_id));
        }
    }
    None
}

fn parse_heroic_gog_installed(content: &str) -> Vec<GameEntry> {
    let mut results = Vec::new();
    let Ok(json) = serde_json::from_str::<Value>(content) else {
        return results;
    };
    let Some(arr) = json.get("installed").and_then(|v| v.as_array()) else {
        return results;
    };
    for item in arr {
        let Some(install_path_str) = item.get("install_path").and_then(|v| v.as_str())
        else {
            continue;
        };
        let install_path = PathBuf::from(install_path_str);
        let app_id = item
            .get("appName")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let name = item
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| {
                install_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            });
        if let Some(name) = name {
            let save_dir = app_id
                .as_deref()
                .and_then(|id| resolve_heroic_wine_save_dir(id, &name))
                .unwrap_or_else(|| resolve_generic_save_dir(&install_path));
            let mut entry = make_game_entry(
                Provider::Gog,
                name,
                app_id.clone(),
                Some(install_path),
                save_dir,
            );
            entry.prefix_dir = app_id.as_deref().and_then(heroic_wine_prefix);
            results.push(entry);
        }
    }
    results
}

/// Reads the new Epic Games Launcher's library: one JSON object per line in
/// `installations.jsonl` (the first line is file metadata) and the titles in
/// `cache/prod/catalog-cache.json`. The layout follows Ludusavi's reader for the same launcher;
/// games whose title the catalog does not know are skipped, since nothing else names them.
fn scan_epic_v2_library(root: &Path) -> Vec<GameEntry> {
    let Ok(installations) = fs::read_to_string(root.join("installations.jsonl")) else {
        return Vec::new();
    };
    let titles: BTreeMap<String, String> =
        fs::read_to_string(root.join("cache/prod/catalog-cache.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|doc| doc.get("items").and_then(|v| v.as_object()).cloned())
            .map(|items| {
                items
                    .values()
                    .filter_map(|wrapper| {
                        let item = wrapper.get("item")?;
                        Some((
                            item.get("id")?.as_str()?.to_string(),
                            item.get("title")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();

    // Later lines replace earlier ones for the same item (an install is logged as pending,
    // then complete).
    let mut latest: BTreeMap<String, Value> = BTreeMap::new();
    for line in installations.lines().skip(1) {
        let Ok(game) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let complete = game
            .get("complete")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let deleted = game
            .get("deleted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if let Some(id) = game.get("itemId").and_then(|v| v.as_str()) {
            if complete && !deleted {
                latest.insert(id.to_string(), game.clone());
            } else if deleted {
                latest.remove(id);
            }
        }
    }

    let mut results = Vec::new();
    for (item_id, game) in latest {
        let Some(title) = titles.get(&item_id) else {
            continue;
        };
        let install = game
            .get("dir")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let save_dir = install
            .as_deref()
            .map(resolve_generic_save_dir)
            .unwrap_or_default();
        let mut entry = make_game_entry(
            Provider::EpicGames,
            title.clone(),
            Some(item_id),
            install,
            save_dir,
        );
        entry.prefix_dir = game
            .get("artifactId")
            .and_then(|v| v.as_str())
            .map(|artifact| root.join("compat/compatdata").join(artifact).join("pfx"))
            .filter(|p| p.exists());
        results.push(entry);
    }
    results
}

fn scan_epic_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();

    for root in paths {
        if !root.exists() {
            continue;
        }

        let mut found_manifest = false;

        // 1. Heroic / Legendary `installed.json`
        let installed_json = root.join("installed.json");
        if installed_json.is_file()
            && let Ok(content) = fs::read_to_string(&installed_json)
        {
            let parsed = parse_legendary_installed_json(&content);
            if !parsed.is_empty() {
                found_manifest = true;
                for mut entry in parsed {
                    entry.library_root.get_or_insert_with(|| root.clone());
                    results.push(entry);
                }
            }
        }

        // 1b. The new Epic Games Launcher: `installations.jsonl` plus a catalog with the titles.
        let epic_v2 = scan_epic_v2_library(root);
        if !epic_v2.is_empty() {
            found_manifest = true;
            results.extend(epic_v2);
        }

        // 2. Epic Games Launcher `.item` manifests
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("item")
                    && let Ok(content) = fs::read_to_string(&path)
                    && let Some(game) = parse_epic_item_manifest(&content)
                {
                    found_manifest = true;
                    results.push(game);
                }
            }
        }

        // 3. Direct subdirectories inside an Epic install library (e.g., ~/Games/Heroic/<Game>)
        // Never treat Heroic/Legendary metadata/config directories themselves as game installs.
        let root_name = root.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let is_launcher_config_dir = matches!(
            root_name,
            "legendary" | "legendaryConfig" | "gog_store" | "metadata"
        ) || root.components().any(|c| {
            c.as_os_str() == "legendaryConfig" || c.as_os_str() == "gog_store"
        });
        if !found_manifest && !is_launcher_config_dir {
            scan_direct_subdirectories(Provider::EpicGames, root, &mut results);
        }
    }

    results
}

/// Parses a Legendary / Heroic `installed.json` object mapping `app_name` -> metadata.
pub fn parse_legendary_installed_json(content: &str) -> Vec<GameEntry> {
    let mut results = Vec::new();
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(content) else {
        return results;
    };

    for (app_name, meta) in map {
        let Some(title) = meta.get("title").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(install_path_str) = meta.get("install_path").and_then(|v| v.as_str())
        else {
            continue;
        };
        let install_path = PathBuf::from(install_path_str);
        let save_dir = resolve_generic_save_dir(&install_path);
        let mut entry = make_game_entry(
            Provider::EpicGames,
            title.to_string(),
            Some(app_name.clone()),
            Some(install_path),
            save_dir,
        );
        entry.prefix_dir = heroic_wine_prefix(&app_name);
        results.push(entry);
    }

    results
}

/// Parses an Epic Games Launcher `.item` manifest JSON file.
pub fn parse_epic_item_manifest(content: &str) -> Option<GameEntry> {
    let json: Value = serde_json::from_str(content).ok()?;
    let display_name = json
        .get("DisplayName")
        .and_then(|v| v.as_str())?
        .to_string();
    let install_loc =
        PathBuf::from(json.get("InstallLocation").and_then(|v| v.as_str())?);
    let app_name = json
        .get("AppName")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let save_dir = resolve_generic_save_dir(&install_loc);
    Some(make_game_entry(
        Provider::EpicGames,
        display_name,
        app_name,
        Some(install_loc),
        save_dir,
    ))
}

/// True for the folders Heroic keeps its own data in (settings, store caches, tools). They sit
/// next to each other in Heroic's config folder and were listed as games when that folder was
/// given as a library.
fn is_launcher_metadata_dir(path: &Path) -> bool {
    const NAMES: [&str; 11] = [
        "GamesConfig",
        "store_cache",
        "gog_store",
        "legendaryConfig",
        "nile_config",
        "sideload_apps",
        "store",
        "tools",
        "icons",
        "images-cache",
        "fixes",
    ];
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    NAMES.contains(&name)
        && path.parent().is_some_and(|parent| {
            parent.join("GamesConfig").is_dir() || parent.join("store_cache").is_dir()
        })
}

/// EA app / Origin library: every game folder carries `__Installer/installerdata.xml`, which
/// names the game properly (folder names are often shortened).
fn scan_ea_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    for root in paths {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let installer = dir.join("__Installer");
            if !installer.is_dir() {
                continue;
            }
            let folder = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let xml = fs::read_to_string(installer.join("installerdata.xml"))
                .unwrap_or_default();
            let title = ea_title_from_installer_xml(&xml).unwrap_or(folder);
            if title.is_empty() {
                continue;
            }
            let content_id = xml_text_between(&xml, "<contentID>", "</contentID>");
            let save_dir = resolve_generic_save_dir(&dir);
            results.push(make_game_entry(
                Provider::Ea,
                title,
                content_id,
                Some(dir),
                save_dir,
            ));
        }
    }
    results
}

fn xml_text_between(xml: &str, open: &str, close: &str) -> Option<String> {
    let start = xml.find(open)? + open.len();
    let end = xml[start..].find(close)? + start;
    let text = xml[start..end].trim();
    (!text.is_empty()).then(|| {
        text.replace("&amp;", "&")
            .replace("&apos;", "'")
            .replace("&quot;", "\"")
    })
}

/// The English title from an EA `installerdata.xml` (`<gameTitle locale="en_US">`), or the
/// first title listed.
fn ea_title_from_installer_xml(xml: &str) -> Option<String> {
    let english = xml
        .find("<gameTitle locale=\"en_US\">")
        .map(|i| &xml[i..])
        .and_then(|rest| xml_text_between(rest, ">", "</gameTitle>"));
    english.or_else(|| {
        let rest = &xml[xml.find("<gameTitle")?..];
        xml_text_between(rest, ">", "</gameTitle>")
    })
}

/// Ubisoft Connect: games are folders under `<launcher>/games`; saves live in
/// `<launcher>/savegames`, which the save database addresses relative to the launcher folder.
fn scan_ubisoft_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    for root in paths {
        // Accept the launcher folder or its `games` folder.
        let (launcher, games) = if root
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("games"))
        {
            (root.parent().map(Path::to_path_buf), root.clone())
        } else {
            (Some(root.clone()), root.join("games"))
        };
        let mut found = Vec::new();
        scan_direct_subdirectories(Provider::Ubisoft, &games, &mut found);
        for mut entry in found {
            entry.library_root = launcher.clone();
            results.push(entry);
        }
    }
    results
}

/// Microsoft Store / Xbox app: `<library>/<Game>/Content` holds the game.
fn scan_microsoft_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    for root in paths {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            let content = dir.join("Content");
            if !content.is_dir() {
                continue;
            }
            let Some(title) =
                dir.file_name().and_then(|n| n.to_str()).map(str::to_string)
            else {
                continue;
            };
            let save_dir = resolve_generic_save_dir(&content);
            results.push(make_game_entry(
                Provider::Microsoft,
                title,
                None,
                Some(content),
                save_dir,
            ));
        }
    }
    results
}

fn scan_direct_subdirectories(
    provider: Provider,
    root: &Path,
    out: &mut Vec<GameEntry>,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let subdir = entry.path();
        if !subdir.is_dir() {
            continue;
        }
        let dir_name = subdir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if dir_name.starts_with('.') || dir_name.eq_ignore_ascii_case("Prefixes") {
            continue;
        }
        if has_any_game_like_content(&subdir) {
            let save_dir = resolve_generic_save_dir(&subdir);
            out.push(make_game_entry(
                provider,
                dir_name,
                None,
                Some(subdir),
                save_dir,
            ));
        }
    }
}

pub(crate) fn has_any_game_like_content(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|mut it| it.next().is_some())
        .unwrap_or(false)
}

fn resolve_heroic_wine_save_dir(app_id: &str, game_name: &str) -> Option<PathBuf> {
    let config_dir = dirs::config_dir()?;
    let candidates = [
        config_dir
            .join("heroic/GamesConfig")
            .join(format!("{app_id}.json")),
        dirs::home_dir()?
            .join(".var/app/com.heroicgameslauncher.hgl/config/heroic/GamesConfig")
            .join(format!("{app_id}.json")),
    ];
    for cfg_path in candidates {
        let Ok(raw) = fs::read_to_string(&cfg_path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(prefix_str) = json
            .get(app_id)
            .and_then(|v| v.get("winePrefix"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        let prefix = PathBuf::from(prefix_str);
        for drive_c in [prefix.join("pfx/drive_c"), prefix.join("drive_c")] {
            let user_dir = drive_c.join("users/steamuser");
            if !user_dir.is_dir() {
                continue;
            }
            for exact in [
                user_dir.join("Saved Games/CD Projekt Red").join(game_name),
                user_dir.join("Saved Games").join(game_name),
                user_dir.join("Documents/My Games").join(game_name),
                user_dir.join("Documents").join(game_name),
                user_dir.join("AppData/Local").join(game_name),
                user_dir.join("AppData/Roaming").join(game_name),
            ] {
                if exact.is_dir() {
                    return Some(exact);
                }
            }
            if let Some(found) = scan_proton_prefix_save_dirs(&user_dir) {
                return Some(found);
            }
        }
    }
    None
}

pub(crate) fn resolve_generic_save_dir(install_dir: &Path) -> PathBuf {
    let candidates = vec![
        install_dir.join("saves"),
        install_dir.join("Saves"),
        install_dir.join("Saved"),
        install_dir.join("Saved Games"),
        install_dir.join("SaveGames"),
    ];
    resolve_save_dir_candidates(candidates, install_dir.join("saves"))
}

// ---- Additional launchers -----------------------------------------------------------

/// Amazon Games via Heroic's `nile_store` (`installed.json` + `library.json`).
fn scan_amazon_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    for root in paths {
        let Ok(raw) = fs::read_to_string(root.join("installed.json")) else {
            continue;
        };
        let Ok(installed) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let titles: std::collections::HashMap<String, String> =
            fs::read_to_string(root.join("library.json"))
                .ok()
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                .and_then(|v| v.get("library").and_then(|l| l.as_array()).cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|g| {
                    Some((
                        g.get("app_name")?.as_str()?.to_string(),
                        g.get("title")?.as_str()?.to_string(),
                    ))
                })
                .collect();
        let items = installed
            .as_array()
            .cloned()
            .or_else(|| {
                installed
                    .get("installed")
                    .and_then(|v| v.as_array())
                    .cloned()
            })
            .unwrap_or_default();
        for item in items {
            let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(path) = item.get("path").and_then(|v| v.as_str()) else {
                continue;
            };
            let install = PathBuf::from(path);
            let name = titles.get(id).cloned().or_else(|| {
                install
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            });
            let Some(name) = name else { continue };
            let save_dir = resolve_generic_save_dir(&install);
            let mut entry = make_game_entry(
                Provider::Amazon,
                name,
                Some(id.to_string()),
                Some(install),
                save_dir,
            );
            entry.prefix_dir = heroic_wine_prefix(id);
            entry.library_root.get_or_insert_with(|| root.clone());
            results.push(entry);
        }
    }
    results
}

/// Heroic sideloaded apps (`sideload_apps/library.json`).
/// Where Faugus Launcher keeps its game list (native and Flatpak installs).
pub fn faugus_library_paths(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".config/faugus-launcher"),
        home.join(".var/app/io.github.Faugus.faugus-launcher/config/faugus-launcher"),
    ]
}

/// Reads Faugus Launcher's `games.json`: a list of `{gameid, title, path, prefix}` where `path`
/// is the executable (absolute, or relative to the Wine prefix). The file layout follows
/// Ludusavi's reader for the same launcher; unlike Ludusavi, titles missing from the save
/// database are kept, because SaveVault can still find their saves by scanning the prefix.
fn scan_faugus_library(root: &Path) -> Vec<GameEntry> {
    let Ok(raw) = fs::read_to_string(root.join("games.json")) else {
        return Vec::new();
    };
    let Ok(Value::Array(games)) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let text = |game: &Value, key: &str| {
        game.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let mut results = Vec::new();
    for game in &games {
        let Some(title) = text(game, "title") else {
            continue;
        };
        let prefix = text(game, "prefix").map(PathBuf::from);
        let exe = text(game, "path").map(PathBuf::from).and_then(|exe| {
            if exe.is_absolute() {
                Some(exe)
            } else {
                prefix.as_ref().map(|p| p.join(exe))
            }
        });
        let install = exe.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        let save_dir = install
            .as_deref()
            .map(resolve_generic_save_dir)
            .unwrap_or_default();
        let mut entry = make_game_entry(
            Provider::Other,
            title,
            text(game, "gameid"),
            install,
            save_dir,
        );
        entry.prefix_dir = prefix;
        results.push(entry);
    }
    results
}

fn scan_sideload_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    for root in paths {
        results.extend(scan_faugus_library(root));
        let Ok(raw) = fs::read_to_string(root.join("library.json")) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        for game in json
            .get("games")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
        {
            let Some(title) = game.get("title").and_then(|v| v.as_str()) else {
                continue;
            };
            let app_name = game
                .get("app_name")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let exe = game
                .get("install")
                .and_then(|i| i.get("executable"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let install = game
                .get("folder_name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    exe.and_then(|e| Path::new(e).parent().map(Path::to_path_buf))
                });
            let save_dir = install
                .as_deref()
                .map(resolve_generic_save_dir)
                .unwrap_or_default();
            let mut entry = make_game_entry(
                Provider::Other,
                title.to_string(),
                app_name.clone(),
                install,
                save_dir,
            );
            entry.prefix_dir = app_name.as_deref().and_then(heroic_wine_prefix);
            results.push(entry);
        }
    }
    results
}

/// Lutris game configs (`games/<slug>-<timestamp>.yml`).
fn scan_lutris_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    for root in paths {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("yml" | "yaml")
            ) {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(doc) = serde_norway::from_str::<Value>(&raw) else {
                continue;
            };
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            // "<slug>-<unix timestamp>"
            let file_slug = match stem.rsplit_once('-') {
                Some((slug, ts)) if ts.chars().all(|c| c.is_ascii_digit()) => slug,
                _ => stem,
            };
            let slug = doc
                .get("game_slug")
                .or_else(|| doc.get("slug"))
                .and_then(|v| v.as_str())
                .unwrap_or(file_slug)
                .to_string();
            let name = doc
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    slug.split('-')
                        .filter(|w| !w.is_empty())
                        .map(|w| {
                            let mut c = w.chars();
                            c.next()
                                .map(|f| {
                                    f.to_uppercase().collect::<String>() + c.as_str()
                                })
                                .unwrap_or_default()
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                });
            let game = doc.get("game");
            let exe = game
                .and_then(|g| g.get("exe"))
                .and_then(|v| v.as_str())
                .map(PathBuf::from);
            let prefix = game
                .and_then(|g| g.get("prefix"))
                .and_then(|v| v.as_str())
                .and_then(|p| normalize_prefix_dir(Path::new(p)));
            let working_dir = game
                .and_then(|g| g.get("working_dir"))
                .and_then(|v| v.as_str())
                .map(PathBuf::from);
            let install = working_dir.or_else(|| {
                exe.as_deref()
                    .and_then(|e| e.parent())
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
            });
            if install.is_none() && prefix.is_none() {
                continue;
            }
            let save_dir = install
                .as_deref()
                .map(resolve_generic_save_dir)
                .unwrap_or_default();
            let mut e =
                make_game_entry(Provider::Lutris, name, Some(slug), install, save_dir);
            e.prefix_dir = prefix;
            results.push(e);
        }
    }
    results
}

/// Bottles: every bottle is a prefix; its `External_Programs` are the games.
fn scan_bottles_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    for root in paths {
        let Ok(bottles) = fs::read_dir(root) else {
            continue;
        };
        for bottle in bottles.flatten() {
            let bottle_dir = bottle.path();
            let Some(prefix) = normalize_prefix_dir(&bottle_dir) else {
                continue;
            };
            let doc = fs::read_to_string(bottle_dir.join("bottle.yml"))
                .ok()
                .and_then(|raw| serde_norway::from_str::<Value>(&raw).ok());
            let programs = doc
                .as_ref()
                .and_then(|d| d.get("External_Programs"))
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            for (_, prog) in programs {
                let Some(name) = prog.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let install = prog
                    .get("path")
                    .and_then(|v| v.as_str())
                    .and_then(|raw| {
                        let drive = crate::launchers::WindowsDrive {
                            drive_c: prefix.join("drive_c"),
                            wine_prefix: Some(prefix.clone()),
                        };
                        let resolved = drive
                            .resolve(raw)
                            .unwrap_or_else(|| PathBuf::from(raw.replace('\\', "/")));
                        resolved.parent().map(Path::to_path_buf)
                    })
                    .filter(|p| p.is_dir());
                let save_dir = install
                    .as_deref()
                    .map(resolve_generic_save_dir)
                    .unwrap_or_default();
                let mut e = make_game_entry(
                    Provider::Bottles,
                    name.to_string(),
                    None,
                    install,
                    save_dir,
                );
                e.prefix_dir = Some(prefix.clone());
                results.push(e);
            }
        }
    }
    results
}

/// One entry of Steam's binary `shortcuts.vdf`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SteamShortcut {
    pub app_id: u32,
    pub name: String,
    pub exe: String,
    pub start_dir: String,
}

/// Parses Steam's binary `shortcuts.vdf` (non-Steam games added to the library).
pub fn parse_steam_shortcuts_vdf(data: &[u8]) -> Vec<SteamShortcut> {
    fn read_cstr(data: &[u8], pos: &mut usize) -> Option<String> {
        let start = *pos;
        let end = data[start..].iter().position(|&b| b == 0)? + start;
        *pos = end + 1;
        Some(String::from_utf8_lossy(&data[start..end]).into_owned())
    }

    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut depth = 0usize;
    let mut current: Option<SteamShortcut> = None;

    while pos < data.len() {
        let ty = data[pos];
        pos += 1;
        match ty {
            0x00 => {
                if read_cstr(data, &mut pos).is_none() {
                    break;
                }
                depth += 1;
                if depth == 2 {
                    current = Some(SteamShortcut::default());
                }
            }
            0x01 => {
                let (Some(key), Some(val)) =
                    (read_cstr(data, &mut pos), read_cstr(data, &mut pos))
                else {
                    break;
                };
                if depth == 2
                    && let Some(cur) = current.as_mut()
                {
                    let unquoted = val.trim_matches('"').to_string();
                    match key.to_ascii_lowercase().as_str() {
                        "appname" => cur.name = val,
                        "exe" => cur.exe = unquoted,
                        "startdir" => cur.start_dir = unquoted,
                        _ => {}
                    }
                }
            }
            0x02 => {
                let Some(key) = read_cstr(data, &mut pos) else {
                    break;
                };
                if pos + 4 > data.len() {
                    break;
                }
                let val = u32::from_le_bytes([
                    data[pos],
                    data[pos + 1],
                    data[pos + 2],
                    data[pos + 3],
                ]);
                pos += 4;
                if depth == 2
                    && key.eq_ignore_ascii_case("appid")
                    && let Some(cur) = current.as_mut()
                {
                    cur.app_id = val;
                }
            }
            0x08 => {
                if depth == 2
                    && let Some(cur) = current.take()
                    && !cur.name.is_empty()
                {
                    out.push(cur);
                }
                depth = depth.saturating_sub(1);
            }
            _ => break,
        }
    }
    out
}

fn scan_steam_shortcuts(steam_paths: &[PathBuf]) -> Vec<GameEntry> {
    let mut results = Vec::new();
    let mut seen_roots = BTreeSet::new();
    for root in steam_paths {
        let Ok(canon) = root.canonicalize() else {
            continue;
        };
        if !seen_roots.insert(canon.clone()) {
            continue;
        }
        let Ok(users) = fs::read_dir(canon.join("userdata")) else {
            continue;
        };
        for user in users.flatten() {
            let Ok(data) = fs::read(user.path().join("config/shortcuts.vdf")) else {
                continue;
            };
            for sc in parse_steam_shortcuts_vdf(&data) {
                let prefix = normalize_prefix_dir(
                    &canon
                        .join("steamapps/compatdata")
                        .join(sc.app_id.to_string()),
                );
                let install = Some(PathBuf::from(&sc.start_dir))
                    .filter(|p| p.is_dir())
                    .or_else(|| {
                        Path::new(&sc.exe)
                            .parent()
                            .map(Path::to_path_buf)
                            .filter(|p| p.is_dir())
                    });
                if prefix.is_none() && install.is_none() {
                    continue;
                }
                let mut e = make_game_entry(
                    Provider::Other,
                    sc.name.clone(),
                    Some(sc.app_id.to_string()),
                    install,
                    PathBuf::new(),
                );
                e.prefix_dir = prefix;
                e.library_root = Some(canon.clone());
                results.push(e);
            }
        }
    }
    results
}

#[cfg(test)]
mod launcher_tests {
    use super::*;

    #[test]
    fn steam_library_folders_and_app_manifests_are_read() {
        let libraries = r#"
"libraryfolders"
{
	"0" { "path" "/home/me/.local/share/Steam" "apps" { "4200" "123" } }
	"1" { "path" "D:\\SteamLibrary" }
}"#;
        assert_eq!(
            parse_steam_libraryfolders_vdf(libraries),
            vec![
                PathBuf::from("/home/me/.local/share/Steam"),
                PathBuf::from(r"D:\SteamLibrary")
            ]
        );
        let manifest = r#"
"AppState"
{
	"appid"		"1245620"
	"name"		"ELDEN RING"
	"installdir"		"ELDEN RING"
	"UserConfig" { "language" "english" }
}"#;
        assert_eq!(
            parse_steam_acf(manifest),
            Some(SteamAppManifest {
                appid: "1245620".into(),
                name: "ELDEN RING".into(),
                installdir: "ELDEN RING".into(),
                build_id: None,
                beta_key: None,
                last_updated: None,
            })
        );
        assert_eq!(
            parse_steam_acf(r#""AppState" { "appid" "1" }"#),
            None,
            "incomplete manifests are skipped"
        );
    }

    #[test]
    fn launcher_app_entry_is_dropped_once_its_games_are_found() {
        let prefix = PathBuf::from("/games/battlenet");
        let entry = |provider: Provider, name: &str, prefix_dir: Option<&Path>| {
            let mut game = make_game_entry(
                provider,
                name.to_string(),
                None,
                None,
                PathBuf::from("/saves"),
            );
            game.prefix_dir = prefix_dir.map(Path::to_path_buf);
            game
        };
        let mut found = FoundGames::default();
        found.add_games(vec![
            entry(Provider::Lutris, "Battle.net", Some(&prefix)),
            entry(
                Provider::Bottles,
                "Rockstar Games Launcher",
                Some(Path::new("/other")),
            ),
            entry(Provider::BattleNet, "Diablo IV", Some(&prefix)),
        ]);

        found.drop_launcher_apps_with_found_games();

        let names: Vec<(Provider, String)> = found
            .games
            .iter()
            .map(|g| (g.provider, g.name.clone()))
            .collect();
        assert_eq!(
            names,
            vec![
                (Provider::Bottles, "Rockstar Games Launcher".to_string()),
                (Provider::BattleNet, "Diablo IV".to_string()),
            ],
            "a launcher app is kept when no games were found in its prefix"
        );
    }

    #[test]
    fn new_launchers_get_defaults_on_windows() {
        let home = Path::new(r"C:\Users\me");
        for provider in [Provider::Rockstar, Provider::BattleNet, Provider::Humble] {
            assert!(
                !default_library_paths(provider, Platform::Windows, home).is_empty(),
                "{provider:?}"
            );
            assert!(
                default_library_paths(provider, Platform::Linux, home).is_empty(),
                "{provider:?} on Linux uses Wine prefixes"
            );
        }
    }

    #[test]
    fn faugus_games_are_found_including_titles_the_database_does_not_know() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/ludusavi/launchers/faugus");
        let games = scan_sideload_paths(&[fixture]);
        let by_title = |t: &str| {
            games
                .iter()
                .find(|g| g.name == t)
                .unwrap_or_else(|| panic!("missing {t}"))
        };

        let exact = by_title("Exact Match");
        assert_eq!(exact.provider, Provider::Other);
        assert_eq!(exact.app_id.as_deref(), Some("exact-match"));
        assert_eq!(
            exact.install_dir.as_deref(),
            Some(Path::new("/path/to/game"))
        );
        assert_eq!(
            exact.prefix_dir.as_deref(),
            Some(Path::new("/home/user/Faugus/game-title"))
        );

        // No executable and no prefix: still listed, to be located later.
        let fuzzy = by_title("fuZZy: MATch™");
        assert_eq!(fuzzy.install_dir, None);
        assert_eq!(fuzzy.prefix_dir, None);
    }

    fn scan_one(provider: Provider, path: PathBuf) -> Vec<GameEntry> {
        scan_provider_libraries(&[ProviderLibraryConfig {
            provider,
            library_paths: vec![path],
            enabled: true,
        }])
    }

    /// SaveVault's launcher readers, run over the launcher fixtures of Ludusavi's test suite.
    #[test]
    fn launcher_readers_understand_ludusavis_fixtures() {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/ludusavi/launchers");

        // New Epic Games Launcher: titles from the catalog, Wine prefix per artifact.
        let epic = scan_one(Provider::EpicGames, base.join("epic-v2"));
        let exact = epic
            .iter()
            .find(|g| g.name == "Exact Match")
            .expect("Epic v2 game");
        assert_eq!(exact.install_dir.as_deref(), Some(Path::new("/exact")));
        assert!(
            exact
                .prefix_dir
                .as_ref()
                .is_some_and(|p| p.ends_with("compat/compatdata/exact/pfx"))
        );
        assert_eq!(epic.len(), 2);

        for (provider, dir) in [
            (Provider::Gog, "heroic-gog-without-store-cache/gog_store"),
            (Provider::Gog, "heroic-gog-with-store-cache/gog_store"),
            (Provider::Other, "heroic-sideload/sideload_apps"),
            (Provider::EpicGames, "legendary"),
        ] {
            let games = scan_one(provider, base.join(dir));
            assert_eq!(games.len(), 1, "{dir}");
            assert_eq!(
                games[0].install_dir.as_deref(),
                Some(Path::new("/games/game-1")),
                "{dir}"
            );
        }

        // Lutris game files may end in .yaml as well as .yml.
        let lutris = scan_one(Provider::Lutris, base.join("lutris-spec/games"));
        assert_eq!(lutris.len(), 1);
        assert_eq!(lutris[0].name, "Windows Game");
        assert_eq!(
            lutris[0].install_dir.as_deref(),
            Some(Path::new(
                "/home/deck/Games/service/windows-game/drive_c/game"
            ))
        );

        // Pointing a launcher at Heroic's whole config folder must not list its bookkeeping
        // folders (GamesConfig, store_cache, gog_store) as games.
        for (provider, dir) in [
            (Provider::Gog, "heroic-gog-with-store-cache"),
            (Provider::EpicGames, "heroic-legendary"),
        ] {
            let games = scan_one(provider, base.join(dir));
            assert!(
                games.is_empty(),
                "{dir}: {:?}",
                games.iter().map(|g| &g.name).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn ea_ubisoft_and_microsoft_libraries_are_read() {
        let tmp = tempfile::TempDir::new().unwrap();

        // EA app: the proper title comes from installerdata.xml, not the folder name.
        let ea = tmp.path().join("EA Games");
        let game = ea.join("ME Legendary");
        fs::create_dir_all(game.join("__Installer")).unwrap();
        fs::write(
            game.join("__Installer/installerdata.xml"),
            "<DiPManifest><contentIDs><contentID>1234</contentID></contentIDs>\
             <gameTitles><gameTitle locale=\"de_DE\">Mass Effect DE</gameTitle>\
             <gameTitle locale=\"en_US\">Mass Effect&apos;s Legendary Edition</gameTitle></gameTitles></DiPManifest>",
        )
        .unwrap();
        fs::create_dir_all(ea.join("Not A Game")).unwrap();
        let found = scan_one(Provider::Ea, ea);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Mass Effect's Legendary Edition");
        assert_eq!(found[0].app_id.as_deref(), Some("1234"));
        assert_eq!(found[0].provider, Provider::Ea);

        // Ubisoft Connect: games under <launcher>/games, saves relative to the launcher folder.
        let ubi = tmp.path().join("Ubisoft Game Launcher");
        fs::create_dir_all(ubi.join("games/Anno 1800/bin")).unwrap();
        fs::create_dir_all(ubi.join("savegames/user/4553")).unwrap();
        for root in [ubi.clone(), ubi.join("games")] {
            let found = scan_one(Provider::Ubisoft, root);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].name, "Anno 1800");
            assert_eq!(found[0].library_root.as_deref(), Some(ubi.as_path()));
        }

        // Microsoft Store / Xbox app: <library>/<Game>/Content.
        let xbox = tmp.path().join("XboxGames");
        fs::create_dir_all(xbox.join("Forza Horizon 5/Content")).unwrap();
        fs::create_dir_all(xbox.join("GamingServices")).unwrap();
        let found = scan_one(Provider::Microsoft, xbox.clone());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Forza Horizon 5");
        assert_eq!(
            found[0].install_dir.as_deref(),
            Some(xbox.join("Forza Horizon 5/Content").as_path())
        );

        // Every provider has a distinct repository folder name.
        let slugs: BTreeSet<&str> = Provider::all().iter().map(|p| p.slug()).collect();
        assert_eq!(slugs.len(), Provider::all().len());
    }

    #[test]
    fn titles_without_ascii_letters_get_distinct_slugs() {
        let a = slugify_game_name("東方紅魔郷");
        let b = slugify_game_name("ゼルダの伝説");
        assert!(a.starts_with("game_") && b.starts_with("game_"));
        assert_ne!(
            a, b,
            "two such games must not share an id or a repository folder"
        );
        assert_eq!(a, slugify_game_name("東方紅魔郷"), "stable across runs");
        // Titles that already produced a slug are unchanged, so existing ids keep working.
        assert_eq!(slugify_game_name("DARK SOULS™ III"), "dark_souls_iii");
        assert_eq!(slugify_game_name("   "), "unnamed_game");
    }

    #[test]
    fn bottles_resolves_windows_external_program_paths_in_prefix() {
        let tmp = tempfile::TempDir::new().unwrap();
        let bottles = tmp.path().join("bottles");
        let bottle = bottles.join("MyBottle");
        let install = bottle.join("drive_c/Games/CoolGame");
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join("game.exe"), b"exe").unwrap();
        fs::write(
            bottle.join("bottle.yml"),
            "External_Programs:\n  abc:\n    name: Cool Game\n    path: 'C:\\Games\\CoolGame\\game.exe'\n",
        )
        .unwrap();

        let found = scan_bottles_paths(&[bottles]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Cool Game");
        assert_eq!(found[0].install_dir.as_deref(), Some(install.as_path()));
    }
}
