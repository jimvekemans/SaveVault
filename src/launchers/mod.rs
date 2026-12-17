//! Launchers that only exist on Windows (Rockstar, Battle.net, Humble): found on `C:\` on
//! Windows and inside Wine prefixes on Linux and macOS.

pub mod battlenet;
pub mod humble;
pub mod rockstar;

use crate::models::{GameEntry, Platform, Provider};
use crate::providers::{
    make_game_entry, normalize_prefix_dir, resolve_generic_save_dir,
};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Largest launcher file read into memory (Epic's catalog cache is the biggest in practice).
const MAX_LAUNCHER_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Why a launcher's file could not be used. A file that is not there is not an error.
#[derive(Debug, thiserror::Error)]
pub enum LauncherFileError {
    #[error("{path} could not be read: {source}")]
    Unreadable {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is larger than {limit_bytes} bytes")]
    TooLarge { path: PathBuf, limit_bytes: u64 },
}

/// Text of a file a launcher keeps; `None` when the file is not there. A byte order mark is
/// dropped and bytes that are not valid text become replacement characters, so one odd byte
/// does not make a launcher look uninstalled.
pub fn read_launcher_file(path: &Path) -> Result<Option<String>, LauncherFileError> {
    read_launcher_file_up_to(path, MAX_LAUNCHER_FILE_BYTES)
}

/// [`read_launcher_file`] for a file that is never larger than `limit_bytes` when it is
/// what it should be.
pub fn read_launcher_file_up_to(
    path: &Path,
    limit_bytes: u64,
) -> Result<Option<String>, LauncherFileError> {
    let unreadable = |source| LauncherFileError::Unreadable {
        path: path.to_path_buf(),
        source,
    };
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(unreadable(err)),
    };
    let mut bytes = Vec::new();
    file.take(limit_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > limit_bytes {
        return Err(LauncherFileError::TooLarge {
            path: path.to_path_buf(),
            limit_bytes,
        });
    }
    Ok(Some(decode_launcher_text(&bytes)))
}

fn decode_launcher_text(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], from_pair: fn([u8; 2]) -> u16| {
        let (pairs, _) = rest.as_chunks::<2>();
        let units = pairs.iter().map(|pair| from_pair(*pair));
        char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<String>()
    };
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// [`read_launcher_text`] of a JSON file; text that is not JSON is a warning too.
pub fn read_launcher_json(path: &Path) -> Option<serde_json::Value> {
    let text = read_launcher_text(path)?;
    match serde_json::from_str(&text) {
        Ok(json) => Some(json),
        Err(err) => {
            tracing::warn!(
                "{} is not valid JSON ({err}); its games are left out of this scan",
                path.display()
            );
            None
        }
    }
}

/// [`read_launcher_file`] for a scan: a missing file is a launcher that is not installed;
/// any other failure is a warning in the log, because the player's games are then missing
/// from the list for a reason that can be fixed.
pub fn read_launcher_text(path: &Path) -> Option<String> {
    match read_launcher_file(path) {
        Ok(text) => text,
        Err(err) => {
            tracing::warn!("{err}; its games are left out of this scan");
            None
        }
    }
}

/// One Windows file system to look in: the real `C:\`, or a Wine prefix's `drive_c`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsDrive {
    pub drive_c: PathBuf,
    pub wine_prefix: Option<PathBuf>,
}

impl WindowsDrive {
    /// Where a Windows path written by a launcher (`C:/Games/Diablo IV`) is on this computer.
    pub fn resolve(&self, windows_path: &str) -> Option<PathBuf> {
        let text = windows_path.trim().replace('\\', "/");
        let (letter, rest) = split_drive_letter(&text)?;
        let Some(prefix) = &self.wine_prefix else {
            return Some(PathBuf::from(windows_path.trim()));
        };
        let drive_root = match letter {
            'c' => self.drive_c.clone(),
            other => prefix.join("dosdevices").join(format!("{other}:")),
        };
        let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        let (resolved, _) = crate::detect::template::descend(
            &drive_root,
            &segments,
            crate::detect::template::CaseMatch::Insensitive,
        );
        Some(resolved)
    }
}

/// `C:/Games/x` -> `('c', "/Games/x")`; `None` for paths without a drive letter.
fn split_drive_letter(path: &str) -> Option<(char, &str)> {
    let mut chars = path.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    let rest = chars.as_str().strip_prefix(':')?;
    Some((letter.to_ascii_lowercase(), rest))
}

/// One game a Windows-only launcher reports as installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherInstall {
    pub provider: Provider,
    pub title: String,
    pub install_dir: PathBuf,
    pub wine_prefix: Option<PathBuf>,
}

impl LauncherInstall {
    /// A tracked-game record; its save location is filled in by detection afterwards.
    pub fn new(
        provider: Provider,
        title: impl Into<String>,
        install_dir: PathBuf,
    ) -> Self {
        LauncherInstall {
            provider,
            title: title.into(),
            wine_prefix: wine_prefix_of(&install_dir),
            install_dir,
        }
    }

