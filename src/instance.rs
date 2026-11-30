//! Cross-process coordination between SaveVault windows (two can be open at once, and they
//! share one config file and one git repository).
//!
//! Everything here is an advisory lock on a small file: the OS releases it when the holder
//! exits or crashes, so no lock can go stale.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

/// Held by the one window that runs automatic work (snapshots after play, scheduled sync).
pub const BACKGROUND_OWNER: &str = "savevault-background.lock";
/// Held while any window runs a job that touches the config or the repository.
pub const JOB: &str = "savevault-job.lock";

/// Per-user directory for lock files (`$XDG_RUNTIME_DIR` where there is one).
pub fn lock_dir() -> PathBuf {
    dirs::runtime_dir().unwrap_or_else(crate::config::default_data_dir)
}

/// Takes the exclusive lock at `path` without waiting. `None` means another process holds it
/// (or the file cannot be created). Dropping the returned file releases the lock.
pub fn try_lock_at(path: &Path) -> Option<File> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Takes the named lock in [`lock_dir`] without waiting.
pub fn try_lock(name: &str) -> Option<File> {
    try_lock_at(&lock_dir().join(name))
}

/// True when another process currently holds the named lock.
pub fn is_locked(name: &str) -> bool {
    is_locked_at(&lock_dir().join(name))
}

/// True when another process (or another handle) currently holds the lock at `path`.
pub fn is_locked_at(path: &Path) -> bool {
    path.exists() && try_lock_at(path).is_none()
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
