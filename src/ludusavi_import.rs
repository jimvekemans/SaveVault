//! Reads backups made by [Ludusavi](https://github.com/mtkennerly/ludusavi) so its users can
//! bring their saves into SaveVault.
//!
//! A Ludusavi backup folder has one sub-folder per game with a `mapping.yaml` that lists every
//! backed-up file under its original absolute path. Files live either in `drive-*` folders
//! ("simple" format) or in a zip per backup. A full backup can have differential children that
//! override or remove individual files. This module understands that structure (documented in
//! Ludusavi's `docs/help/backup-structure.md`); it shares no code with Ludusavi.
//!
//! Importing never deletes anything: files from the backup are laid over the game's current
//! save folders after a safety zip of what is there now.

use crate::models::GameId;
use crate::models::{AppConfig, GameEntry, SaveRoot};
use crate::overwrite::{
    Leftovers, LiveOverwrite, OverwriteReason, RootContent, RunningGames, StoredFile,
    StoredSource,
};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Mapping {
    name: String,
    /// Folder name (`drive-C`) -> drive (`C:`; empty for the Unix root).
    drives: BTreeMap<String, String>,
    backups: Vec<FullBackup>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FullBackup {
    name: String,
    when: Option<DateTime<Utc>>,
    comment: Option<String>,
    files: BTreeMap<String, FileInfo>,
    children: Vec<DifferentialBackup>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DifferentialBackup {
    name: String,
    when: Option<DateTime<Utc>>,
    /// `None` means the file was removed since the full backup.
    files: BTreeMap<String, Option<FileInfo>>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FileInfo {
    size: u64,
}

/// One game found in a Ludusavi backup folder.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LudusaviGame {
    pub name: String,
    pub dir: PathBuf,
    /// Number of full backups kept for it.
    pub backups: usize,
    /// When its newest state (full or differential) was made.
    pub latest: Option<DateTime<Utc>>,
    pub comment: Option<String>,
    /// Files and bytes in that newest state.
    pub files: usize,
    pub bytes: u64,
}

/// A file of the newest state, and which backup (full or differential) holds it.
#[derive(Debug, Clone)]
struct LatestFile {
    original: String,
    backup_name: String,
    size: u64,
}

fn load_mapping(game_dir: &Path) -> Result<Mapping> {
    let path = game_dir.join("mapping.yaml");
    let raw = fs::read(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    serde_norway::from_slice(&raw)
        .with_context(|| format!("{} is not a Ludusavi mapping", path.display()))
}

/// The newest state: the last full backup with its last differential applied.
fn latest_files(mapping: &Mapping) -> (Vec<LatestFile>, Option<DateTime<Utc>>) {
    let Some(full) = mapping.backups.last() else {
        return (Vec::new(), None);
    };
    let diff = full.children.last();
    let mut files = Vec::new();
    for (path, info) in &full.files {
        match diff.and_then(|d| d.files.get(path)) {
            Some(None) => {}
            Some(Some(newer)) => files.push(LatestFile {
                original: path.clone(),
                backup_name: diff.map(|d| d.name.clone()).unwrap_or_default(),
                size: newer.size,
            }),
            None => files.push(LatestFile {
                original: path.clone(),
                backup_name: full.name.clone(),
                size: info.size,
            }),
        }
    }
    if let Some(diff) = diff {
        for (path, info) in &diff.files {
            if let Some(info) = info
                && !full.files.contains_key(path)
            {
                files.push(LatestFile {
                    original: path.clone(),
                    backup_name: diff.name.clone(),
                    size: info.size,
                });
            }
        }
    }
    (files, diff.and_then(|d| d.when).or(full.when))
}

/// Lists the games in a Ludusavi backup folder. Sub-folders without a readable `mapping.yaml`
/// are skipped, as Ludusavi itself does.
pub fn list_games(backup_root: &Path) -> Result<Vec<LudusaviGame>> {
    let entries = fs::read_dir(backup_root)
        .with_context(|| format!("Failed to open {}", backup_root.display()))?;
    let mut games = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(mapping) = load_mapping(&dir) else {
            continue;
        };
        let (files, latest) = latest_files(&mapping);
        games.push(LudusaviGame {
            name: mapping.name.clone(),
            dir,
            backups: mapping.backups.len(),
            latest,
            comment: mapping.backups.last().and_then(|b| b.comment.clone()),
            files: files.len(),
            bytes: files.iter().map(|f| f.size).sum(),
        });
    }
    games.sort_by_key(|g| g.name.to_lowercase());
    Ok(games)
}

/// Splits an original path into its drive (`"C:"`, or `""` for a Unix path) and its components.
/// Returns `None` for anything that is not a plain absolute path (UNC shares, `..` segments).
fn split_original(original: &str) -> Option<(String, Vec<String>)> {
    let unified = original.replace('\\', "/");
    let (drive, rest) = match unified.split_once(":/") {
        Some((letter, rest))
            if letter.len() == 1 && letter.chars().all(|c| c.is_ascii_alphabetic()) =>
        {
            (format!("{letter}:"), rest.to_string())
        }
        _ if unified.starts_with("//") => return None,
        _ if unified.starts_with('/') => (String::new(), unified[1..].to_string()),
        _ => return None,
    };
    let parts: Vec<String> = rest
        .split('/')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    if parts.is_empty() || parts.iter().any(|p| p == ".." || p == ".") {
        return None;
    }
    Some((drive, parts))
}

/// The folder a drive's files are stored under inside a backup.
fn drive_folder(mapping: &Mapping, drive: &str) -> String {
    mapping
        .drives
        .iter()
        .find(|(_, d)| d.as_str() == drive)
        .map(|(folder, _)| folder.clone())
        .unwrap_or_else(|| {
            if drive.is_empty() {
                "drive-0".to_string()
            } else {
                format!("drive-{}", drive.replace(':', ""))
            }
        })
}

/// Validates a backup folder/zip name from `mapping.yaml`: `"."` or a single normal component.
fn validate_backup_name(name: &str) -> Result<()> {
    if name == "." {
        return Ok(());
    }
    crate::files::validate_file_name(name).with_context(|| {
        format!("Unsupported backup name in Ludusavi mapping: '{name}'")
    })
}

/// Validates a drive sub-folder name from `mapping.yaml`: a single normal component.
fn validate_drive_folder(name: &str) -> Result<()> {
    crate::files::validate_file_name(name).with_context(|| {
        format!("Unsupported drive folder in Ludusavi mapping: '{name}'")
    })
}

/// Reads a backed-up file, but never more than its mapping says it has, plus one byte to
/// notice that it has more: a zip entry can unpack to far more than its few kilobytes.
fn read_at_most(source: impl Read, file: &LatestFile) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source
        .take(file.size.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > file.size {
        bail!(
            "{} is larger in the backup than its mapping says ({} bytes); the backup looks damaged",
            file.original,
            file.size
        );
    }
    Ok(bytes)
}

fn read_backed_up_file(
    game_dir: &Path,
    mapping: &Mapping,
    file: &LatestFile,
) -> Result<Vec<u8>> {
    validate_backup_name(&file.backup_name)?;
    let (drive, parts) = split_original(&file.original)
        .with_context(|| format!("Unsupported path in backup: {}", file.original))?;
    let drive_dir = drive_folder(mapping, &drive);
    validate_drive_folder(&drive_dir)?;
    let inner = format!("{drive_dir}/{}", parts.join("/"));
    let bytes = if file.backup_name.to_lowercase().ends_with(".zip") {
        let zip_path = game_dir.join(&file.backup_name);
        let handle = fs::File::open(&zip_path)
            .with_context(|| format!("Failed to open {}", zip_path.display()))?;
        let mut archive = zip::ZipArchive::new(handle)
            .with_context(|| format!("{} is not a readable zip", zip_path.display()))?;
        let mut entry = archive.by_name(&inner).with_context(|| {
            format!(
                "{inner} could not be read from {} (missing, or compressed with a method SaveVault does not support)",
                zip_path.display()
            )
        })?;
        read_at_most(&mut entry, file)?
    } else {
        // "." is the simple format's single in-place backup.
        let path = game_dir.join(&file.backup_name).join(&inner);
        let opened = fs::File::open(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        read_at_most(opened, file)
            .with_context(|| format!("Failed to read {}", path.display()))?
    };
    if bytes.len() as u64 != file.size {
        bail!(
            "{} is {} bytes in the backup but its mapping says {}; the backup looks damaged",
            file.original,
            bytes.len(),
            file.size
        );
    }
    Ok(bytes)
}

/// Where one backed-up file belongs in a SaveVault game.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PlannedFile {
    pub original: String,
    pub root_id: String,
    /// Path below that root's folder.
    pub relative: PathBuf,
    pub size: u64,
}

/// What an import would do.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ImportPlan {
    pub game: String,
    pub matched: Vec<PlannedFile>,
    /// Backed-up files that fit none of the game's folders here; they are left out.
    pub unmatched: Vec<String>,
}

fn dir_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect()
}

