//! Packing the history into one file, sending it, and keeping the number of backups in check.
//!
//! Packing needs the repository to stand still, so it runs under the job lock. Sending works
//! on the packed file alone and may take as long as the connection needs.

use super::{
    BackupDetails, BackupStore, CloudStorageSettings, LastBackup, NewBackup,
    StorageError, StoredBackup, TransferWatch,
};
use crate::git_ops::{head_commit, write_history_bundle};
use crate::models::AppConfig;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

/// Longer than any upload: a staging folder this old was left by a run that was killed.
const ABANDONED_AFTER: Duration = Duration::from_secs(2 * 24 * 60 * 60);

/// What to do when the newest backup already holds every snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenUnchanged {
    Skip,
    BackUpAnyway,
}

pub enum Preparation {
    /// There is no snapshot yet.
    NothingToBackUp,
    AlreadyBackedUp(LastBackup),
    Ready(PreparedBackup),
}

/// The history as one file on this PC, removed again when this is dropped.
pub struct PreparedBackup {
    file: PathBuf,
    details: BackupDetails,
    created_at: DateTime<Utc>,
    _folder: TempDir,
}

impl PreparedBackup {
    pub fn details(&self) -> &BackupDetails {
        &self.details
    }

    pub fn file(&self) -> &Path {
        &self.file
    }
}

/// Packs every snapshot of every game (with labels, profiles and the catalog) into one file
/// below `staging_dir`. The caller holds the job lock.
pub fn prepare_backup(
    config: &AppConfig,
    staging_dir: &Path,
    when_unchanged: WhenUnchanged,
) -> Result<Preparation, StorageError> {
    let repository = &config.local_repo_path;
    let Some(revision) = head_commit(repository) else {
        return Ok(Preparation::NothingToBackUp);
    };
    if when_unchanged == WhenUnchanged::Skip
        && let Some(last) = &config.cloud_storage.last_backup
        && last.revision == revision
    {
        return Ok(Preparation::AlreadyBackedUp(last.clone()));
    }

    let folder = prepare_staging_folder(staging_dir)?;
    let created_at = Utc::now();
    let name = backup_file_name(&config.machine_name, created_at);
    let file = folder.path().join(&name);
    write_history_bundle(repository, &file).map_err(StorageError::History)?;
    let fingerprint = fingerprint_file(&file)?;
    Ok(Preparation::Ready(PreparedBackup {
        details: BackupDetails {
            name,
            machine: config.machine_name.clone(),
            revision,
            size_bytes: fingerprint.size_bytes,
            sha256: Some(fingerprint.sha256),
        },
        file,
        created_at,
        _folder: folder,
    }))
}

/// A folder only this user can read, after clearing what killed runs left behind.
fn prepare_staging_folder(staging_dir: &Path) -> Result<TempDir, StorageError> {
    fs::create_dir_all(staging_dir).map_err(StorageError::local_file(staging_dir))?;
    remove_abandoned_folders(staging_dir);
    tempfile::Builder::new()
        .prefix("backup-")
        .tempdir_in(staging_dir)
        .map_err(StorageError::local_file(staging_dir))
}

fn remove_abandoned_folders(staging_dir: &Path) {
    let Ok(entries) = fs::read_dir(staging_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_ours = entry.file_name().to_string_lossy().starts_with("backup-");
        let is_abandoned = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age >= ABANDONED_AFTER);
        if is_ours && is_abandoned {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// `savevault-<pc>-20261217T101500Z.bundle`: sorts by time, and is valid on every system.
fn backup_file_name(machine: &str, created_at: DateTime<Utc>) -> String {
    let pc: String = machine
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    let pc = pc.trim_matches('-');
    let pc = if pc.is_empty() { "pc" } else { pc };
    format!(
        "savevault-{pc}-{}.bundle",
        created_at.format("%Y%m%dT%H%M%SZ")
    )
}

struct Fingerprint {
    size_bytes: u64,
    sha256: String,
}

fn fingerprint_file(path: &Path) -> Result<Fingerprint, StorageError> {
    let mut file = fs::File::open(path).map_err(StorageError::local_file(path))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut size_bytes = 0;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(StorageError::local_file(path))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size_bytes += read as u64;
    }
    let sha256 = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(Fingerprint { size_bytes, sha256 })
}

/// True when what is stored, or what arrived, is the file that was meant.
fn matches_details(found: &Fingerprint, expected: &BackupDetails) -> bool {
    found.size_bytes == expected.size_bytes
        && expected
            .sha256
            .as_ref()
            .is_none_or(|sha256| sha256.eq_ignore_ascii_case(&found.sha256))
}

/// One backup to send, and what to do with the older ones after it.
pub struct SendRequest<'a> {
    pub store: &'a dyn BackupStore,
    pub backup: &'a PreparedBackup,
    /// How many backups of this PC stay, the new one included.
    pub keep: u32,
    pub watch: &'a TransferWatch<'a>,
}

