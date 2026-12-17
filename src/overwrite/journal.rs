//! The note kept while live saves are being replaced, and the way back from it.
//!
//! Before the first file changes, the journal records which files will be written (and the
//! content they get) and which deleted, and what each of them was before. If SaveVault stops
//! halfway, that is all that is left to tell a half-restored folder from the player's own
//! progress: the way back is the safety zip, and it is only taken when every file in question
//! is still either as it was before or as the overwrite left it. A file is only ever removed
//! on the way back when the note says it did not exist before.

use super::write::{
    WriteError, content_hash, forget_half_written_copies, hash_reader,
    put_reader_in_place, remove_emptied_folders, remove_file,
};
use crate::files::{FileAccess, resolve_symlink_target, write_file_atomically};
use crate::models::{AppConfig, GameEntry, GameId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Component, Path, PathBuf};
use zip::ZipArchive;

const JOURNAL_VERSION: u32 = 1;

/// How the notes of one game start: its id with the characters a file name cannot hold made
/// harmless.
pub fn file_stem_of(game_id: &GameId) -> String {
    game_id.as_str().replace([':', '/', '\\'], "_")
}

/// Folder that holds the journals: SaveVault's data folder, next to the repository.
pub fn journal_folder(config: &AppConfig) -> PathBuf {
    config
        .local_repo_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| config.local_repo_path.clone())
        .join("overwrite_journals")
}

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("The recovery note {path} could not be read: {reason}")]
    Unreadable { path: PathBuf, reason: String },
    #[error("The recovery note {path} could not be written: {reason}")]
    Unwritable { path: PathBuf, reason: String },
}

/// What there is to go back to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum SafetyRecord {
    /// A zip that holds every file as it was before.
    Zip(PathBuf),
    /// The folders held no files, so before the overwrite there was nothing to keep.
    NoFilesToProtect,
    /// The user switched safety backups off.
    SwitchedOff,
}

impl SafetyRecord {
    pub fn zip(&self) -> Option<&Path> {
        match self {
            SafetyRecord::Zip(path) => Some(path),
            _ => None,
        }
    }
}

fn existed() -> bool {
    true
}

/// A folder whose files the overwrite touches.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JournalRoot {
    pub id: String,
    pub path: PathBuf,
    /// False when the overwrite had to make the folder. A folder that was there and is not now
    /// is a drive that is unplugged, and the files in it cannot be judged.
    #[serde(default = "existed")]
    pub existed_before: bool,
}

/// What one file is meant to be once the overwrite is through.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum After {
    Content { sha256: String },
    Deleted,
}

/// What a file was before the overwrite touched it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum Was {
    /// A note from before this was recorded: nothing is assumed, and nothing is deleted.
    #[default]
    Unknown,
    /// There was no such file.
    Absent,
    Present {
        sha256: String,
        /// The safety zip holds this content under the file's name.
        in_zip: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JournalChange {
    pub root_id: String,
    /// Path below the root, forward slashes, valid UTF-8.
    pub path: String,
    pub after: After,
    #[serde(default)]
    pub was: Was,
}

/// What a finished overwrite expects of the configuration, which its caller saves a moment
/// later. If the next job finds the configuration disagreeing, the files go back.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ConfigExpectation {
    /// The profile named is the game's active one.
    ActiveProfile { profile_id: String },
}

impl ConfigExpectation {
    pub fn is_met_by(&self, game: &GameEntry) -> bool {
        match self {
            ConfigExpectation::ActiveProfile { profile_id } => {
                game.active_profile == *profile_id
            }
        }
    }
}

/// What a job that put off settling a note was waiting for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Waiting {
    ForGameToClose,
    ForDrive,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Journal {
    pub version: u32,
    pub game_id: GameId,
    pub game_name: String,
    /// Why the saves are being replaced, e.g. `restore`.
    pub reason: String,
    pub started_at: DateTime<Utc>,
    pub before: SafetyRecord,
    pub roots: Vec<JournalRoot>,
    pub changes: Vec<JournalChange>,
    /// Set once every file is in place: what the configuration must say for it to stay so.
    #[serde(default)]
    pub awaiting: Option<ConfigExpectation>,
    /// What the last job that could not settle this note said it waited for, so the next one
    /// does not say it again.
    #[serde(default)]
    pub waiting_noticed: Option<Waiting>,
}

