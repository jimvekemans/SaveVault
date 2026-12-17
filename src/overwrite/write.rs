//! Putting one file in place, and taking one away, without ever leaving half of either.

use super::stored::StoredSource;
use crate::chunker::{reassemble_into_file, sha256_file, to_hex};
use crate::files::{FileAccess, apply_permissions, persist_over};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

/// A file that could not be written or removed, and why.
#[derive(Debug, thiserror::Error)]
#[error("{path}: {reason}")]
pub struct WriteError {
    pub path: PathBuf,
    pub reason: String,
}

impl WriteError {
    pub(super) fn at(path: &Path, reason: impl std::fmt::Display) -> Self {
        WriteError {
            path: path.to_path_buf(),
            reason: format!("{reason:#}"),
        }
    }
}

/// How big a file will be and what it will hold, as far as its source says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub size: u64,
    pub sha256: String,
}

/// Reads what `source` will put in place. A split file states both in its manifest.
pub fn identity_of(source: &StoredSource) -> Result<Identity, WriteError> {
    match source {
        StoredSource::Copy(path) => Ok(Identity {
            size: fs::metadata(path)
                .map_err(|err| WriteError::at(path, err))?
                .len(),
            sha256: sha256_file(path).map_err(|err| WriteError::at(path, err))?,
        }),
        StoredSource::Parts { manifest, .. } => Ok(Identity {
            size: manifest.total_size,
            sha256: manifest.full_sha256.clone(),
        }),
        StoredSource::Bytes(bytes) => Ok(Identity {
            size: bytes.len() as u64,
            sha256: to_hex(&Sha256::digest(bytes)),
        }),
    }
}

/// True when `path` is a file that already holds exactly `identity`.
pub fn holds_exactly(path: &Path, identity: &Identity) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == identity.size)
        && sha256_file(path).is_ok_and(|sha256| sha256 == identity.sha256)
}

/// The SHA-256 of the file at `path`, or `None` when there is no such file.
pub fn content_hash(path: &Path) -> Result<Option<String>, WriteError> {
    match File::open(path) {
        Ok(file) => hash_reader(BufReader::new(file))
            .map(Some)
            .map_err(|err| WriteError::at(path, err)),
        Err(err) if is_absent(&err) => Ok(None),
        Err(err) => Err(WriteError::at(path, err)),
    }
}

/// No such file: it is not there, or something that is not a folder stands in its way.
fn is_absent(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

pub fn hash_reader(mut reader: impl Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(to_hex(&hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
    }
}

/// Writes `source` to a new file beside `target`, then renames it over `target`: a reader, or
/// a crash, sees the old file or the new one, never half of each. Permissions of an existing
/// `target` carry over.
pub fn put_in_place(target: &Path, source: &StoredSource) -> Result<(), WriteError> {
    write_beside(target, |file, temp_path| match source {
        StoredSource::Copy(from) => {
            let mut reader =
                File::open(from).map_err(|err| WriteError::at(from, err))?;
            io::copy(&mut reader, file)
                .map(drop)
                .map_err(|err| WriteError::at(from, err))
        }
        StoredSource::Bytes(bytes) => file
            .write_all(bytes)
            .map_err(|err| WriteError::at(temp_path, err)),
        StoredSource::Parts {
            manifest,
            parts_dir,
        } => reassemble_into_file(manifest, parts_dir, temp_path)
            .map_err(|err| WriteError::at(parts_dir, err)),
    })
}

/// [`put_in_place`] for content that is read from a stream, such as a zip entry.
pub fn put_reader_in_place(
    target: &Path,
    reader: &mut impl Read,
) -> Result<(), WriteError> {
    write_beside(target, |file, temp_path| {
        io::copy(reader, file)
            .map(drop)
            .map_err(|err| WriteError::at(temp_path, err))
    })
}

fn write_beside(
    target: &Path,
    fill: impl FnOnce(&mut File, &Path) -> Result<(), WriteError>,
) -> Result<(), WriteError> {
    let folder = target
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .ok_or_else(|| WriteError::at(target, "it has no folder"))?;
    fs::create_dir_all(folder).map_err(|err| WriteError::at(folder, err))?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("restored");
    let mut temp = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".sgm_restore_tmp")
        .tempfile_in(folder)
        .map_err(|err| WriteError::at(folder, err))?;
    apply_permissions(temp.path(), target, FileAccess::KeepExisting)
        .map_err(|err| WriteError::at(target, err))?;
    let temp_path = temp.path().to_path_buf();
    fill(temp.as_file_mut(), &temp_path)?;
    flush_to_disk(temp.as_file());
    persist_over(temp, target).map_err(|err| WriteError::at(target, err))
}

/// Best effort: some file systems do not support it, and the rename still holds.
fn flush_to_disk(file: &File) {
    let _ = file.sync_all();
}

/// Removes `path`. A file that is already gone is what was wanted.
pub fn remove_file(path: &Path) -> Result<(), WriteError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(WriteError::at(path, err)),
    }
}