#[derive(Debug, Clone)]
pub struct SendReport {
    pub stored: StoredBackup,
    /// Older backups of this PC, now in the provider's trash.
    pub trashed: Vec<String>,
    /// Why older backups are still there. The new backup is safe either way.
    pub cleanup_problem: Option<String>,
}

impl SendReport {
    pub fn last_backup(&self) -> LastBackup {
        LastBackup {
            name: self.stored.details.name.clone(),
            revision: self.stored.details.revision.clone(),
            size_bytes: self.stored.details.size_bytes,
            created_at: self.stored.created_at,
        }
    }

    /// Notes the backup in the settings, unless the player disconnected meanwhile.
    pub fn record_in(&self, settings: &mut CloudStorageSettings) {
        if settings.account.is_some() {
            settings.record_backup(self.last_backup());
        }
    }
}

impl SendRequest<'_> {
    /// Uploads the backup, then moves this PC's oldest ones to the trash.
    pub fn run(&self) -> Result<SendReport, StorageError> {
        let uploaded = self.store.upload(
            &NewBackup {
                file: &self.backup.file,
                details: &self.backup.details,
            },
            self.watch,
        )?;
        let stored = StoredBackup {
            created_at: self.backup.created_at,
            ..uploaded
        };
        let mut report = SendReport {
            stored,
            trashed: Vec::new(),
            cleanup_problem: None,
        };
        if let Err(problem) = self.trash_expired(&mut report) {
            report.cleanup_problem = Some(problem.to_string());
        }
        Ok(report)
    }

    fn trash_expired(&self, report: &mut SendReport) -> Result<(), StorageError> {
        let stored = self.store.list()?;
        for expired in expired_backups(&stored, &report.stored, self.keep) {
            self.store.move_to_trash(expired)?;
            report.trashed.push(expired.details.name.clone());
        }
        Ok(())
    }
}

/// The backups that no longer count among the newest `keep` of the PC that made `newest`.
/// Never `newest` itself, and never another PC's.
pub fn expired_backups<'a>(
    stored: &'a [StoredBackup],
    newest: &StoredBackup,
    keep: u32,
) -> Vec<&'a StoredBackup> {
    let mut older: Vec<&StoredBackup> = stored
        .iter()
        .filter(|backup| backup.details.machine == newest.details.machine)
        .filter(|backup| backup.id != newest.id)
        .collect();
    older.sort_by_key(|backup| std::cmp::Reverse(backup.created_at));
    let others_to_keep = keep.saturating_sub(1) as usize;
    older.into_iter().skip(others_to_keep).collect()
}

/// The backup the player means: `latest`, a file name, or the provider's id.
pub fn find_backup<'a>(
    stored: &'a [StoredBackup],
    wanted: &str,
) -> Result<&'a StoredBackup, StorageError> {
    let found = if wanted.eq_ignore_ascii_case("latest") {
        stored.iter().max_by_key(|backup| backup.created_at)
    } else {
        stored
            .iter()
            .find(|backup| backup.details.name == wanted || backup.id == wanted)
    };
    found.ok_or_else(|| StorageError::BackupNotFound {
        wanted: wanted.to_string(),
    })
}

