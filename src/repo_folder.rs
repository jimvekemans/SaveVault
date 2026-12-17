//! Which folders SaveVault may keep its repository in.
//!
//! SaveVault adds everything it finds in its repository folder with `git add -f` (so a file
//! git ignores, such as `.env`, goes in too), puts the folder back to the last snapshot
//! when a pass opens, cleans what is not tracked, and uploads the result. In a folder that is
//! somebody's own git project that would commit and upload their secrets and wipe their
//! uncommitted work. So a folder that is a git repository SaveVault did not make is refused,
//! and nothing in it is ever touched. The same goes for a folder with files of somebody's in
//! it and no repository (picture `~/Documents`): SaveVault would start one and add them all.
//! An empty folder, one that does not exist yet and one that holds only what SaveVault itself
//! writes are fine: SaveVault makes the repository there. A `.git` git cannot read is
//! reported, not repaired and not mistaken for a repository around it.
//!
//! SaveVault's own repositories carry `savevault.repository = true` in their git config.
//! Older versions wrote no marker, so a repository is also recognised by what it holds:
//! SaveVault's catalog file in the newest snapshot, or a commit SaveVault wrote (every one
//! ends in a `Machine:` line, or is made with SaveVault's own git identity). A recognised
//! repository is marked at once.

use crate::git_ops::{git_base, git_ok, git_out, run_git_checked};
use crate::sync_engine::REPO_METADATA_FILE;
use std::path::{Path, PathBuf};

/// The git setting that says SaveVault made this repository.
pub const MARKER_KEY: &str = "savevault.repository";

/// The git identity SaveVault gives a repository that has none of its own.
const OWN_IDENTITY_NAME: &str = "SaveVault";
const OWN_IDENTITY_EMAIL: &str = "savevault@localhost";

/// What a repository folder holds, as far as SaveVault is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoFolder {
    /// No git repository there and nothing in the folder that is not SaveVault's (it is new,
    /// empty, or holds only files SaveVault writes): SaveVault makes one.
    NoRepository,
    /// A repository SaveVault made: marked, or recognised by what it holds.
    Own,
    /// A git repository SaveVault did not make.
    Foreign,
    /// No git repository, but files of somebody's own: SaveVault would start one and commit
    /// and upload them all.
    HoldsOtherFiles,
    /// A `.git` that git cannot read.
    Damaged,
}

impl RepoFolder {
    /// True when SaveVault may work in the folder.
    pub fn is_usable(self) -> bool {
        matches!(self, RepoFolder::NoRepository | RepoFolder::Own)
    }
}

/// Why a folder cannot be SaveVault's repository.
#[derive(Debug, thiserror::Error)]
pub enum RepoFolderError {
    #[error(
        "{} is a git repository that SaveVault did not create, so SaveVault will not use it: it would commit every file there (even ones git ignores, such as .env files), upload them and put the folder back to the last snapshot. Nothing in it was changed. Choose an empty or new folder for the repository in Settings > Cloud (or `local_repo_path` in the settings file).",
        .path.display()
    )]
    NotSaveVaults { path: PathBuf },
    #[error(
        "{} has files in it that SaveVault did not put there (for example {example}) and no git repository, so SaveVault will not use it: it would add every file there to the backups and upload them. Nothing in it was changed. Choose an empty or new folder for the repository in Settings > Cloud (or `local_repo_path` in the settings file).",
        .path.display()
    )]
    HoldsOtherFiles { path: PathBuf, example: String },
    #[error(
        "The git data of {} (its .git folder) is damaged or cannot be read, so SaveVault will not use that folder: it cannot tell it from the repository around it. Nothing in it was changed. If it is SaveVault's repository, move the folder away and SaveVault starts a new one from the cloud copy, or choose another folder in Settings > Cloud.",
        .path.display()
    )]
    Damaged { path: PathBuf },
}

/// Tells which kind of folder `path` is. Reads only.
pub fn classify(path: &Path) -> RepoFolder {
    if std::fs::symlink_metadata(path.join(".git")).is_err() {
        return match first_foreign_entry(path) {
            Some(_) => RepoFolder::HoldsOtherFiles,
            None => RepoFolder::NoRepository,
        };
    }
    // Asked about this folder's own `.git` only (see `git_base`): a damaged one does not
    // answer with the repository around it.
    if !git_ok(path, &["rev-parse", "--git-dir"]) {
        return RepoFolder::Damaged;
    }
    if is_marked(path) || recognised(path) {
        RepoFolder::Own
    } else {
        RepoFolder::Foreign
    }
}

