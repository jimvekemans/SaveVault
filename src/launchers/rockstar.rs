//! Rockstar Games Launcher: every game is a folder under `Program Files\Rockstar Games`.

use super::{LauncherInstall, WindowsDrive, standardize_unique_folders};
use crate::models::{GameEntry, Provider};
use crate::providers::has_any_game_like_content;
use std::fs;
use std::path::{Path, PathBuf};

const LIBRARY_FOLDERS: [&str; 2] = [
    "Program Files/Rockstar Games",
    "Program Files (x86)/Rockstar Games",
];
/// Folders the launcher itself puts next to the games.
const NOT_GAMES: [&str; 3] = ["Launcher", "Social Club", "Rockstar Games Launcher"];

pub fn gather_rockstar_games(
    drives: &[WindowsDrive],
    extra_folders: &[PathBuf],
) -> Vec<GameEntry> {
    let on_drives = drives.iter().flat_map(|drive| {
        LIBRARY_FOLDERS
            .iter()
            .map(|folder| drive.drive_c.join(folder))
    });
    let libraries =
        standardize_unique_folders(on_drives.chain(extra_folders.iter().cloned()));
    libraries
        .iter()
        .flat_map(|library| gather_game_folders(library))
        .map(|folder| {
            LauncherInstall::new(Provider::Rockstar, folder_title(&folder), folder)
        })
        .map(LauncherInstall::into_game_entry)
        .collect()
}

/// Non-empty game folders in one `Rockstar Games` folder, sorted by name.
fn gather_game_folders(library: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = fs::read_dir(library)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && has_any_game_like_content(path))
        .filter(|path| !NOT_GAMES.contains(&folder_title(path).as_str()))
        .collect();
    folders.sort();
    folders
}

fn folder_title(folder: &Path) -> String {
    folder
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{GameId, Provider};
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn install(folder: &Path) {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("PlayGTAV.exe"), b"exe").unwrap();
    }

    fn prefix_drive(prefix: &Path) -> WindowsDrive {
        WindowsDrive {
            drive_c: prefix.join("drive_c"),
            wine_prefix: Some(prefix.to_path_buf()),
        }
    }

    #[test]
    fn rockstar_games_are_folders_under_rockstar_games() {
        let tmp = TempDir::new().unwrap();
        let drive = prefix_drive(&tmp.path().join("prefix"));
        let library = drive.drive_c.join("Program Files/Rockstar Games");
        install(&library.join("Grand Theft Auto V"));
        install(&library.join("Red Dead Redemption 2"));

        let games = gather_rockstar_games(std::slice::from_ref(&drive), &[]);

        let ids: Vec<&GameId> = games.iter().map(|g| &g.id).collect();
        assert_eq!(
            ids,
            vec![
                "rockstar:grand_theft_auto_v",
                "rockstar:red_dead_redemption_2"
            ]
        );
        assert!(games.iter().all(|g| g.provider == Provider::Rockstar));
        assert_eq!(games[0].prefix_dir, drive.wine_prefix);
        assert_eq!(
            games[0].install_dir.as_deref(),
            Some(library.join("Grand Theft Auto V").as_path())
        );
    }

    #[test]
    fn launcher_and_social_club_folders_are_not_games() {
        let tmp = TempDir::new().unwrap();
        let library = tmp.path().join("Rockstar Games");
        install(&library.join("Launcher"));
        install(&library.join("Social Club"));
        fs::create_dir_all(library.join("Empty Leftover")).unwrap();
        install(&library.join("Max Payne 3"));

        let games = gather_rockstar_games(&[], &[library]);

        let names: Vec<&str> = games.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, vec!["Max Payne 3"]);
    }

    #[test]
    fn same_library_reached_twice_lists_each_game_once() {
        let tmp = TempDir::new().unwrap();
        let drive = prefix_drive(&tmp.path().join("prefix"));
        let library = drive.drive_c.join("Program Files/Rockstar Games");
        install(&library.join("Bully"));

        let games = gather_rockstar_games(&[drive], &[library]);

        assert_eq!(games.len(), 1);
    }
}