impl Journal {
    pub fn begin(game: &GameEntry, reason: &str, before: SafetyRecord) -> Self {
        Journal {
            version: JOURNAL_VERSION,
            game_id: game.id.clone(),
            game_name: game.name.clone(),
            reason: reason.to_string(),
            started_at: Utc::now(),
            before,
            roots: Vec::new(),
            changes: Vec::new(),
            awaiting: None,
            waiting_noticed: None,
        }
    }

    pub fn note_root(&mut self, root: JournalRoot) {
        if !self.roots.iter().any(|known| known.id == root.id) {
            self.roots.push(root);
        }
    }

    pub fn note_change(&mut self, change: JournalChange) {
        self.changes.push(change);
    }

    /// Writes the note and flushes it to disk, so it exists before the first file changes.
    pub fn save(&self, path: &Path) -> Result<(), JournalError> {
        let unwritable = |reason: String| JournalError::Unwritable {
            path: path.to_path_buf(),
            reason,
        };
        let json = serde_json::to_vec_pretty(self)
            .map_err(|err| unwritable(err.to_string()))?;
        write_file_atomically(path, &json, FileAccess::OwnerOnly)
            .map_err(|err| unwritable(err.to_string()))
    }

    pub fn load(path: &Path) -> Result<Self, JournalError> {
        let unreadable = |reason: String| JournalError::Unreadable {
            path: path.to_path_buf(),
            reason,
        };
        let raw = fs::read(path).map_err(|err| unreadable(err.to_string()))?;
        serde_json::from_slice(&raw).map_err(|err| unreadable(err.to_string()))
    }

    /// Removes the note. One that is already gone is what was wanted.
    pub fn discard(path: &Path) {
        let _ = fs::remove_file(path);
    }
}

/// How an attempt to go back to the saves from before an overwrite ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollBack {
    /// Every file touched is as it was before; `files` were put back or removed.
    Restored { files: usize },
    /// The player changed files since: nothing was touched.
    PlayerChangedFiles { files: Vec<String> },
    /// What could be put back was. These files were replaced or deleted and no copy of them
    /// exists, so they stay as the overwrite left them.
    PartlyPutBack {
        restored: usize,
        no_copy: Vec<String>,
    },
    /// Safety backups were off, so there is nothing to go back to.
    NoSafetyCopy,
    /// A folder the overwrite worked in is not there (an unplugged drive): its files cannot be
    /// judged until it is back, so nothing was touched.
    WaitingForFolders { folders: Vec<PathBuf> },
    /// The safety zip cannot be used, or putting a file back failed.
    Failed { reason: String },
}

/// What to do about one file to go back.
enum Undo {
    /// Put back the entry of the zip.
    FromZip { entry: String },
    /// The overwrite created it: take it away again.
    Remove,
}

struct UndoStep {
    target: PathBuf,
    undo: Undo,
}

/// What each file looks like now compared with before the overwrite and after it.
enum Standing {
    /// Nothing to do: it is still as it was, or it never got as far.
    Untouched,
    /// The overwrite changed it and nobody since: it can be put back.
    Overwritten(UndoStep),
    /// The overwrite changed it, and no copy of what it was exists.
    NoCopy,
    /// It is neither: someone, most likely the player, changed it meanwhile.
    ChangedSince,
}

type Archive = ZipArchive<BufReader<File>>;

fn open_archive(zip: &Path) -> Result<Archive, String> {
    let file = File::open(zip).map_err(|err| format!("{}: {err}", zip.display()))?;
    ZipArchive::new(BufReader::new(file))
        .map_err(|err| format!("{}: {err}", zip.display()))
}