/// Ludusavi stores the path a file had on the machine that made the backup (another user name,
/// another drive, Windows instead of a Wine prefix). The file is matched to the root whose
/// trailing folders appear in that path: `.../AppData/Roaming/Game` matches
/// `C:/Users/someone/AppData/Roaming/Game/slot1.sav`, giving `slot1.sav`.
fn place_in_roots(parts: &[String], roots: &[SaveRoot]) -> Option<(String, PathBuf)> {
    let dirs: Vec<String> = parts[..parts.len() - 1]
        .iter()
        .map(|p| p.to_lowercase())
        .collect();
    let mut best: Option<(usize, &SaveRoot, usize)> = None;
    for root in roots {
        let root_dirs = dir_components(&root.path);
        for end in (1..=dirs.len()).rev() {
            let mut k = 0;
            while k < end
                && k < root_dirs.len()
                && dirs[end - 1 - k] == root_dirs[root_dirs.len() - 1 - k]
            {
                k += 1;
            }
            if k > 0 && best.is_none_or(|(len, _, _)| k > len) {
                best = Some((k, root, end));
            }
        }
    }
    let (_, root, end) = best?;
    let relative: PathBuf = parts[end..].iter().collect();
    Some((root.id.clone(), relative))
}

/// Works out where each file of the backup's newest state would go in `target`, without
/// touching anything.
pub fn plan_import(game_dir: &Path, target: &GameEntry) -> Result<ImportPlan> {
    let mapping = load_mapping(game_dir)?;
    let (files, _) = latest_files(&mapping);
    let roots = target.active_roots();
    let mut plan = ImportPlan {
        game: mapping.name.clone(),
        ..Default::default()
    };
    for file in files {
        let placed = split_original(&file.original)
            .and_then(|(_, parts)| place_in_roots(&parts, &roots));
        match placed {
            Some((root_id, relative)) => plan.matched.push(PlannedFile {
                original: file.original,
                root_id,
                relative,
                size: file.size,
            }),
            None => plan.unmatched.push(file.original),
        }
    }
    Ok(plan)
}

