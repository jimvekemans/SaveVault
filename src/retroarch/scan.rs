//! RetroArch library scanning (playlists and ROM folders), per-ROM save filtering,
//! playlist maintenance, and honest save-root detection.

use crate::context::HostDirs;
use crate::detect::template::{PathContext, tokenize_path};
use crate::detect::{DetectedRoot, Detection, measure_root};
use crate::files::{read_text_if_present, replace_file_keeping_link};
use crate::models::GameId;
use crate::models::{
    DetectionInfo, DetectionSource, GameEntry, Provider, RootKind, SyncSelectionMode,
};
use crate::providers::ascii_game_slug;
use crate::retroarch::cfg::{
    RetroArchConfig, default_retroarch_config_dir, infer_kbm_from_existing_cfg,
    resolve_core_for_rom_with_root,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn is_unambiguous_rom_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "nds"
            | "dsi"
            | "ids"
            | "3ds"
            | "cci"
            | "cxi"
            | "3dsx"
            | "iso"
            | "chd"
            | "cso"
            | "zso"
            | "cue"
            | "m3u"
    )
}

fn clean_rom_display_name(stem: &str) -> String {
    let mut parts = Vec::new();
    let mut rest = stem.trim();
    if let Some(idx) = rest.find('(') {
        let base = rest[..idx].trim();
        if !base.is_empty() {
            parts.push(base.to_string());
        }
        rest = &rest[idx..];
        if let Some(end) = rest.find(')') {
            let region = rest[..=end].trim();
            if !region.starts_with("(En") {
                parts.push(region.to_string());
            }
        }
    } else if !rest.is_empty() {
        parts.push(rest.to_string());
    }
    if parts.is_empty() {
        stem.to_string()
    } else {
        parts.join(" ")
    }
}

fn normalize_rom_key(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Returns a per-ROM glob include list so multiple games sharing a RetroArch core folder
/// (e.g. `saves/<core>/`) remain isolated during backup and rollback.
pub fn per_rom_save_includes(rom_stem: &str) -> Vec<String> {
    vec![
        format!("{rom_stem}.*"),
        format!("{rom_stem}_*"),
        format!("{rom_stem}/**"),
    ]
}

/// Detects RetroArch primary save and save-state roots for `game` using `retroarch.cfg` paths
/// and dynamic path templates (`tokenize_path`).
pub fn detect_retroarch_roots(game: &GameEntry) -> Detection {
    detect_retroarch_roots_on(&HostDirs::from_environment(), game)
}

/// [`detect_retroarch_roots`] on the PC whose folders are `host`.
pub fn detect_retroarch_roots_on(host: &HostDirs, game: &GameEntry) -> Detection {
    let Some(meta) = game.retroarch.as_ref() else {
        return Detection::default();
    };
    let ra_root = game
        .library_root
        .clone()
        .unwrap_or_else(default_retroarch_config_dir);
    let settings = RetroArchConfig::try_load(&ra_root);
    let settings_unreadable = settings.is_err();
    let ra_cfg = settings.unwrap_or_else(|err| {
        tracing::warn!("{err}; RetroArch's default folders are assumed");
        RetroArchConfig::default()
    });
    let ctx = PathContext::for_game_on(host, game);

    let rom_stem = meta
        .rom_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&game.name);

    let save_dir = ra_cfg.saves_dir_for(&ra_root, &meta.core_name, &meta.rom_path);
    let states_dir = ra_cfg.states_dir_for(&ra_root, &meta.core_name, &meta.rom_path);

    let save_includes = per_rom_save_includes(rom_stem);
    let state_includes = vec![format!("{rom_stem}.state*")];

    let primary = DetectedRoot {
        kind: RootKind::Saves,
        id_hint: None,
        label_hint: None,
        template: tokenize_path(&save_dir, &ctx),
        stats: measure_root(&save_dir, &save_includes, &game.exclude_globs),
        path: save_dir,
        include: save_includes,
        exclude: Vec::new(),
        ..Default::default()
    };
    let states = DetectedRoot {
        kind: RootKind::Saves,
        id_hint: Some("savestates".to_string()),
        label_hint: Some("Save States".to_string()),
        template: tokenize_path(&states_dir, &ctx),
        stats: measure_root(&states_dir, &state_includes, &game.exclude_globs),
        path: states_dir,
        include: state_includes,
        exclude: Vec::new(),
        ..Default::default()
    };

    Detection {
        info: DetectionInfo {
            source: DetectionSource::Heuristic,
            confidence: if settings_unreadable {
                UNREADABLE_SETTINGS_CONFIDENCE
            } else {
                90
            },
            reason: if settings_unreadable {
                format!(
                    "RetroArch's settings file could not be read, so these are RetroArch's default folders ({}). Check them before turning protection on.",
                    meta.core_name,
                )
            } else {
                format!(
                    "RetroArch ({}) per-game saves & save states ({}).",
                    meta.core_name,
                    meta.system_name.as_deref().unwrap_or("RetroArch"),
                )
            },
            database_title: None,
        },
        saves: vec![primary, states],
        configs: Vec::new(),
        mod_sources: Vec::new(),
        alternatives: Vec::new(),
        registry_keys: Vec::new(),
    }
}

