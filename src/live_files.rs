//! The files a save folder holds right now, and every place in it that could not be read.
//!
//! A walk that silently drops what it cannot read makes an unreadable folder look empty, and
//! an empty folder looks like a deletion. Everything that decides to store, replace or delete
//! files works from [`LiveFiles`], so an unreadable place is kept apart from a missing one.

use crate::chunker::normalize_rel_path;
use crate::models::SaveRoot;
use crate::pattern::PathFilter;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// A file or folder under a save root that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadablePath {
    /// Where it is on disk.
    pub path: PathBuf,
    /// Relative to the save root; empty when the root itself cannot be read.
    pub relative: PathBuf,
    /// What the system said, e.g. "Permission denied (os error 13)".
    pub reason: String,
}

impl UnreadablePath {
    /// True when `stored_rel` (a forward-slash path inside the root) is this place or lies
    /// beneath it, so a stored copy of it must be kept.
    pub fn covers(&self, stored_rel: &str) -> bool {
        let unreadable = normalize_rel_path(&self.relative);
        unreadable.is_empty()
            || stored_rel == unreadable
            || stored_rel
                .strip_prefix(&unreadable)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// The backed-up files of one save root, plus the places that were not looked at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveFiles {
    /// Relative paths of the readable files that belong to the backup, sorted.
    pub files: Vec<PathBuf>,
    pub unreadable: Vec<UnreadablePath>,
}

impl LiveFiles {
    /// True when the walk saw everything there is: no place was skipped.
    pub fn is_complete(&self) -> bool {
        self.unreadable.is_empty()
    }
}

/// Folders that only ever hold caches and logs; skipped when the whole save folder is backed up.
fn is_transient_dir_name(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "Cache"
            | "Logs"
            | "ShaderCache"
            | "D3DSCache"
            | "CrashReports"
            | ".gogdl-download-cache"
            | "Demos"
    )
}

/// Lists the files under `root` that `filter` accepts.
///
/// A save folder that does not exist (not installed, drive not plugged in) has no files and
/// nothing unreadable. Any other failure, such as a missing permission or a share that dropped
/// off the network, lands in `unreadable` instead of vanishing from the list.
pub fn gather_live_files(root: &SaveRoot, filter: &PathFilter) -> LiveFiles {
    if root.path.as_os_str().is_empty() {
        return LiveFiles::default();
    }
    match fs::metadata(&root.path) {
        Ok(_) => walk_root(root, filter),
        Err(err) if is_absent(&err) => LiveFiles::default(),
        Err(err) => LiveFiles {
            files: Vec::new(),
            unreadable: vec![unreadable_root(root, &err)],
        },
    }
}

fn is_absent(err: &std::io::Error) -> bool {
    matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

fn unreadable_root(root: &SaveRoot, err: &std::io::Error) -> UnreadablePath {
    UnreadablePath {
        path: root.path.clone(),
        relative: PathBuf::new(),
        reason: plain_reason(err),
    }
}

/// What the system said, without the "(os error 13)" tail: "Permission denied".
pub fn plain_reason(err: &std::io::Error) -> String {
    let text = err.to_string();
    match text.split_once(" (os error") {
        Some((reason, _)) => reason.to_string(),
        None => text,
    }
}

fn walk_root(root: &SaveRoot, filter: &PathFilter) -> LiveFiles {
    let whole_folder = filter.includes_everything();
    let mut live = LiveFiles::default();
    // Symbolic links are followed (a save folder often links to another drive). walkdir
    // refuses to descend into a link that leads back to one of its own parents, so a loop
    // ends the walk of that branch instead of running forever.
    for entry in WalkDir::new(&root.path)
        .follow_links(true)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_str().unwrap_or("");
            if name == ".git" {
                return false;
            }
            // Whole-folder roots skip caches and logs; explicit selections are honoured as-is.
            !(whole_folder
                && e.depth() > 0
                && e.file_type().is_dir()
                && is_transient_dir_name(name))
        })
    {
        match entry {
            Ok(entry) if entry.file_type().is_file() => {
                let Ok(rel) = entry.path().strip_prefix(&root.path) else {
                    continue;
                };
                if filter.accepts(&normalize_rel_path(rel)) {
                    live.files.push(rel.to_path_buf());
                }
            }
            Ok(_) => {}
            Err(err) => {
                if let Some(place) = unreadable_place(root, filter, &err) {
                    live.unreadable.push(place);
                }
            }
        }
    }
    live.files.sort();
    live.unreadable.sort_by(|a, b| a.relative.cmp(&b.relative));
    live
}