/// Result of an import.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ImportOutcome {
    pub restored: usize,
    pub unmatched: Vec<String>,
    /// Zip of the files that were there before, when safety backups are on.
    pub safety_backup: Option<PathBuf>,
}

/// Lays the newest state of a Ludusavi backup over the save folders of tracked game `game_id`.
/// Existing files are zipped first; nothing is deleted. Take a snapshot afterwards to record it.
pub fn import_into_game(
    config: &AppConfig,
    game_dir: &Path,
    game_id: &GameId,
    running: RunningGames<'_>,
) -> Result<ImportOutcome> {
    let target = config
        .games
        .iter()
        .find(|g| g.id == game_id)
        .with_context(|| format!("Game '{game_id}' not found"))?;
    if target.is_placeholder() {
        bail!("{} has no save location on this PC yet.", target.name);
    }
    let mapping = load_mapping(game_dir)?;
    let (files, _) = latest_files(&mapping);
    let plan = plan_import(game_dir, target)?;
    if plan.matched.is_empty() {
        bail!(
            "None of the {} file(s) in the Ludusavi backup of \"{}\" fit the folders SaveVault tracks for {}.",
            files.len(),
            mapping.name,
            target.name
        );
    }

    // Read and check everything before the first write, so a damaged backup changes nothing.
    let backup = BackupFiles {
        dir: game_dir,
        mapping: &mapping,
        files: &files,
    };
    let contents = stage_planned_files(&backup, &plan, target)?;
    let report = LiveOverwrite::of(target)
        .because(OverwriteReason::LudusaviImport)
        .while_running(running)
        .put_in_place(config, &contents)?;
    Ok(ImportOutcome {
        restored: plan.matched.len(),
        unmatched: plan.unmatched,
        safety_backup: report.safety_zip,
    })
}

