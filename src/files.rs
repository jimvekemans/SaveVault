//! File-system building blocks shared by the config, the save editor and save imports.

use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Who may read a file written by [`write_file_atomically`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAccess {
    /// Readable by this user only (config and secrets).
    OwnerOnly,
    /// The replaced file's permissions; a new file gets the usual ones.
    KeepExisting,
}

/// `name` is a single file name: not empty, no folder separators, not `.` or `..`. Names read
/// from files someone else wrote (manifests, backups) must pass before they are joined to a
/// folder, so they cannot point outside it.
pub fn validate_file_name(name: &str) -> Result<()> {
    let has_separator = name.contains(['/', '\\', '\0']);
    let mut components = Path::new(name).components();
    let single_plain_name = matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    if name.is_empty() || has_separator || !single_plain_name {
        anyhow::bail!("'{name}' is not a plain file name");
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

/// Writes `contents` to a temporary file beside `path` and renames it over `path`, so a reader
/// (or a crash) sees the old file or the new one, never half of each. Missing folders are made.
pub fn write_file_atomically(path: &Path, contents: &[u8], access: FileAccess) -> Result<()> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(folder).with_context(|| format!("Failed to create directory {}", folder.display()))?;
    let temp_path = temp_path_beside(path);
    let written = write_temp_file(&temp_path, contents, access, path)
        .and_then(|()| fs::rename(&temp_path, path).with_context(|| format!("Failed to replace {}", path.display())));
    if written.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    written
}

fn temp_path_beside(path: &Path) -> PathBuf {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("savevault");
    path.with_file_name(format!(".{name}.{}.sgm_tmp", std::process::id()))
}

fn write_temp_file(temp_path: &Path, contents: &[u8], access: FileAccess, replaced: &Path) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if access == FileAccess::OwnerOnly {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(temp_path).with_context(|| format!("Failed to write {}", temp_path.display()))?;
    file.write_all(contents).with_context(|| format!("Failed to write {}", temp_path.display()))?;
    file.sync_all().ok();
    if access == FileAccess::KeepExisting
        && let Ok(existing) = fs::metadata(replaced)
    {
        fs::set_permissions(temp_path, existing.permissions())
            .with_context(|| format!("Failed to copy the permissions of {}", replaced.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn only_plain_file_names_pass() {
        for bad in ["", ".", "..", "../evil.sav", "/abs.sav", "sub/file.sav", r"sub\file.sav", "nul\0byte"] {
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
        assert_eq!(fs::metadata(&private).unwrap().permissions().mode() & 0o777, 0o600);

        let shared = tmp.path().join("save.sav");
        fs::write(&shared, b"old").unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o640)).unwrap();
        write_file_atomically(&shared, b"new", FileAccess::KeepExisting).unwrap();
        assert_eq!(fs::metadata(&shared).unwrap().permissions().mode() & 0o777, 0o640);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_resolve_to_their_target() {
        let tmp = TempDir::new().unwrap();
        let real = tmp.path().join("real.sav");
        let link = tmp.path().join("link.sav");
        fs::write(&real, b"x").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(resolve_symlink_target(&link), fs::canonicalize(&real).unwrap());
        assert_eq!(resolve_symlink_target(&real), real);
    }
}
