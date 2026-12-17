//! Cross-process coordination between SaveVault windows (two can be open at once, and they
//! share one config file and one git repository).
//!
//! Everything here is an advisory lock on a small file: the OS releases it when the holder
//! exits or crashes, so no lock can go stale.

use std::fs::{File, OpenOptions};
use std::path::{Component, Path, PathBuf};

/// Held by the one window that runs automatic work (snapshots after play, scheduled sync).
pub const BACKGROUND_OWNER: &str = "savevault-background.lock";
/// File name of the job lock, in the data folder beside the repository.
pub const JOB: &str = "savevault-job.lock";

/// Per-user directory for lock files (`$XDG_RUNTIME_DIR` where there is one).
pub fn lock_dir() -> PathBuf {
    dirs::runtime_dir().unwrap_or_else(crate::config::default_data_dir)
}

/// Why a lock file could not be taken.
#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("{path} is held by another SaveVault window or command")]
    Held { path: PathBuf },
    #[error("The lock file {path} cannot be used: {reason}")]
    Unavailable { path: PathBuf, reason: String },
}

/// Takes the exclusive lock at `path` without waiting. Dropping the returned file releases it.
pub fn lock_at(path: &Path) -> Result<File, LockError> {
    let unavailable = |err: std::io::Error| LockError::Unavailable {
        path: path.to_path_buf(),
        reason: err.to_string(),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(unavailable)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(unavailable)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(LockError::Held {
            path: path.to_path_buf(),
        }),
        Err(std::fs::TryLockError::Error(err)) => Err(unavailable(err)),
    }
}

/// Takes the exclusive lock at `path` without waiting. `None` means another process holds it
/// (or the file cannot be created). Dropping the returned file releases the lock.
pub fn try_lock_at(path: &Path) -> Option<File> {
    lock_at(path).ok()
}

/// Takes the named lock in [`lock_dir`] without waiting.
pub fn try_lock(name: &str) -> Option<File> {
    try_lock_at(&lock_dir().join(name))
}

/// Where the job lock lives for one repository, and which older locks to take as well.
///
/// The lock is a file beside the repository, in its data folder: every desktop session, cron
/// job and second configuration that works on that repository meets at the same file, which
/// a per-session runtime folder cannot do. Releases before this kept the lock in
/// `$XDG_RUNTIME_DIR` (or the data folder when there was none); such a release may still be
/// running during an upgrade, so those files are taken too.
#[derive(Debug, Clone)]
pub struct JobLockSpec {
    repository: PathBuf,
    older_folders: Vec<PathBuf>,
}

impl JobLockSpec {
    /// The lock of `repository` plus the older lock files of this session's environment.
    pub fn for_repository(repository: &Path) -> Self {
        let mut older_folders = vec![lock_dir()];
        let data = crate::config::default_data_dir();
        if !older_folders.contains(&data) {
            older_folders.push(data);
        }
        Self::with_older_folders(repository, older_folders)
    }

    /// Like [`for_repository`](Self::for_repository), with the folders that held older locks
    /// named (tests keep them away from the real ones).
    pub fn with_older_folders(repository: &Path, older_folders: Vec<PathBuf>) -> Self {
        Self {
            repository: repository.to_path_buf(),
            older_folders,
        }
    }

    /// The file every job on this repository takes: in the repository's data folder, with
    /// symbolic links resolved so two paths to one repository give one file.
    pub fn lock_file(&self) -> PathBuf {
        let resolved = resolve_existing_prefix(&self.repository);
        resolved
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| resolved.clone())
            .join(JOB)
    }

    /// Every file that makes up the lock, each once: with the default setup the older
    /// release's file is the very file beside the repository, and taking one file twice
    /// through two handles would lock the job out of itself.
    fn lock_files(&self) -> Vec<PathBuf> {
        let mut files = vec![self.lock_file()];
        for dir in &self.older_folders {
            let older = resolve_existing_prefix(dir).join(JOB);
            if !files.contains(&older) {
                files.push(older);
            }
        }
        files
    }

    /// True when another process holds the job lock of this repository.
    pub fn is_held(&self) -> bool {
        self.lock_files().iter().any(|path| is_locked_at(path))
    }
}

/// `path` with every symbolic link in its existing part resolved; the part that does not
/// exist yet (a repository not created so far) is appended as it is.
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut existing = path.to_path_buf();
    while !existing.exists() {
        match existing.components().next_back() {
            Some(Component::Normal(name)) => missing.push(name.to_os_string()),
            Some(Component::ParentDir) => missing.push("..".into()),
            Some(Component::CurDir) => {}
            _ => return path.to_path_buf(),
        }
        existing.pop();
    }
    let mut resolved = std::fs::canonicalize(&existing).unwrap_or(existing);
    for name in missing.iter().rev() {
        if name == ".." {
            resolved.pop();
        } else {
            resolved.push(name);
        }
    }
    resolved
}

