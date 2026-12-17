//! File-system building blocks shared by the config, the save editor and save imports.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Typed errors returned by file-system building blocks.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("'{name}' is not a plain file name")]
    InvalidFileName { name: String },
    #[error("Failed to create directory {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Failed to create temporary file in {folder}: {source}")]
    CreateTemp {
        folder: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Failed to write temporary file {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Failed to flush {path} to disk: {source}")]
    Sync {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Failed to set permissions on {path}: {source}")]
    Permissions {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Failed to replace {path}: {source}")]
    Persist {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Who may read a file written by [`write_file_atomically`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAccess {
    /// Readable by this user only (config and secrets).
    OwnerOnly,
    /// The replaced file's permissions; a new file gets standard readable permissions.
    KeepExisting,
}

/// `name` is a single file name: not empty, no folder separators, not `.` or `..`. Names read
/// from files someone else wrote (manifests, backups) must pass before they are joined to a
/// folder, so they cannot point outside it.
pub fn validate_file_name(name: &str) -> Result<(), FileError> {
    let has_separator = name.contains(['/', '\\', '\0']);
    let mut components = Path::new(name).components();
    let single_plain_name = matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    if name.is_empty() || has_separator || !single_plain_name {
        return Err(FileError::InvalidFileName {
            name: name.to_string(),
        });
    }
    Ok(())
}

/// The file `path` refers to: a symlink's target, so writing replaces the target and keeps the
/// link. Other paths (and links that cannot be resolved) come back unchanged.
pub fn resolve_symlink_target(path: &Path) -> PathBuf {
    if path.is_symlink() {
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    }
}

/// Replaces the file `path` names with `contents`, atomically: through a link, so the link
/// stays, and with the permissions the file had. For files that belong to the player and
/// other programs (a RetroArch override, a playlist), where [`FileAccess::OwnerOnly`] and a
/// link turned into a plain file would be a change the player did not ask for.
pub fn replace_file_keeping_link(
    path: &Path,
    contents: &[u8],
) -> Result<(), FileError> {
    write_file_atomically(
        &resolve_symlink_target(path),
        contents,
        FileAccess::KeepExisting,
    )
}

/// Reads a text file that may not exist: `None` when it is not there, an error for anything
/// else (no permission, not UTF-8, a folder), so a file that cannot be read is never taken
/// for an empty one.
pub fn read_text_if_present(path: &Path) -> std::io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Writes `contents` to a unique temporary file (`O_EXCL`) beside `path` and renames it over
/// `path`, so a reader (or a crash) sees the old file or the new one, never half of each.
pub fn write_file_atomically(
    path: &Path,
    contents: &[u8],
    access: FileAccess,
) -> Result<(), FileError> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(folder).map_err(|source| FileError::CreateDir {
        path: folder.to_path_buf(),
        source,
    })?;

    let prefix_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("savevault");
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{prefix_name}."))
        .suffix(".sgm_tmp")
        .tempfile_in(folder)
        .map_err(|source| FileError::CreateTemp {
            folder: folder.to_path_buf(),
            source,
        })?;

    apply_permissions(tmp.path(), path, access)?;

    tmp.as_file_mut()
        .write_all(contents)
        .map_err(|source| FileError::Write {
            path: tmp.path().to_path_buf(),
            source,
        })?;
    if let Err(source) = tmp.as_file().sync_all() {
        match source.kind() {
            std::io::ErrorKind::InvalidInput
            | std::io::ErrorKind::Unsupported
            | std::io::ErrorKind::PermissionDenied => {}
            _ => {
                return Err(FileError::Sync {
                    path: tmp.path().to_path_buf(),
                    source,
                });
            }
        }
    }

    persist_over(tmp, path)
}

/// Renames the finished temporary file over `path`.
#[cfg(not(windows))]
pub(crate) fn persist_over(
    tmp: tempfile::NamedTempFile,
    path: &Path,
) -> Result<(), FileError> {
    tmp.persist(path)
        .map(drop)
        .map_err(|err| FileError::Persist {
            path: path.to_path_buf(),
            source: err.error,
        })
}

/// Renames the finished temporary file over `path`. Windows refuses to replace a file while
/// another rename onto it is in flight, or while a virus scanner or indexer briefly holds it
/// open. So renames from this process take turns, and a refused one is retried for about half
/// a second before the error is returned.
#[cfg(windows)]
pub(crate) fn persist_over(
    mut tmp: tempfile::NamedTempFile,
    path: &Path,
) -> Result<(), FileError> {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const RETRY_DELAYS_MS: [u64; 8] = [5, 10, 20, 40, 80, 100, 100, 100];
    static RENAME_TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    let mut delays = RETRY_DELAYS_MS.iter();
    loop {
        let attempt = {
            let _turn = RENAME_TURN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tmp.persist(path)
        };
        let err = match attempt {
            Ok(_) => return Ok(()),
            Err(err) => err,
        };
        let transient = matches!(
            err.error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
        );
        match delays.next() {
            Some(&ms) if transient => {
                tmp = err.file;
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            _ => {
                return Err(FileError::Persist {
                    path: path.to_path_buf(),
                    source: err.error,
                });
            }
        }
    }
}

pub(crate) fn apply_permissions(
    temp_path: &Path,
    replaced: &Path,
    access: FileAccess,
) -> Result<(), FileError> {
    match access {
        FileAccess::OwnerOnly => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(temp_path, fs::Permissions::from_mode(0o600))
                    .map_err(|source| FileError::Permissions {
                        path: temp_path.to_path_buf(),
                        source,
                    })?;
            }
            let _ = (temp_path, replaced);
        }
        FileAccess::KeepExisting => {
            if let Ok(existing) = fs::metadata(replaced) {
                fs::set_permissions(temp_path, existing.permissions()).map_err(
                    |source| FileError::Permissions {
                        path: temp_path.to_path_buf(),
                        source,
                    },
                )?;
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(temp_path, fs::Permissions::from_mode(0o644))
                        .map_err(|source| FileError::Permissions {
                        path: temp_path.to_path_buf(),
                        source,
                    })?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn only_plain_file_names_pass() {
        for bad in [
            "",
            ".",
            "..",
            "../evil.sav",
            "/abs.sav",
            "sub/file.sav",
            r"sub\file.sav",
            "nul\0byte",
        ] {
            assert!(validate_file_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_file_name("ER0000.sl2").is_ok());
        assert!(validate_file_name("Profile 1.sav").is_ok());
    }

    #[test]
    fn replaces_whole_file_and_creates_folders() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("new/folder/save.dat");
        write_file_atomically(&path, b"v1", FileAccess::KeepExisting).unwrap();
        write_file_atomically(&path, b"v2", FileAccess::KeepExisting).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"v2");
        let leftovers = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1, "no temporary file is left behind");
    }

    #[cfg(unix)]
    #[test]
    fn owner_only_and_kept_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let private = tmp.path().join("config.json");
        write_file_atomically(&private, b"{}", FileAccess::OwnerOnly).unwrap();
        assert_eq!(
            fs::metadata(&private).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let shared = tmp.path().join("save.sav");
        fs::write(&shared, b"old").unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o640)).unwrap();
        write_file_atomically(&shared, b"new", FileAccess::KeepExisting).unwrap();
        assert_eq!(
            fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn write_file_atomically_handles_concurrent_same_process_writers_without_collision()
    {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("concurrent.json");
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..12)
                .map(|i| {
                    let target = &target;
                    scope.spawn(move || {
                        for iter in 0..10 {
                            let payload = format!("writer-{i}-iter-{iter}");
                            write_file_atomically(
                                target,
                                payload.as_bytes(),
                                FileAccess::OwnerOnly,
                            )
                            .unwrap();
                        }
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap();
            }
        });
        let final_contents = fs::read_to_string(&target).unwrap();
        assert!(final_contents.starts_with("writer-"));
        let leftovers = fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(leftovers, 1, "no temporary files left behind");
    }

    #[cfg(unix)]
    #[test]
    fn write_file_atomically_enforces_owner_only_even_over_existing_loose_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("secrets.json");
        fs::write(&target, b"{}").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();

        // Pre-seed the legacy deterministic temp name with loose permissions to prove O_EXCL / Builder resists it.
        let legacy_tmp = tmp
            .path()
            .join(format!(".secrets.json.{}.sgm_tmp", std::process::id()));
        fs::write(&legacy_tmp, b"stale").unwrap();
        fs::set_permissions(&legacy_tmp, fs::Permissions::from_mode(0o644)).unwrap();

        write_file_atomically(&target, b"{\"secret\":1}", FileAccess::OwnerOnly)
            .unwrap();
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_file(&legacy_tmp);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_resolve_to_their_target() {
        let tmp = TempDir::new().unwrap();
        let real = tmp.path().join("real.sav");
        let link = tmp.path().join("link.sav");
        fs::write(&real, b"x").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            resolve_symlink_target(&link),
            fs::canonicalize(&real).unwrap()
        );
        assert_eq!(resolve_symlink_target(&real), real);
    }
}