/// Confidence of RetroArch's default folders when its settings file exists but could not be
/// read: below [`crate::detect::AUTO_ENABLE_CONFIDENCE`], so the player confirms them.
const UNREADABLE_SETTINGS_CONFIDENCE: u8 = 50;

struct DiscoveredRetroGame {
    rom_path: PathBuf,
    label: String,
    core_path: PathBuf,
    core_name: String,
    system_name: String,
    playlist_name: Option<String>,
}

fn looks_like_ra_config_root(root: &Path) -> bool {
    root.join("playlists").is_dir()
        || root.join("retroarch.cfg").is_file()
        || root.join("saves").is_dir()
        || root.join("states").is_dir()
}

/// Scans configured RetroArch paths (config directories containing `.lpl` playlists and optional
/// ROM folders) and returns `Provider::RetroArch` `GameEntry` records.
pub fn scan_retroarch_paths(paths: &[PathBuf]) -> Vec<GameEntry> {
    let existing: Vec<&PathBuf> = paths.iter().filter(|p| p.exists()).collect();
    let config_roots: Vec<&PathBuf> = existing
        .iter()
        .copied()
        .filter(|p| looks_like_ra_config_root(p))
        .collect();
    let ra_root = config_roots.first().map(|p| p.to_path_buf());

    let mut by_rom: BTreeMap<String, DiscoveredRetroGame> = BTreeMap::new();
    for root in &config_roots {
        gather_playlist_games(root, &mut by_rom);
    }
    for root in existing.iter().filter(|p| !looks_like_ra_config_root(p)) {
        gather_loose_roms(root, ra_root.as_deref(), &mut by_rom);
    }

    let ra_cfg_root = ra_root.unwrap_or_else(default_retroarch_config_dir);
    let mut used_ids = BTreeSet::new();
    by_rom
        .into_values()
        .map(|discovered| prepare_game_entry(discovered, &ra_cfg_root, &mut used_ids))
        .collect()
}

/// Pass 1: games listed in the `.lpl` playlists of a RetroArch config root (any core).
fn gather_playlist_games(
    root: &Path,
    by_rom: &mut BTreeMap<String, DiscoveredRetroGame>,
) {
    let Ok(entries) = fs::read_dir(root.join("playlists")) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension().and_then(|e| e.to_str()) != Some("lpl") {
            continue;
        }
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if file_name.contains("history") || file_name.contains("favorites") {
            continue;
        }
        let Some(playlist) = crate::launchers::read_launcher_json(&path) else {
            continue;
        };
        let playlist_title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string);
        let items = playlist
            .get("items")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for item in items {
            if let Some(game) =
                playlist_item_game(root, &playlist, &item, playlist_title.as_deref())
            {
                by_rom.insert(normalize_rom_key(&game.rom_path), game);
            }
        }
    }
}

