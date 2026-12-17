//! The branch moves in one step.
//!
//! Merging the cloud's saves, switching to a history another PC compacted, and rewriting the
//! history here (compaction, deleting a snapshot, purging a game) all end in a new tip. Done
//! with git's own multi-step commands, a stop between two of them leaves the repository half
//! way: a merge that records the cloud's commit without its files, a branch on the rewritten
//! history without the marker that says so, a branch on the cloud's history without the saves
//! this PC had not uploaded. The next pass then saves that state as the newest one and other
//! PCs download older saves.
//!
//! So the whole new commit, marker included, is built first (objects only, nothing visible);
//! then the branch is moved to it in one compare-and-swap. A stop before that changes nothing.
//! A stop after it leaves only the working folder behind the branch, and the working folder
//! is derived data: [`settle_unfinished_step`] puts it back when the next job opens.

use super::{
    abort_merge, current_branch, ensure_save_attributes, git_base, head_commit,
    reset_working_tree, run_git_checked,
};
use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

/// The commit a branch is moved to.
pub struct NewHead<'a> {
    /// The tree (object id) of the new commit, marker file included.
    pub tree: &'a str,
    pub parents: &'a [String],
    pub message: &'a str,
    /// The commit the branch must still point at; `None` when it has no commit yet. The move
    /// fails when the branch is anywhere else (another git moved it in the meantime).
    pub replaces: Option<&'a str>,
}

/// Builds the commit described by `head`, then moves the current branch to it, and puts the
/// working folder in line. Returns the new commit's id.
pub fn publish_head(repo_path: &Path, head: NewHead<'_>) -> Result<String> {
    ensure_save_attributes(repo_path)?;
    let commit = write_commit(repo_path, head.tree, head.parents, head.message)?;
    move_branch(repo_path, &commit, head.replaces)?;
    Ok(commit)
}

/// Writes a commit object. No branch, index or working folder is touched.
pub(super) fn write_commit(
    repo_path: &Path,
    tree: &str,
    parents: &[String],
    message: &str,
) -> Result<String> {
    let mut cmd = git_base(repo_path);
    cmd.arg("commit-tree").arg(tree);
    for parent in parents {
        cmd.arg("-p").arg(parent);
    }
    cmd.arg("-m").arg(message);
    Ok(run_git_checked(cmd, "commit-tree")?.trim().to_string())
}

/// Points the current branch at `new_tip`, but only when it is still at `replaces`, then makes
/// the index and working folder match. The reference moves first and in one write; what
/// follows is repeatable, and [`settle_unfinished_step`] repeats it after a stop.
pub(super) fn move_branch(
    repo_path: &Path,
    new_tip: &str,
    replaces: Option<&str>,
) -> Result<()> {
    ensure_save_attributes(repo_path)?;
    let branch = current_branch(repo_path)?;
    let mut update = git_base(repo_path);
    update
        .args(["update-ref", "-m", "SaveVault: new history tip"])
        .arg(format!("refs/heads/{branch}"))
        .arg(new_tip)
        .arg(replaces.unwrap_or(""));
    run_git_checked(update, "update-ref").map_err(|err| {
        err.context(
            "The saved history changed while it was being updated, so nothing was changed. Run it again.",
        )
    })?;
    reset_working_tree(repo_path)
}

/// One change to a tree: a file put in place, or removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TreeEdit {
    Put {
        path: String,
        mode: String,
        oid: String,
    },
    Remove {
        path: String,
    },
}

impl TreeEdit {
    pub(super) fn path(&self) -> &str {
        match self {
            TreeEdit::Put { path, .. } | TreeEdit::Remove { path } => path,
        }
    }

    /// The line `git update-index --index-info` takes (mode 0 removes the entry).
    fn index_line(&self) -> Vec<u8> {
        let (mode, oid, path) = match self {
            TreeEdit::Put { path, mode, oid } => (mode.as_str(), oid.as_str(), path),
            TreeEdit::Remove { path } => ("0", ZERO_OID, path),
        };
        let mut line = format!("{mode} {oid}\t").into_bytes();
        line.extend_from_slice(path.as_bytes());
        line.push(0);
        line
    }
}

const ZERO_OID: &str = "0000000000000000000000000000000000000000";

/// The tree that `base` (a commit or tree) becomes with `edits` applied. Built in a private
/// index file, so the repository's own index and working folder stay as they are. Paths are
/// exact: a name with `[` in it is that name.
pub(super) fn tree_after(
    repo_path: &Path,
    base: &str,
    edits: &[TreeEdit],
) -> Result<String> {
    let scratch = tempfile::TempDir::new().context("No temporary folder for a tree")?;
    let index = scratch.path().join("index");
    let mut read = git_base(repo_path);
    read.env("GIT_INDEX_FILE", &index).args(["read-tree", base]);
    run_git_checked(read, "read-tree")?;
    if !edits.is_empty() {
        let input: Vec<u8> = edits.iter().flat_map(TreeEdit::index_line).collect();
        feed_index_info(repo_path, &index, input)?;
    }
    let mut write = git_base(repo_path);
    write.env("GIT_INDEX_FILE", &index).arg("write-tree");
    Ok(run_git_checked(write, "write-tree")?.trim().to_string())
}