/// SHA-256 of an entry of the zip, or `None` when the zip has no such entry (or there is no
/// zip because nothing was there to keep).
fn entry_hash(
    archive: &mut Option<Archive>,
    entry: &str,
) -> Result<Option<String>, String> {
    let Some(archive) = archive else {
        return Ok(None);
    };
    match archive.by_name(entry) {
        Ok(reader) => hash_reader(reader)
            .map(Some)
            .map_err(|err| format!("{entry}: {err}")),
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(err) => Err(format!("{entry}: {err}")),
    }
}

/// `path` below a root when it is nothing but plain folder and file names.
fn plain_relative(path: &str) -> Option<PathBuf> {
    let rel = Path::new(path);
    let plain = rel
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    (plain && !path.is_empty()).then(|| rel.to_path_buf())
}

/// A file as it is now, set against the overwrite's own record of it.
struct FileNow {
    target: PathBuf,
    entry: String,
    live: Option<String>,
    /// It holds what the overwrite meant it to hold.
    as_left: bool,
}

fn standing_of(
    journal: &Journal,
    change: &JournalChange,
    archive: &mut Option<Archive>,
) -> Result<Standing, String> {
    let Some(root) = journal.roots.iter().find(|root| root.id == change.root_id) else {
        return Ok(Standing::Untouched);
    };
    let Some(rel) = plain_relative(&change.path) else {
        return Ok(Standing::Untouched);
    };
    let target = resolve_symlink_target(&root.path.join(rel));
    let live = content_hash(&target).map_err(|err| err.to_string())?;
    let as_left = match &change.after {
        After::Content { sha256 } => live.as_deref() == Some(sha256.as_str()),
        After::Deleted => live.is_none(),
    };
    let now = FileNow {
        target,
        entry: format!("{}/{}", change.root_id, change.path),
        live,
        as_left,
    };
    match &change.was {
        Was::Absent => Ok(standing_if_absent_before(now)),
        Was::Present { sha256, in_zip } => {
            let copy =
                *in_zip && entry_hash(archive, &now.entry)?.as_deref() == Some(sha256);
            Ok(standing_if_present_before(now, sha256, copy))
        }
        Was::Unknown => match entry_hash(archive, &now.entry)? {
            Some(zipped) => Ok(standing_if_present_before(now, &zipped, true)),
            // Not in the zip, and nothing says whether it was there: it is not deleted.
            None if now.live.is_none() => Ok(Standing::Untouched),
            None if now.as_left => Ok(Standing::NoCopy),
            None => Ok(Standing::ChangedSince),
        },
    }
}

/// There was no such file: the overwrite made it, and only that may be taken away.
fn standing_if_absent_before(now: FileNow) -> Standing {
    match now.live {
        None => Standing::Untouched,
        Some(_) if now.as_left => Standing::Overwritten(UndoStep {
            target: now.target,
            undo: Undo::Remove,
        }),
        Some(_) => Standing::ChangedSince,
    }
}

/// The file held `before`; `copy_held` says the zip has that content.
fn standing_if_present_before(now: FileNow, before: &str, copy_held: bool) -> Standing {
    if now.live.as_deref() == Some(before) {
        Standing::Untouched
    } else if !now.as_left {
        Standing::ChangedSince
    } else if copy_held {
        Standing::Overwritten(UndoStep {
            target: now.target,
            undo: Undo::FromZip { entry: now.entry },
        })
    } else {
        Standing::NoCopy
    }
}

/// Folders of the note that were there before and are not now.
fn folders_that_are_missing(journal: &Journal) -> Vec<PathBuf> {
    journal
        .roots
        .iter()
        .filter(|root| root.existed_before && !root.path.is_dir())
        .filter(|root| journal.changes.iter().any(|c| c.root_id == root.id))
        .map(|root| root.path.clone())
        .collect()
}