/// One playlist entry whose ROM exists and whose core can be resolved.
fn playlist_item_game(
    root: &Path,
    playlist: &Value,
    item: &Value,
    playlist_title: Option<&str>,
) -> Option<DiscoveredRetroGame> {
    let raw_path = item.get("path").and_then(|v| v.as_str())?;
    let archive_path = Path::new(raw_path.split('#').next().unwrap_or(raw_path));
    if !archive_path.exists() {
        return None;
    }
    let rom_path = PathBuf::from(raw_path);
    let text = |value: &Value, key: &str| {
        value.get(key).and_then(|v| v.as_str()).map(str::to_string)
    };
    let core_path =
        text(item, "core_path").or_else(|| text(playlist, "default_core_path"));
    let core_name =
        text(item, "core_name").or_else(|| text(playlist, "default_core_name"));
    let (core_path, core_name, system_name) = resolve_core_for_rom_with_root(
        Some(root),
        core_path.as_deref(),
        core_name.as_deref(),
        &rom_path,
    )?;
    let label = item
        .get("label")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let stem = rom_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("RetroArch Game");
            clean_rom_display_name(stem)
        });
    Some(DiscoveredRetroGame {
        rom_path,
        label,
        core_path,
        core_name,
        system_name: playlist_title.map(str::to_string).unwrap_or(system_name),
        playlist_name: playlist_title.map(str::to_string),
    })
}

/// Pass 2: loose ROMs (three folders deep) whose extension names one system unambiguously.
/// Playlist entries for the same ROM win.
fn gather_loose_roms(
    root: &Path,
    ra_root: Option<&Path>,
    by_rom: &mut BTreeMap<String, DiscoveredRetroGame>,
) {
    let files = walkdir::WalkDir::new(root)
        .max_depth(3)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file());
    for entry in files {
        let rom_path = entry.path().to_path_buf();
        if !is_unambiguous_rom_extension(&rom_path) {
            continue;
        }
        let key = normalize_rom_key(&rom_path);
        if by_rom.contains_key(&key) {
            continue;
        }
        let Some((core_path, core_name, system_name)) =
            resolve_core_for_rom_with_root(ra_root, None, None, &rom_path)
        else {
            continue;
        };
        let stem = rom_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("RetroArch Game")
            .to_string();
        by_rom.insert(
            key,
            DiscoveredRetroGame {
                rom_path,
                label: clean_rom_display_name(&stem),
                core_path,
                core_name,
                system_name,
                playlist_name: None,
            },
        );
    }
}

/// `(slug, id)` from the game's label, falling back to the ROM file name and then a number
/// when another discovered game already has that id.
fn unique_slug_and_id(
    discovered: &DiscoveredRetroGame,
    used_ids: &mut BTreeSet<String>,
) -> (String, String) {
    let id_for = |slug: &str| format!("{}:{slug}", Provider::RetroArch.slug());
    let label_slug = ascii_game_slug(&discovered.label);
    if used_ids.insert(id_for(&label_slug)) {
        return (label_slug.clone(), id_for(&label_slug));
    }
    let stem_slug = ascii_game_slug(
        discovered
            .rom_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&label_slug),
    );
    if used_ids.insert(id_for(&stem_slug)) {
        return (stem_slug.clone(), id_for(&stem_slug));
    }
    (2..)
        .map(|n| format!("{stem_slug}_{n}"))
        .find(|candidate| used_ids.insert(id_for(candidate)))
        .map(|slug| (slug.clone(), id_for(&slug)))
        .expect("an unbounded range always finds a free id")
}