/// Why the job lock was not taken.
#[derive(Debug, thiserror::Error)]
pub enum JobLockError {
    #[error("SaveVault is busy in another window or command ({0})")]
    Busy(PathBuf),
    #[error(
        "SaveVault cannot create a lock file to keep its jobs apart: {}",
        .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
    )]
    Unavailable(Vec<LockError>),
}

/// Proof that this process holds the job lock: no other SaveVault window or command is working
/// on the config or the repository. Steps that are only safe in that situation, such as
/// clearing a git lock a crashed run left behind, ask for one.
#[derive(Debug)]
pub struct JobLock {
    files: Vec<File>,
}

/// A lock lives as long as any copy of its open file does, and a program being started on
/// another thread holds a copy until it replaces itself. Closing the file is therefore not
/// enough to release it at once: unlocking is.
impl Drop for JobLock {
    fn drop(&mut self) {
        for file in &self.files {
            let _ = file.unlock();
        }
    }
}

impl JobLock {
    /// Takes the job lock of the repository, and the older lock files, without waiting.
    ///
    /// A file that cannot be created (a read-only folder) is left out; the lock still holds
    /// through the others. Only when none can be created is there no lock to take.
    pub fn try_acquire(spec: &JobLockSpec) -> Result<Self, JobLockError> {
        // Until it is complete the lock is released by its own `Drop`, on every way out.
        let mut lock = JobLock { files: Vec::new() };
        let mut unusable = Vec::new();
        for path in spec.lock_files() {
            match lock_at(&path) {
                Ok(file) => lock.files.push(file),
                Err(LockError::Held { path }) => return Err(JobLockError::Busy(path)),
                Err(unavailable) => unusable.push(unavailable),
            }
        }
        if lock.files.is_empty() {
            return Err(JobLockError::Unavailable(unusable));
        }
        Ok(lock)
    }

    /// Takes the job lock kept in `path` only, without waiting.
    pub fn try_acquire_at(path: &Path) -> Option<Self> {
        try_lock_at(path).map(|file| JobLock { files: vec![file] })
    }
}

/// True when another process currently holds the named lock.
pub fn is_locked(name: &str) -> bool {
    is_locked_at(&lock_dir().join(name))
}