/// Puts the files an unfinished overwrite touched back as the safety zip has them, unless a
/// file was changed in the meantime, in which case nothing is touched at all.
pub fn roll_back(journal: &Journal) -> RollBack {
    let mut archive = match &journal.before {
        SafetyRecord::Zip(zip) => match open_archive(zip) {
            Ok(archive) => Some(archive),
            Err(reason) => return RollBack::Failed { reason },
        },
        SafetyRecord::NoFilesToProtect => None,
        SafetyRecord::SwitchedOff => return RollBack::NoSafetyCopy,
    };
    let missing = folders_that_are_missing(journal);
    if !missing.is_empty() {
        return RollBack::WaitingForFolders { folders: missing };
    }
    let mut steps = Vec::new();
    let (mut changed_since, mut no_copy) = (Vec::new(), Vec::new());
    for change in &journal.changes {
        match standing_of(journal, change, &mut archive) {
            Ok(Standing::Untouched) => {}
            Ok(Standing::Overwritten(step)) => steps.push(step),
            Ok(Standing::NoCopy) => no_copy.push(change.path.clone()),
            Ok(Standing::ChangedSince) => changed_since.push(change.path.clone()),
            Err(reason) => return RollBack::Failed { reason },
        }
    }
    if !changed_since.is_empty() {
        return RollBack::PlayerChangedFiles {
            files: changed_since,
        };
    }
    match undo_all(journal, archive.as_mut(), &steps) {
        Ok(restored) if no_copy.is_empty() => RollBack::Restored { files: restored },
        Ok(restored) => RollBack::PartlyPutBack { restored, no_copy },
        Err(err) => RollBack::Failed {
            reason: err.to_string(),
        },
    }
}

fn undo_all(
    journal: &Journal,
    mut archive: Option<&mut Archive>,
    steps: &[UndoStep],
) -> Result<usize, WriteError> {
    let mut removed = Vec::new();
    for step in steps {
        match (&step.undo, archive.as_deref_mut()) {
            (Undo::FromZip { entry }, Some(archive)) => {
                let mut reader = archive
                    .by_name(entry)
                    .map_err(|err| WriteError::at(&step.target, err))?;
                put_reader_in_place(&step.target, &mut reader)?;
            }
            (Undo::FromZip { .. }, None) => {
                return Err(WriteError::at(
                    &step.target,
                    "there is no backup to take it from",
                ));
            }
            (Undo::Remove, _) => {
                remove_file(&step.target)?;
                removed.push(step.target.clone());
            }
        }
    }
    clean_up_after(journal, steps, &removed);
    Ok(steps.len())
}

/// Half-written copies a crash left beside the files, and folders only the overwrite made.
fn clean_up_after(journal: &Journal, steps: &[UndoStep], removed: &[PathBuf]) {
    let targets: BTreeSet<&PathBuf> = steps.iter().map(|step| &step.target).collect();
    for target in targets {
        forget_half_written_copies(target);
    }
    for root in &journal.roots {
        remove_emptied_folders(&root.path, removed);
        if !root.existed_before {
            let _ = fs::remove_dir(&root.path); // only when empty
        }
    }
}