/// What SaveVault writes at the top of a repository folder before the first snapshot of a
/// new repository exists (the attributes file) or outside of git (the catalog files).
const OWN_TOP_LEVEL_FILES: [&str; 2] = ["sgm_repo_metadata.json", "sgm_history.json"];

/// The first thing in a folder without git that SaveVault did not put there.
fn first_foreign_entry(path: &Path) -> Option<String> {
    let entries = std::fs::read_dir(path).ok()?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| !is_own_top_level_file(&entry.path()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.into_iter().next()
}

fn is_own_top_level_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    match name {
        Some(".gitattributes") => std::fs::read_to_string(path)
            .is_ok_and(|text| crate::git_ops::is_savevault_gitattributes(&text)),
        Some(name) => OWN_TOP_LEVEL_FILES.contains(&name) && path.is_file(),
        None => false,
    }
}

fn is_marked(path: &Path) -> bool {
    git_out(path, &["config", "--local", "--get", MARKER_KEY]).as_deref()
        == Some("true")
}

/// A repository an older version made: it holds SaveVault's catalog, SaveVault wrote some of
/// its history, it carries the identity or the attributes file SaveVault gives a repository
/// it starts, or it is one that never got a snapshot.
fn recognised(path: &Path) -> bool {
    let newest_snapshot_has_catalog = git_ok(
        path,
        &["cat-file", "-e", &format!("HEAD:{REPO_METADATA_FILE}")],
    );
    newest_snapshot_has_catalog
        || has_savevault_identity(path)
        || has_savevault_attributes(path)
        || savevault_wrote_history(path)
        || is_unused(path)
}

/// Repositories SaveVault starts get this git identity when none is set, so commits never
/// fail on a fresh system.
fn has_savevault_identity(path: &Path) -> bool {
    let local = |key: &str| git_out(path, &["config", "--local", "--get", key]);
    local("user.name").as_deref() == Some(OWN_IDENTITY_NAME)
        || local("user.email").as_deref() == Some(OWN_IDENTITY_EMAIL)
}

/// Every repository SaveVault starts has this file at its root, written before the first
/// snapshot; nobody else has a reason to write exactly this.
fn has_savevault_attributes(path: &Path) -> bool {
    std::fs::read_to_string(path.join(".gitattributes"))
        .is_ok_and(|text| crate::git_ops::is_savevault_gitattributes(&text))
}

/// True when a commit reachable from `HEAD` ends in SaveVault's `Machine:` line or was made
/// with the identity SaveVault gives a repository that has none.
fn savevault_wrote_history(path: &Path) -> bool {
    let found = |filter: &str| {
        git_out(path, &["log", "-1", "--format=%H", filter, "HEAD"])
            .is_some_and(|hash| !hash.is_empty())
    };
    found("--grep=^Machine: ") || found(&format!("--author={OWN_IDENTITY_EMAIL}"))
}

/// A repository without a commit that holds no file of anyone's: nothing there to protect.
fn is_unused(path: &Path) -> bool {
    let has_commit = git_ok(path, &["rev-parse", "--verify", "-q", "HEAD"]);
    !has_commit
        && std::fs::read_dir(path).is_ok_and(|entries| {
            entries.flatten().all(|entry| {
                matches!(entry.file_name().to_str(), Some(".git" | ".gitattributes"))
            })
        })
}

/// Says whether SaveVault may use the folder, without changing anything.
pub fn check_folder(path: &Path) -> Result<RepoFolder, RepoFolderError> {
    let path_buf = path.to_path_buf();
    match classify(path) {
        RepoFolder::Foreign => Err(RepoFolderError::NotSaveVaults { path: path_buf }),
        RepoFolder::Damaged => Err(RepoFolderError::Damaged { path: path_buf }),
        RepoFolder::HoldsOtherFiles => Err(RepoFolderError::HoldsOtherFiles {
            example: first_foreign_entry(path).unwrap_or_default(),
            path: path_buf,
        }),
        usable => Ok(usable),
    }
}

/// Lets SaveVault work in the folder, or says why not. A recognised older repository is
/// marked on the way (a folder that cannot be written to is no reason to refuse it).
pub fn ensure_savevault_repository(path: &Path) -> Result<(), RepoFolderError> {
    if check_folder(path)? == RepoFolder::Own && !is_marked(path) {
        let _ = mark_as_savevaults(path);
    }
    Ok(())
}

/// Records that SaveVault made the repository at `path`.
pub fn mark_as_savevaults(path: &Path) -> anyhow::Result<()> {
    let mut mark = git_base(path);
    mark.args(["config", "--local", MARKER_KEY, "true"]);
    run_git_checked(mark, "config savevault.repository").map(|_| ())
}
