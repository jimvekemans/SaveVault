//! Humble app: installed games are listed in `AppData\Roaming\Humble App\config.json`.

use super::{
    LauncherInstall, WindowsDrive, drive_of, gather_user_profiles, locate_install_dir,
    standardize_unique_folders,
};
use crate::models::{GameEntry, Provider};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Where the Humble app keeps its data inside a Windows user profile (new and old Wine names).
const PROFILE_DATA_FOLDERS: [&str; 2] =
    ["AppData/Roaming/Humble App", "Application Data/Humble App"];
const INSTALLED_STATUSES: [&str; 2] = ["downloaded", "installed"];

/// One installed game from the Humble app's `config.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumbleInstall {
    pub name: String,
    /// As the Humble app wrote it (a Windows path inside a Wine prefix).
    pub install_dir: String,
}

pub fn gather_humble_games(
    drives: &[WindowsDrive],
    extra_folders: &[PathBuf],
) -> Vec<GameEntry> {
    let in_profiles = drives
        .iter()
        .flat_map(gather_user_profiles)
        .flat_map(|profile| PROFILE_DATA_FOLDERS.map(|folder| profile.join(folder)));
    let data_folders =
        standardize_unique_folders(in_profiles.chain(extra_folders.iter().cloned()));
    data_folders
        .iter()
        .flat_map(|data_folder| gather_installs(data_folder))
        .map(LauncherInstall::into_game_entry)
        .collect()
}

/// Installed games listed in one data folder's `config.json` whose folder still exists.
fn gather_installs(data_folder: &Path) -> Vec<LauncherInstall> {
    let Some(config_json) = super::read_launcher_text(&data_folder.join("config.json"))
    else {
        return Vec::new();
    };
    let drive = drive_of(data_folder);
    parse_humble_config(&config_json)
        .into_iter()
        .filter_map(|install| {
            let folder = locate_install_dir(&install.install_dir, &drive)
                .filter(|f| f.is_dir())?;
            Some(LauncherInstall::new(Provider::Humble, install.name, folder))
        })
        .collect()
}

/// Installed games in the Humble app's `config.json` (its `game-collection-4` list). Games
/// that are only owned, or that have no install folder, are left out.
pub fn parse_humble_config(config_json: &str) -> Vec<HumbleInstall> {
    let Ok(config) = serde_json::from_str::<Value>(config_json) else {
        return Vec::new();
    };
    let Some(collection) = config.get("game-collection-4").and_then(Value::as_array)
    else {
        return Vec::new();
    };
    collection
        .iter()
        .filter_map(standardize_humble_entry)
        .collect()
}

fn standardize_humble_entry(entry: &Value) -> Option<HumbleInstall> {
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let installed =
        text("status").is_none_or(|status| INSTALLED_STATUSES.contains(&status));
    if !installed {
        return None;
    }
    Some(HumbleInstall {
        name: text("gameName")?.to_string(),
        install_dir: text("filePath")?.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Provider;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn config(entries: serde_json::Value) -> String {
        serde_json::json!({ "user": { "id": 1 }, "game-collection-4": entries })
            .to_string()
    }

    #[test]
    fn humble_config_lists_installed_games() {
        let json = config(serde_json::json!([
            { "gameName": "Hades", "status": "downloaded", "filePath": "C:\\Users\\me\\Humble Games\\Hades" },
            { "gameName": "Celeste", "status": "installed", "filePath": "C:/Humble/Celeste" },
        ]));
        assert_eq!(
            parse_humble_config(&json),
            vec![
                HumbleInstall {
                    name: "Hades".into(),
                    install_dir: "C:\\Users\\me\\Humble Games\\Hades".into()
                },
                HumbleInstall {
                    name: "Celeste".into(),
                    install_dir: "C:/Humble/Celeste".into()
                },
            ]
        );
    }

    #[test]
    fn games_not_installed_are_ignored() {
        let json = config(serde_json::json!([
            { "gameName": "Owned Only", "status": "available", "filePath": "" },
            { "gameName": "No Path", "status": "downloaded" },
            { "gameName": "Blank", "status": "downloaded", "filePath": "   " },
        ]));
        assert!(parse_humble_config(&json).is_empty());
    }

    #[test]
    fn unknown_humble_layout_gives_no_games() {
        assert!(parse_humble_config("not json").is_empty());
        assert!(parse_humble_config("{}").is_empty());
        assert!(parse_humble_config(r#"{"game-collection-4": "oops"}"#).is_empty());
    }

    fn write_config(profile: &Path, json: &str) {
        let folder = profile.join("AppData/Roaming/Humble App");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("config.json"), json).unwrap();
    }

    #[test]
    fn games_are_found_through_each_wine_user_profile() {
        let tmp = TempDir::new().unwrap();
        let prefix = tmp.path().join("humble");
        let drive = WindowsDrive {
            drive_c: prefix.join("drive_c"),
            wine_prefix: Some(prefix.clone()),
        };
        let game = drive.drive_c.join("users/steamuser/Humble Games/Hades");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("Hades.exe"), b"exe").unwrap();
        write_config(
            &drive.drive_c.join("users/steamuser"),
            &config(serde_json::json!([
                { "gameName": "Hades", "status": "downloaded", "filePath": "C:\\users\\steamuser\\Humble Games\\Hades" },
                { "gameName": "Gone", "status": "downloaded", "filePath": "C:\\users\\steamuser\\Humble Games\\Gone" },
            ])),
        );
        write_config(
            &drive.drive_c.join("users/Public"),
            &config(serde_json::json!([])),
        );

        let games = gather_humble_games(&[drive], &[]);

        assert_eq!(games.len(), 1, "{games:?}");
        assert_eq!(games[0].id, "humble:hades");
        assert_eq!(games[0].provider, Provider::Humble);
        assert_eq!(games[0].install_dir.as_deref(), Some(game.as_path()));
        assert_eq!(games[0].prefix_dir, Some(prefix));
    }
}
