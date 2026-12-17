//! Launcher-reported and manual game version detection.

use crate::models::{
    GameEntry, GameVersion, VersionKey, VersionSource, VersionTracking,
};
use crate::providers::parse_steam_acf;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::path::PathBuf;

/// Version fields read from a Steam `appmanifest_<id>.acf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamBuild {
    pub build_id: String,
    pub beta_key: Option<String>,
    pub last_updated: Option<DateTime<Utc>>,
}

impl SteamBuild {
    pub fn to_game_version(&self) -> GameVersion {
        let name = match &self.beta_key {
            Some(beta) => format!("build {} · beta: {beta}", self.build_id),
            None => format!("build {}", self.build_id),
        };
        GameVersion {
            key: VersionKey::new(self.build_id.clone()),
            name,
            source: VersionSource::SteamBuild,
        }
    }
}

/// Detected version plus optional update timestamp reported by the launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedVersion {
    pub version: GameVersion,
    pub updated_at: Option<DateTime<Utc>>,
}

fn clean_str(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

/// Reads `buildid`, optional `BetaKey`, and optional `LastUpdated` from a Steam `.acf` file.
pub fn read_steam_build(acf: &str) -> Option<SteamBuild> {
    let manifest = parse_steam_acf(acf)?;
    let build_id = manifest.build_id.filter(|s| !s.trim().is_empty())?;
    let last_updated = manifest
        .last_updated
        .filter(|&ts| ts > 0)
        .and_then(|ts| DateTime::from_timestamp(ts, 0));
    Some(SteamBuild {
        build_id,
        beta_key: manifest.beta_key,
        last_updated,
    })
}

/// Reads `version` for `app` from Legendary / Heroic Epic `installed.json`.
pub fn read_legendary_version(installed_json: &str, app: &str) -> Option<GameVersion> {
    let Value::Object(map) = serde_json::from_str::<Value>(installed_json).ok()? else {
        return None;
    };
    let meta = map.get(app)?;
    let ver = clean_str(meta.get("version").and_then(|v| v.as_str()))?;
    Some(GameVersion {
        key: VersionKey::new(ver),
        name: ver.to_string(),
        source: VersionSource::Legendary,
    })
}

/// Reads `version` and `buildId` for `app` from Heroic GOG `installed.json`.
pub fn read_heroic_gog_version(installed_json: &str, app: &str) -> Option<GameVersion> {
    let doc: Value = serde_json::from_str(installed_json).ok()?;
    let items = doc.get("installed").and_then(|v| v.as_array())?;
    let item = items
        .iter()
        .find(|entry| entry.get("appName").and_then(|v| v.as_str()) == Some(app))?;
    let version = clean_str(item.get("version").and_then(|v| v.as_str()));
    let build_id = clean_str(item.get("buildId").and_then(|v| v.as_str()));
    match (build_id, version) {
        (Some(bid), Some(ver)) => Some(GameVersion {
            key: VersionKey::new(bid),
            name: ver.to_string(),
            source: VersionSource::HeroicGog,
        }),
        (Some(bid), None) => Some(GameVersion {
            key: VersionKey::new(bid),
            name: format!("build {bid}"),
            source: VersionSource::HeroicGog,
        }),
        (None, Some(ver)) => Some(GameVersion {
            key: VersionKey::new(ver),
            name: ver.to_string(),
            source: VersionSource::HeroicGog,
        }),
        (None, None) => None,
    }
}

/// Reads `version` for `app` from Heroic Nile / Amazon `installed.json`.
pub fn read_nile_version(installed_json: &str, app: &str) -> Option<GameVersion> {
    let doc: Value = serde_json::from_str(installed_json).ok()?;
    let items = doc
        .as_array()
        .or_else(|| doc.get("installed").and_then(|v| v.as_array()))?;
    let item = items
        .iter()
        .find(|entry| entry.get("id").and_then(|v| v.as_str()) == Some(app))?;
    let ver = clean_str(item.get("version").and_then(|v| v.as_str()))?;
    Some(GameVersion {
        key: VersionKey::new(ver),
        name: ver.to_string(),
        source: VersionSource::Nile,
    })
}

/// Detects the installed version of `game` without external library roots.
pub fn detect_installed_version(game: &GameEntry) -> Option<GameVersion> {
    detect_installed_version_with_meta(game, &[]).map(|d| d.version)
}

/// Detects the installed version and optional launcher update timestamp for `game`.
///
/// Honors `game.version_tracking`; when a non-empty `manual_version` is set, it overrides
/// launcher detection in both `Auto` and `Manual` modes.
pub fn detect_installed_version_with_meta(
    game: &GameEntry,
    provider_roots: &[PathBuf],
) -> Option<DetectedVersion> {
    if game.version_tracking == VersionTracking::Off {
        return None;
    }
    if let Some(manual) = clean_str(game.manual_version.as_deref()) {
        return Some(DetectedVersion {
            version: GameVersion {
                key: VersionKey::new(manual),
                name: manual.to_string(),
                source: VersionSource::Manual,
            },
            updated_at: None,
        });
    }
    if game.version_tracking == VersionTracking::Manual {
        return None;
    }
    detect_from_launcher(game, provider_roots)
}

/// Reads the launcher's reported version for `game` regardless of `version_tracking` or manual override.
///
/// Used by the UI to preview whether automatic version detection works for this game.
pub fn detect_launcher_version_preview(
    game: &GameEntry,
    provider_roots: &[PathBuf],
) -> Option<GameVersion> {
    detect_from_launcher(game, provider_roots).map(|d| d.version)
}

fn detect_from_launcher(
    game: &GameEntry,
    provider_roots: &[PathBuf],
) -> Option<DetectedVersion> {
    match game.provider {
        crate::models::Provider::Steam => detect_steam(game, provider_roots),
        crate::models::Provider::EpicGames => {
            detect_from_installed_json(game, provider_roots, read_legendary_version)
        }
        crate::models::Provider::Gog => {
            detect_from_installed_json(game, provider_roots, read_heroic_gog_version)
        }
        crate::models::Provider::Amazon => {
            detect_from_installed_json(game, provider_roots, read_nile_version)
        }
        _ => None,
    }
}

fn detect_steam(
    game: &GameEntry,
    provider_roots: &[PathBuf],
) -> Option<DetectedVersion> {
    let app_id = clean_str(game.app_id.as_deref())?;
    let fname = format!("appmanifest_{app_id}.acf");
    let mut candidates = Vec::new();

    // Check the game's own install drive first: secondary Steam libraries put manifests next
    // to `common/`, while `library_root` may point to the primary drive's `userdata` root.
    if let Some(steamapps) = game
        .install_dir
        .as_deref()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
    {
        candidates.push(steamapps.join(&fname));
    }
    if let Some(root) = &game.library_root {
        candidates.push(root.join("steamapps").join(&fname));
        candidates.push(root.join(&fname));
    }
    for root in provider_roots {
        candidates.push(root.join("steamapps").join(&fname));
        candidates.push(root.join(&fname));
    }

    for path in candidates {
        if !path.is_file() {
            continue;
        }
        let Some(raw) = crate::launchers::read_launcher_text(&path) else {
            continue;
        };
        if let Some(build) = read_steam_build(&raw) {
            return Some(DetectedVersion {
                version: build.to_game_version(),
                updated_at: build.last_updated,
            });
        }
    }
    None
}

fn detect_from_installed_json(
    game: &GameEntry,
    provider_roots: &[PathBuf],
    parser: fn(&str, &str) -> Option<GameVersion>,
) -> Option<DetectedVersion> {
    let app_id = clean_str(game.app_id.as_deref())?;
    let candidates = game
        .library_root
        .iter()
        .chain(provider_roots.iter())
        .map(|root| root.join("installed.json"));

    for path in candidates {
        if !path.is_file() {
            continue;
        }
        let Some(raw) = crate::launchers::read_launcher_text(&path) else {
            continue;
        };
        if let Some(version) = parser(&raw, app_id) {
            return Some(DetectedVersion {
                version,
                updated_at: None,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Provider;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn steam_build_id_and_beta_branch_become_the_version() {
        let acf = r#"
"AppState"
{
	"appid"		"892970"
	"name"		"Valheim"
	"installdir"	"Valheim"
	"LastUpdated"	"1700000000"
	"buildid"	"15234567"
	"UserConfig"
	{
		"language"	"english"
		"BetaKey"	"public-test"
	}
}"#;
        let build = read_steam_build(acf).expect("steam build");
        assert_eq!(build.build_id, "15234567");
        assert_eq!(build.beta_key.as_deref(), Some("public-test"));
        assert_eq!(
            build.last_updated,
            DateTime::from_timestamp(1_700_000_000, 0)
        );
        let ver = build.to_game_version();
        assert_eq!(ver.key, VersionKey::new("15234567"));
        assert_eq!(ver.name, "build 15234567 · beta: public-test");
        assert_eq!(ver.source, VersionSource::SteamBuild);
    }

    #[test]
    fn steam_manifest_without_build_id_reports_no_version() {
        let acf = r#"
"AppState"
{
	"appid"		"892970"
	"name"		"Valheim"
	"installdir"	"Valheim"
}"#;
        assert!(read_steam_build(acf).is_none());
    }

    #[test]
    fn legendary_installed_json_reports_the_app_version() {
        let raw = r#"{
  "Sugar": {
    "app_name": "Sugar",
    "install_path": "/games/Sugar",
    "title": "Sugar",
    "version": "1.4.2-hotfix"
  }
}"#;
        let ver = read_legendary_version(raw, "Sugar").expect("legendary version");
        assert_eq!(ver.key, VersionKey::new("1.4.2-hotfix"));
        assert_eq!(ver.name, "1.4.2-hotfix");
        assert_eq!(ver.source, VersionSource::Legendary);
    }

    #[test]
    fn heroic_gog_version_uses_build_id_as_the_key() {
        let raw = r#"{
  "installed": [
    {
      "appName": "app-1",
      "version": "3.0",
      "buildId": "52095636268561745"
    }
  ]
}"#;
        let ver = read_heroic_gog_version(raw, "app-1").expect("gog version");
        assert_eq!(ver.key, VersionKey::new("52095636268561745"));
        assert_eq!(ver.name, "3.0");
        assert_eq!(ver.source, VersionSource::HeroicGog);
    }

    #[test]
    fn manual_version_wins_over_the_launcher() {
        let tmp = TempDir::new().unwrap();
        let steamapps = tmp.path().join("steamapps");
        let install = steamapps.join("common/AlphaGame");
        fs::create_dir_all(&install).unwrap();
        fs::write(
            steamapps.join("appmanifest_42.acf"),
            r#""AppState" { "appid" "42" "name" "Alpha" "installdir" "AlphaGame" "buildid" "999" }"#,
        )
        .unwrap();

        let game = GameEntry {
            id: "steam:alpha".into(),
            name: "Alpha".into(),
            game_slug: "alpha".into(),
            provider: Provider::Steam,
            app_id: Some("42".into()),
            install_dir: Some(install),
            library_root: Some(tmp.path().to_path_buf()),
            version_tracking: VersionTracking::Auto,
            manual_version: Some("  0.7.2-ea  ".into()),
            ..Default::default()
        };

        let detected = detect_installed_version(&game).expect("manual override");
        assert_eq!(detected.key, VersionKey::new("0.7.2-ea"));
        assert_eq!(detected.name, "0.7.2-ea");
        assert_eq!(detected.source, VersionSource::Manual);
    }

    #[test]
    fn versions_compare_by_key_not_by_display_name() {
        let first = GameVersion {
            key: VersionKey::new("1001"),
            name: "3.0".into(),
            source: VersionSource::HeroicGog,
        };
        let second = GameVersion {
            key: VersionKey::new("1002"),
            name: "3.0".into(),
            source: VersionSource::HeroicGog,
        };
        assert_ne!(first.key, second.key);
        assert!(first.matches_query("1001"));
        assert!(first.matches_query("3.0"));
        assert!(!first.matches_query("1002"));
    }
}