/// Clears half-written copies beside every file the journal names.
pub fn forget_leftovers_of(journal: &Journal) {
    for change in &journal.changes {
        let (Some(root), Some(rel)) = (
            journal.roots.iter().find(|root| root.id == change.root_id),
            plain_relative(&change.path),
        ) else {
            continue;
        };
        forget_half_written_copies(&resolve_symlink_target(&root.path.join(rel)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunker::to_hex;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;

    fn sha(text: &str) -> String {
        to_hex(&Sha256::digest(text.as_bytes()))
    }

    /// A zip holding `<root id>/<path>` entries, as a safety backup does.
    fn zip_of(path: &Path, entries: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, content) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn journal_for(
        root: &Path,
        before: SafetyRecord,
        changes: &[(&str, After, Was)],
    ) -> Journal {
        let game = GameEntry {
            id: GameId::new("steam:g"),
            name: "G".into(),
            ..Default::default()
        };
        let mut journal = Journal::begin(&game, "restore", before);
        journal.note_root(JournalRoot {
            id: "saves".into(),
            path: root.to_path_buf(),
            existed_before: true,
        });
        for (path, after, was) in changes {
            journal.note_change(JournalChange {
                root_id: "saves".into(),
                path: path.to_string(),
                after: after.clone(),
                was: was.clone(),
            });
        }
        journal
    }

    /// A file that held `text` before, and the zip holds that.
    fn was(text: &str) -> Was {
        Was::Present {
            sha256: sha(text),
            in_zip: true,
        }
    }

    fn written(text: &str) -> After {
        After::Content { sha256: sha(text) }
    }

    #[test]
    fn a_journal_survives_a_round_trip_through_its_file() {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("j/one.json");
        let journal = journal_for(
            tmp.path(),
            SafetyRecord::SwitchedOff,
            &[("a.sav", written("a"), Was::Absent)],
        );

        journal.save(&file).unwrap();

        assert_eq!(Journal::load(&file).unwrap(), journal);
    }

    #[test]
    fn files_the_overwrite_changed_go_back_and_the_ones_it_made_go_away() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot.sav"), "restored").unwrap(); // was "mine"
        fs::write(saves.join("made.sav"), "new").unwrap(); // did not exist
        fs::write(saves.join("untouched.sav"), "mine").unwrap(); // never reached
        let zip = tmp.path().join("before.zip");
        zip_of(
            &zip,
            &[
                ("saves/slot.sav", "mine"),
                ("saves/gone.sav", "was here"),
                ("saves/untouched.sav", "mine"),
            ],
        );
        let journal = journal_for(
            &saves,
            SafetyRecord::Zip(zip),
            &[
                ("slot.sav", written("restored"), was("mine")),
                ("made.sav", written("new"), Was::Absent),
                ("untouched.sav", written("restored too"), was("mine")),
                ("gone.sav", After::Deleted, was("was here")),
            ],
        );

        let outcome = roll_back(&journal);

        assert_eq!(outcome, RollBack::Restored { files: 3 });
        assert_eq!(fs::read_to_string(saves.join("slot.sav")).unwrap(), "mine");
        assert_eq!(
            fs::read_to_string(saves.join("gone.sav")).unwrap(),
            "was here"
        );
        assert_eq!(
            fs::read_to_string(saves.join("untouched.sav")).unwrap(),
            "mine"
        );
        assert!(!saves.join("made.sav").exists());
    }

    #[test]
    fn a_file_the_player_changed_since_stops_the_whole_roll_back() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("a.sav"), "restored").unwrap();
        fs::write(saves.join("b.sav"), "played on").unwrap();
        let zip = tmp.path().join("before.zip");
        zip_of(&zip, &[("saves/a.sav", "mine"), ("saves/b.sav", "mine")]);
        let journal = journal_for(
            &saves,
            SafetyRecord::Zip(zip),
            &[
                ("a.sav", written("restored"), was("mine")),
                ("b.sav", written("restored"), was("mine")),
            ],
        );

        let outcome = roll_back(&journal);

        assert_eq!(
            outcome,
            RollBack::PlayerChangedFiles {
                files: vec!["b.sav".to_string()]
            }
        );
        assert_eq!(fs::read_to_string(saves.join("a.sav")).unwrap(), "restored");
        assert_eq!(
            fs::read_to_string(saves.join("b.sav")).unwrap(),
            "played on"
        );
    }

    #[test]
    fn without_a_safety_zip_there_is_nothing_to_go_back_to() {
        let tmp = TempDir::new().unwrap();
        let journal = journal_for(
            tmp.path(),
            SafetyRecord::SwitchedOff,
            &[("a.sav", written("a"), Was::Absent)],
        );

        assert_eq!(roll_back(&journal), RollBack::NoSafetyCopy);
    }

    #[test]
    fn a_missing_safety_zip_is_a_failure_not_a_success() {
        let tmp = TempDir::new().unwrap();
        let journal = journal_for(
            tmp.path(),
            SafetyRecord::Zip(tmp.path().join("gone.zip")),
            &[("a.sav", written("a"), Was::Absent)],
        );

        assert!(matches!(roll_back(&journal), RollBack::Failed { .. }));
    }

    #[test]
    fn a_note_cannot_point_outside_its_root() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(&saves).unwrap();
        let outside = tmp.path().join("outside.sav");
        fs::write(&outside, "keep").unwrap();
        let zip = tmp.path().join("before.zip");
        zip_of(&zip, &[("saves/../outside.sav", "x")]);
        let journal = journal_for(
            &saves,
            SafetyRecord::Zip(zip),
            &[("../outside.sav", After::Deleted, was("x"))],
        );

        let outcome = roll_back(&journal);

        assert_eq!(outcome, RollBack::Restored { files: 0 });
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
    }

    #[test]
    fn a_file_that_existed_and_has_no_copy_is_never_deleted_nor_called_put_back() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("settings.ini"), "theirs").unwrap(); // was the player's "mine"
        fs::write(saves.join("slot.sav"), "restored").unwrap(); // was "mine", zipped
        let zip = tmp.path().join("before.zip");
        zip_of(&zip, &[("saves/slot.sav", "mine")]);
        let no_copy = Was::Present {
            sha256: sha("mine"),
            in_zip: false,
        };
        let journal = journal_for(
            &saves,
            SafetyRecord::Zip(zip),
            &[
                ("slot.sav", written("restored"), was("mine")),
                ("settings.ini", written("theirs"), no_copy),
            ],
        );

        let outcome = roll_back(&journal);

        assert_eq!(
            outcome,
            RollBack::PartlyPutBack {
                restored: 1,
                no_copy: vec!["settings.ini".to_string()]
            }
        );
        assert_eq!(fs::read_to_string(saves.join("slot.sav")).unwrap(), "mine");
        assert_eq!(
            fs::read_to_string(saves.join("settings.ini")).unwrap(),
            "theirs",
            "the file is not deleted"
        );
    }

    #[test]
    fn a_note_from_before_files_were_described_deletes_nothing_it_cannot_vouch_for() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("unknown.sav"), "restored").unwrap();
        let zip = tmp.path().join("before.zip");
        zip_of(&zip, &[("saves/other.sav", "x")]);
        let journal = journal_for(
            &saves,
            SafetyRecord::Zip(zip),
            &[("unknown.sav", written("restored"), Was::Unknown)],
        );
        // The same note as an older SaveVault wrote it: no `was` in it.
        let mut raw: serde_json::Value = serde_json::to_value(&journal).unwrap();
        for change in raw["changes"].as_array_mut().unwrap() {
            change.as_object_mut().unwrap().remove("was");
        }
        raw["roots"][0]
            .as_object_mut()
            .unwrap()
            .remove("existed_before");
        let legacy: Journal = serde_json::from_value(raw).unwrap();

        let outcome = roll_back(&legacy);

        assert!(
            matches!(outcome, RollBack::PartlyPutBack { .. }),
            "{outcome:?}"
        );
        assert!(saves.join("unknown.sav").exists());
    }

    #[test]
    fn a_folder_that_is_not_there_is_waited_for_not_read_as_empty() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("gone/saves"); // the drive is unplugged
        let zip = tmp.path().join("before.zip");
        zip_of(&zip, &[("saves/a.sav", "mine")]);
        let journal = journal_for(
            &saves,
            SafetyRecord::Zip(zip),
            &[("a.sav", written("theirs"), was("mine"))],
        );

        let outcome = roll_back(&journal);

        assert_eq!(
            outcome,
            RollBack::WaitingForFolders {
                folders: vec![saves.clone()]
            }
        );
        assert!(!saves.exists(), "nothing is made on the missing drive");
    }

    #[test]
    fn a_folder_the_overwrite_made_that_is_gone_means_it_never_got_that_far() {
        let tmp = TempDir::new().unwrap();
        let saves = tmp.path().join("new_folder");
        let mut journal = journal_for(
            &saves,
            SafetyRecord::NoFilesToProtect,
            &[("a.sav", written("theirs"), Was::Absent)],
        );
        journal.roots[0].existed_before = false;

        assert_eq!(roll_back(&journal), RollBack::Restored { files: 0 });
    }
}