fn prepare_game_entry(
    discovered: DiscoveredRetroGame,
    ra_cfg_root: &Path,
    used_ids: &mut BTreeSet<String>,
) -> GameEntry {
    let (slug, id) = unique_slug_and_id(&discovered, used_ids);
    let rom_stem = discovered
        .rom_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&discovered.label)
        .to_string();
    let cfg_file = ra_cfg_root
        .join("config")
        .join(&discovered.core_name)
        .join(format!("{rom_stem}.cfg"));
    let kbm_enabled = infer_kbm_from_existing_cfg(&cfg_file);
    let meta = crate::kbm::keys::RetroArchGameMeta {
        rom_path: discovered.rom_path.clone(),
        core_path: discovered.core_path.clone(),
        core_name: discovered.core_name.clone(),
        playlist_name: discovered.playlist_name,
        system_name: Some(discovered.system_name.clone()),
        kbm_enabled,
        kbm_profile: crate::kbm::keys::KbmProfile::default(),
        kbm_customized: kbm_enabled,
    };
    let mut entry = GameEntry {
        id: GameId::new(id),
        name: discovered.label,
        game_slug: slug,
        provider: Provider::RetroArch,
        app_id: Some(discovered.core_name),
        install_dir: discovered.rom_path.parent().map(Path::to_path_buf),
        enabled: true,
        sync_selection: SyncSelectionMode::SelectedFiles(per_rom_save_includes(
            &rom_stem,
        )),
        library_root: Some(ra_cfg_root.to_path_buf()),
        retroarch: Some(meta),
        ..Default::default()
    };
    let detection = detect_retroarch_roots(&entry);
    crate::detect::apply_detection(
        &mut entry,
        &detection,
        crate::detect::ConfigRoots::Skip,
    );
    entry
}

/// Returns a list of existing RetroArch save state file paths for `game`.
pub fn list_retroarch_save_states(game: &GameEntry) -> Vec<PathBuf> {
    let Some(root) = game.extra_roots.iter().find(|r| r.id == "savestates") else {
        return Vec::new();
    };
    let Ok(rels) =
        crate::sync_engine::collect_root_files(root, &game.exclude_globs, &[])
    else {
        return Vec::new();
    };
    rels.into_iter().map(|rel| root.path.join(rel)).collect()
}

/// Ensures `rom_path` exists in RetroArch `.lpl` JSON playlist at `lpl_path` atomically.
pub fn ensure_playlist_item(
    lpl_path: &Path,
    rom_path: &Path,
    label: &str,
    core_path: &Path,
    core_name: &str,
    db_name: Option<&str>,
) -> Result<()> {
    if let Some(parent) = lpl_path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!("Failed to create playlist dir {}", parent.display())
        })?;
    }
    let mut data = read_playlist_or_start_one(lpl_path, core_path, core_name)?;

    let rom_str = rom_path.display().to_string();
    let db = db_name
        .map(str::to_string)
        .or_else(|| {
            lpl_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "playlist.lpl".to_string());

    let items = data
        .get_mut("items")
        .and_then(|v| v.as_array_mut())
        .context("Invalid RetroArch playlist JSON (missing items array)")?;

    if !items
        .iter()
        .any(|it| it.get("path").and_then(|v| v.as_str()) == Some(rom_str.as_str()))
    {
        items.push(json!({
            "path": rom_str,
            "label": label,
            "core_path": core_path.display().to_string(),
            "core_name": core_name,
            "crc32": "DETECT",
            "db_name": db,
        }));
    }

    let rendered = format!("{}\n", serde_json::to_string_pretty(&data)?);
    replace_file_keeping_link(lpl_path, rendered.as_bytes())
        .with_context(|| format!("Failed to write playlist {}", lpl_path.display()))?;
    Ok(())
}