/// The place a walk error is about, unless it is not worth reporting: a link that loops back
/// (the walk of that branch ends by design), something that vanished or a link to nothing
/// (there is nothing to save), or a folder the user excluded.
fn unreadable_place(
    root: &SaveRoot,
    filter: &PathFilter,
    err: &walkdir::Error,
) -> Option<UnreadablePath> {
    if err.loop_ancestor().is_some() {
        return None;
    }
    let io_error = err.io_error()?;
    if is_absent(io_error) {
        return None;
    }
    let path = err.path().unwrap_or(&root.path);
    let relative = relative_to(&root.path, path);
    if !relative.as_os_str().is_empty()
        && filter.excludes(&normalize_rel_path(&relative))
    {
        return None;
    }
    Some(UnreadablePath {
        path: path.to_path_buf(),
        relative,
        reason: plain_reason(io_error),
    })
}

fn relative_to(root: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(root)
        .unwrap_or(Path::new(""))
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn root_at(path: &Path) -> SaveRoot {
        SaveRoot {
            path: path.to_path_buf(),
            enabled: true,
            ..Default::default()
        }
    }

    fn everything() -> PathFilter {
        PathFilter::new::<&str, &str>(&[], &[])
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn a_folder_that_does_not_exist_has_no_files_and_nothing_unreadable() {
        let tmp = TempDir::new().unwrap();

        let live =
            gather_live_files(&root_at(&tmp.path().join("missing")), &everything());

        assert_eq!(live, LiveFiles::default());
    }

    #[test]
    fn readable_files_are_listed_in_order_and_cache_folders_are_skipped() {
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("b.sav"), "b");
        write(&tmp.path().join("a/slot.sav"), "a");
        write(&tmp.path().join("Cache/junk.bin"), "junk");

        let live = gather_live_files(&root_at(tmp.path()), &everything());

        assert_eq!(
            live.files,
            vec![PathBuf::from("a/slot.sav"), PathBuf::from("b.sav")]
        );
        assert!(live.is_complete());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_subfolder_is_named_and_the_rest_is_still_listed() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("slot1.sav"), "1");
        write(&tmp.path().join("chars/hero.sav"), "hero");
        let chars = tmp.path().join("chars");
        fs::set_permissions(&chars, fs::Permissions::from_mode(0o000)).unwrap();
        let readable_anyway = fs::read_dir(&chars).is_ok(); // running as root

        let live = gather_live_files(&root_at(tmp.path()), &everything());
        fs::set_permissions(&chars, fs::Permissions::from_mode(0o755)).unwrap();

        if readable_anyway {
            return;
        }
        assert_eq!(live.files, vec![PathBuf::from("slot1.sav")]);
        assert_eq!(live.unreadable.len(), 1);
        assert_eq!(live.unreadable[0].relative, PathBuf::from("chars"));
        assert_eq!(live.unreadable[0].path, chars);
        assert!(!live.unreadable[0].reason.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_the_user_excluded_is_not_reported() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("slot1.sav"), "1");
        write(&tmp.path().join("private/x.sav"), "x");
        let private = tmp.path().join("private");
        fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
        let filter = PathFilter::new(&[] as &[&str], &["private"]);

        let live = gather_live_files(&root_at(tmp.path()), &filter);
        fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(live.is_complete());
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_cannot_be_reached_is_unreadable_not_empty() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("locked/saves/slot1.sav"), "1");
        let locked = tmp.path().join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let reachable_anyway = fs::metadata(locked.join("saves")).is_ok(); // running as root

        let live = gather_live_files(&root_at(&locked.join("saves")), &everything());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        if reachable_anyway {
            return;
        }
        assert!(live.files.is_empty());
        assert_eq!(live.unreadable.len(), 1);
        assert_eq!(live.unreadable[0].relative, PathBuf::new());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_nothing_and_a_link_loop_are_not_unreadable_places() {
        let tmp = TempDir::new().unwrap();
        write(&tmp.path().join("slot1.sav"), "1");
        std::os::unix::fs::symlink(
            tmp.path().join("gone"),
            tmp.path().join("dangling"),
        )
        .unwrap();
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("loop")).unwrap();

        let live = gather_live_files(&root_at(tmp.path()), &everything());

        assert!(live.is_complete(), "{:?}", live.unreadable);
        assert_eq!(live.files, vec![PathBuf::from("slot1.sav")]);
    }

    #[test]
    fn a_stored_copy_is_covered_by_the_place_it_sits_under_and_nothing_else() {
        let chars = UnreadablePath {
            path: PathBuf::from("/saves/chars"),
            relative: PathBuf::from("chars"),
            reason: String::new(),
        };
        let whole_root = UnreadablePath {
            relative: PathBuf::new(),
            ..chars.clone()
        };

        assert!(chars.covers("chars/hero.sav"));
        assert!(chars.covers("chars/deep/x.sav"));
        assert!(!chars.covers("chars2/hero.sav"));
        assert!(!chars.covers("slot1.sav"));
        assert!(whole_root.covers("slot1.sav"));
    }
}
