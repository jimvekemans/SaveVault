//! What a save folder should hold according to a stored copy: the repository (where large
//! files are split into parts) or a folder of loose files.
//!
//! The one walk that says which files a restore brings back, so what is restored, what a
//! preview announces and what may be deleted all agree.

use crate::chunker::{
    ChunkManifest, is_chunk_part_file_name, is_manifest_file_name, normalize_rel_path,
    validate_manifest_file_name,
};
use crate::git_ops::{PROFILES_DIR, ROOTS_DIR, SNAPSHOT_META_FILE};
use crate::models::SaveRoot;
use crate::pattern::PathFilter;
use crate::sync_engine::REPO_METADATA_FILE;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Debug, thiserror::Error)]
pub enum StoredError {
    #[error(
        "{path} cannot be read ({reason}), so SaveVault cannot tell what the saves should hold"
    )]
    Unreadable { path: PathBuf, reason: String },
    #[error("The description of a split file, {path}, is damaged: {reason}")]
    DamagedManifest { path: PathBuf, reason: String },
}

/// Where the bytes of one file to put in place come from.
#[derive(Debug, Clone)]
pub enum StoredSource {
    /// A file as it is.
    Copy(PathBuf),
    /// A large file the repository holds as verified parts.
    Parts {
        manifest: ChunkManifest,
        parts_dir: PathBuf,
    },
    /// Content already in memory.
    Bytes(Vec<u8>),
}

/// One file of a stored copy.
#[derive(Debug, Clone)]
pub struct StoredFile {
    /// Path below the save root, under the file's original name.
    pub rel: PathBuf,
    pub source: StoredSource,
}

/// What happens to live files that the stored copy does not have.
#[derive(Debug, Clone)]
pub enum Leftovers {
    /// Make the folder equal to the copy: such files are removed, if a backup holds them.
    Remove,
    /// Only those the filter accepts are removed: the others are not part of what the copy
    /// speaks for.
    RemoveIfAccepted(PathFilter),
    /// Leave them be.
    Keep,
}

/// What one save root of a game should hold afterwards.
#[derive(Debug, Clone)]
pub struct RootContent {
    pub root: SaveRoot,
    pub files: Vec<StoredFile>,
    pub leftovers: Leftovers,
}

impl RootContent {
    /// The repository folder of a profile, restored into `root`.
    pub fn from_repository(
        root: &SaveRoot,
        folder: &Path,
        filter: &PathFilter,
        leftovers: Leftovers,
    ) -> Result<Self, StoredError> {
        Ok(RootContent {
            root: root.clone(),
            files: gather_stored_files(folder, filter)?,
            leftovers,
        })
    }

    /// A folder of loose files (an extracted archive, a shared folder), every file as it is.
    pub fn from_loose_files(
        root: &SaveRoot,
        folder: &Path,
        leftovers: Leftovers,
    ) -> Result<Self, StoredError> {
        Ok(RootContent {
            root: root.clone(),
            files: gather_loose_files(folder)?,
            leftovers,
        })
    }

    /// A root with no files at all: a fresh profile starts from nothing.
    pub fn empty(root: &SaveRoot, leftovers: Leftovers) -> Self {
        RootContent {
            root: root.clone(),
            files: Vec::new(),
            leftovers,
        }
    }
}

/// Folders and files at the top of a repository game folder that are SaveVault's own.
fn is_reserved_name(name: &str) -> bool {
    name == PROFILES_DIR || name == ROOTS_DIR || name == SNAPSHOT_META_FILE
}

/// File names the repository keeps for its own sake. A restore never brings them back, so a
/// live file of that name is not something a restore may remove either.
pub fn is_never_restored(file_name: &str) -> bool {
    file_name == ".gitattributes"
        || file_name == ".gitkeep"
        || file_name == REPO_METADATA_FILE
        || is_chunk_part_file_name(file_name)
}

fn unreadable(err: &walkdir::Error, folder: &Path) -> StoredError {
    StoredError::Unreadable {
        path: err.path().unwrap_or(folder).to_path_buf(),
        reason: err
            .io_error()
            .map(crate::live_files::plain_reason)
            .unwrap_or_else(|| err.to_string()),
    }
}

fn read_manifest(path: &Path) -> Result<ChunkManifest, StoredError> {
    let damaged = |reason: String| StoredError::DamagedManifest {
        path: path.to_path_buf(),
        reason,
    };
    let raw = fs::read_to_string(path).map_err(|err| damaged(err.to_string()))?;
    let manifest: ChunkManifest =
        serde_json::from_str(&raw).map_err(|err| damaged(err.to_string()))?;
    validate_manifest_file_name(&manifest.original_file_name)
        .map_err(|err| damaged(format!("{err:#}")))?;
    Ok(manifest)
}