/// The playlist at `lpl_path`, or a new one when there is none. A playlist that is there but
/// cannot be read as RetroArch's JSON (its older text format, a compressed one, no
/// permission) is an error: it is the player's, and a new one would replace it.
fn read_playlist_or_start_one(
    lpl_path: &Path,
    core_path: &Path,
    core_name: &str,
) -> Result<Value> {
    let text = read_text_if_present(lpl_path).with_context(|| {
        format!(
            "The playlist {} could not be read, so SaveVault left it as it is",
            lpl_path.display()
        )
    })?;
    let Some(text) = text else {
        return Ok(json!({
            "version": "1.5",
            "default_core_path": core_path.display().to_string(),
            "default_core_name": core_name,
            "label_display_mode": 0,
            "right_thumbnail_mode": 0,
            "left_thumbnail_mode": 0,
            "thumbnail_match_mode": 0,
            "sort_mode": 0,
            "items": []
        }));
    };
    serde_json::from_str(&text).with_context(|| {
        format!(
            "The playlist {} is not in RetroArch's JSON playlist format (an older or compressed playlist?), so SaveVault left it as it is",
            lpl_path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"rom").unwrap();
    }

    #[test]
    fn finds_playlist_and_loose_roms_with_unique_ids() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("ra");
        let roms = tmp.path().join("roms");
        let europe = roms.join("ps2/Black (Europe).iso");
        let usa = roms.join("ps2/Black (USA).iso");
        let loose = roms.join("nds/Puzzle Quest.nds");
        for rom in [&europe, &usa, &loose] {
            touch(rom);
        }
        let playlist = serde_json::json!({
            "default_core_name": "LRPS2",
            "items": [
                { "path": europe, "label": "Black" },
                { "path": usa, "label": "Black" },
                { "path": roms.join("ps2/missing.iso"), "label": "Gone" },
            ]
        });
        fs::create_dir_all(ra.join("playlists")).unwrap();
        fs::write(
            ra.join("playlists/Sony - PlayStation 2.lpl"),
            playlist.to_string(),
        )
        .unwrap();
        fs::write(ra.join("playlists/favorites.lpl"), playlist.to_string()).unwrap();

        let games = scan_retroarch_paths(&[ra.clone(), roms.clone()]);

        let ids: BTreeSet<&str> = games.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(games.len(), 3, "{ids:?}");
        assert_eq!(ids.len(), 3, "ids are unique: {ids:?}");
        assert!(ids.contains("retroarch:black"), "{ids:?}");
        let from_playlist: Vec<&GameEntry> =
            games.iter().filter(|g| g.name == "Black").collect();
        assert_eq!(from_playlist.len(), 2);
        for game in from_playlist {
            let meta = game.retroarch.as_ref().unwrap();
            assert_eq!(meta.playlist_name.as_deref(), Some("Sony - PlayStation 2"));
            assert_eq!(game.library_root.as_deref(), Some(ra.as_path()));
        }
        let nds = games
            .iter()
            .find(|g| g.retroarch.as_ref().unwrap().rom_path == loose)
            .unwrap();
        let meta = nds.retroarch.as_ref().unwrap();
        assert_eq!(meta.playlist_name, None);
        assert_eq!(meta.system_name.as_deref(), Some("Nintendo - Nintendo DS"));
    }

    fn add_black(lpl: &Path) -> Result<()> {
        ensure_playlist_item(
            lpl,
            Path::new("/roms/ps2/Black.iso"),
            "Black",
            Path::new("/cores/lrps2_libretro.so"),
            "LRPS2",
            None,
        )
    }

    #[test]
    fn a_new_playlist_is_created_and_an_existing_one_gains_the_game() {
        let tmp = TempDir::new().unwrap();
        let lpl = tmp.path().join("playlists/Sony - PlayStation 2.lpl");

        add_black(&lpl).unwrap();
        add_black(&lpl).unwrap();

        let doc: Value =
            serde_json::from_str(&fs::read_to_string(&lpl).unwrap()).unwrap();
        assert_eq!(doc["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_playlist_in_another_format_is_left_alone_and_reported() {
        let tmp = TempDir::new().unwrap();
        let lpl = tmp.path().join("playlists/Sony - PlayStation 2.lpl");
        fs::create_dir_all(lpl.parent().unwrap()).unwrap();
        // RetroArch's older text format: six lines per game.
        let old_format = "/roms/ps2/Gran Turismo.iso\nGran Turismo\n/cores/lrps2_libretro.so\nLRPS2\nDETECT\nSony - PlayStation 2.lpl\n";
        fs::write(&lpl, old_format).unwrap();

        let err = add_black(&lpl).unwrap_err();

        assert!(
            format!("{err:#}").contains("Sony - PlayStation 2.lpl"),
            "{err:#}"
        );
        assert_eq!(fs::read_to_string(&lpl).unwrap(), old_format);
    }

    #[test]
    fn a_playlist_that_cannot_be_read_is_left_alone_and_reported() {
        let tmp = TempDir::new().unwrap();
        let lpl = tmp.path().join("playlists/Sony - PlayStation 2.lpl");
        fs::create_dir_all(lpl.parent().unwrap()).unwrap();
        let compressed = b"\xff\xfe not text \x00\x01";
        fs::write(&lpl, compressed).unwrap();

        assert!(add_black(&lpl).is_err());

        assert_eq!(fs::read(&lpl).unwrap(), compressed);
    }

    #[cfg(unix)]
    #[test]
    fn a_playlist_that_is_a_link_stays_a_link() {
        let tmp = TempDir::new().unwrap();
        let real = tmp.path().join("dotfiles/ps2.lpl");
        let lpl = tmp.path().join("playlists/Sony - PlayStation 2.lpl");
        fs::create_dir_all(real.parent().unwrap()).unwrap();
        fs::create_dir_all(lpl.parent().unwrap()).unwrap();
        fs::write(&real, r#"{"version":"1.5","items":[]}"#).unwrap();
        std::os::unix::fs::symlink(&real, &lpl).unwrap();

        add_black(&lpl).unwrap();

        assert!(lpl.is_symlink());
        assert!(fs::read_to_string(&real).unwrap().contains("Black.iso"));
    }

    #[test]
    fn a_playlist_cannot_send_a_core_folder_outside_retroarchs_own() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("ra");
        let rom = tmp.path().join("roms/snes/Chrono Trigger.sfc");
        touch(&rom);
        let playlist = serde_json::json!({
            "items": [{
                "path": rom,
                "label": "Chrono Trigger",
                "core_path": "/cores/snes9x_libretro.so",
                "core_name": "../../../outside"
            }]
        });
        fs::create_dir_all(ra.join("playlists")).unwrap();
        fs::write(
            ra.join("playlists/Super Nintendo.lpl"),
            playlist.to_string(),
        )
        .unwrap();

        let games = scan_retroarch_paths(std::slice::from_ref(&ra));

        assert_eq!(games.len(), 1);
        let meta = games[0].retroarch.as_ref().unwrap();
        assert_eq!(meta.core_name, "snes9x");
        let cfg = crate::retroarch::game_override_cfg_path(&games[0]).unwrap();
        assert!(cfg.starts_with(ra.join("config")), "{}", cfg.display());
        assert!(
            games[0].save_dir.starts_with(&ra),
            "{}",
            games[0].save_dir.display()
        );
    }

    #[test]
    fn zipped_playlist_roms_with_hash_member_are_kept() {
        let tmp = TempDir::new().unwrap();
        let ra = tmp.path().join("ra");
        let zip_rom = tmp.path().join("roms/snes/Chrono Trigger.zip");
        touch(&zip_rom);
        let playlist = serde_json::json!({
            "default_core_path": "/usr/lib/libretro/snes9x_libretro.so",
            "default_core_name": "Snes9x",
            "items": [
                { "path": format!("{}#Chrono Trigger (USA).sfc", zip_rom.display()), "label": "Chrono Trigger" }
            ]
        });
        fs::create_dir_all(ra.join("playlists")).unwrap();
        fs::write(
            ra.join("playlists/Nintendo - Super Nintendo Entertainment System.lpl"),
            playlist.to_string(),
        )
        .unwrap();

        let games = scan_retroarch_paths(&[ra]);
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "Chrono Trigger");
    }
}