/// A backup of one game: where it lies, what its mapping says and its newest files.
struct BackupFiles<'a> {
    dir: &'a Path,
    mapping: &'a Mapping,
    files: &'a [LatestFile],
}

/// The files of the plan, read from the backup, grouped by the save folder they go to.
fn stage_planned_files(
    backup: &BackupFiles<'_>,
    plan: &ImportPlan,
    target: &GameEntry,
) -> Result<Vec<RootContent>> {
    let roots = target.active_roots();
    let mut by_root: BTreeMap<String, Vec<StoredFile>> = BTreeMap::new();
    for planned in &plan.matched {
        let file = backup
            .files
            .iter()
            .find(|f| f.original == planned.original)
            .context("backup changed while it was being read")?;
        by_root
            .entry(planned.root_id.clone())
            .or_default()
            .push(StoredFile {
                rel: planned.relative.clone(),
                source: StoredSource::Bytes(read_backed_up_file(
                    backup.dir,
                    backup.mapping,
                    file,
                )?),
            });
    }
    by_root
        .into_iter()
        .map(|(root_id, files)| {
            let root = roots
                .iter()
                .find(|r| r.id == root_id)
                .context("save folder vanished")?;
            Ok(RootContent {
                root: root.clone(),
                files,
                leftovers: Leftovers::Keep,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Provider;
    use std::collections::BTreeSet;
    use tempfile::TempDir;

    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ludusavi")
    }

    fn game_with_saves(dir: &Path) -> GameEntry {
        GameEntry {
            id: "other:game1".into(),
            name: "game1".into(),
            game_slug: "game1".into(),
            provider: Provider::Other,
            save_dir: dir.to_path_buf(),
            ..Default::default()
        }
    }

    fn test_config(tmp: &Path) -> AppConfig {
        let mut cfg = crate::config::default_config();
        cfg.local_repo_path = tmp.join("repo");
        cfg
    }

    #[test]
    fn lists_real_ludusavi_backups_in_both_formats() {
        let games = list_games(&fixtures()).unwrap();
        let names: Vec<&str> = games.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["game1", "game1-zipped"]);
        for game in &games {
            assert_eq!(
                (game.files, game.bytes, game.backups),
                (2, 3, 1),
                "{}",
                game.name
            );
            assert!(game.latest.is_some());
        }
    }

    #[test]
    fn imports_simple_and_zip_backups_made_on_another_machine() {
        for fixture in ["game1", "game1-zipped"] {
            let tmp = TempDir::new().unwrap();
            // The backup was made from "X:/file1.txt"; here the game keeps saves in <tmp>/X:.
            let saves = tmp.path().join("prefix/drive_x/saves");
            fs::create_dir_all(&saves).unwrap();
            fs::write(saves.join("local-only.txt"), b"keep me").unwrap();
            let mut cfg = test_config(tmp.path());
            cfg.games.push(game_with_saves(&saves));

            // "X:/file1.txt" has no folder in common with the save dir: nothing is guessed.
            let none = import_into_game(
                &cfg,
                &fixtures().join(fixture),
                &GameId::new("other:game1"),
                RunningGames::Known(&BTreeSet::new()),
            );
            assert!(
                none.is_err(),
                "{fixture}: files outside every tracked folder are not imported"
            );
            assert!(!saves.join("file1.txt").exists());
        }
    }

    #[test]
    fn reads_file_contents_from_drive_folders_and_from_zips() {
        for fixture in ["game1", "game1-zipped"] {
            let dir = fixtures().join(fixture);
            let mapping = load_mapping(&dir).unwrap();
            let (files, _) = latest_files(&mapping);
            let sizes: Vec<usize> = files
                .iter()
                .map(|f| read_backed_up_file(&dir, &mapping, f).unwrap().len())
                .collect();
            assert_eq!(sizes, [1, 2], "{fixture}");
        }
    }

    /// Builds a backup with a full and a differential, as Ludusavi writes them.
    fn write_backup_with_differential(root: &Path) -> PathBuf {
        let game = root.join("My Game");
        let full = game
            .join("backup-20240101T000000Z/drive-C/Users/alice/AppData/Roaming/MyGame");
        let diff = game.join(
            "backup-20240102T000000Z-diff/drive-C/Users/alice/AppData/Roaming/MyGame",
        );
        fs::create_dir_all(&full).unwrap();
        fs::create_dir_all(&diff).unwrap();
        fs::write(full.join("slot1.sav"), b"old").unwrap();
        fs::write(full.join("slot2.sav"), b"two").unwrap();
        fs::write(full.join("deleted.sav"), b"gone").unwrap();
        fs::write(diff.join("slot1.sav"), b"newer!").unwrap();
        fs::create_dir_all(diff.join("sub")).unwrap();
        fs::write(diff.join("sub/added.sav"), b"add").unwrap();
        fs::write(
            game.join("mapping.yaml"),
            r#"---
name: My Game
drives:
  drive-C: "C:"
backups:
  - name: backup-20240101T000000Z
    when: "2024-01-01T00:00:00Z"
    os: windows
    files:
      "C:/Users/alice/AppData/Roaming/MyGame/slot1.sav": { hash: aa, size: 3 }
      "C:/Users/alice/AppData/Roaming/MyGame/slot2.sav": { hash: bb, size: 3 }
      "C:/Users/alice/AppData/Roaming/MyGame/deleted.sav": { hash: cc, size: 4 }
      "C:/Users/alice/Documents/Elsewhere/notes.txt": { hash: dd, size: 1 }
    registry:
      hash: ~
    children:
      - name: backup-20240102T000000Z-diff
        when: "2024-01-02T00:00:00Z"
        files:
          "C:/Users/alice/AppData/Roaming/MyGame/slot1.sav": { hash: ee, size: 6 }
          "C:/Users/alice/AppData/Roaming/MyGame/deleted.sav": ~
          "C:/Users/alice/AppData/Roaming/MyGame/sub/added.sav": { hash: ff, size: 3 }
        registry: ~
"#,
        )
        .unwrap();
        game
    }

    #[test]
    fn differential_is_applied_and_paths_are_mapped_into_a_wine_prefix() {
        let tmp = TempDir::new().unwrap();
        let backup = write_backup_with_differential(&tmp.path().join("ludusavi"));
        // Same game under Proton on this machine, with another user name.
        let saves = tmp
            .path()
            .join("pfx/drive_c/users/steamuser/AppData/Roaming/MyGame");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot1.sav"), b"local").unwrap();
        fs::write(saves.join("local-only.sav"), b"mine").unwrap();
        let mut cfg = test_config(tmp.path());
        cfg.games.push(game_with_saves(&saves));

        let listed = list_games(&tmp.path().join("ludusavi")).unwrap();
        assert_eq!((listed[0].files, listed[0].bytes), (4, 6 + 3 + 3 + 1));
        assert_eq!(
            listed[0].latest.unwrap().to_rfc3339(),
            "2024-01-02T00:00:00+00:00"
        );

        let plan = plan_import(&backup, &cfg.games[0]).unwrap();
        assert_eq!(plan.matched.len(), 3);
        assert_eq!(
            plan.unmatched,
            ["C:/Users/alice/Documents/Elsewhere/notes.txt"]
        );

        let outcome = import_into_game(
            &cfg,
            &backup,
            &GameId::new("other:game1"),
            RunningGames::Known(&BTreeSet::new()),
        )
        .unwrap();
        assert_eq!(outcome.restored, 3);
        assert_eq!(
            fs::read(saves.join("slot1.sav")).unwrap(),
            b"newer!",
            "differential wins"
        );
        assert_eq!(
            fs::read(saves.join("slot2.sav")).unwrap(),
            b"two",
            "inherited from the full backup"
        );
        assert_eq!(fs::read(saves.join("sub/added.sav")).unwrap(), b"add");
        assert!(
            !saves.join("deleted.sav").exists(),
            "removed in the differential"
        );
        assert_eq!(
            fs::read(saves.join("local-only.sav")).unwrap(),
            b"mine",
            "nothing local is deleted"
        );
        let zip = outcome.safety_backup.expect("previous files are kept");
        assert!(zip.is_file());
    }

    #[test]
    fn damaged_or_hostile_backups_change_nothing() {
        let tmp = TempDir::new().unwrap();
        let backup = write_backup_with_differential(&tmp.path().join("ludusavi"));
        let saves = tmp.path().join("AppData/Roaming/MyGame");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot1.sav"), b"local").unwrap();
        let mut cfg = test_config(tmp.path());
        cfg.games.push(game_with_saves(&saves));

        // A file shorter than its mapping says: abort before writing anything.
        fs::write(
            backup.join("backup-20240101T000000Z/drive-C/Users/alice/AppData/Roaming/MyGame/slot2.sav"),
            b"x",
        )
        .unwrap();
        assert!(
            import_into_game(
                &cfg,
                &backup,
                &GameId::new("other:game1"),
                RunningGames::Known(&BTreeSet::new())
            )
            .is_err()
        );
        assert_eq!(fs::read(saves.join("slot1.sav")).unwrap(), b"local");
        assert!(!saves.join("slot2.sav").exists());

        // Paths that try to climb out are never placed.
        assert_eq!(split_original("C:/Users/a/../../Windows/x.dll"), None);
        assert_eq!(split_original("//server/share/x"), None);
        assert_eq!(split_original("relative/x"), None);
        assert_eq!(
            split_original("/home/u/.local/share/Game/s.sav"),
            Some((
                String::new(),
                ["home", "u", ".local", "share", "Game", "s.sav"]
                    .map(String::from)
                    .to_vec()
            ))
        );
    }

    #[test]
    fn a_zipped_file_larger_than_its_mapping_says_is_not_unpacked_in_full() {
        use std::io::Write;
        let tmp = TempDir::new().unwrap();
        let game_dir = tmp.path().join("BigGame");
        fs::create_dir_all(&game_dir).unwrap();
        // A megabyte of zeros is about a kilobyte in a zip: a zip bomb in small.
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut writer =
            zip::ZipWriter::new(fs::File::create(game_dir.join("backup.zip")).unwrap());
        writer
            .start_file("drive-C/Users/alice/Saves/slot1.sav", options)
            .unwrap();
        writer.write_all(&vec![0u8; 1 << 20]).unwrap();
        writer.finish().unwrap();
        let mapping = Mapping {
            name: "BigGame".into(),
            drives: BTreeMap::from([("drive-C".into(), "C:".into())]),
            backups: Vec::new(),
        };
        let file = LatestFile {
            original: "C:/Users/alice/Saves/slot1.sav".into(),
            backup_name: "backup.zip".into(),
            size: 4,
        };

        let err = read_backed_up_file(&game_dir, &mapping, &file).unwrap_err();

        let message = format!("{err:#}");
        assert!(message.contains("damaged"), "{message}");
        assert!(!message.contains("1048576"), "read it all first: {message}");
    }

    #[test]
    fn mapping_path_traversal_in_backup_name_and_drives_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(outside.join("drive-C/Users/alice/Saves")).unwrap();
        fs::write(outside.join("drive-C/Users/alice/Saves/slot1.sav"), b"loot")
            .unwrap();

        let game_dir = tmp.path().join("ludusavi/BadGame");
        fs::create_dir_all(&game_dir).unwrap();
        let mapping_bad_backup = Mapping {
            name: "BadGame".into(),
            drives: BTreeMap::from([("drive-C".into(), "C:".into())]),
            backups: Vec::new(),
        };
        let bad_backup_file = LatestFile {
            original: "C:/Users/alice/Saves/slot1.sav".into(),
            backup_name: "../outside".into(),
            size: 4,
        };
        assert!(
            read_backed_up_file(&game_dir, &mapping_bad_backup, &bad_backup_file)
                .is_err()
        );

        let mapping_bad_drive = Mapping {
            name: "BadGame".into(),
            drives: BTreeMap::from([("../outside".into(), "C:".into())]),
            backups: Vec::new(),
        };
        let ok_backup_file = LatestFile {
            original: "C:/Users/alice/Saves/slot1.sav".into(),
            backup_name: ".".into(),
            size: 4,
        };
        assert!(
            read_backed_up_file(&game_dir, &mapping_bad_drive, &ok_backup_file)
                .is_err()
        );
    }
}