    pub fn into_game_entry(self) -> GameEntry {
        let save_dir = resolve_generic_save_dir(&self.install_dir);
        let mut entry = make_game_entry(
            self.provider,
            self.title,
            None,
            Some(self.install_dir),
            save_dir,
        );
        entry.prefix_dir = self.wine_prefix;
        entry
    }
}

/// The Wine prefix a path lies in (the folder holding its `drive_c` or `dosdevices`), if any.
pub(crate) fn wine_prefix_of(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|ancestor| {
            ancestor
                .file_name()
                .is_some_and(|name| name == "drive_c" || name == "dosdevices")
        })
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

/// The Windows file system a launcher's data folder belongs to: its Wine prefix, or this
/// computer's own drives.
pub(crate) fn drive_of(folder: &Path) -> WindowsDrive {
    match wine_prefix_of(folder) {
        Some(prefix) => WindowsDrive {
            drive_c: prefix.join("drive_c"),
            wine_prefix: Some(prefix),
        },
        None => WindowsDrive {
            drive_c: PathBuf::from(r"C:\"),
            wine_prefix: None,
        },
    }
}

/// An install folder a launcher wrote down, located on this computer: Windows paths through
/// `drive`, macOS paths as they are.
pub(crate) fn locate_install_dir(
    written_path: &str,
    drive: &WindowsDrive,
) -> Option<PathBuf> {
    let written_path = written_path.trim();
    if written_path.starts_with('/') {
        return Some(PathBuf::from(written_path));
    }
    drive.resolve(written_path)
}

/// Windows user profile folders inside `drive` (`drive_c/users/<name>`), without `Public`.
pub(crate) fn gather_user_profiles(drive: &WindowsDrive) -> Vec<PathBuf> {
    std::fs::read_dir(drive.drive_c.join("users"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && !path.ends_with("Public"))
        .collect()
}

/// Every Windows file system on this computer: `C:\` on Windows, otherwise the Wine prefixes.
pub fn gather_windows_drives(
    platform: Platform,
    found_games: &[GameEntry],
    home: &Path,
) -> Vec<WindowsDrive> {
    if platform == Platform::Windows {
        return vec![WindowsDrive {
            drive_c: PathBuf::from(r"C:\"),
            wine_prefix: None,
        }];
    }
    gather_wine_prefixes(found_games, home)
        .into_iter()
        .map(|prefix| WindowsDrive {
            drive_c: prefix.join("drive_c"),
            wine_prefix: Some(prefix),
        })
        .collect()
}

/// Wine prefixes of games other launchers found, plus `~/.wine` and the prefixes in `~/Games`
/// (where Lutris installs launchers such as Battle.net). Each listed once.
pub fn gather_wine_prefixes(found_games: &[GameEntry], home: &Path) -> Vec<PathBuf> {
    let from_games = found_games
        .iter()
        .filter_map(|game| game.prefix_dir.clone());
    let default_prefix = std::iter::once(home.join(".wine"));
    let games_folder = std::fs::read_dir(home.join("Games"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path());
    let candidates = from_games
        .chain(default_prefix)
        .chain(games_folder)
        .filter_map(|candidate| normalize_prefix_dir(&candidate));
    standardize_unique_folders(candidates)
}

/// Keeps the first spelling of each folder; two spellings of one real folder count once.
pub(crate) fn standardize_unique_folders(
    folders: impl Iterator<Item = PathBuf>,
) -> Vec<PathBuf> {
    let mut seen = std::collections::BTreeSet::new();
    folders
        .filter(|folder| {
            seen.insert(
                std::fs::canonicalize(folder).unwrap_or_else(|_| folder.clone()),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GameId;
    use std::fs;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    /// A log sink that keeps what is written to it.
    #[derive(Clone, Default)]
    struct LogCapture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = LogCapture;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// Runs `work` and returns what it logged.
    fn logged_during(work: impl FnOnce()) -> String {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, work);
        let bytes = capture.0.lock().unwrap().clone();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[test]
    fn a_launcher_file_that_is_not_there_is_not_a_warning() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("installed.json");

        let log = logged_during(|| assert_eq!(read_launcher_text(&missing), None));

        assert_eq!(log, "");
    }

    #[test]
    fn a_launcher_file_that_cannot_be_read_is_a_warning_naming_it() {
        let tmp = TempDir::new().unwrap();
        let folder_not_file = tmp.path().join("installed.json");
        fs::create_dir(&folder_not_file).unwrap();

        let log =
            logged_during(|| assert_eq!(read_launcher_text(&folder_not_file), None));

        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains("installed.json"), "{log}");
    }

    #[test]
    fn launcher_text_survives_a_byte_order_mark_and_a_stray_byte() {
        let tmp = TempDir::new().unwrap();
        let with_bom = tmp.path().join("bom.json");
        fs::write(&with_bom, b"\xEF\xBB\xBF{\"name\": \"Hades\"}").unwrap();
        let stray = tmp.path().join("stray.json");
        fs::write(&stray, b"{\"name\": \"Caf\xe9\"}").unwrap();
        let utf16 = tmp.path().join("utf16.json");
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "{\"name\": \"Hades\"}".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&utf16, bytes).unwrap();

        assert_eq!(
            read_launcher_text(&with_bom).unwrap(),
            "{\"name\": \"Hades\"}"
        );
        assert_eq!(
            read_launcher_text(&stray).unwrap(),
            "{\"name\": \"Caf\u{fffd}\"}"
        );
        assert_eq!(read_launcher_text(&utf16).unwrap(), "{\"name\": \"Hades\"}");
    }

    fn make_prefix(path: &Path) -> PathBuf {
        fs::create_dir_all(path.join("drive_c")).unwrap();
        path.to_path_buf()
    }

    fn game_in(prefix: &Path) -> GameEntry {
        GameEntry {
            id: GameId::new("lutris:battle_net"),
            prefix_dir: Some(prefix.to_path_buf()),
            ..Default::default()
        }
    }

    #[test]
    fn windows_drive_is_c_on_windows() {
        let drives =
            gather_windows_drives(Platform::Windows, &[], Path::new("/nowhere"));
        assert_eq!(
            drives,
            vec![WindowsDrive {
                drive_c: PathBuf::from(r"C:\"),
                wine_prefix: None
            }]
        );
    }

    #[test]
    fn prefixes_come_from_found_games_and_usual_folders() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let lutris_prefix = make_prefix(&tmp.path().join("lutris/battlenet"));
        let default_wine = make_prefix(&home.join(".wine"));
        let games_folder_prefix = make_prefix(&home.join("Games/rockstar"));
        fs::create_dir_all(home.join("Games/not-a-prefix")).unwrap();

        let prefixes = gather_wine_prefixes(&[game_in(&lutris_prefix)], &home);

        assert_eq!(prefixes.len(), 3, "{prefixes:?}");
        for expected in [&lutris_prefix, &default_wine, &games_folder_prefix] {
            assert!(prefixes.contains(expected), "{expected:?} in {prefixes:?}");
        }
    }

    #[test]
    fn same_prefix_listed_twice_is_scanned_once() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let prefix = make_prefix(&home.join("Games/battlenet"));
        let spelled_differently = home.join("Games/./battlenet");

        let drives = gather_windows_drives(
            Platform::Linux,
            &[game_in(&prefix), game_in(&spelled_differently)],
            &home,
        );

        assert_eq!(drives.len(), 1, "{drives:?}");
        assert_eq!(drives[0].drive_c, prefix.join("drive_c"));
    }

    #[test]
    fn proton_style_pfx_folders_are_used() {
        let tmp = TempDir::new().unwrap();
        let compat = tmp.path().join("compatdata/123");
        make_prefix(&compat.join("pfx"));

        let prefixes = gather_wine_prefixes(&[game_in(&compat)], tmp.path());

        assert_eq!(prefixes, vec![compat.join("pfx")]);
    }

    #[test]
    fn resolve_maps_c_drive_into_the_prefix() {
        let drive = WindowsDrive {
            drive_c: PathBuf::from("/p/drive_c"),
            wine_prefix: Some(PathBuf::from("/p")),
        };
        let expected = PathBuf::from("/p/drive_c/Program Files (x86)/Diablo IV");
        assert_eq!(
            drive.resolve(r"C:\Program Files (x86)\Diablo IV"),
            Some(expected.clone())
        );
        assert_eq!(
            drive.resolve("c:/Program Files (x86)/Diablo IV/"),
            Some(expected)
        );
    }

    // Wine paths use `/`; on Windows `D:` would start a drive path instead.
    #[cfg(unix)]
    #[test]
    fn resolve_uses_dosdevices_for_other_drive_letters() {
        let drive = WindowsDrive {
            drive_c: PathBuf::from("/p/drive_c"),
            wine_prefix: Some(PathBuf::from("/p")),
        };
        assert_eq!(
            drive.resolve(r"D:\Games\Overwatch"),
            Some(PathBuf::from("/p/dosdevices/d:/Games/Overwatch"))
        );
        assert_eq!(drive.resolve("relative/path"), None);
        assert_eq!(drive.resolve(""), None);
    }

    #[test]
    fn resolve_keeps_windows_paths_on_windows() {
        let drive = WindowsDrive {
            drive_c: PathBuf::from(r"C:\"),
            wine_prefix: None,
        };
        assert_eq!(
            drive.resolve(r"D:\Games\Overwatch"),
            Some(PathBuf::from(r"D:\Games\Overwatch"))
        );
    }

    // Needs a case-sensitive filesystem (Linux, where Wine prefixes live); on macOS and
    // Windows the first spelling tried already exists.
    #[cfg(target_os = "linux")]
    #[test]
    fn resolve_matches_wine_paths_case_insensitively() {
        let tmp = TempDir::new().unwrap();
        let prefix = make_prefix(&tmp.path().join("wine"));
        let docs = prefix.join("drive_c/users/steamuser/Documents");
        fs::create_dir_all(&docs).unwrap();
        let drive = WindowsDrive {
            drive_c: prefix.join("drive_c"),
            wine_prefix: Some(prefix),
        };
        assert_eq!(drive.resolve(r"C:\Users\SteamUser\Documents"), Some(docs));
    }
}