/// The files of a repository folder that `filter` accepts, under the names they had live.
///
/// SaveVault's own bookkeeping (other profiles, extra roots, snapshot description, the
/// repository catalog) is left out, parts of split files are joined behind their manifest, and
/// a folder or manifest that cannot be read is an error: it must not read as "no files".
pub fn gather_stored_files(
    folder: &Path,
    filter: &PathFilter,
) -> Result<Vec<StoredFile>, StoredError> {
    let mut files = Vec::new();
    let entries = WalkDir::new(folder).into_iter().filter_entry(|entry| {
        let name = entry.file_name().to_str().unwrap_or("");
        name != ".git" && !(entry.depth() == 1 && is_reserved_name(name))
    });
    for entry in entries {
        let entry = entry.map_err(|err| unreadable(&err, folder))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_str().unwrap_or("");
        if is_never_restored(name) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(folder) else {
            continue;
        };
        if let Some(file) = stored_file_at(entry.path(), rel, filter)? {
            files.push(file);
        }
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(files)
}

fn stored_file_at(
    path: &Path,
    rel: &Path,
    filter: &PathFilter,
) -> Result<Option<StoredFile>, StoredError> {
    let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !is_manifest_file_name(name) {
        return Ok(filter
            .accepts(&normalize_rel_path(rel))
            .then(|| StoredFile {
                rel: rel.to_path_buf(),
                source: StoredSource::Copy(path.to_path_buf()),
            }));
    }
    let manifest = read_manifest(path)?;
    let original = rel.with_file_name(&manifest.original_file_name);
    if !filter.accepts(&normalize_rel_path(&original)) {
        return Ok(None);
    }
    Ok(Some(StoredFile {
        rel: original,
        source: StoredSource::Parts {
            manifest,
            parts_dir: path.parent().unwrap_or(path).to_path_buf(),
        },
    }))
}

/// Every file of a folder as it is: no filter, no interpretation. For what comes from outside
/// SaveVault, such as an unpacked archive.
pub fn gather_loose_files(folder: &Path) -> Result<Vec<StoredFile>, StoredError> {
    let mut files = Vec::new();
    for entry in WalkDir::new(folder).into_iter() {
        let entry = entry.map_err(|err| unreadable(&err, folder))?;
        if !entry.file_type().is_file() {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(folder) {
            files.push(StoredFile {
                rel: rel.to_path_buf(),
                source: StoredSource::Copy(entry.path().to_path_buf()),
            });
        }
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunker::{LargeFilePolicy, Oversized, copy_or_split_file};
    use tempfile::TempDir;

    fn everything() -> PathFilter {
        PathFilter::new::<&str, &str>(&[], &[])
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn names(files: &[StoredFile]) -> Vec<String> {
        files.iter().map(|f| normalize_rel_path(&f.rel)).collect()
    }

    #[test]
    fn the_repository_bookkeeping_is_not_part_of_the_saves() {
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("slot.sav"), "1");
        write(&tmp.path().join("sub/slot2.sav"), "2");
        write(&tmp.path().join(".gitkeep"), "");
        write(&tmp.path().join(".gitattributes"), "* -text\n");
        write(&tmp.path().join(PROFILES_DIR).join("alt/slot.sav"), "alt");
        write(&tmp.path().join(ROOTS_DIR).join("config/a.ini"), "a");
        write(&tmp.path().join(SNAPSHOT_META_FILE), "{}");

        let files = gather_stored_files(tmp.path(), &everything()).unwrap();

        assert_eq!(names(&files), ["slot.sav", "sub/slot2.sav"]);
    }

    #[test]
    fn a_split_file_is_found_under_its_original_name() {
        let tmp = TempDir::new().unwrap();
        let source = tmp.path().join("big.sav");
        fs::write(&source, vec![7u8; 5000]).unwrap();
        let stored = tmp.path().join("stored");
        copy_or_split_file(
            &source,
            &stored.join("sub"),
            "big.sav",
            LargeFilePolicy {
                threshold_bytes: 1024,
                chunk_size_bytes: 1024,
                oversized: Oversized::Split,
            },
        )
        .unwrap();

        let files = gather_stored_files(&stored, &everything()).unwrap();

        assert_eq!(names(&files), ["sub/big.sav"]);
        assert!(matches!(files[0].source, StoredSource::Parts { .. }));
    }

    #[test]
    fn a_filter_decides_which_stored_files_count() {
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("slot.sav"), "1");
        write(&tmp.path().join("video.ini"), "v");
        let filter = PathFilter::new(&[] as &[&str], &["video.ini"]);

        let files = gather_stored_files(tmp.path(), &filter).unwrap();

        assert_eq!(names(&files), ["slot.sav"]);
    }

    #[test]
    fn a_damaged_or_hostile_manifest_is_an_error_not_a_missing_file() {
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("a.sav.sgm_manifest.json"), "{ not json");
        let broken = gather_stored_files(tmp.path(), &everything());
        assert!(matches!(broken, Err(StoredError::DamagedManifest { .. })));

        fs::write(
            tmp.path().join("a.sav.sgm_manifest.json"),
            r#"{"original_file_name":"../evil.sav","total_size":1,"full_sha256":"00","chunk_size":1,"chunks":[]}"#,
        )
        .unwrap();
        let hostile = gather_stored_files(tmp.path(), &everything());
        assert!(matches!(hostile, Err(StoredError::DamagedManifest { .. })));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_listed_is_an_error_not_an_empty_copy() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("locked/slot.sav"), "1");
        let locked = tmp.path().join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let enforced = fs::read_dir(&locked).is_err();

        let result = gather_stored_files(tmp.path(), &everything());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        if enforced {
            assert!(matches!(result, Err(StoredError::Unreadable { .. })));
        }
    }

    #[test]
    fn loose_files_are_taken_as_they_are() {
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("a.sav"), "1");
        write(&tmp.path().join("sub/.gitkeep"), "");
        write(&tmp.path().join("Thumbs.db"), "t");

        let files = gather_loose_files(tmp.path()).unwrap();

        assert_eq!(names(&files), ["Thumbs.db", "a.sav", "sub/.gitkeep"]);
    }
}