fn feed_index_info(repo_path: &Path, index: &Path, input: Vec<u8>) -> Result<()> {
    let mut child = git_base(repo_path)
        .env("GIT_INDEX_FILE", index)
        .args(["update-index", "-z", "--index-info"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to run git update-index")?;
    let mut stdin = child
        .stdin
        .take()
        .context("git update-index has no stdin")?;
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output()?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("update-index writer panicked"))?
        .context("Failed to write index entries to git update-index")?;
    if !out.status.success() {
        bail!(
            "git update-index failed: {} {}",
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }
    Ok(())
}

/// What turns the tree of `from` into the tree of `to`, file by file.
pub(super) fn tree_changes(
    repo_path: &Path,
    from: &str,
    to: &str,
) -> Result<Vec<TreeEdit>> {
    let mut diff = git_base(repo_path);
    diff.args(["diff-tree", "-r", "-z", "--no-renames", "--raw", from, to]);
    let raw = run_git_checked(diff, "diff-tree")?;
    let mut parts = raw.split('\0');
    let mut changes = Vec::new();
    while let Some(meta) = parts.next() {
        let Some(path) = parts.next() else { break };
        let fields: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [_, mode, _, oid, status] = fields[..] else {
            continue;
        };
        changes.push(if status.starts_with('D') {
            TreeEdit::Remove {
                path: path.to_string(),
            }
        } else {
            TreeEdit::Put {
                path: path.to_string(),
                mode: mode.to_string(),
                oid: oid.to_string(),
            }
        });
    }
    Ok(changes)
}

/// The tree of a commit.
pub(super) fn tree_of(repo_path: &Path, commit: &str) -> Result<String> {
    let mut cmd = git_base(repo_path);
    cmd.args(["rev-parse", "--verify", &format!("{commit}^{{tree}}")]);
    Ok(run_git_checked(cmd, "rev-parse tree")?.trim().to_string())
}

/// `base` with one file put in place, written to the object store first.
pub(super) fn tree_with_file(
    repo_path: &Path,
    base: &str,
    path: &str,
    content: &[u8],
) -> Result<String> {
    let mut hash = git_base(repo_path);
    hash.args(["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = hash.spawn().context("Failed to run git hash-object")?;
    let mut stdin = child.stdin.take().context("git hash-object has no stdin")?;
    let bytes = content.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&bytes));
    let out = child.wait_with_output()?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("hash-object writer panicked"))?
        .context("Failed to write the file to git hash-object")?;
    if !out.status.success() {
        bail!(
            "git hash-object failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    tree_after(
        repo_path,
        base,
        &[TreeEdit::Put {
            path: path.to_string(),
            mode: "100644".to_string(),
            oid,
        }],
    )
}

/// A name for one rewrite of the history, different for every rewrite on every PC: it tells
/// two PCs that each rewrote the history apart even when both counted the same generation.
pub(super) fn new_rewrite_id(machine: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(machine.as_bytes());
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let digest = hasher.finalize();
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What [`settle_unfinished_step`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnfinishedStep {
    /// The repository was as the last commit says.
    Nothing,
    /// A step was left half done (a merge, or a working folder behind the branch); the
    /// working folder is back at the last commit.
    PutBack,
}

/// Puts the working folder, the index and any merge left in the middle back to the commit the
/// branch points at. Only a caller that holds the job lock may do this (no other SaveVault
/// can be in the middle of a step), and only in a repository the guard accepts: in somebody
/// else's project this would wipe their uncommitted work.
pub fn settle_unfinished_step(
    repo_path: &Path,
    _job_lock: &crate::instance::JobLock,
) -> Result<UnfinishedStep> {
    if !crate::repo_folder::classify(repo_path).is_usable() {
        return Ok(UnfinishedStep::Nothing);
    }
    ensure_save_attributes(repo_path)?;
    if head_commit(repo_path).is_none() {
        return Ok(UnfinishedStep::Nothing);
    }
    if !is_unfinished(repo_path)? {
        return Ok(UnfinishedStep::Nothing);
    }
    if repo_path.join(".git").join("MERGE_HEAD").exists() {
        abort_merge(repo_path);
    }
    reset_working_tree(repo_path)?;
    Ok(UnfinishedStep::PutBack)
}

/// A merge left in the middle, or a working folder or index that is not the branch's tip.
fn is_unfinished(repo_path: &Path) -> Result<bool> {
    if repo_path.join(".git").join("MERGE_HEAD").exists() {
        return Ok(true);
    }
    let mut status = git_base(repo_path);
    status.args(["status", "--porcelain", "--untracked-files=normal"]);
    Ok(!run_git_checked(status, "status")?.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_ops::{commit_all_if_changed, git_out, init_or_open_local_repo};
    use std::fs;

    fn repo_with_two_commits(tmp: &Path) -> (std::path::PathBuf, String, String) {
        let repo = tmp.join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        fs::write(repo.join("a.txt"), b"1").unwrap();
        let first = commit_all_if_changed(&repo, "first").unwrap().unwrap();
        fs::write(repo.join("a.txt"), b"2").unwrap();
        let second = commit_all_if_changed(&repo, "second").unwrap().unwrap();
        (repo, first, second)
    }

    fn lock(tmp: &Path) -> crate::instance::JobLock {
        crate::instance::JobLock::try_acquire_at(&tmp.join("job.lock")).unwrap()
    }

    #[test]
    fn the_branch_moves_only_while_it_still_points_where_the_caller_saw_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, first, second) = repo_with_two_commits(tmp.path());
        let tree = tree_with_file(&repo, &second, "b.txt", b"new").unwrap();
        let publish = |replaces: &str| {
            publish_head(
                &repo,
                NewHead {
                    tree: &tree,
                    parents: std::slice::from_ref(&second),
                    message: "third",
                    replaces: Some(replaces),
                },
            )
        };

        let stale = publish(&first);

        assert!(format!("{:#}", stale.unwrap_err()).contains("nothing was changed"));
        assert_eq!(head_commit(&repo).as_deref(), Some(second.as_str()));
        assert!(
            !repo.join("b.txt").exists(),
            "the working folder did not move either"
        );
        let published = publish(&second).unwrap();
        assert_eq!(head_commit(&repo).as_deref(), Some(published.as_str()));
        assert_eq!(fs::read(repo.join("b.txt")).unwrap(), b"new");
        assert_eq!(fs::read(repo.join("a.txt")).unwrap(), b"2");
        assert_eq!(
            git_out(&repo, &["rev-parse", "HEAD^"]).as_deref(),
            Some(second.as_str())
        );
    }

    #[test]
    fn a_commit_built_but_never_published_changes_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _first, second) = repo_with_two_commits(tmp.path());
        let tree = tree_with_file(&repo, &second, "b.txt", b"new").unwrap();

        write_commit(
            &repo,
            &tree,
            std::slice::from_ref(&second),
            "never published",
        )
        .unwrap();

        assert_eq!(head_commit(&repo).as_deref(), Some(second.as_str()));
        assert!(!repo.join("b.txt").exists());
        assert_eq!(
            git_out(&repo, &["status", "--porcelain"]).as_deref(),
            Some("")
        );
    }

    #[test]
    fn a_working_folder_left_behind_the_branch_is_put_right_when_a_job_opens() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _first, second) = repo_with_two_commits(tmp.path());
        let tree = tree_with_file(&repo, &second, "b.txt", b"new").unwrap();
        let third =
            write_commit(&repo, &tree, std::slice::from_ref(&second), "third").unwrap();
        // The branch moved, and then the process stopped before the folder followed.
        let mut moved = git_base(&repo);
        moved.args(["update-ref", "refs/heads/main", &third]);
        run_git_checked(moved, "update-ref").unwrap();
        assert!(!repo.join("b.txt").exists());

        let job = lock(tmp.path());

        let settled = settle_unfinished_step(&repo, &job).unwrap();

        assert_eq!(settled, UnfinishedStep::PutBack);
        assert_eq!(fs::read(repo.join("b.txt")).unwrap(), b"new");
        assert_eq!(
            git_out(&repo, &["status", "--porcelain"]).as_deref(),
            Some("")
        );
        let again = settle_unfinished_step(&repo, &job).unwrap();
        assert_eq!(again, UnfinishedStep::Nothing);
    }

    #[test]
    fn a_merge_an_older_version_left_in_the_middle_is_ended_when_a_job_opens() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, first, _second) = repo_with_two_commits(tmp.path());
        let mut side = git_base(&repo);
        side.args(["checkout", "-q", "-b", "side", &first]);
        run_git_checked(side, "checkout side").unwrap();
        fs::write(repo.join("b.txt"), b"side").unwrap();
        commit_all_if_changed(&repo, "on the side").unwrap();
        let mut back = git_base(&repo);
        back.args(["checkout", "-q", "main"]);
        run_git_checked(back, "checkout main").unwrap();
        crate::git_ops::start_ours_merge(&repo, "side", Some(&first)).unwrap();
        assert!(repo.join(".git/MERGE_HEAD").exists());

        let settled = settle_unfinished_step(&repo, &lock(tmp.path())).unwrap();

        assert_eq!(settled, UnfinishedStep::PutBack);
        assert!(!repo.join(".git/MERGE_HEAD").exists());
    }
}