/// Brings a backup to `destination`, which appears only when the whole file is there and is
/// the one that was stored. An existing file is never replaced.
pub fn download_backup(
    store: &dyn BackupStore,
    backup: &StoredBackup,
    destination: &Path,
    watch: &TransferWatch<'_>,
) -> Result<(), StorageError> {
    let refuse_existing = || StorageError::DestinationExists {
        path: destination.to_path_buf(),
    };
    if destination.exists() {
        return Err(refuse_existing());
    }
    let folder = match destination.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(folder).map_err(StorageError::local_file(folder))?;
    let partial = tempfile::Builder::new()
        .prefix(".savevault-download-")
        .tempfile_in(folder)
        .map_err(StorageError::local_file(folder))?;

    store.download(backup, partial.path(), watch)?;
    let arrived = fingerprint_file(partial.path())?;
    if !matches_details(&arrived, &backup.details) {
        return Err(StorageError::Damaged {
            name: backup.details.name.clone(),
        });
    }
    partial
        .persist_noclobber(destination)
        .map_err(|err| match err.error.kind() {
            std::io::ErrorKind::AlreadyExists => refuse_existing(),
            _ => StorageError::local_file(destination)(err.error),
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::testing::{FakeStorage, UNWATCHED};
    use super::*;
    use crate::config::default_config;
    use crate::git_ops::{commit_all_if_changed, init_or_open_local_repo};
    use chrono::Duration as Days;

    struct Pc {
        _home: TempDir,
        staging: PathBuf,
        config: AppConfig,
    }

    impl Pc {
        fn with_one_snapshot() -> Self {
            let home = TempDir::new().unwrap();
            let mut config = default_config();
            config.machine_name = "Living room".into();
            config.local_repo_path = home.path().join("repo");
            let pc = Self {
                staging: home.path().join("staging"),
                _home: home,
                config,
            };
            init_or_open_local_repo(&pc.config.local_repo_path, None).unwrap();
            pc.snapshot("level 1");
            pc
        }

        fn snapshot(&self, progress: &str) {
            let game = self.config.local_repo_path.join("steam/hades");
            fs::create_dir_all(&game).unwrap();
            fs::write(game.join("save.dat"), progress).unwrap();
            commit_all_if_changed(&self.config.local_repo_path, progress).unwrap();
        }

        fn prepared(&self) -> PreparedBackup {
            match prepare_backup(&self.config, &self.staging, WhenUnchanged::Skip)
                .unwrap()
            {
                Preparation::Ready(prepared) => prepared,
                _ => panic!("expected a backup to send"),
            }
        }
    }

    fn send(storage: &FakeStorage, backup: &PreparedBackup, keep: u32) -> SendReport {
        SendRequest {
            store: storage,
            backup,
            keep,
            watch: &UNWATCHED,
        }
        .run()
        .unwrap()
    }

    fn stored(id: &str, machine: &str, days_ago: i64) -> StoredBackup {
        StoredBackup {
            id: id.into(),
            created_at: Utc::now() - Days::days(days_ago),
            details: BackupDetails {
                name: format!("{id}.bundle"),
                machine: machine.into(),
                revision: id.into(),
                size_bytes: 1,
                sha256: None,
            },
        }
    }

    #[test]
    fn a_backup_holds_the_whole_history_and_comes_back_as_it_was_sent() {
        let pc = Pc::with_one_snapshot();
        pc.snapshot("level 2");
        let storage = FakeStorage::default();

        let report = send(&storage, &pc.prepared(), 10);
        let target = pc.staging.join("back.bundle");
        download_backup(&storage, &report.stored, &target, &UNWATCHED).unwrap();

        let copy = pc.staging.join("copy");
        crate::git_ops::clone_without_checkout(&target, &copy).unwrap();
        crate::git_ops::check_out_head(&copy).unwrap();
        let save = fs::read_to_string(copy.join("steam/hades/save.dat")).unwrap();
        assert_eq!(save, "level 2");
        assert_eq!(
            head_commit(&copy),
            head_commit(&pc.config.local_repo_path),
            "the same history, not a new one"
        );
    }

    #[test]
    fn an_empty_history_is_nothing_to_back_up() {
        let mut pc = Pc::with_one_snapshot();
        pc.config.local_repo_path = pc.staging.join("never made");

        let outcome =
            prepare_backup(&pc.config, &pc.staging, WhenUnchanged::BackUpAnyway);

        assert!(matches!(outcome, Ok(Preparation::NothingToBackUp)));
    }

    #[test]
    fn a_history_that_is_already_backed_up_is_not_sent_again_unless_asked() {
        let mut pc = Pc::with_one_snapshot();
        let report = send(&FakeStorage::default(), &pc.prepared(), 10);
        pc.config.cloud_storage.record_backup(report.last_backup());

        let again = prepare_backup(&pc.config, &pc.staging, WhenUnchanged::Skip);
        let forced =
            prepare_backup(&pc.config, &pc.staging, WhenUnchanged::BackUpAnyway);
        pc.snapshot("level 2");
        let changed = prepare_backup(&pc.config, &pc.staging, WhenUnchanged::Skip);

        assert!(matches!(again, Ok(Preparation::AlreadyBackedUp(_))));
        assert!(matches!(forced, Ok(Preparation::Ready(_))));
        assert!(matches!(changed, Ok(Preparation::Ready(_))));
    }

    #[test]
    fn the_packed_file_is_gone_once_it_is_no_longer_needed() {
        let pc = Pc::with_one_snapshot();
        let prepared = pc.prepared();
        let file = prepared.file().to_path_buf();
        assert!(file.is_file());

        drop(prepared);

        assert!(!file.exists());
        assert_eq!(fs::read_dir(&pc.staging).unwrap().count(), 0);
    }

    #[test]
    fn only_this_pcs_oldest_backups_expire_and_never_the_new_one() {
        let all = [
            stored("new", "here", 0),
            stored("b", "here", 2),
            stored("c", "here", 5),
            stored("other", "there", 90),
        ];
        let ids = |keep| -> Vec<&str> {
            expired_backups(&all, &all[0], keep)
                .iter()
                .map(|backup| backup.id.as_str())
                .collect()
        };

        assert_eq!(ids(2), ["c"]);
        assert_eq!(ids(1), ["b", "c"]);
        assert_eq!(ids(0), ["b", "c"], "the new backup always stays");
        assert!(ids(10).is_empty());
    }

    #[test]
    fn sending_moves_the_oldest_backup_to_the_trash() {
        let pc = Pc::with_one_snapshot();
        let storage = FakeStorage::default();
        let first = send(&storage, &pc.prepared(), 1);
        pc.snapshot("level 2");

        let second = send(&storage, &pc.prepared(), 1);

        assert_eq!(second.trashed, [first.stored.details.name]);
        let left: Vec<String> =
            storage.list().unwrap().into_iter().map(|b| b.id).collect();
        assert_eq!(left, [second.stored.id]);
    }

    #[test]
    fn a_failed_clean_up_does_not_make_the_backup_a_failure() {
        let pc = Pc::with_one_snapshot();
        let storage = FakeStorage::default();
        send(&storage, &pc.prepared(), 1);
        pc.snapshot("level 2");
        storage.refuse_trash();

        let report = send(&storage, &pc.prepared(), 1);

        assert!(report.trashed.is_empty());
        assert!(report.cleanup_problem.is_some());
        assert_eq!(storage.list().unwrap().len(), 2);
    }

    #[test]
    fn a_download_that_arrives_damaged_leaves_no_file() {
        let pc = Pc::with_one_snapshot();
        let storage = FakeStorage::default();
        let report = send(&storage, &pc.prepared(), 10);
        storage.damage_contents();
        let target = pc.staging.join("back.bundle");

        let outcome = download_backup(&storage, &report.stored, &target, &UNWATCHED);

        assert!(matches!(outcome, Err(StorageError::Damaged { .. })));
        assert_eq!(fs::read_dir(&pc.staging).unwrap().count(), 0);
    }

    #[test]
    fn a_download_never_replaces_a_file() {
        let pc = Pc::with_one_snapshot();
        let storage = FakeStorage::default();
        let report = send(&storage, &pc.prepared(), 10);
        let target = pc.staging.join("mine.txt");
        fs::write(&target, "mine").unwrap();

        let outcome = download_backup(&storage, &report.stored, &target, &UNWATCHED);

        assert!(matches!(
            outcome,
            Err(StorageError::DestinationExists { .. })
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    }

    #[test]
    fn a_backup_is_found_by_name_by_id_and_as_the_latest() {
        let all = [stored("old", "here", 4), stored("new", "there", 1)];

        assert_eq!(find_backup(&all, "latest").unwrap().id, "new");
        assert_eq!(find_backup(&all, "old.bundle").unwrap().id, "old");
        assert_eq!(find_backup(&all, "old").unwrap().id, "old");
        assert!(matches!(
            find_backup(&all, "nope"),
            Err(StorageError::BackupNotFound { .. })
        ));
        assert!(find_backup(&[], "latest").is_err());
    }

    #[test]
    fn file_names_are_safe_whatever_the_pc_is_called() {
        let at = DateTime::from_timestamp(1_797_500_000, 0).unwrap();
        let name = |pc| backup_file_name(pc, at);

        assert!(name("Jo's PC / attic").starts_with("savevault-Jo-s-PC---attic-"));
        assert!(name("../..").starts_with("savevault-pc-"));
        assert!(name("").ends_with("Z.bundle"));
        crate::files::validate_file_name(&name("a\\b:c*?")).unwrap();
    }
}