/// Removes the folders that became empty because their files were taken away, up to (not
/// including) `root`. Folders a game made empty itself are left as they were.
pub fn remove_emptied_folders(root: &Path, removed_files: &[PathBuf]) {
    for file in removed_files {
        let mut folder = file.parent();
        while let Some(current) = folder {
            if current == root || !current.starts_with(root) {
                break;
            }
            if fs::remove_dir(current).is_err() {
                break; // not empty, or already gone
            }
            folder = current.parent();
        }
    }
}

/// Deletes what a crash left beside `target`: half-written copies of it.
pub fn forget_half_written_copies(target: &Path) {
    let (Some(folder), Some(name)) = (
        target.parent(),
        target.file_name().and_then(|name| name.to_str()),
    ) else {
        return;
    };
    let prefix = format!(".{name}.");
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let leftover = entry.file_name();
        let leftover = leftover.to_string_lossy();
        if leftover.starts_with(&prefix) && leftover.ends_with(".sgm_restore_tmp") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn a_file_is_replaced_whole_and_nothing_is_left_beside_it() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("deep/er/slot.sav");

        put_in_place(&target, &StoredSource::Bytes(b"one".to_vec())).unwrap();
        put_in_place(&target, &StoredSource::Bytes(b"two".to_vec())).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"two");
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn the_permissions_of_the_file_it_replaces_are_kept() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("slot.sav");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();

        put_in_place(&target, &StoredSource::Bytes(b"new".to_vec())).unwrap();

        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    #[test]
    fn a_failing_source_leaves_the_file_and_the_folder_as_they_were() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("slot.sav");
        fs::write(&target, "old").unwrap();

        let result =
            put_in_place(&target, &StoredSource::Copy(tmp.path().join("missing.sav")));

        assert!(result.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn what_a_file_holds_is_told_by_size_and_content() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("slot.sav");
        fs::write(&path, "same").unwrap();
        let same = identity_of(&StoredSource::Bytes(b"same".to_vec())).unwrap();
        let other = identity_of(&StoredSource::Bytes(b"diff".to_vec())).unwrap();

        assert!(holds_exactly(&path, &same));
        assert!(!holds_exactly(&path, &other));
        assert_eq!(content_hash(&path).unwrap(), Some(same.sha256));
        assert_eq!(content_hash(&tmp.path().join("none")).unwrap(), None);
    }

    #[test]
    fn folders_emptied_by_a_removal_go_but_the_root_and_busy_folders_stay() {
        let tmp = TempDir::new().unwrap();
        let (a, b) = (tmp.path().join("x/y/a.sav"), tmp.path().join("x/b.sav"));
        fs::create_dir_all(a.parent().unwrap()).unwrap();
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        fs::remove_file(&a).unwrap();

        remove_emptied_folders(tmp.path(), &[a]);

        assert!(!tmp.path().join("x/y").exists());
        assert!(tmp.path().join("x/b.sav").exists());
    }
}
