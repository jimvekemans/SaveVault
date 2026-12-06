//! Battle.net: installed games are listed in `ProgramData\Battle.net\Agent\product.db`.

use super::{
    LauncherInstall, WindowsDrive, drive_of, locate_install_dir,
    standardize_unique_folders,
};
use crate::models::{GameEntry, Provider};
use std::fs;
use std::path::{Path, PathBuf};

const DATA_FOLDER: &str = "ProgramData/Battle.net";
/// The Battle.net app installs itself like a game; it is not one.
const LAUNCHER_FOLDER: &str = "Battle.net";

pub fn gather_battlenet_games(
    drives: &[WindowsDrive],
    extra_folders: &[PathBuf],
) -> Vec<GameEntry> {
    let on_drives = drives.iter().map(|drive| drive.drive_c.join(DATA_FOLDER));
    let data_folders =
        standardize_unique_folders(on_drives.chain(extra_folders.iter().cloned()));
    data_folders
        .iter()
        .flat_map(|data_folder| gather_installed_folders(data_folder))
        .filter(|folder| !folder.ends_with(LAUNCHER_FOLDER))
        .map(|folder| {
            let title = folder
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            LauncherInstall::new(Provider::BattleNet, title, folder)
        })
        .map(LauncherInstall::into_game_entry)
        .collect()
}

/// Install folders listed in one data folder's `Agent/product.db` that still hold a game.
fn gather_installed_folders(data_folder: &Path) -> Vec<PathBuf> {
    let Ok(product_db) = fs::read(data_folder.join("Agent/product.db")) else {
        return Vec::new();
    };
    let drive = drive_of(data_folder);
    gather_install_paths_from_product_db(&product_db)
        .iter()
        .filter_map(|written_path| locate_game_folder(written_path, &drive))
        .collect()
}

/// A Battle.net game folder always holds a `.build.info` file. A path read from the database
/// may end in the next field's marker byte, so up to two trailing characters are dropped.
fn locate_game_folder(written_path: &str, drive: &WindowsDrive) -> Option<PathBuf> {
    let mut candidate = written_path.to_string();
    for _ in 0..3 {
        let folder = locate_install_dir(candidate.trim_end_matches(['/', '\\']), drive);
        if let Some(folder) = folder.filter(|f| f.join(".build.info").is_file()) {
            return Some(folder);
        }
        candidate.pop();
    }
    None
}

/// Install folders named in a `product.db` file (a protobuf database): every text run that
/// starts like an absolute path (`C:/...`, `D:\...` or `/Applications/...`), once each.
pub fn gather_install_paths_from_product_db(product_db: &[u8]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for run in product_db.split(|byte| *byte < 0x20 || *byte == 0x7f) {
        let Ok(text) = std::str::from_utf8(run) else {
            continue;
        };
        if let Some(path) =
            path_within(text).filter(|p| !paths.iter().any(|seen| seen == p))
        {
            paths.push(path.to_string());
        }
    }
    paths
}

/// The part of `text` from where an absolute path begins (a length byte may precede it).
fn path_within(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let windows_start = (0..bytes.len().saturating_sub(2)).find(|&i| {
        bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && matches!(bytes[i + 2], b'/' | b'\\')
    });
    match windows_start {
        Some(start) => Some(&text[start..]),
        None => text
            .find('/')
            .map(|start| &text[start..])
            .filter(|p| p.len() > 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Provider;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    /// One length-delimited protobuf field (all lengths here are below 128).
    fn field(number: u8, bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![(number << 3) | 2, bytes.len() as u8];
        out.extend_from_slice(bytes);
        out
    }

    /// `ProductInstall { uid, product_code, settings { install_path, play_region } }`.
    fn product_install(code: &str, install_path: &str) -> Vec<u8> {
        let settings = [field(1, install_path.as_bytes()), field(2, b"eu")].concat();
        let install = [
            field(1, code.as_bytes()),
            field(2, code.as_bytes()),
            field(3, &settings),
        ]
        .concat();
        field(1, &install)
    }

    fn installed(folder: &Path) {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join(".build.info"), b"Branch!STRING:0").unwrap();
    }

    fn write_product_db(drive: &WindowsDrive, entries: &[(&str, &str)]) {
        let agent = drive.drive_c.join("ProgramData/Battle.net/Agent");
        fs::create_dir_all(&agent).unwrap();
        let bytes: Vec<u8> = entries
            .iter()
            .flat_map(|(code, path)| product_install(code, path))
            .collect();
        fs::write(agent.join("product.db"), bytes).unwrap();
    }

    fn prefix_drive(prefix: &Path) -> WindowsDrive {
        WindowsDrive {
            drive_c: prefix.join("drive_c"),
            wine_prefix: Some(prefix.to_path_buf()),
        }
    }

    #[test]
    fn install_paths_are_read_from_product_db() {
        let bytes = [
            product_install("fenris", "C:/Program Files (x86)/Diablo IV"),
            product_install("pro", r"D:\Games\Overwatch"),
        ]
        .concat();
        assert_eq!(
            gather_install_paths_from_product_db(&bytes),
            vec![
                "C:/Program Files (x86)/Diablo IV".to_string(),
                r"D:\Games\Overwatch".to_string()
            ]
        );
    }

    #[test]
    fn truncated_product_db_gives_no_games() {
        let bytes = product_install("fenris", "C:/Program Files (x86)/Diablo IV");
        let cut = &bytes[..12];
        assert!(gather_install_paths_from_product_db(cut).is_empty());
        assert!(gather_install_paths_from_product_db(&[]).is_empty());
        assert!(gather_install_paths_from_product_db(&[0xff; 64]).is_empty());
    }

    #[test]
    fn product_db_paths_with_build_info_become_games() {
        let tmp = TempDir::new().unwrap();
        let drive = prefix_drive(&tmp.path().join("battlenet"));
        installed(&drive.drive_c.join("Program Files (x86)/Diablo IV"));
        installed(&drive.drive_c.join("Program Files (x86)/Battle.net"));
        write_product_db(
            &drive,
            &[
                ("fenris", "C:/Program Files (x86)/Diablo IV"),
                ("bna", "C:/Program Files (x86)/Battle.net"),
            ],
        );

        let games = gather_battlenet_games(std::slice::from_ref(&drive), &[]);

        assert_eq!(
            games.len(),
            1,
            "the Battle.net app itself is not a game: {games:?}"
        );
        assert_eq!(games[0].id, "battlenet:diablo_iv");
        assert_eq!(games[0].provider, Provider::BattleNet);
        assert_eq!(games[0].prefix_dir, drive.wine_prefix);
    }

    #[test]
    fn paths_that_no_longer_exist_are_dropped() {
        let tmp = TempDir::new().unwrap();
        let drive = prefix_drive(&tmp.path().join("battlenet"));
        write_product_db(&drive, &[("fenris", "C:/Program Files (x86)/Diablo IV")]);

        assert!(gather_battlenet_games(&[drive], &[]).is_empty());
    }

    #[test]
    fn native_data_folder_from_settings_is_read() {
        let tmp = TempDir::new().unwrap();
        let game = tmp.path().join("Applications/StarCraft II");
        installed(&game);
        let data = tmp.path().join("Battle.net");
        fs::create_dir_all(data.join("Agent")).unwrap();
        fs::write(
            data.join("Agent/product.db"),
            product_install("s2", game.to_str().unwrap()),
        )
        .unwrap();

        let games = gather_battlenet_games(&[], &[data]);

        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "StarCraft II");
        assert_eq!(games[0].prefix_dir, None);
    }
}