/// True when another process (or another handle) currently holds the lock at `path`.
pub fn is_locked_at(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    match lock_at(path) {
        Err(LockError::Held { .. }) => true,
        Err(LockError::Unavailable { .. }) => false,
        Ok(probe) => {
            // Taken only to find out: it must not look held to the next one who asks.
            let _ = probe.unlock();
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_is_exclusive_until_its_holder_drops_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("nested/test.lock");
        assert!(!is_locked_at(&path), "a lock nobody took is free");

        let held = try_lock_at(&path).expect("first taker gets the lock");
        assert!(try_lock_at(&path).is_none(), "second taker is refused");
        assert!(is_locked_at(&path));

        drop(held);
        assert!(released_soon(&path), "released when the holder goes away");
    }

    fn spec(tmp: &Path, repository: &str) -> JobLockSpec {
        JobLockSpec::with_older_folders(
            &tmp.join(repository),
            vec![tmp.join("runtime")],
        )
    }

    #[test]
    fn the_job_lock_sits_beside_the_repository_not_in_a_session_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = spec(tmp.path(), "data/repo");

        let lock = JobLock::try_acquire(&spec).unwrap();

        // The lock file is named by the folder's real path (`/private/var` on macOS, `\\?\` on
        // Windows), so compare against that.
        let data = std::fs::canonicalize(tmp.path().join("data")).unwrap();
        assert_eq!(spec.lock_file(), data.join(JOB));
        assert!(spec.lock_file().exists());
        assert!(matches!(
            JobLock::try_acquire(&spec),
            Err(JobLockError::Busy(_))
        ));
        drop(lock);
        assert!(released_soon_job(&spec));
    }

    fn released_soon_job(spec: &JobLockSpec) -> bool {
        (0..100).any(|_| {
            let free = !spec.is_held();
            if !free {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            free
        })
    }

    #[test]
    fn two_sessions_with_different_runtime_folders_still_exclude_each_other() {
        let tmp = tempfile::TempDir::new().unwrap();
        let desktop = JobLockSpec::with_older_folders(
            &tmp.path().join("data/repo"),
            vec![tmp.path().join("run-user-1000")],
        );
        let cron = JobLockSpec::with_older_folders(
            &tmp.path().join("data/repo"),
            vec![tmp.path().join("data")],
        );

        let _held_by_desktop = JobLock::try_acquire(&desktop).unwrap();

        assert!(matches!(
            JobLock::try_acquire(&cron),
            Err(JobLockError::Busy(_))
        ));
    }

    #[test]
    fn an_older_release_holding_the_old_lock_keeps_a_new_job_out() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = spec(tmp.path(), "data/repo");
        let held_by_older_release = try_lock_at(&tmp.path().join("runtime").join(JOB));
        assert!(held_by_older_release.is_some());

        let refused = JobLock::try_acquire(&spec);

        assert!(matches!(refused, Err(JobLockError::Busy(_))), "{refused:?}");
        assert!(!spec.lock_file().exists() || !is_locked_at(&spec.lock_file()));
    }

    #[test]
    fn a_new_job_holds_the_old_lock_too_so_an_older_release_waits() {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = spec(tmp.path(), "data/repo");

        let _lock = JobLock::try_acquire(&spec).unwrap();

        assert!(is_locked_at(&tmp.path().join("runtime").join(JOB)));
    }

    #[test]
    fn an_older_lock_that_is_the_very_same_file_is_taken_once() {
        let tmp = tempfile::TempDir::new().unwrap();
        // The default setup: the repository sits in the data folder, where older
        // releases kept their lock when there was no runtime folder.
        let spec = JobLockSpec::with_older_folders(
            &tmp.path().join("data/repo"),
            vec![tmp.path().join("data"), tmp.path().join("data/../data")],
        );

        let lock = JobLock::try_acquire(&spec);

        assert!(lock.is_ok(), "{lock:?}");
        assert!(spec.is_held() || lock.is_ok());
    }

    #[test]
    fn two_configurations_sharing_one_repository_share_one_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let first = spec(tmp.path(), "shared/repo");
        let second = spec(tmp.path(), "shared/repo");

        let _lock = JobLock::try_acquire(&first).unwrap();

        assert!(matches!(
            JobLock::try_acquire(&second),
            Err(JobLockError::Busy(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_reaches_the_repository_through_a_symlink_shares_its_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("data/repo")).unwrap();
        std::os::unix::fs::symlink(
            tmp.path().join("data/repo"),
            tmp.path().join("shortcut"),
        )
        .unwrap();
        let direct = spec(tmp.path(), "data/repo");
        let through_link = spec(tmp.path(), "shortcut");

        let _lock = JobLock::try_acquire(&direct).unwrap();

        assert_eq!(through_link.lock_file(), direct.lock_file());
        assert!(matches!(
            JobLock::try_acquire(&through_link),
            Err(JobLockError::Busy(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_repository_that_is_not_there_yet_still_resolves_through_a_symlinked_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("real")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real"), tmp.path().join("link"))
            .unwrap();

        let via_link = spec(tmp.path(), "link/repo");

        let real = std::fs::canonicalize(tmp.path().join("real")).unwrap();
        assert_eq!(via_link.lock_file(), real.join(JOB));
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_data_folder_falls_back_to_the_older_lock_and_still_excludes() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o555))
            .unwrap();
        let enforced = std::fs::File::create(data.join("probe")).is_err();
        let spec = spec(tmp.path(), "data/repo");

        let first = JobLock::try_acquire(&spec);
        let second = JobLock::try_acquire(&spec);
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755))
            .unwrap();

        if enforced {
            assert!(first.is_ok(), "{first:?}");
            assert!(matches!(second, Err(JobLockError::Busy(_))), "{second:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn with_no_folder_to_lock_in_the_job_is_told_so_instead_of_being_called_busy() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let sealed = tmp.path().join("sealed");
        std::fs::create_dir_all(&sealed).unwrap();
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o555))
            .unwrap();
        let enforced = std::fs::File::create(sealed.join("probe")).is_err();
        let spec = JobLockSpec::with_older_folders(
            &sealed.join("repo"),
            vec![sealed.join("runtime")],
        );

        let refused = JobLock::try_acquire(&spec);
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o755))
            .unwrap();

        if enforced {
            assert!(
                matches!(refused, Err(JobLockError::Unavailable(_))),
                "{refused:?}"
            );
        }
    }

    /// A program started on another thread shares our open files until it replaces itself,
    /// and a lock lives as long as any copy of the open file does, so closing the file is
    /// not enough to release it.
    #[cfg(unix)]
    #[test]
    fn a_job_lock_is_free_the_moment_it_is_dropped_even_while_programs_start_elsewhere()
    {
        let tmp = tempfile::TempDir::new().unwrap();
        let spec = spec(tmp.path(), "data/repo");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let starter = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = std::process::Command::new("true").status();
                }
            })
        };

        let mut still_held = 0;
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_millis(500) {
            match JobLock::try_acquire(&spec) {
                Ok(lock) => drop(lock),
                Err(_) => still_held += 1,
            }
            if is_locked_at(&spec.lock_file()) {
                still_held += 1;
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        starter.join().unwrap();

        assert_eq!(
            still_held, 0,
            "the lock outlived its holder {still_held} times"
        );
    }

    /// Other tests start git processes in parallel; a child that has not yet replaced itself
    /// with git still shares our open files, so the release can lag `drop` by a moment.
    fn released_soon(path: &Path) -> bool {
        (0..100).any(|_| {
            let free = !is_locked_at(path);
            if !free {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            free
        })
    }
}
