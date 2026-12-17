//! Thin, defensive wrapper around the `git` command line.
//!
//! The save repository is driven non-interactively: no prompts, no user hooks, no commit
//! signing, no line-ending conversion. Credentials are handed to git through the process
//! environment (never the command line, which other local users can read) and the token is
//! scoped to `github.com` so it can never be sent to another host.

use crate::auth::git_ssh_command_for_key;
use crate::chunker::normalize_rel_path;
use crate::git_program::git_program;
use crate::models::{AuthMethod, CommitInfo, Provider};
use anyhow::{Context, Result, bail};
use base64::Engine;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

mod publish;
pub use publish::{NewHead, UnfinishedStep, publish_head, settle_unfinished_step};
use publish::{
    TreeEdit, move_branch, new_rewrite_id, tree_after, tree_changes, tree_of,
    tree_with_file, write_commit,
};

/// A git commit hash or other revision (`HEAD`, or a short hash typed on the command line).
/// Its own type so it cannot be swapped with a game or profile id, which are plain strings.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Revision(String);

impl Revision {
    pub fn new(rev: impl Into<String>) -> Self {
        Revision(rev.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Revision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Folder (inside a game's repository folder) that holds non-main profiles.
pub const PROFILES_DIR: &str = "@sgm_profiles";
/// Folder (inside a profile folder) that holds roots other than the primary one.
pub const ROOTS_DIR: &str = "@sgm_roots";
/// Per-profile snapshot description (mod fingerprint, root templates).
pub const SNAPSHOT_META_FILE: &str = "@sgm_snapshot.json";

const GITATTRIBUTES_LEGACY: &str = "*.sgm_part.* binary\n*.sav binary\n*.bin binary\n";
/// Save files are opaque: never convert line endings, never diff, never merge.
const GITATTRIBUTES: &str = "* -text -diff -merge\n";
/// True for a root `.gitattributes` that SaveVault wrote, in this or an older version.
pub(crate) fn is_savevault_gitattributes(text: &str) -> bool {
    text == GITATTRIBUTES || text == GITATTRIBUTES_LEGACY
}

/// Same rules, but in `.git/info/attributes`, which outranks every `.gitattributes` in the
/// tree, including the ones that belong to a game's save folder. Also switches off filters
/// (LFS, smudge), keyword expansion, re-encoding and `archive` exclusions that such a file
/// could ask for, so every byte stored is every byte restored.
const SAVE_ATTRIBUTES: &str = "* -text -diff -merge -filter -ident -working-tree-encoding -eol -export-ignore -export-subst\n";
const DEFAULT_HISTORY_LIMIT: usize = 200;

/// Repository-level file recording how many times the history has been compacted.
///
/// Compacting rewrites history, which git would normally answer by merging the old and the new
/// history back together. Every machine compares this number on both sides instead: the side
/// with the higher generation wins the *shape* of the history, and the other side's saves are
/// carried over game by game.
pub const HISTORY_FILE: &str = "sgm_history.json";
/// The remote commit whose content this repository has fully taken in (set after every
/// successful integrate and push). It is the common starting point when the two histories no
/// longer share any commit.
const SYNC_BASE_REF: &str = "refs/savevault/sync-base";
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

#[derive(
    Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize,
)]
pub struct HistoryMarker {
    #[serde(default)]
    pub generation: u64,
    #[serde(default)]
    pub compacted_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub compacted_by: Option<String>,
    /// Snapshots older than this were folded into the first snapshot of the history.
    #[serde(default)]
    pub kept_since: Option<chrono::DateTime<chrono::Utc>>,
    /// Names this rewrite of the history, different for every rewrite on every PC. Two PCs
    /// that each rewrote the history count the same generation; the ids tell them apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_id: Option<String>,
}

impl HistoryMarker {
    /// True when `self` and `other` come from different rewrites of the history, so their
    /// commits cannot be merged the ordinary way. A history that was never rewritten (no id,
    /// generation 0) is the same on every PC.
    pub fn is_other_rewrite(&self, other: &HistoryMarker) -> bool {
        self.generation != other.generation
            || matches!(
                (&self.rewrite_id, &other.rewrite_id),
                (Some(mine), Some(theirs)) if mine != theirs
            )
    }

    /// True when `self` is the rewrite that wins over `other`: the one with the higher
    /// generation, and between rewrites of the same generation the later one, then the one
    /// with the greater id. Both PCs read the same two markers, so both pick the same winner.
    pub fn supersedes(&self, other: &HistoryMarker) -> bool {
        self.is_other_rewrite(other) && self.rank() > other.rank()
    }

    fn rank(&self) -> (u64, Option<chrono::DateTime<chrono::Utc>>, Option<&String>) {
        (self.generation, self.compacted_at, self.rewrite_id.as_ref())
    }
}

/// Reads `sgm_history.json` as of `rev` (defaults to generation 0 when absent).
pub fn read_history_marker(repo_path: &Path, rev: &str) -> HistoryMarker {
    read_file_at(repo_path, rev, Path::new(HISTORY_FILE))
        .and_then(|raw| serde_json::from_slice::<HistoryMarker>(&raw).ok())
        .unwrap_or_default()
}

/// How many times the history at `rev` has been compacted (0 for a repository that never was).
pub fn history_generation(repo_path: &Path, rev: &str) -> u64 {
    read_history_marker(repo_path, rev).generation
}

fn set_sync_base(repo_path: &Path, rev: &str) {
    let _ = git_ok(repo_path, &["update-ref", SYNC_BASE_REF, rev]);
}

fn sync_base(repo_path: &Path) -> Option<String> {
    rev_parse(repo_path, SYNC_BASE_REF)
}

/// Drops everything no branch or reference points at any more and repacks. Only called after a
/// compaction has fully replaced the old history.
pub fn prune_unreachable(repo_path: &Path) {
    if crate::repo_folder::ensure_savevault_repository(repo_path).is_err() {
        return;
    }
    let _ = git_ok(repo_path, &["reflog", "expire", "--expire=now", "--all"]);
    let _ = git_ok(repo_path, &["gc", "--quiet", "--prune=now"]);
}

/// A git command with SaveVault's fixed settings, run by the bundled git when there is one
/// (see `git_program`).
pub(crate) fn git_command() -> Command {
    let mut cmd = git_program().command();
    cmd.args([
        "-c",
        "commit.gpgsign=false",
        "-c",
        "tag.gpgsign=false",
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.safecrlf=false",
        "-c",
        "core.quotepath=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "advice.detachedHead=false",
        // Give up on a stalled HTTPS transfer instead of hanging the job (and its lock) forever.
        "-c",
        "http.lowSpeedLimit=1000",
        "-c",
        "http.lowSpeedTime=60",
        // A snapshot is on disk when git says it is: git's default leaves loose objects to
        // the operating system's cache, so a power cut could lose one the settings name.
        "-c",
        "core.fsync=all",
    ]);
    #[cfg(unix)]
    cmd.args(["-c", "core.hooksPath=/dev/null"]);
    #[cfg(windows)]
    cmd.args(["-c", "core.longpaths=true"]);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    // Nothing may open a dialog or wait on a terminal: an expired token has to fail, not hang
    // the job (and its lock). An empty value also stops git from falling back to
    // `core.askPass` and `SSH_ASKPASS`.
    cmd.env("GIT_ASKPASS", "");
    cmd.env("SSH_ASKPASS", "");
    cmd.env("SSH_ASKPASS_REQUIRE", "never");
    cmd.env("GCM_INTERACTIVE", "never");
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("LC_ALL", "C");
    for inherited in LOCATION_VARIABLES {
        cmd.env_remove(inherited);
    }
    cmd.stdin(Stdio::null());
    cmd
}

/// Variables that would point git at another repository, folder or object store than the
/// one a command names (SaveVault started from a git hook inherits them).
const LOCATION_VARIABLES: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// A git command for the repository in `repo_path`, and only that one.
///
/// Git finds its repository by walking up from the folder until a folder looks like one. A
/// `.git` that is damaged does not look like one, so the walk would reach a repository around
/// it (a dotfiles repository in the home folder, say) and add, reset and push that one. Naming
/// the git folder and the working folder stops the walk: a damaged repository is an error.
pub(crate) fn git_base(repo_path: &Path) -> Command {
    let folder =
        std::path::absolute(repo_path).unwrap_or_else(|_| repo_path.to_path_buf());
    let mut cmd = git_command();
    cmd.arg("--git-dir").arg(folder.join(".git"));
    cmd.arg("--work-tree").arg(&folder);
    cmd.arg("-C").arg(&folder);
    cmd
}

/// Applies credentials to a git command through its environment.
pub fn apply_auth_to_git_command(cmd: &mut Command, auth: &AuthMethod) {
    match auth {
        AuthMethod::ExistingSshKey {
            private_key_path, ..
        }
        | AuthMethod::NewSshKey {
            private_key_path, ..
        } => {
            cmd.env("GIT_SSH_COMMAND", git_ssh_command_for_key(private_key_path));
        }
        AuthMethod::PersonalAccessToken { token, .. } => {
            let trimmed = token.expose().trim();
            if !trimmed.is_empty() {
                let raw = format!("x-access-token:{trimmed}");
                let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
                cmd.env("GIT_CONFIG_COUNT", "1");
                cmd.env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraheader");
                cmd.env(
                    "GIT_CONFIG_VALUE_0",
                    format!("Authorization: Basic {encoded}"),
                );
            }
        }
    }
}

/// Applies credentials for a remote operation, preferring HTTP Basic auth extracted from
/// `custom_remote` (so credentials are never persisted to `.git/config`) before falling back
/// to `auth`.
pub fn apply_remote_auth(
    cmd: &mut Command,
    auth: &AuthMethod,
    custom_remote: Option<&str>,
) {
    if let Some(url) = custom_remote
        && let (_, Some((user, pass))) = crate::config::strip_http_url_credentials(url)
        && let Some(prefix) = crate::config::http_origin_prefix(url)
    {
        let raw = format!("{user}:{pass}");
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
        cmd.env("GIT_CONFIG_COUNT", "1");
        cmd.env("GIT_CONFIG_KEY_0", format!("http.{prefix}.extraheader"));
        cmd.env(
            "GIT_CONFIG_VALUE_0",
            format!("Authorization: Basic {encoded}"),
        );
        return;
    }
    apply_auth_to_git_command(cmd, auth);
}

pub(crate) fn run_git_checked(mut cmd: Command, desc: &str) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("Failed to run git ({desc}). Is git installed?"))?;
    if !out.status.success() {
        let stderr = crate::config::scrub_credentials_in_text(
            &String::from_utf8_lossy(&out.stderr),
        );
        let stdout = crate::config::scrub_credentials_in_text(
            &String::from_utf8_lossy(&out.stdout),
        );
        bail!("git {desc} failed: {} {}", stderr.trim(), stdout.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// How long one call to the remote (fetch, push, a reachability check) may take. The transfer
/// limits in [`git_command`] stop a stalled connection after a minute; this stops everything
/// else (a server that accepts and never answers, a sign-in git cannot ask for).
pub const REMOTE_CALL_DEADLINE: std::time::Duration =
    std::time::Duration::from_secs(15 * 60);

/// Runs a git command that talks to the remote, and stops it after
/// [`REMOTE_CALL_DEADLINE`].
pub fn run_remote_git(cmd: Command, desc: &str) -> Result<String> {
    run_git_with_deadline(cmd, desc, REMOTE_CALL_DEADLINE)
}

/// Runs `cmd`; when it has not finished within `deadline`, kills it and every process it
/// started (git starts a helper for each transfer) and says so. The job and its lock are then
/// free again, and nothing the command had not finished is left half done: git's own writes
/// are atomic.
pub(crate) fn run_git_with_deadline(
    mut cmd: Command,
    desc: &str,
    deadline: std::time::Duration,
) -> Result<String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to run git ({desc}). Is git installed?"))?;
    let read_stdout = drain_in_background(child.stdout.take());
    let read_stderr = drain_in_background(child.stderr.take());

    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= deadline {
            kill_with_helpers(&mut child);
            bail!(
                "git {desc} did not finish within {} and was stopped. The server may be slow or not answering, or want a sign-in that cannot be asked for. Nothing was lost: the snapshots stay on this PC and the next sync tries again.",
                describe_wait(deadline)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    let stdout = read_stdout.join().unwrap_or_default();
    let stderr = read_stderr.join().unwrap_or_default();
    if !status.success() {
        let stderr =
            crate::config::scrub_credentials_in_text(&String::from_utf8_lossy(&stderr));
        let stdout =
            crate::config::scrub_credentials_in_text(&String::from_utf8_lossy(&stdout));
        bail!("git {desc} failed: {} {}", stderr.trim(), stdout.trim());
    }
    Ok(String::from_utf8_lossy(&stdout).to_string())
}

fn describe_wait(wait: std::time::Duration) -> String {
    match wait.as_secs() {
        secs if secs >= 120 => format!("{} minutes", secs / 60),
        1 => "a second".to_string(),
        secs if secs > 1 => format!("{secs} seconds"),
        _ => "a moment".to_string(),
    }
}

/// Reads a child's pipe to the end on its own thread, so a full pipe never stops the child.
fn drain_in_background<R: Read + Send + 'static>(
    pipe: Option<R>,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// Kills `child` and the processes it started. Unix: the whole process group (the child was
/// made its leader). Windows: `taskkill /T` takes the tree.
fn kill_with_helpers(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: plain signal to a process group this function created.
        #[allow(unsafe_code)]
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn git_ok(repo_path: &Path, args: &[&str]) -> bool {
    git_base(repo_path)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub(crate) fn git_out(repo_path: &Path, args: &[&str]) -> Option<String> {
    git_base(repo_path)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Returns true when the git SaveVault uses can be run.
pub fn git_available() -> bool {
    git_program().version().is_some()
}

/// Initializes a local git repository at `repo_path` if needed, configures local identity,
/// writes `.gitattributes`, and optionally sets `remote origin`.
pub fn init_or_open_local_repo(
    repo_path: &Path,
    remote_url: Option<&str>,
) -> Result<()> {
    // Before anything is created or changed: a git project somebody else made is not ours.
    crate::repo_folder::ensure_savevault_repository(repo_path)?;
    fs::create_dir_all(repo_path).with_context(|| {
        format!("Failed to create local repo dir {}", repo_path.display())
    })?;

    if !repo_path.join(".git").exists() {
        let mut init = git_command();
        init.arg("init").arg("-b").arg("main").arg(repo_path);
        if run_git_checked(init, "init -b main").is_err() {
            let mut fallback = git_command();
            fallback.arg("init").arg(repo_path);
            run_git_checked(fallback, "init")?;
        }
        crate::repo_folder::mark_as_savevaults(repo_path)?;
    }

    // Ensure repo-local git author identity exists so commits never fail on fresh systems.
    if git_out(repo_path, &["config", "user.name"]).is_none_or(|s| s.is_empty()) {
        let mut cmd = git_base(repo_path);
        cmd.args(["config", "--local", "user.name", "SaveVault"]);
        run_git_checked(cmd, "config user.name")?;
    }
    if git_out(repo_path, &["config", "user.email"]).is_none_or(|s| s.is_empty()) {
        let mut cmd = git_base(repo_path);
        cmd.args(["config", "--local", "user.email", "savevault@localhost"]);
        run_git_checked(cmd, "config user.email")?;
    }

    let gitattributes_path = repo_path.join(".gitattributes");
    let current = fs::read_to_string(&gitattributes_path).ok();
    if current.is_none() || current.as_deref() == Some(GITATTRIBUTES_LEGACY) {
        crate::files::write_file_atomically(
            &gitattributes_path,
            GITATTRIBUTES.as_bytes(),
            crate::files::FileAccess::KeepExisting,
        )?;
    }
    ensure_save_attributes(repo_path)?;

    if let Some(url) = remote_url {
        let (stored_url, _) = crate::config::strip_http_url_credentials(url);
        // Only Unix can narrow file permissions, so only Unix needs to know.
        #[cfg(unix)]
        let has_non_http_creds = crate::config::url_has_credentials(&stored_url);
        #[cfg(unix)]
        if has_non_http_creds && repo_path.join(".git/config").exists() {
            restrict_git_config_to_owner(repo_path);
        }
        match git_out(repo_path, &["remote", "get-url", "origin"]) {
            Some(current) => {
                if current != stored_url {
                    let mut cmd = git_base(repo_path);
                    cmd.args(["remote", "set-url", "origin", &stored_url]);
                    run_git_checked(cmd, "remote set-url origin")?;
                }
            }
            None => {
                let mut cmd = git_base(repo_path);
                cmd.args(["remote", "add", "origin", &stored_url]);
                run_git_checked(cmd, "remote add origin")?;
            }
        }
        #[cfg(unix)]
        if has_non_http_creds {
            restrict_git_config_to_owner(repo_path);
        }
    }

    Ok(())
}

/// Makes git treat every file in `repo_path` as opaque bytes, for repositories SaveVault
/// created long ago as well as new ones (see [`SAVE_ATTRIBUTES`]). Every function here that
/// reads or writes file content through git calls this first, because a repository is not
/// always opened through [`init_or_open_local_repo`] before it is used.
pub fn ensure_save_attributes(repo_path: &Path) -> Result<()> {
    // Every function that changes the repository starts here, so this is also where a git
    // project that is not SaveVault's is turned away before anything in it is touched.
    crate::repo_folder::ensure_savevault_repository(repo_path)?;
    let git_dir = repo_path.join(".git");
    if !git_dir.is_dir() {
        return Ok(());
    }
    let attributes = git_dir.join("info").join("attributes");
    if fs::read_to_string(&attributes).ok().as_deref() == Some(SAVE_ATTRIBUTES) {
        return Ok(());
    }
    crate::files::write_file_atomically(
        &attributes,
        SAVE_ATTRIBUTES.as_bytes(),
        crate::files::FileAccess::KeepExisting,
    )?;
    Ok(())
}

/// Pathspecs for files that are never save data (launcher bookkeeping, OS thumbnails,
/// SaveVault's own temporary files). Adding with `-f` would otherwise commit them from the
/// repository folder, where a leftover can sit after a crash or a visit with a file browser.
fn never_commit_pathspecs() -> Vec<String> {
    crate::pattern::BUILTIN_EXCLUDES
        .iter()
        .filter(|pattern| pattern.starts_with("**/"))
        .map(|pattern| format!(":(exclude,glob,icase){pattern}"))
        .collect()
}

/// Stages all changes in `repo_path` and creates a commit if anything changed.
///
/// Ignore rules (`.gitignore` in a save folder, a global ignore file, `.git/info/exclude`)
/// are meant for source code: a save file they match must still be backed up, so files are
/// added with `-f`.
pub fn commit_all_if_changed(
    repo_path: &Path,
    message: &str,
) -> Result<Option<String>> {
    ensure_save_attributes(repo_path)?;
    let mut add = git_base(repo_path);
    add.args(["add", "-A", "-f", "--", "."]);
    add.args(never_commit_pathspecs());
    run_git_checked(add, "add -A -f")?;

    let mut status = git_base(repo_path);
    status.args(["status", "--porcelain", "--", "."]);
    status.args(never_commit_pathspecs());
    let status_out = run_git_checked(status, "status --porcelain")?;
    if status_out.trim().is_empty() {
        return Ok(None);
    }

    let mut commit = git_base(repo_path);
    commit.args(["commit", "-q", "-m", message]);
    run_git_checked(commit, "commit")?;

    Ok(head_commit(repo_path))
}

/// Turns a stored path into a pathspec that matches exactly that path. Git reads `save[1].dat`
/// as a pattern that also matches `save1.dat`; a file name is not a pattern. Spec that only
/// carves paths out (`:(exclude)folder`) keeps working, still as a literal folder name.
/// Globs SaveVault means as globs (`never_commit_pathspecs`) never go through here.
pub(crate) fn literal_pathspec(spec: &str) -> String {
    match spec.strip_prefix(":(exclude)") {
        Some(path) => format!(":(exclude,literal){path}"),
        None => format!(":(literal){spec}"),
    }
}

/// True for a pathspec that only removes paths from a selection (`:(exclude)folder`).
fn is_exclude_pathspec(spec: &str) -> bool {
    spec.starts_with(":(exclude") || spec.starts_with(":!") || spec.starts_with(":^")
}

/// Puts `paths` back to how they are in the last commit, removing anything new under them.
/// Used when copying a game's saves into the repository failed part-way, so the half-written
/// folder is not swept into the next snapshot.
///
/// `paths` holds the folders to reset, optionally followed by `:(exclude)` pathspecs that
/// carve parts out of them. Each git command runs once over the whole list: an exclude-only
/// pathspec on its own selects everything else in the repository, so it must never be given
/// to git by itself. When there is no folder in `paths`, nothing is touched.
pub fn discard_uncommitted_under(repo_path: &Path, paths: &[PathBuf]) -> Result<()> {
    ensure_save_attributes(repo_path)?;
    let specs: Vec<String> = paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    let (carve_outs, folders): (Vec<&String>, Vec<&String>) =
        specs.iter().partition(|spec| is_exclude_pathspec(spec));
    if folders.is_empty() {
        return Ok(());
    }

    let tracked: Vec<&String> = if has_head_commit(repo_path) {
        folders
            .iter()
            .copied()
            .filter(|folder| path_exists_at(repo_path, "HEAD", Path::new(folder)))
            .collect()
    } else {
        Vec::new()
    };
    if !tracked.is_empty() {
        let mut restore = git_base(repo_path);
        restore.args(["checkout", "-q", "HEAD", "--"]);
        restore.args(
            tracked
                .iter()
                .chain(carve_outs.iter())
                .map(|spec| literal_pathspec(spec)),
        );
        run_git_checked(restore, "checkout HEAD (discard partial copy)")?;
    }
    let mut clean = git_base(repo_path);
    clean.args(["clean", "-fdqx", "--"]);
    clean.args(
        folders
            .iter()
            .chain(carve_outs.iter())
            .map(|spec| literal_pathspec(spec)),
    );
    run_git_checked(clean, "clean (discard partial copy)")?;
    Ok(())
}

/// Clones `source` into `destination` without checking anything out, so the save
/// attributes are in place before the first file is written.
pub fn clone_without_checkout(source: &Path, destination: &Path) -> Result<()> {
    let mut clone = git_command();
    clone
        .args(["clone", "--quiet", "--no-checkout"])
        .arg(source)
        .arg(destination);
    run_git_checked(clone, "clone")?;
    // SaveVault made this folder, whatever the repository it was cloned from.
    crate::repo_folder::mark_as_savevaults(destination)?;
    ensure_save_attributes(destination)
}

/// Writes the files of `HEAD` into the working folder of a repository made by
/// [`clone_without_checkout`]. A repository without any commit has nothing to write.
pub fn check_out_head(repo_path: &Path) -> Result<()> {
    ensure_save_attributes(repo_path)?;
    if !has_head_commit(repo_path) {
        return Ok(());
    }
    let mut checkout = git_base(repo_path);
    checkout.args(["reset", "-q", "--hard", "HEAD"]);
    run_git_checked(checkout, "checkout HEAD")?;
    Ok(())
}

/// A `.git/index.lock` younger than this may belong to a git command that is still running
/// (git holds it from the start of `add` until the index is written, which takes seconds for a
/// big save folder and minutes at the very most), so it is never removed.
pub const STALE_INDEX_LOCK_AGE: std::time::Duration =
    std::time::Duration::from_secs(10 * 60);

/// What [`clear_stale_index_lock`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexLockCleanup {
    NoLock,
    /// A lock file exists but is recent, so it was left alone.
    LeftAlone,
    /// An old lock file was removed.
    Removed {
        age: std::time::Duration,
    },
}

/// Removes a `.git/index.lock` that a crashed or killed git left behind, which would otherwise
/// make every later backup fail.
///
/// Only the holder of the job lock may do this: every SaveVault window and command that uses
/// the repository takes that lock first, so none of them can own the lock file. Another
/// program's git (an editor, a terminal) could, which is why a file younger than
/// [`STALE_INDEX_LOCK_AGE`] is never touched.
pub fn clear_stale_index_lock(
    repo_path: &Path,
    _job_lock: &crate::instance::JobLock,
) -> Result<IndexLockCleanup> {
    if !crate::repo_folder::classify(repo_path).is_usable() {
        // The lock may belong to the git of whoever owns that project.
        return Ok(IndexLockCleanup::LeftAlone);
    }
    remove_index_lock_older_than(repo_path, STALE_INDEX_LOCK_AGE)
}

fn remove_index_lock_older_than(
    repo_path: &Path,
    min_age: std::time::Duration,
) -> Result<IndexLockCleanup> {
    let lock = repo_path.join(".git").join("index.lock");
    let Ok(meta) = fs::symlink_metadata(&lock) else {
        return Ok(IndexLockCleanup::NoLock);
    };
    // A modification time in the future (clock changes) says nothing about age: keep the file.
    let age = meta.modified().ok().and_then(|modified| {
        std::time::SystemTime::now().duration_since(modified).ok()
    });
    match age {
        Some(age) if meta.is_file() && age >= min_age => {
            fs::remove_file(&lock).with_context(|| {
                format!("Failed to remove the stale lock file {}", lock.display())
            })?;
            Ok(IndexLockCleanup::Removed { age })
        }
        _ => Ok(IndexLockCleanup::LeftAlone),
    }
}

/// Name of the checked-out branch (`main` when the repository has no commits yet), or an error
/// when `HEAD` is detached.
pub fn current_branch(repo_path: &Path) -> Result<String> {
    if let Some(branch) = git_out(repo_path, &["symbolic-ref", "--short", "-q", "HEAD"])
        .filter(|b| !b.is_empty())
    {
        return Ok(branch);
    }
    if has_head_commit(repo_path) {
        bail!(
            "Repository {} is in detached HEAD state; check out a branch (e.g. 'main') before syncing.",
            repo_path.display()
        );
    }
    Ok("main".to_string())
}

fn has_head_commit(repo_path: &Path) -> bool {
    git_ok(repo_path, &["rev-parse", "--verify", "-q", "HEAD"])
}

/// Full hash of `HEAD`, if the repository has any commit.
pub fn head_commit(repo_path: &Path) -> Option<String> {
    git_out(repo_path, &["rev-parse", "--verify", "-q", "HEAD"])
        .filter(|s| !s.is_empty())
}

fn rev_parse(repo_path: &Path, rev: &str) -> Option<String> {
    git_out(
        repo_path,
        &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")],
    )
    .filter(|s| !s.is_empty())
}

/// Resolves a commit hash or revision expression to its full 40-char commit hash.
pub fn resolve_commit(repo_path: &Path, rev: &str) -> Option<String> {
    rev_parse(repo_path, rev)
}

/// Checks whether an `origin` remote is configured on `repo_path`.
pub fn has_origin_remote(repo_path: &Path) -> bool {
    git_ok(repo_path, &["remote", "get-url", "origin"])
}

/// Number of local commits not yet on `origin/<branch>` (0 when there is no remote branch).
pub fn unpushed_commit_count(repo_path: &Path) -> usize {
    let Ok(branch) = current_branch(repo_path) else {
        return 0;
    };
    let remote_ref = format!("origin/{branch}");
    if rev_parse(repo_path, &remote_ref).is_none() {
        return if has_origin_remote(repo_path) && has_head_commit(repo_path) {
            git_out(repo_path, &["rev-list", "--count", "HEAD"])
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        } else {
            0
        };
    }
    git_out(
        repo_path,
        &["rev-list", "--count", &format!("{remote_ref}..HEAD")],
    )
    .and_then(|s| s.parse().ok())
    .unwrap_or(0)
}

/// Pushes the active branch of `repo_path` to `origin` using `auth`.
pub fn push_to_remote(repo_path: &Path, auth: &AuthMethod) -> Result<()> {
    push_to_remote_with_url(repo_path, auth, None)
}

/// Pushes the active branch of `repo_path` to `origin`, passing `custom_remote` HTTP
/// credentials via environment config instead of `.git/config`.
pub fn push_to_remote_with_url(
    repo_path: &Path,
    auth: &AuthMethod,
    custom_remote: Option<&str>,
) -> Result<()> {
    crate::repo_folder::ensure_savevault_repository(repo_path)?;
    if !has_origin_remote(repo_path) {
        bail!(
            "No 'origin' remote is configured for {}",
            repo_path.display()
        );
    }
    if !has_head_commit(repo_path) {
        return Ok(());
    }

    let branch = current_branch(repo_path)?;
    let remote = rev_parse(repo_path, &format!("origin/{branch}"));
    // After compacting here, the remote still holds the old history and has to be replaced.
    // The lease makes that fail if another PC uploaded something this PC has not seen yet.
    let replace_remote = remote.as_deref().is_some_and(|remote_sha| {
        read_history_marker(repo_path, "HEAD")
            .supersedes(&read_history_marker(repo_path, remote_sha))
    });
    let mut cmd = git_base(repo_path);
    apply_remote_auth(&mut cmd, auth, custom_remote);
    cmd.args(["push", "-q", "-u"]);
    if let (true, Some(remote_sha)) = (replace_remote, remote.as_deref()) {
        cmd.arg(format!("--force-with-lease={branch}:{remote_sha}"));
    }
    cmd.args(["origin", &branch]);
    run_remote_git(cmd, "push")?;
    if let Some(head) = head_commit(repo_path) {
        set_sync_base(repo_path, &head);
    }
    if replace_remote {
        // The old history is no longer referenced anywhere here: reclaim the space.
        prune_unreachable(repo_path);
    }
    Ok(())
}

/// True when a push error means the remote has commits we do not have yet.
pub fn is_non_fast_forward_error(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("non-fast-forward")
        || m.contains("fetch first")
        || m.contains("[rejected]")
        || m.contains("stale info")
}

/// Fetches `origin`. Returns true when the remote has the current branch.
pub fn fetch_remote(repo_path: &Path, auth: &AuthMethod) -> Result<bool> {
    fetch_remote_with_url(repo_path, auth, None)
}

/// Fetches `origin`, passing `custom_remote` HTTP credentials via environment config instead of
/// `.git/config`. Returns true when the remote has the current branch.
pub fn fetch_remote_with_url(
    repo_path: &Path,
    auth: &AuthMethod,
    custom_remote: Option<&str>,
) -> Result<bool> {
    crate::repo_folder::ensure_savevault_repository(repo_path)?;
    if !has_origin_remote(repo_path) {
        return Ok(false);
    }
    let mut fetch = git_base(repo_path);
    apply_remote_auth(&mut fetch, auth, custom_remote);
    fetch.args(["fetch", "-q", "--prune", "origin"]);
    run_remote_git(fetch, "fetch origin")?;
    let branch = current_branch(repo_path)?;
    Ok(rev_parse(repo_path, &format!("origin/{branch}")).is_some())
}

/// Writes every snapshot of the current branch to one file, which `git clone` and
/// [`integrate_bundle`] read back.
pub fn write_history_bundle(repo_path: &Path, destination: &Path) -> Result<()> {
    crate::repo_folder::ensure_savevault_repository(repo_path)?;
    let mut bundle = git_base(repo_path);
    bundle
        .args(["bundle", "create", "-q"])
        .arg(destination)
        .arg("HEAD");
    run_git_checked(bundle, "bundle create")?;
    if fs::metadata(destination).map(|m| m.len()).unwrap_or(0) == 0 {
        bail!("git wrote nothing to {}", destination.display());
    }
    Ok(())
}

/// Brings the history in a file made by [`write_history_bundle`] into `repo_path`, the way
/// [`integrate_remote`] brings in the cloud's. The configured remote, and what is known of
/// it, stay as they were: the file is not a place to sync with.
pub fn integrate_bundle(
    repo_path: &Path,
    bundle: &Path,
    machine: &str,
) -> Result<IntegrationOutcome> {
    crate::repo_folder::ensure_savevault_repository(repo_path)?;
    let bundle = std::path::absolute(bundle)
        .with_context(|| format!("Failed to resolve {}", bundle.display()))?;
    let tracking = format!("refs/remotes/origin/{}", current_branch(repo_path)?);
    let known_remote = rev_parse(repo_path, &tracking);
    let known_base = sync_base(repo_path);

    let mut fetch = git_base(repo_path);
    fetch
        .args(["fetch", "-q", "--no-tags"])
        .arg(&bundle)
        .arg(format!("+HEAD:{tracking}"));
    run_git_checked(fetch, "fetch from a backup file").with_context(|| {
        format!("{} is not a SaveVault history backup", bundle.display())
    })?;
    let outcome = integrate_remote(repo_path, machine);

    put_ref(repo_path, &tracking, known_remote.as_deref())?;
    put_ref(repo_path, SYNC_BASE_REF, known_base.as_deref())?;
    outcome
}

/// Points `name` at `commit`, or removes it.
fn put_ref(repo_path: &Path, name: &str, commit: Option<&str>) -> Result<()> {
    let mut update = git_base(repo_path);
    match commit {
        Some(commit) => update.args(["update-ref", name, commit]),
        None if rev_parse(repo_path, name).is_none() => return Ok(()),
        None => update.args(["update-ref", "-d", name]),
    };
    run_git_checked(update, "update-ref").map(|_| ())
}

/// What `integrate_remote` did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum IntegrationKind {
    /// No remote branch, or nothing new on it.
    #[default]
    UpToDate,
    /// Local history is strictly ahead of the remote.
    LocalAhead,
    /// Local history was behind and moved forward to the remote.
    FastForward,
    /// Both sides had new commits; they were combined game by game.
    Merged,
}

/// A game profile both sides changed; the local version was kept in the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitConflict {
    /// Repository path of the profile folder (see [`unit_of_path`]).
    pub unit: String,
    /// Remote commit that holds the other side.
    pub their_commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IntegrationOutcome {
    pub kind: IntegrationKind,
    /// Profile folders whose content now comes from the remote.
    pub updated_units: BTreeSet<String>,
    pub conflicts: Vec<UnitConflict>,
    /// Snapshots of this PC that were copied onto another history (the old id and the new
    /// one), so labels and pins that name them can follow.
    pub remap: BTreeMap<String, String>,
}

/// Maps a repository file path to the profile folder ("unit") it belongs to:
/// `<provider>/<game>`, `<game>`, or either followed by `/@sgm_profiles/<profile>`.
/// Returns `None` for repository-level files.
pub fn unit_of_path(path: &str) -> Option<String> {
    let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    if comps.len() < 2 {
        return None;
    }
    let provider_layout =
        comps.len() >= 3 && Provider::all().iter().any(|p| p.slug() == comps[0]);
    let game_len = if provider_layout { 2 } else { 1 };
    let mut unit = comps[..game_len].join("/");
    if comps.len() > game_len + 2 && comps[game_len] == PROFILES_DIR {
        unit = format!("{unit}/{PROFILES_DIR}/{}", comps[game_len + 1]);
    }
    Some(unit)
}

/// Brings `origin/<branch>` into the local repository after a fetch.
///
/// The working tree only mirrors save folders, so integration is done per game profile
/// rather than per text hunk: a profile changed only by the remote is taken from the remote,
/// one changed only locally stays, and one changed by both is reported as a conflict with the
/// local version kept (the remote version stays reachable in history).
///
/// Every outcome is one new tip published in one step ([`publish_head`]), so a stop halfway
/// leaves the branch where it was or on the finished result, never between.
pub fn integrate_remote(repo_path: &Path, machine: &str) -> Result<IntegrationOutcome> {
    ensure_save_attributes(repo_path)?;
    let branch = current_branch(repo_path)?;
    let remote_ref = format!("origin/{branch}");
    let Some(theirs) = rev_parse(repo_path, &remote_ref) else {
        return Ok(IntegrationOutcome::default());
    };
    let outcome = match head_commit(repo_path) {
        Some(head)
            if head != theirs
                && read_history_marker(repo_path, &head)
                    .is_other_rewrite(&read_history_marker(repo_path, &theirs)) =>
        {
            integrate_across_rewrite(repo_path, machine, &head, &theirs)?
        }
        _ => integrate_shared_history(repo_path, machine)?,
    };
    // Whatever happened, everything the remote had is now part of this repository.
    set_sync_base(repo_path, &theirs);
    Ok(outcome)
}

/// Combines this repository with a remote whose history was rewritten (compacted, a snapshot
/// deleted, a game purged) on one side, or on both.
///
/// The two histories share no commits, so a git merge would glue the old history back on.
/// Instead the content is combined game by game against the last state both sides agreed on,
/// on top of whichever side's rewrite wins (see [`HistoryMarker::supersedes`]).
fn integrate_across_rewrite(
    repo_path: &Path,
    machine: &str,
    head: &str,
    theirs: &str,
) -> Result<IntegrationOutcome> {
    reset_working_tree(repo_path)?;

    let adopt_theirs = read_history_marker(repo_path, theirs)
        .supersedes(&read_history_marker(repo_path, head));
    let branch = current_branch(repo_path)?;
    let base = gather_compaction_base(repo_path, &branch, head, theirs);

    let their_changes = tree_changes(repo_path, &base, theirs)?;
    let our_units = gather_changed_units(repo_path, &base, head)?;

    let plan = prepare_their_change_plan(their_changes, &our_units);
    let sides = IntegrationSides {
        repo_path,
        machine,
        head,
        theirs,
    };
    let conflicts = gather_unit_conflicts(&sides, &plan.conflict_units);

    let (kind, remap) = if adopt_theirs {
        adopt_rewritten_history(&sides, &base, &our_units)?
    } else {
        (snapshot_remote_saves(&sides, &plan)?, BTreeMap::new())
    };
    Ok(IntegrationOutcome {
        kind,
        updated_units: plan.updated_units,
        conflicts,
        remap,
    })
}

fn integrate_shared_history(
    repo_path: &Path,
    machine: &str,
) -> Result<IntegrationOutcome> {
    let branch = current_branch(repo_path)?;
    let remote_ref = format!("origin/{branch}");
    let Some(theirs) = rev_parse(repo_path, &remote_ref) else {
        return Ok(IntegrationOutcome::default());
    };

    let Some(head) = head_commit(repo_path) else {
        // Fresh local repository: adopt the remote history as-is.
        return adopt_remote_history(repo_path, &theirs);
    };

    if head == theirs {
        return Ok(IntegrationOutcome::default());
    }

    // The working tree is derived data; make sure it matches HEAD before moving it.
    reset_working_tree(repo_path)?;

    let base =
        git_out(repo_path, &["merge-base", &head, &theirs]).filter(|s| !s.is_empty());

    if base.as_deref() == Some(theirs.as_str()) {
        return Ok(IntegrationOutcome {
            kind: IntegrationKind::LocalAhead,
            ..Default::default()
        });
    }

    if base.as_deref() == Some(head.as_str()) {
        return fast_forward_to_remote(repo_path, &head, &theirs);
    }

    // Diverged (or unrelated histories): combine per profile folder.
    let sides = IntegrationSides {
        repo_path,
        machine,
        head: &head,
        theirs: &theirs,
    };
    merge_diverged_history(&sides, base)
}

/// This repository's HEAD and the fetched remote commit being integrated into it.
struct IntegrationSides<'a> {
    repo_path: &'a Path,
    machine: &'a str,
    head: &'a str,
    theirs: &'a str,
}

/// How the remote's changes split up against the profile folders this side changed.
#[derive(Default)]
struct TheirChangePlan {
    /// Their changed files in games this side did not touch.
    take: Vec<TreeEdit>,
    updated_units: BTreeSet<String>,
    /// Profile folders both sides changed.
    conflict_units: BTreeSet<String>,
}

fn reset_working_tree(repo_path: &Path) -> Result<()> {
    ensure_save_attributes(repo_path)?;
    let mut reset = git_base(repo_path);
    reset.args(["reset", "-q", "--hard", "HEAD"]);
    run_git_checked(reset, "reset --hard")?;
    let mut clean = git_base(repo_path);
    clean.args(["clean", "-q", "-fd"]);
    run_git_checked(clean, "clean")?;
    Ok(())
}

fn gather_compaction_base(
    repo_path: &Path,
    branch: &str,
    head: &str,
    theirs: &str,
) -> String {
    // The last remote state this repository took in. Repositories that synced before this was
    // recorded fall back to where the remote branch pointed before the fetch.
    sync_base(repo_path)
        .or_else(|| rev_parse(repo_path, &format!("origin/{branch}@{{1}}")))
        .or_else(|| {
            git_out(repo_path, &["merge-base", head, theirs]).filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| EMPTY_TREE.to_string())
}

fn gather_changed_units(
    repo_path: &Path,
    base: &str,
    rev: &str,
) -> Result<BTreeSet<String>> {
    Ok(tree_changes(repo_path, base, rev)?
        .iter()
        .filter_map(|change| unit_of_path(change.path()))
        .collect())
}

fn prepare_their_change_plan(
    their_changes: Vec<TreeEdit>,
    our_units: &BTreeSet<String>,
) -> TheirChangePlan {
    let mut plan = TheirChangePlan::default();
    for change in their_changes {
        let Some(unit) = unit_of_path(change.path()) else {
            continue; // repository-level files are regenerated locally
        };
        if our_units.contains(&unit) {
            plan.conflict_units.insert(unit);
            continue;
        }
        plan.updated_units.insert(unit);
        plan.take.push(change);
    }
    plan
}

/// A profile both sides changed identically is not a conflict.
fn gather_unit_conflicts(
    sides: &IntegrationSides,
    conflict_units: &BTreeSet<String>,
) -> Vec<UnitConflict> {
    let mut conflicts = Vec::new();
    for unit in conflict_units {
        let same = git_base(sides.repo_path)
            .args(["diff", "--quiet", sides.head, sides.theirs, "--"])
            .arg(literal_pathspec(unit))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !same {
            conflicts.push(UnitConflict {
                unit: unit.clone(),
                their_commit: sides.theirs.to_string(),
            });
        }
    }
    conflicts
}

/// Switches to the history the remote's rewrite produced, and puts this PC's own snapshots
/// that the remote has not seen on top of it, one by one with their messages, authors and
/// dates, so their labels survive (the returned map says which new commit holds each).
///
/// A game this PC did not change since the last sync comes from the remote as it is; a game
/// it did change keeps this PC's files (a game both changed is reported as a conflict by the
/// caller, with the cloud's version one commit back). All of it is built first and published
/// in one step: until then the branch is where it was.
fn adopt_rewritten_history(
    sides: &IntegrationSides,
    base: &str,
    our_units: &BTreeSet<String>,
) -> Result<(IntegrationKind, BTreeMap<String, String>)> {
    if our_units.is_empty() {
        move_branch(sides.repo_path, sides.theirs, Some(sides.head))?;
        finish_adopting(sides);
        return Ok((IntegrationKind::FastForward, BTreeMap::new()));
    }
    let (tip, remap) = replay_local_snapshots(sides, base, our_units)?;
    move_branch(sides.repo_path, &tip, Some(sides.head))?;
    finish_adopting(sides);
    Ok((IntegrationKind::Merged, remap))
}

fn finish_adopting(sides: &IntegrationSides) {
    // Move the sync-base ref first so it no longer pins the replaced history during pruning.
    set_sync_base(sides.repo_path, sides.theirs);
    // The old history now hangs off nothing here; its saves live on in the commits above.
    prune_unreachable(sides.repo_path);
}

/// Builds, on top of `theirs`, a copy of every snapshot this PC made since `base` that
/// touched a game in `our_units`, then a last commit when the result still differs from this
/// PC's files in those games. Nothing is published. Returns the new tip and old -> new ids.
fn replay_local_snapshots(
    sides: &IntegrationSides,
    base: &str,
    our_units: &BTreeSet<String>,
) -> Result<(String, BTreeMap<String, String>)> {
    let own_snapshots = if rev_parse(sides.repo_path, base).is_some() {
        read_commits(
            sides.repo_path,
            &[
                "--first-parent",
                "--no-merges",
                &format!("{base}..{}", sides.head),
            ],
        )?
    } else {
        read_commits(
            sides.repo_path,
            &["--first-parent", "--no-merges", sides.head],
        )?
    };
    let mut tip = sides.theirs.to_string();
    let mut tip_tree = tree_of(sides.repo_path, &tip)?;
    let mut remap = BTreeMap::new();
    for snapshot in &own_snapshots {
        let from = snapshot.parents.first().map_or(EMPTY_TREE, String::as_str);
        let edits = own_edits(sides.repo_path, from, &snapshot.hash, our_units)?;
        let tree = tree_after(sides.repo_path, &tip_tree, &edits)?;
        if tree == tip_tree {
            continue;
        }
        tip = recommit_tree(
            sides.repo_path,
            &tree,
            snapshot,
            std::slice::from_ref(&tip),
        )?;
        tip_tree = tree;
        remap.insert(snapshot.hash.clone(), tip.clone());
    }
    let own_files = own_edits(sides.repo_path, sides.theirs, sides.head, our_units)?;
    let final_tree = tree_after(
        sides.repo_path,
        &tree_of(sides.repo_path, sides.theirs)?,
        &own_files,
    )?;
    if final_tree != tip_tree {
        let message = format!(
            "Carry over this PC's saves after the history was rewritten\n\nMachine: {}",
            sides.machine
        );
        tip = write_commit(sides.repo_path, &final_tree, &[tip], &message)?;
    }
    Ok((tip, remap))
}

/// The changes between two trees that fall in the games in `units`.
fn own_edits(
    repo_path: &Path,
    from: &str,
    to: &str,
    units: &BTreeSet<String>,
) -> Result<Vec<TreeEdit>> {
    Ok(tree_changes(repo_path, from, to)?
        .into_iter()
        .filter(|change| {
            unit_of_path(change.path()).is_some_and(|u| units.contains(&u))
        })
        .collect())
}

/// This PC rewrote the history (and the rewrite wins); the remote still has the old history
/// plus something new. The new saves become one ordinary snapshot on top; the next upload
/// replaces the remote history.
fn snapshot_remote_saves(
    sides: &IntegrationSides,
    plan: &TheirChangePlan,
) -> Result<IntegrationKind> {
    if plan.take.is_empty() {
        return Ok(IntegrationKind::LocalAhead);
    }
    let tree = tree_after(sides.repo_path, sides.head, &plan.take)?;
    let message = format!("Combine saves from the cloud\n\nMachine: {}", sides.machine);
    publish_head(
        sides.repo_path,
        NewHead {
            tree: &tree,
            parents: &[sides.head.to_string()],
            message: &message,
            replaces: Some(sides.head),
        },
    )?;
    Ok(IntegrationKind::Merged)
}

fn adopt_remote_history(repo_path: &Path, theirs: &str) -> Result<IntegrationOutcome> {
    move_branch(repo_path, theirs, None)?;
    let mut cmd = git_base(repo_path);
    cmd.args(["ls-tree", "-r", "--name-only", "-z", "HEAD"]);
    let listing = run_git_checked(cmd, "ls-tree")?;
    Ok(IntegrationOutcome {
        kind: IntegrationKind::FastForward,
        updated_units: listing.split('\0').filter_map(unit_of_path).collect(),
        ..Default::default()
    })
}

fn fast_forward_to_remote(
    repo_path: &Path,
    head: &str,
    theirs: &str,
) -> Result<IntegrationOutcome> {
    let changed = tree_changes(repo_path, head, theirs)?;
    move_branch(repo_path, theirs, Some(head))?;
    Ok(IntegrationOutcome {
        kind: IntegrationKind::FastForward,
        updated_units: changed
            .iter()
            .filter_map(|change| unit_of_path(change.path()))
            .collect(),
        ..Default::default()
    })
}

/// Records `theirs` as merged while taking its files for the games this side did not touch:
/// one merge commit, built whole, then published.
fn merge_diverged_history(
    sides: &IntegrationSides,
    base: Option<String>,
) -> Result<IntegrationOutcome> {
    let base_rev = base.unwrap_or_else(|| EMPTY_TREE.to_string());
    let their_changes = tree_changes(sides.repo_path, &base_rev, sides.theirs)?;
    let our_units = gather_changed_units(sides.repo_path, &base_rev, sides.head)?;

    let plan = prepare_their_change_plan(their_changes, &our_units);
    let conflicts = gather_unit_conflicts(sides, &plan.conflict_units);

    let tree = tree_after(sides.repo_path, sides.head, &plan.take)?;
    let message = format!("Combine saves from the cloud\n\nMachine: {}", sides.machine);
    publish_head(
        sides.repo_path,
        NewHead {
            tree: &tree,
            parents: &[sides.head.to_string(), sides.theirs.to_string()],
            message: &message,
            replaces: Some(sides.head),
        },
    )?;
    Ok(IntegrationOutcome {
        kind: IntegrationKind::Merged,
        updated_units: plan.updated_units,
        conflicts,
        ..Default::default()
    })
}

/// The remote URL in `.git/config` holds a token: only this user may read the file. A failure
/// does not stop the sync, but it is reported.
#[cfg(unix)]
fn restrict_git_config_to_owner(repo_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let git_config = repo_path.join(".git/config");
    if let Err(err) =
        fs::set_permissions(&git_config, fs::Permissions::from_mode(0o600))
    {
        tracing::warn!(
            path = %git_config.display(),
            error = %err,
            "Could not restrict .git/config permissions to owner"
        );
    }
}

/// Ends a merge git left in the middle (an older SaveVault stopped between `merge --no-commit`
/// and its commit).
fn abort_merge(repo_path: &Path) {
    if !git_ok(repo_path, &["merge", "--abort"]) {
        let _ = git_ok(repo_path, &["reset", "--hard", "HEAD"]);
    }
}

/// How older versions started a merge and could be stopped in the middle of it. Kept for the
/// test that leaves one half done.
#[cfg(test)]
fn start_ours_merge(repo_path: &Path, theirs: &str, base: Option<&str>) -> Result<()> {
    let mut merge = git_base(repo_path);
    merge.args(["merge", "-q", "-s", "ours", "--no-commit"]);
    if base.is_none() {
        merge.arg("--allow-unrelated-histories");
    }
    merge.arg(theirs);
    run_git_checked(merge, "merge -s ours")?;
    Ok(())
}

/// Fetches `origin` into a repository that only mirrors it (the cache of a repository
/// somebody shared) and makes its branch exactly the remote's, never a merge with what was
/// there: whatever the cache held before is not part of the remote.
pub fn mirror_remote_with_url(
    repo_path: &Path,
    auth: &AuthMethod,
    custom_remote: Option<&str>,
) -> Result<()> {
    if !fetch_remote_with_url(repo_path, auth, custom_remote)? {
        return Ok(());
    }
    let branch = current_branch(repo_path)?;
    let Some(theirs) = rev_parse(repo_path, &format!("origin/{branch}")) else {
        return Ok(());
    };
    move_branch(repo_path, &theirs, head_commit(repo_path).as_deref())
}

/// Fetches and integrates `origin` into `repo_path` (see [`integrate_remote`]).
pub fn pull_from_remote(repo_path: &Path, auth: &AuthMethod) -> Result<()> {
    pull_from_remote_with_url(repo_path, auth, None)
}

/// Fetches and integrates `origin` into `repo_path`, using `custom_remote` HTTP credentials
/// when present.
pub fn pull_from_remote_with_url(
    repo_path: &Path,
    auth: &AuthMethod,
    custom_remote: Option<&str>,
) -> Result<()> {
    if !fetch_remote_with_url(repo_path, auth, custom_remote)? {
        return Ok(());
    }
    integrate_remote(repo_path, "import")?;
    Ok(())
}

fn parse_machine_trailer(body: &str) -> Option<String> {
    body.lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("Machine:"))
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
}

/// Lists recent commits that touched any of `relative_paths`, newest first.
pub fn list_commits_for_paths(
    repo_path: &Path,
    relative_paths: &[PathBuf],
    limit: usize,
) -> Result<Vec<CommitInfo>> {
    if !repo_path.join(".git").exists() || !has_head_commit(repo_path) {
        return Ok(Vec::new());
    }

    let mut log_cmd = git_base(repo_path);
    log_cmd.args([
        "log",
        "--pretty=format:%x1e%H%x1f%h%x1f%ad%x1f%at%x1f%s%x1f%b%x1d",
        "--date=iso",
        "--name-only",
        "--no-renames",
        "-n",
        &limit.to_string(),
        "--",
    ]);
    for p in relative_paths {
        log_cmd.arg(literal_pathspec(&normalize_rel_path(p)));
    }
    let raw = run_git_checked(log_cmd, "log")?;

    let mut commits = Vec::new();
    for record in raw.split('\x1e') {
        let Some((header, files)) = record.split_once('\x1d') else {
            continue;
        };
        let mut parts = header.splitn(6, '\x1f');
        let (
            Some(commit_hash),
            Some(short_hash),
            Some(timestamp),
            Some(unix),
            Some(message),
        ) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        )
        else {
            continue;
        };
        let body = parts.next().unwrap_or("");
        let changed_files = files
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        commits.push(CommitInfo {
            commit_hash: commit_hash.trim().to_string(),
            short_hash: short_hash.to_string(),
            timestamp: timestamp.to_string(),
            message: message.to_string(),
            changed_files,
            label: extract_label_from_commit_message(message),
            machine: parse_machine_trailer(body),
            unix_time: unix.trim().parse().unwrap_or(0),
            size_bytes: None,
            game_version: None,
            checkpoint_of: None,
        });
    }

    Ok(commits)
}

/// Lists recent commits that affected `relative_subpath` in `repo_path`.
pub fn list_commits_for_path(
    repo_path: &Path,
    relative_subpath: &Path,
) -> Result<Vec<CommitInfo>> {
    list_commits_for_paths(
        repo_path,
        &[relative_subpath.to_path_buf()],
        DEFAULT_HISTORY_LIMIT,
    )
}

/// Storage and history counts for one repository subpath prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathHistoryStats {
    pub disk_bytes: u64,
    pub raw_bytes: u64,
    pub commit_count: usize,
}

/// Computes compressed git blob disk usage (`objectsize:disk`), unique uncompressed save
/// bytes (`objectsize`), and distinct commit counts for each normalized repository subpath prefix.
pub fn history_stats_by_prefix(
    repo_path: &Path,
    prefixes: &[String],
) -> Result<HashMap<String, PathHistoryStats>> {
    if prefixes.is_empty()
        || !repo_path.join(".git").exists()
        || !has_head_commit(repo_path)
    {
        return Ok(HashMap::new());
    }

    let mut unique: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in prefixes {
        let norm = raw.trim_end_matches('/').to_string();
        if !norm.is_empty() && seen.insert(norm.clone()) {
            unique.push(norm);
        }
    }
    if unique.is_empty() {
        return Ok(HashMap::new());
    }

    // Longest-first ensures nested prefixes match the most specific entry.
    unique.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    let matchers: Vec<(&str, String)> = unique
        .iter()
        .map(|p| (p.as_str(), format!("{p}/")))
        .collect();
    let match_prefix = |path: &str| -> Option<usize> {
        matchers.iter().position(|(exact, slash)| {
            path == *exact || path.starts_with(slash.as_str())
        })
    };

    let mut stats = vec![PathHistoryStats::default(); unique.len()];

    // Pass 1: unique reachable blob objects -> batched `objectsize` + `objectsize:disk`.
    let mut rev_list = git_base(repo_path);
    rev_list.args([
        "-c",
        "core.quotepath=false",
        "rev-list",
        "--objects",
        "HEAD",
    ]);
    let rev_raw = run_git_checked(rev_list, "rev-list --objects")?;
    let mut object_refs: Vec<(&str, usize, bool)> = Vec::new();
    for line in rev_raw.lines() {
        if let Some((oid, path)) = line.split_once(' ') {
            let trimmed = path.trim();
            if let Some(idx) = match_prefix(trimmed) {
                let file_name = trimmed.rsplit('/').next().unwrap_or(trimmed);
                let is_meta = file_name == SNAPSHOT_META_FILE
                    || crate::chunker::is_manifest_file_name(file_name);
                object_refs.push((oid, idx, is_meta));
            }
        }
    }

    if !object_refs.is_empty() {
        use std::io::{BufRead, BufReader, BufWriter};
        let mut cmd = git_base(repo_path);
        cmd.args([
            "cat-file",
            "--batch-check=%(objecttype) %(objectsize) %(objectsize:disk)",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .context("Failed to run git cat-file --batch-check")?;
        let mut stdin = child.stdin.take().context("git cat-file missing stdin")?;
        let stdout = child.stdout.take().context("git cat-file missing stdout")?;
        let reader = BufReader::new(stdout);

        let object_slice = object_refs.as_slice();
        let pipe_res: Result<()> = std::thread::scope(|s| {
            let writer = s.spawn(move || -> std::io::Result<()> {
                let mut buf = BufWriter::new(&mut stdin);
                for &(oid, _, _) in object_slice {
                    writeln!(buf, "{oid}")?;
                }
                buf.flush()?;
                drop(buf);
                drop(stdin);
                Ok(())
            });

            for (row, line) in reader.lines().enumerate() {
                let line = line?;
                if let Some(&(_, prefix_idx, is_meta)) = object_refs.get(row)
                    && let Some(rest) = line.strip_prefix("blob ")
                    && let Some((raw_str, disk_str)) = rest.trim().split_once(' ')
                    && let (Ok(raw_bytes), Ok(disk_bytes)) =
                        (raw_str.parse::<u64>(), disk_str.parse::<u64>())
                {
                    stats[prefix_idx].disk_bytes =
                        stats[prefix_idx].disk_bytes.saturating_add(disk_bytes);
                    if !is_meta {
                        stats[prefix_idx].raw_bytes =
                            stats[prefix_idx].raw_bytes.saturating_add(raw_bytes);
                    }
                }
            }
            writer
                .join()
                .map_err(|_| anyhow::anyhow!("git cat-file writer thread panicked"))?
                .context("Failed while streaming object ids to git cat-file")?;
            Ok(())
        });
        let status = child.wait()?;
        pipe_res?;
        if !status.success() {
            bail!("git cat-file --batch-check failed with {status}");
        }
    }

    // Pass 2: count distinct commits touching each prefix.
    let mut log_cmd = git_base(repo_path);
    log_cmd.args([
        "-c",
        "core.quotepath=false",
        "log",
        "--format=%x1e%H",
        "--name-only",
        "--no-renames",
        "HEAD",
    ]);
    let log_raw = run_git_checked(log_cmd, "log --name-only")?;
    let mut touched: HashSet<usize> = HashSet::new();
    for record in log_raw.split('\x1e') {
        let mut lines = record.lines();
        if lines.next().is_none() {
            continue;
        }
        touched.clear();
        for path in lines {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(idx) = match_prefix(trimmed) {
                touched.insert(idx);
            }
        }
        for &idx in &touched {
            stats[idx].commit_count += 1;
        }
    }

    Ok(unique.into_iter().zip(stats).collect())
}

/// Whether [`tree_size_bytes_at`] and [`tree_sizes_for_commits`] include non-main profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeScope {
    WholeSubtree,
    ExcludeProfiles,
}

/// Sums the uncompressed size (bytes) of save blobs stored under `subpath` at `commit_hash`,
/// excluding internal snapshot metadata, chunk manifests, and (under
/// [`TreeScope::ExcludeProfiles`]) `@sgm_profiles/`.
pub fn tree_size_bytes_at(
    repo_path: &Path,
    commit_hash: &str,
    subpath: &Path,
    scope: TreeScope,
) -> Result<u64> {
    if !repo_path.join(".git").exists() || !has_head_commit(repo_path) {
        return Ok(0);
    }
    let norm_subpath = normalize_rel_path(subpath)
        .trim_end_matches('/')
        .to_string();
    let profiles_exact = if norm_subpath.is_empty() {
        PROFILES_DIR.to_string()
    } else {
        format!("{norm_subpath}/{PROFILES_DIR}")
    };
    let profiles_prefix = format!("{profiles_exact}/");

    let mut cmd = git_base(repo_path);
    cmd.args([
        "-c",
        "core.quotepath=false",
        "ls-tree",
        "-r",
        "-l",
        commit_hash,
    ]);
    if !norm_subpath.is_empty() {
        cmd.args(["--"]).arg(literal_pathspec(&norm_subpath));
    }
    let raw = run_git_checked(cmd, "ls-tree -r -l")?;

    let mut total = 0u64;
    for line in raw.lines() {
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        if scope == TreeScope::ExcludeProfiles
            && (path == profiles_exact || path.starts_with(&profiles_prefix))
        {
            continue;
        }
        let file_name = path.rsplit('/').next().unwrap_or(path);
        if file_name == SNAPSHOT_META_FILE
            || crate::chunker::is_manifest_file_name(file_name)
        {
            continue;
        }
        let mut cols = meta.split_whitespace();
        let (_mode, Some(obj_type), _oid, Some(size_str)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if obj_type != "blob" {
            continue;
        }
        if let Ok(bytes) = size_str.parse::<u64>() {
            total = total.saturating_add(bytes);
        }
    }
    Ok(total)
}

/// Computes `tree_size_bytes_at` for each commit in `commit_hashes`, skipping any commit
/// that fails to resolve.
pub fn tree_sizes_for_commits(
    repo_path: &Path,
    commit_hashes: &[String],
    subpath: &Path,
    scope: TreeScope,
) -> HashMap<String, u64> {
    let mut out = HashMap::with_capacity(commit_hashes.len());
    for hash in commit_hashes {
        if let Ok(bytes) = tree_size_bytes_at(repo_path, hash, subpath, scope) {
            out.insert(hash.clone(), bytes);
        }
    }
    out
}

/// Extracts an embedded `[Label: ...]` tag from a git commit message if present.
pub fn extract_label_from_commit_message(message: &str) -> Option<String> {
    let marker = "[Label:";
    let start = message.find(marker)?;
    let after = &message[start + marker.len()..];
    let end = after.find(']')?;
    let lbl = after[..end].trim();
    if lbl.is_empty() {
        None
    } else {
        Some(lbl.to_string())
    }
}

/// Restores `relative_subpath` inside `repo_path` to its exact state at `commit_hash`.
pub fn checkout_path_at_commit(
    repo_path: &Path,
    commit_hash: &str,
    relative_subpath: &Path,
) -> Result<()> {
    ensure_save_attributes(repo_path)?;
    let subpath_str = normalize_rel_path(relative_subpath);

    if rev_parse(repo_path, commit_hash).is_none() {
        bail!("Snapshot {commit_hash} does not exist in this repository.");
    }

    let mut rm_cmd = git_base(repo_path);
    rm_cmd.args(["rm", "-rqf", "--ignore-unmatch", "--"]);
    rm_cmd.arg(literal_pathspec(&subpath_str));
    run_git_checked(rm_cmd, "rm before checkout")?;

    let full_subpath = repo_path.join(relative_subpath);
    if full_subpath.exists() {
        if full_subpath.is_dir() {
            fs::remove_dir_all(&full_subpath)?;
        } else {
            fs::remove_file(&full_subpath)?;
        }
    }

    let mut co_cmd = git_base(repo_path);
    co_cmd.args(["checkout", "-q", commit_hash, "--"]);
    co_cmd.arg(literal_pathspec(&subpath_str));
    run_git_checked(co_cmd, "checkout path at commit")?;

    Ok(())
}

/// True when `relative_path` exists in `rev`.
pub fn path_exists_at(repo_path: &Path, rev: &str, relative_path: &Path) -> bool {
    let spec = format!("{rev}:{}", normalize_rel_path(relative_path));
    git_ok(repo_path, &["cat-file", "-e", &spec])
}

/// Reads one file as it was at `rev`.
pub fn read_file_at(
    repo_path: &Path,
    rev: &str,
    relative_path: &Path,
) -> Option<Vec<u8>> {
    let spec = format!("{rev}:{}", normalize_rel_path(relative_path));
    git_base(repo_path)
        .args(["cat-file", "blob", &spec])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
}

/// Reads multiple `<rev>:<path>` blobs in a single `git cat-file --batch` invocation.
/// Missing or non-blob objects yield `None` at the corresponding index.
pub fn read_blobs_at(
    repo_path: &Path,
    specs: &[String],
) -> Result<Vec<Option<Vec<u8>>>> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    use std::io::{BufRead, BufReader, BufWriter, Read, Write};
    let mut cmd = git_base(repo_path);
    cmd.args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().context("Failed to run git cat-file --batch")?;
    let mut stdin = child.stdin.take().context("git cat-file missing stdin")?;
    let stdout = child.stdout.take().context("git cat-file missing stdout")?;
    let mut reader = BufReader::new(stdout);
    let mut out = Vec::with_capacity(specs.len());

    let pipe_res: Result<()> = std::thread::scope(|s| {
        let writer = s.spawn(move || -> std::io::Result<()> {
            let mut buf = BufWriter::new(&mut stdin);
            for spec in specs {
                writeln!(buf, "{spec}")?;
            }
            buf.flush()?;
            drop(buf);
            drop(stdin);
            Ok(())
        });

        let mut header = String::new();
        for _ in specs {
            header.clear();
            let read = reader.read_line(&mut header)?;
            if read == 0 {
                break;
            }
            let line = header.trim_end_matches(['\r', '\n']);
            let mut parts = line.split_ascii_whitespace();
            let parsed = match (parts.next(), parts.next(), parts.next(), parts.next())
            {
                (Some(_oid), Some(kind), Some(size_str), None) => {
                    size_str.parse::<usize>().ok().map(|sz| (kind, sz))
                }
                _ => None,
            };
            match parsed {
                Some((kind, size)) => {
                    let mut bytes = vec![0u8; size];
                    reader.read_exact(&mut bytes)?;
                    let mut lf = [0u8; 1];
                    reader.read_exact(&mut lf)?;
                    if kind == "blob" {
                        out.push(Some(bytes));
                    } else {
                        out.push(None);
                    }
                }
                None => out.push(None),
            }
        }
        writer
            .join()
            .map_err(|_| anyhow::anyhow!("git cat-file writer thread panicked"))?
            .context("Failed while streaming specs to git cat-file")?;
        Ok(())
    });

    let status = child.wait()?;
    pipe_res?;
    if !status.success() {
        bail!("git cat-file --batch failed with {status}");
    }
    while out.len() < specs.len() {
        out.push(None);
    }
    Ok(out)
}

/// Extracts `relative_path` as it was at `rev` into `dst_dir` (which receives the
/// *contents* of that folder), without touching the working tree or the index.
/// Returns false when the path does not exist at `rev`.
pub fn extract_path_at(
    repo_path: &Path,
    rev: &str,
    relative_path: &Path,
    dst_dir: &Path,
) -> Result<bool> {
    if rev_parse(repo_path, rev).is_none() {
        bail!("Snapshot {rev} does not exist in this repository.");
    }
    if !path_exists_at(repo_path, rev, relative_path) {
        return Ok(false);
    }
    // `git archive` honours `export-ignore` from the snapshot's own .gitattributes files.
    ensure_save_attributes(repo_path)?;
    fs::create_dir_all(dst_dir)?;
    let rel = normalize_rel_path(relative_path);
    let mut child = git_base(repo_path)
        .args(["archive", "--format=tar", rev, "--"])
        .arg(literal_pathspec(&rel))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to run git archive")?;
    let stdout = child
        .stdout
        .take()
        .context("git archive produced no output")?;
    // Collect stderr on its own thread. Reading the two pipes one after the other can deadlock:
    // git blocks writing whichever pipe is full while this side waits on the other one.
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    });

    let prefix = PathBuf::from(&rel);
    let mut archive = tar::Archive::new(stdout);
    let mut unpack_err = None;
    match archive.entries() {
        Ok(entries) => {
            for entry in entries {
                let mut entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        unpack_err = Some(anyhow::Error::from(e));
                        break;
                    }
                };
                if !entry.header().entry_type().is_file() {
                    continue;
                }
                let path = entry.path()?.into_owned();
                let Ok(stripped) = path.strip_prefix(&prefix) else {
                    continue;
                };
                // Never follow anything that could escape the destination.
                if stripped
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
                {
                    continue;
                }
                let target = dst_dir.join(stripped);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut out = fs::File::create(&target)
                    .with_context(|| format!("Failed to write {}", target.display()))?;
                std::io::copy(&mut entry, &mut out)?;
            }
        }
        Err(e) => unpack_err = Some(anyhow::Error::from(e)),
    }

    // The tar reader stops at the end-of-archive marker, but git still has padding to write.
    // Drain it, or git blocks on a full pipe (pipes can be as small as 4 KiB) and never exits.
    let _ = std::io::copy(&mut archive.into_inner(), &mut std::io::sink());
    let status = child.wait()?;
    let stderr = stderr_reader
        .and_then(|t| t.join().ok())
        .unwrap_or_default();
    if let Some(e) = unpack_err {
        return Err(e.context("Failed to unpack snapshot"));
    }
    if !status.success() {
        bail!("git archive failed: {}", stderr.trim());
    }
    Ok(true)
}

/// Lists every file in `rev` as `(path, blob hash)`.
pub fn list_tree(repo_path: &Path, rev: &str) -> Vec<(String, String)> {
    let Some(raw) = git_out(repo_path, &["ls-tree", "-r", "-z", rev]) else {
        return Vec::new();
    };
    raw.split('\0')
        .filter_map(|line| {
            // "<mode> <type> <hash>\t<path>"
            let (meta, path) = line.split_once('\t')?;
            let hash = meta.split_whitespace().nth(2)?;
            Some((path.to_string(), hash.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A SaveVault repository with one snapshot of `progress`.
    fn repository_with(folder: &Path, progress: &str) {
        init_or_open_local_repo(folder, None).unwrap();
        add_snapshot(folder, progress);
    }

    fn add_snapshot(repo: &Path, progress: &str) {
        fs::create_dir_all(repo.join("steam/hades")).unwrap();
        fs::write(repo.join("steam/hades/save.dat"), progress).unwrap();
        commit_all_if_changed(repo, progress).unwrap();
    }

    fn progress_in(repo: &Path) -> String {
        fs::read_to_string(repo.join("steam/hades/save.dat")).unwrap()
    }

    #[test]
    fn a_history_bundle_brings_its_snapshots_in_and_leaves_the_remote_as_it_was() {
        let dir = tempfile::TempDir::new().unwrap();
        let (other, mine) = (dir.path().join("other"), dir.path().join("mine"));
        repository_with(&other, "level 1");
        clone_without_checkout(&other, &mine).unwrap();
        check_out_head(&mine).unwrap();
        crate::repo_folder::mark_as_savevaults(&mine).unwrap();
        let remote = "https://github.com/me/saves.git";
        init_or_open_local_repo(&mine, Some(remote)).unwrap();
        let known_remote = rev_parse(&mine, "origin/main");
        add_snapshot(&other, "level 2");
        let bundle = dir.path().join("saves.bundle");
        write_history_bundle(&other, &bundle).unwrap();

        integrate_bundle(&mine, &bundle, "test").unwrap();

        assert_eq!(progress_in(&mine), "level 2");
        assert_eq!(
            git_out(&mine, &["remote", "get-url", "origin"]).as_deref(),
            Some(remote)
        );
        assert!(known_remote.is_some());
        assert_eq!(rev_parse(&mine, "origin/main"), known_remote);
        assert_eq!(sync_base(&mine), None);
    }

    #[test]
    fn an_older_bundle_does_not_take_newer_snapshots_away() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().join("repo");
        repository_with(&repo, "level 1");
        let bundle = dir.path().join("saves.bundle");
        write_history_bundle(&repo, &bundle).unwrap();
        add_snapshot(&repo, "level 2");
        let head = head_commit(&repo);

        integrate_bundle(&repo, &bundle, "test").unwrap();

        assert_eq!(progress_in(&repo), "level 2");
        assert_eq!(head_commit(&repo), head);
    }

    #[test]
    fn a_file_that_is_no_backup_is_refused_by_name_and_changes_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().join("repo");
        repository_with(&repo, "level 1");
        let not_a_bundle = dir.path().join("holiday.jpg");
        fs::write(&not_a_bundle, "not a bundle").unwrap();
        let head = head_commit(&repo);

        let refused = integrate_bundle(&repo, &not_a_bundle, "test").unwrap_err();

        assert!(
            format!("{refused:#}").contains("holiday.jpg"),
            "{refused:#}"
        );
        assert_eq!(head_commit(&repo), head);
    }

    #[test]
    fn unit_mapping_handles_layouts_and_profiles() {
        assert_eq!(
            unit_of_path("steam/elden_ring/ER0000.sl2").as_deref(),
            Some("steam/elden_ring")
        );
        assert_eq!(
            unit_of_path("steam/elden_ring/@sgm_profiles/mage/ER0000.sl2").as_deref(),
            Some("steam/elden_ring/@sgm_profiles/mage")
        );
        assert_eq!(
            unit_of_path("steam/elden_ring/@sgm_roots/config/a.xml").as_deref(),
            Some("steam/elden_ring")
        );
        assert_eq!(
            unit_of_path("elden_ring/sub/ER0000.sl2").as_deref(),
            Some("elden_ring")
        );
        assert_eq!(
            unit_of_path("elden_ring/@sgm_profiles/mage/x").as_deref(),
            Some("elden_ring/@sgm_profiles/mage")
        );
        assert_eq!(unit_of_path("sgm_repo_metadata.json"), None);
        assert_eq!(unit_of_path(".gitattributes"), None);
    }

    #[test]
    fn machine_trailer_and_label_are_parsed() {
        assert_eq!(
            parse_machine_trailer("\nMachine: desk\n").as_deref(),
            Some("desk")
        );
        assert_eq!(parse_machine_trailer("no trailer"), None);
        assert_eq!(
            extract_label_from_commit_message("Sync x [Label: Before boss]").as_deref(),
            Some("Before boss")
        );
        assert!(is_non_fast_forward_error(
            "! [rejected] main -> main (fetch first)"
        ));
    }

    #[test]
    fn current_branch_handles_unborn_and_rejects_detached_head() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        assert_eq!(current_branch(&repo).unwrap(), "main");

        fs::write(repo.join("a.txt"), b"v1").unwrap();
        let c1 = commit_all_if_changed(&repo, "first").unwrap().unwrap();
        assert_eq!(current_branch(&repo).unwrap(), "main");

        let mut co = git_base(&repo);
        co.args(["checkout", "-q", "--detach", &c1]);
        run_git_checked(co, "detach").unwrap();
        assert!(current_branch(&repo).is_err());
    }

    #[test]
    fn abort_merge_clears_merge_head() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        fs::write(repo.join("a.txt"), b"v1").unwrap();
        let c1 = commit_all_if_changed(&repo, "first").unwrap().unwrap();

        let mut br = git_base(&repo);
        br.args(["checkout", "-q", "-b", "other", &c1]);
        run_git_checked(br, "branch").unwrap();
        fs::write(repo.join("b.txt"), b"v2").unwrap();
        commit_all_if_changed(&repo, "second").unwrap();

        let mut back = git_base(&repo);
        back.args(["checkout", "-q", "main"]);
        run_git_checked(back, "back").unwrap();

        start_ours_merge(&repo, "other", Some(&c1)).unwrap();
        assert!(repo.join(".git/MERGE_HEAD").exists());
        abort_merge(&repo);
        assert!(!repo.join(".git/MERGE_HEAD").exists());
    }

    #[test]
    fn a_stored_path_with_brackets_names_that_path_and_no_other() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        for folder in ["steam/game[1]", "steam/game1"] {
            fs::create_dir_all(repo.join(folder)).unwrap();
            fs::write(repo.join(folder).join("a.sav"), b"first").unwrap();
            fs::write(repo.join(folder).join("save[1].dat"), b"first").unwrap();
            fs::write(repo.join(folder).join("save1.dat"), b"first").unwrap();
        }
        let first = commit_all_if_changed(&repo, "first").unwrap().unwrap();
        fs::write(repo.join("steam/game1/a.sav"), b"second").unwrap();
        commit_all_if_changed(&repo, "second").unwrap();

        let commits =
            list_commits_for_paths(&repo, &[PathBuf::from("steam/game[1]")], 10)
                .unwrap();
        fs::write(repo.join("steam/game[1]/a.sav"), b"edited").unwrap();
        fs::write(repo.join("steam/game1/a.sav"), b"edited").unwrap();
        discard_uncommitted_under(&repo, &[PathBuf::from("steam/game[1]")]).unwrap();
        let after_discard = fs::read(repo.join("steam/game1/a.sav")).unwrap();
        fs::write(repo.join("steam/game1/a.sav"), b"second").unwrap();
        checkout_path_at_commit(&repo, &first, Path::new("steam/game[1]")).unwrap();
        let after_checkout = fs::read(repo.join("steam/game1/a.sav")).unwrap();
        let without = tree_after(
            &repo,
            "HEAD",
            &[TreeEdit::Remove {
                path: "steam/game1/save[1].dat".to_string(),
            }],
        )
        .unwrap();
        let left = git_out(&repo, &["ls-tree", "-r", "--name-only", &without]).unwrap();

        assert_eq!(commits.len(), 1, "only the first commit touched game[1]");
        assert_eq!(after_discard, b"edited", "game1 was not game[1]");
        assert_eq!(after_checkout, b"second", "game1 was not game[1]");
        assert!(!left.lines().any(|path| path == "steam/game1/save[1].dat"));
        assert!(left.lines().any(|path| path == "steam/game1/save1.dat"));
        assert!(left.lines().any(|path| path == "steam/game[1]/save[1].dat"));
    }

    #[cfg(unix)]
    #[test]
    fn a_remote_call_that_does_not_finish_is_stopped_with_its_helpers_and_says_so() {
        let tmp = tempfile::TempDir::new().unwrap();
        let helper_pid = tmp.path().join("helper.pid");
        let mut stuck = Command::new("sh");
        stuck.arg("-c").arg(format!(
            "sleep 60 & echo $! > '{}'; wait",
            helper_pid.display()
        ));
        let started = std::time::Instant::now();

        let result = run_git_with_deadline(
            stuck,
            "fetch origin",
            std::time::Duration::from_millis(400),
        );

        let message = format!("{:#}", result.unwrap_err());
        assert!(message.contains("did not finish"), "{message}");
        assert!(message.contains("fetch origin"), "{message}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let pid = fs::read_to_string(&helper_pid).unwrap().trim().to_string();
        // Gone, or killed and only waiting to be reaped (no /proc on macOS: nothing to check).
        let gone = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|stat| stat.contains(") Z"))
                .unwrap_or(true)
        });
        assert!(gone, "the helper process {pid} was left running");
    }

    #[cfg(unix)]
    #[test]
    fn a_git_call_that_finishes_in_time_returns_its_output_or_its_error() {
        let mut fine = Command::new("sh");
        fine.args(["-c", "echo hello; echo trouble >&2"]);
        let mut failing = Command::new("sh");
        failing.args(["-c", "echo trouble >&2; exit 3"]);

        let ok = run_git_with_deadline(fine, "x", std::time::Duration::from_secs(30));
        let err =
            run_git_with_deadline(failing, "y", std::time::Duration::from_secs(30));

        assert_eq!(ok.unwrap().trim(), "hello");
        assert!(format!("{:#}", err.unwrap_err()).contains("git y failed: trouble"));
    }

    #[test]
    fn git_runs_with_snapshots_flushed_and_nothing_that_could_ask_a_question() {
        let command = git_command();
        let env: HashMap<_, _> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();

        let mut flushed = git_command();
        flushed.args(["config", "--get", "core.fsync"]);
        let setting = run_git_checked(flushed, "config core.fsync").unwrap();

        assert_eq!(setting.trim(), "all");
        for ask in ["GIT_ASKPASS", "SSH_ASKPASS"] {
            assert_eq!(env[ask].as_deref(), Some(""), "{ask} must be set and empty");
        }
        assert_eq!(env["GIT_TERMINAL_PROMPT"].as_deref(), Some("0"));
        assert_eq!(env["SSH_ASKPASS_REQUIRE"].as_deref(), Some("never"));
        assert_eq!(env["GCM_INTERACTIVE"].as_deref(), Some("never"));
    }

    #[test]
    fn markers_from_different_rewrites_are_told_apart_and_both_pcs_pick_one_winner() {
        let at = |secs: i64| chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0);
        let marker = |generation: u64, secs: i64, id: Option<&str>| HistoryMarker {
            generation,
            compacted_at: at(secs),
            rewrite_id: id.map(str::to_string),
            ..Default::default()
        };
        let never = HistoryMarker::default();
        let mine = marker(1, 100, Some("aaaa"));
        let theirs = marker(1, 100, Some("bbbb"));
        let later = marker(1, 200, Some("0000"));
        let old_version = marker(1, 100, None);

        assert!(
            !never.is_other_rewrite(&never),
            "never rewritten: the same everywhere"
        );
        assert!(!mine.is_other_rewrite(&mine));
        assert!(
            mine.is_other_rewrite(&theirs),
            "same generation, other rewrite"
        );
        assert!(
            !mine.is_other_rewrite(&old_version),
            "no id to tell them apart by"
        );
        assert!(mine.is_other_rewrite(&marker(2, 50, Some("aaaa"))));
        assert!(
            theirs.supersedes(&mine) && !mine.supersedes(&theirs),
            "greater id wins a tie"
        );
        assert!(
            later.supersedes(&theirs) && !theirs.supersedes(&later),
            "the later rewrite wins"
        );
        assert!(
            marker(2, 1, None).supersedes(&later),
            "a higher generation wins"
        );
        assert!(!mine.supersedes(&mine));
    }

    #[test]
    fn a_marker_an_older_version_wrote_still_reads_and_carries_no_rewrite_id() {
        let old: HistoryMarker = serde_json::from_str(
            r#"{"generation":2,"compacted_at":"2026-01-01T00:00:00Z","compacted_by":"pc","kept_since":null}"#,
        )
        .unwrap();

        assert_eq!(old.generation, 2);
        assert_eq!(old.rewrite_id, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("rewrite_id"));
    }

    fn git_blob_exists(repo: &Path, sha: &str) -> bool {
        git_ok(repo, &["cat-file", "-e", sha])
    }

    fn hash_file_blob(repo: &Path, path: &Path) -> String {
        git_out(repo, &["hash-object", path.to_str().unwrap()]).unwrap()
    }

    #[test]
    fn history_scope_matches_subtrees_and_profiles_precisely() {
        let sub = HistoryScope::Subtree(PathBuf::from("steam/elden_ring"));
        assert!(sub.matches_path("steam/elden_ring/ER0000.sl2"));
        assert!(sub.matches_path("steam/elden_ring/@sgm_profiles/mage/ER0000.sl2"));
        assert!(!sub.matches_path("steam/elden_ring_2/ER0000.sl2"));

        let main_prof = HistoryScope::Profile {
            game_dir: PathBuf::from("steam/elden_ring"),
            profile_id: String::new(),
        };
        assert!(main_prof.matches_path("steam/elden_ring/ER0000.sl2"));
        assert!(main_prof.matches_path("steam/elden_ring/@sgm_roots/cfg/a.ini"));
        assert!(
            !main_prof.matches_path("steam/elden_ring/@sgm_profiles/mage/ER0000.sl2")
        );

        let mage_prof = HistoryScope::Profile {
            game_dir: PathBuf::from("steam/elden_ring"),
            profile_id: "mage".to_string(),
        };
        assert!(
            mage_prof.matches_path("steam/elden_ring/@sgm_profiles/mage/ER0000.sl2")
        );
        assert!(
            !mage_prof.matches_path("steam/elden_ring/@sgm_profiles/mage_2/ER0000.sl2")
        );
        assert!(!mage_prof.matches_path("steam/elden_ring/ER0000.sl2"));
    }

    #[test]
    fn delete_snapshot_from_history_handles_middle_multigame_latest_only_and_profiles()
    {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();

        let game_a = repo.join("steam/alpha");
        let game_a_prof = game_a.join(PROFILES_DIR).join("mage");
        let game_b = repo.join("steam/beta");
        fs::create_dir_all(&game_a_prof).unwrap();
        fs::create_dir_all(&game_b).unwrap();

        fs::write(game_a.join("slot.sav"), b"alpha-v1").unwrap();
        let c1 = commit_all_if_changed(&repo, "alpha v1").unwrap().unwrap();

        fs::write(game_a.join("slot.sav"), b"alpha-v2-secret").unwrap();
        let blob_v2 = hash_file_blob(&repo, &game_a.join("slot.sav"));
        let c2 = commit_all_if_changed(&repo, "alpha v2").unwrap().unwrap();

        fs::write(game_b.join("slot.sav"), b"beta-v1").unwrap();
        let c3 = commit_all_if_changed(&repo, "beta v1").unwrap().unwrap();

        fs::write(game_a.join("slot.sav"), b"alpha-v3").unwrap();
        fs::write(game_b.join("slot.sav"), b"beta-v2").unwrap();
        let c4 = commit_all_if_changed(&repo, "both v3/v2").unwrap().unwrap();

        fs::write(game_a_prof.join("slot.sav"), b"mage-v1").unwrap();
        let _c5 = commit_all_if_changed(&repo, "mage v1").unwrap().unwrap();

        // 1. Delete middle commit c2 for alpha main profile: c2 collapses, c3 keeps beta-v1,
        //    c4 keeps alpha-v3 + beta-v2, and mage profile stays untouched.
        let main_scope = HistoryScope::Profile {
            game_dir: PathBuf::from("steam/alpha"),
            profile_id: String::new(),
        };
        let rep = delete_snapshot_from_history(&repo, &c2, &main_scope, "pc").unwrap();
        assert!(rep.dropped_commits >= 1);
        assert!(!rep.emitted_remap.contains_key(&c2));
        assert!(rep.emitted_remap.contains_key(&c3));
        assert!(rep.emitted_remap.contains_key(&c4));
        assert!(
            !git_blob_exists(&repo, &blob_v2),
            "deleted snapshot blob must be pruned"
        );
        assert!(!git_blob_exists(&repo, &format!("{c2}^{{commit}}")));
        assert_eq!(fs::read(game_a.join("slot.sav")).unwrap(), b"alpha-v3");
        assert_eq!(fs::read(game_b.join("slot.sav")).unwrap(), b"beta-v2");
        assert_eq!(fs::read(game_a_prof.join("slot.sav")).unwrap(), b"mage-v1");

        // 2. Delete multi-game commit (remapped c4) for alpha main profile only: beta-v2 survives!
        let c4_new = rep.emitted_remap[&c4].clone();
        let blob_a_v3 = hash_file_blob(&repo, &game_a.join("slot.sav"));
        let rep2 =
            delete_snapshot_from_history(&repo, &c4_new, &main_scope, "pc").unwrap();
        assert!(
            rep2.emitted_remap.contains_key(&c4_new),
            "beta-v2 change keeps the commit alive"
        );
        assert!(!git_blob_exists(&repo, &blob_a_v3));
        assert_eq!(fs::read(game_a.join("slot.sav")).unwrap(), b"alpha-v1");
        assert_eq!(fs::read(game_b.join("slot.sav")).unwrap(), b"beta-v2");
        assert_eq!(fs::read(game_a_prof.join("slot.sav")).unwrap(), b"mage-v1");

        // 3. Delete the remaining (now only) snapshot of alpha main profile (remapped c1).
        let c1_cur = rep2.emitted_remap[&rep.emitted_remap[&c1]].clone();
        delete_snapshot_from_history(&repo, &c1_cur, &main_scope, "pc").unwrap();
        assert!(
            !game_a.join("slot.sav").exists(),
            "main profile files removed from repo"
        );
        assert_eq!(fs::read(game_b.join("slot.sav")).unwrap(), b"beta-v2");
        assert_eq!(fs::read(game_a_prof.join("slot.sav")).unwrap(), b"mage-v1");
    }

    #[test]
    fn purge_path_from_history_removes_all_blobs_and_returns_none_when_absent() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();

        let game_a = repo.join("steam/alpha");
        let game_b = repo.join("steam/beta");
        fs::create_dir_all(game_a.join(PROFILES_DIR).join("alt")).unwrap();
        fs::create_dir_all(&game_b).unwrap();

        fs::write(game_a.join("slot.sav"), b"alpha-secret-1").unwrap();
        let blob1 = hash_file_blob(&repo, &game_a.join("slot.sav"));
        commit_all_if_changed(&repo, "alpha 1").unwrap();

        fs::write(
            game_a.join(PROFILES_DIR).join("alt/slot.sav"),
            b"alpha-secret-alt",
        )
        .unwrap();
        let blob_alt =
            hash_file_blob(&repo, &game_a.join(PROFILES_DIR).join("alt/slot.sav"));
        commit_all_if_changed(&repo, "alpha alt").unwrap();

        fs::write(game_b.join("slot.sav"), b"beta-keep").unwrap();
        commit_all_if_changed(&repo, "beta 1").unwrap();

        let scope_a = HistoryScope::Subtree(PathBuf::from("steam/alpha"));
        let report = purge_path_from_history(&repo, &scope_a, "pc")
            .unwrap()
            .expect("alpha was in history");
        assert!(report.generation >= 1);
        assert!(!game_a.exists());
        assert_eq!(fs::read(game_b.join("slot.sav")).unwrap(), b"beta-keep");
        assert!(!git_blob_exists(&repo, &blob1));
        assert!(!git_blob_exists(&repo, &blob_alt));

        // Purging again finds nothing and does not rewrite history.
        assert!(
            purge_path_from_history(&repo, &scope_a, "pc")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn git_error_output_never_leaks_custom_remote_credentials() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        let mut cmd = git_base(&repo);
        cmd.args([
            "ls-remote",
            "https://alice:TOPSECRET_TOKEN_XYZ@127.0.0.1:1/nonexistent.git",
        ]);
        let err = run_git_checked(cmd, "ls-remote test")
            .unwrap_err()
            .to_string();
        assert!(
            !err.contains("TOPSECRET_TOKEN_XYZ"),
            "leaked secret in error: {err}"
        );
    }

    #[test]
    fn http_custom_remote_with_credentials_does_not_write_password_to_git_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(
            &repo,
            Some("https://alice:TOPSECRET_PASS@git.example.org/team/saves.git"),
        )
        .unwrap();
        let git_config = fs::read_to_string(repo.join(".git/config")).unwrap();
        assert!(!git_config.contains("TOPSECRET_PASS"), "{git_config}");
        assert!(
            git_config.contains("https://git.example.org/team/saves.git"),
            "{git_config}"
        );

        let mut cmd = git_base(&repo);
        apply_remote_auth(
            &mut cmd,
            &AuthMethod::default(),
            Some("https://alice:TOPSECRET_PASS@git.example.org/team/saves.git"),
        );
        let envs: HashMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_string_lossy().into_owned(),
                    v?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        assert_eq!(envs.get("GIT_CONFIG_COUNT").map(String::as_str), Some("1"));
        assert_eq!(
            envs.get("GIT_CONFIG_KEY_0").map(String::as_str),
            Some("http.https://git.example.org/.extraheader")
        );
        let expected_b64 =
            base64::engine::general_purpose::STANDARD.encode("alice:TOPSECRET_PASS");
        assert_eq!(
            envs.get("GIT_CONFIG_VALUE_0").map(String::as_str),
            Some(format!("Authorization: Basic {expected_b64}").as_str())
        );
    }

    #[test]
    fn tree_size_bytes_at_respects_tree_scope_exclude_profiles_vs_whole_subtree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        let game = repo.join("steam/alpha");
        let prof = game.join(PROFILES_DIR).join("alt");
        fs::create_dir_all(&prof).unwrap();
        fs::write(game.join("main.sav"), vec![b'1'; 100]).unwrap();
        fs::write(prof.join("alt.sav"), vec![b'2'; 250]).unwrap();
        let commit = commit_all_if_changed(&repo, "init").unwrap().unwrap();

        let main_only = tree_size_bytes_at(
            &repo,
            &commit,
            Path::new("steam/alpha"),
            TreeScope::ExcludeProfiles,
        )
        .unwrap();
        assert_eq!(main_only, 100);

        let whole = tree_size_bytes_at(
            &repo,
            &commit,
            Path::new("steam/alpha"),
            TreeScope::WholeSubtree,
        )
        .unwrap();
        assert_eq!(whole, 350);
    }

    #[test]
    fn history_stats_by_prefix_handles_many_objects_without_stderr_deadlock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        let game = repo.join("steam/many");
        fs::create_dir_all(&game).unwrap();
        for i in 0..300 {
            fs::write(
                game.join(format!("slot_{i:03}.sav")),
                format!("payload-{i}"),
            )
            .unwrap();
        }
        commit_all_if_changed(&repo, "many saves").unwrap();
        let stats =
            history_stats_by_prefix(&repo, &["steam/many".to_string()]).unwrap();
        let entry = &stats["steam/many"];
        assert_eq!(entry.commit_count, 1);
        assert!(entry.disk_bytes > 0);
    }

    #[test]
    fn apply_remote_auth_transmits_basic_header_over_http() {
        use std::io::BufRead;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream);
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0
                    || line == "\r\n"
                    || line == "\n"
                {
                    break;
                }
                headers.push(line);
            }
            let mut inner = reader.into_inner();
            let _ =
                inner.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            headers.join("")
        });

        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let cred_url =
            format!("http://alice:HTTP_BASIC_TEST_TOKEN@{addr}/team/saves.git");
        init_or_open_local_repo(&repo, Some(&cred_url)).unwrap();
        let _ = fetch_remote_with_url(&repo, &AuthMethod::default(), Some(&cred_url));

        let received = handle.join().unwrap();
        let expected_b64 = base64::engine::general_purpose::STANDARD
            .encode("alice:HTTP_BASIC_TEST_TOKEN");
        assert!(
            received.to_ascii_lowercase().contains(
                &format!("authorization: basic {expected_b64}").to_ascii_lowercase()
            ),
            "expected Authorization header in HTTP request, got:\n{received}"
        );
    }

    #[test]
    fn history_stats_by_prefix_reports_both_raw_and_compressed_disk_bytes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        let game = repo.join("steam/compressible");
        fs::create_dir_all(&game).unwrap();

        let payload_one = vec![b'A'; 256 * 1024];
        fs::write(game.join("slot1.sav"), &payload_one).unwrap();
        fs::write(game.join(SNAPSHOT_META_FILE), b"{}").unwrap();
        commit_all_if_changed(&repo, "snap 1").unwrap();

        let payload_two = vec![b'B'; 256 * 1024];
        fs::write(game.join("slot1.sav"), &payload_two).unwrap();
        commit_all_if_changed(&repo, "snap 2").unwrap();

        let stats = history_stats_by_prefix(&repo, &["steam/compressible".to_string()])
            .unwrap();
        let entry = &stats["steam/compressible"];
        assert_eq!(entry.commit_count, 2);
        assert_eq!(entry.raw_bytes, 512 * 1024);
        assert!(entry.disk_bytes > 0);
        assert!(
            entry.raw_bytes > entry.disk_bytes,
            "expected raw {} > compressed disk {}",
            entry.raw_bytes,
            entry.disk_bytes
        );
    }

    #[test]
    fn read_blobs_at_handles_mixed_present_and_missing_specs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        let game = repo.join("steam/alpha");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("a.txt"), b"first").unwrap();
        let c1 = commit_all_if_changed(&repo, "one").unwrap().unwrap();
        fs::write(game.join("b.txt"), b"second").unwrap();
        let c2 = commit_all_if_changed(&repo, "two").unwrap().unwrap();

        let specs = vec![
            format!("{c1}:steam/alpha/a.txt"),
            format!("{c1}:steam/alpha/b.txt"),
            format!("{c2}:steam/alpha/b.txt"),
        ];
        let blobs = read_blobs_at(&repo, &specs).unwrap();
        assert_eq!(
            blobs,
            vec![Some(b"first".to_vec()), None, Some(b"second".to_vec()),]
        );
    }

    fn committed_paths(repo: &Path) -> Vec<String> {
        list_tree(repo, "HEAD")
            .into_iter()
            .map(|(path, _)| path)
            .collect()
    }

    fn write_in(repo: &Path, rel: &str, content: &[u8]) {
        let path = repo.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn files_that_an_ignore_rule_matches_are_still_committed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        write_in(&repo, "game/.gitignore", b"*.sav\n");
        write_in(&repo, "game/hero.sav", b"hero");
        write_in(&repo, "game/notes.dat", b"notes");
        write_in(&repo, ".git/info/exclude", b"*.dat\n");

        commit_all_if_changed(&repo, "save").unwrap();

        let paths = committed_paths(&repo);
        assert!(paths.contains(&"game/hero.sav".to_string()), "{paths:?}");
        assert!(paths.contains(&"game/notes.dat".to_string()), "{paths:?}");
    }

    #[test]
    fn files_that_are_never_save_data_are_not_committed_from_the_repository_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        write_in(&repo, "game/slot.sav", b"slot");
        write_in(&repo, ".sgm_repo_metadata.json.Ab12.sgm_tmp", b"half");
        write_in(&repo, "game/.slot.sav.sgm_restore_tmp", b"half");
        write_in(&repo, "game/Thumbs.db", b"thumbs");
        write_in(&repo, "game/sub/.DS_Store", b"finder");

        commit_all_if_changed(&repo, "save").unwrap();
        assert_eq!(
            committed_paths(&repo),
            vec![".gitattributes", "game/slot.sav"]
        );

        // Cleaning the leftovers up afterwards is not a change worth a snapshot either.
        fs::remove_file(repo.join("game/Thumbs.db")).unwrap();
        assert_eq!(commit_all_if_changed(&repo, "again").unwrap(), None);
    }

    #[test]
    fn a_repository_made_before_the_attributes_file_existed_gets_it_when_used() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let mut init = git_command();
        init.arg("init").arg("-q").arg("-b").arg("main").arg(&repo);
        run_git_checked(init, "init").unwrap();
        run_git_checked(
            {
                let mut cmd = git_base(&repo);
                cmd.args(["config", "user.name", "SaveVault"]);
                cmd
            },
            "name",
        )
        .unwrap();
        run_git_checked(
            {
                let mut cmd = git_base(&repo);
                cmd.args(["config", "user.email", "sv@localhost"]);
                cmd
            },
            "email",
        )
        .unwrap();
        assert!(!repo.join(".git/info/attributes").exists());
        write_in(&repo, "game/.gitattributes", b"* text eol=lf\n");
        write_in(&repo, "game/save.ini", b"a=1\r\nb=2\r\n");

        commit_all_if_changed(&repo, "save").unwrap();

        assert_eq!(
            read_file_at(&repo, "HEAD", Path::new("game/save.ini")).unwrap(),
            b"a=1\r\nb=2\r\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join(".git/info/attributes")).unwrap(),
            SAVE_ATTRIBUTES
        );
    }

    #[test]
    fn an_archive_of_a_snapshot_ignores_export_rules_in_the_save_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        write_in(&repo, "game/.gitattributes", b"hero.sav export-ignore\n");
        write_in(&repo, "game/hero.sav", b"hero");
        commit_all_if_changed(&repo, "save").unwrap();
        // A repository from an older version has no attributes file yet.
        fs::remove_file(repo.join(".git/info/attributes")).unwrap();

        let out = tmp.path().join("out");
        extract_path_at(&repo, "HEAD", Path::new("game"), &out).unwrap();

        assert_eq!(fs::read(out.join("hero.sav")).unwrap(), b"hero");
    }

    #[test]
    fn a_clone_keeps_line_endings_as_stored() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = tmp.path().join("source");
        init_or_open_local_repo(&source, None).unwrap();
        write_in(&source, "game/.gitattributes", b"* text eol=crlf\n");
        write_in(&source, "game/save.ini", b"a=1\nb=2\n");
        commit_all_if_changed(&source, "save").unwrap();

        let copy = tmp.path().join("copy");
        clone_without_checkout(&source, &copy).unwrap();
        check_out_head(&copy).unwrap();

        assert_eq!(fs::read(copy.join("game/save.ini")).unwrap(), b"a=1\nb=2\n");
    }

    #[test]
    fn discarding_a_folder_leaves_every_other_folder_alone() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        write_in(&repo, "steam/aaa/slot1.sav", b"1");
        write_in(&repo, "steam/zzz/z.sav", b"z");
        write_in(&repo, "steam/zzz/@sgm_profiles/alt/z.sav", b"alt");
        commit_all_if_changed(&repo, "first").unwrap();
        write_in(
            &repo,
            "steam/aaa/slot2.sav",
            b"another game, not mine to touch",
        );
        write_in(&repo, "steam/zzz/z.sav", b"half written");
        write_in(&repo, "steam/zzz/new.sav", b"half written");
        write_in(
            &repo,
            "steam/zzz/@sgm_profiles/alt/new.sav",
            b"another profile",
        );

        discard_uncommitted_under(
            &repo,
            &[
                PathBuf::from("steam/zzz"),
                PathBuf::from(":(exclude)steam/zzz/@sgm_profiles"),
            ],
        )
        .unwrap();

        assert_eq!(fs::read(repo.join("steam/zzz/z.sav")).unwrap(), b"z");
        assert!(!repo.join("steam/zzz/new.sav").exists());
        assert!(repo.join("steam/aaa/slot2.sav").exists());
        assert!(repo.join("steam/zzz/@sgm_profiles/alt/new.sav").exists());
    }

    #[test]
    fn discarding_with_only_an_exclusion_touches_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        write_in(&repo, "steam/aaa/slot1.sav", b"1");
        commit_all_if_changed(&repo, "first").unwrap();
        write_in(&repo, "steam/aaa/slot2.sav", b"new");

        discard_uncommitted_under(&repo, &[PathBuf::from(":(exclude)steam/zzz")])
            .unwrap();

        assert!(repo.join("steam/aaa/slot2.sav").exists());
    }

    fn set_age(path: &Path, age: std::time::Duration) {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
    }

    #[test]
    fn an_old_index_lock_is_removed_and_a_fresh_one_never_is() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        let lock = repo.join(".git/index.lock");
        let hour = std::time::Duration::from_secs(3600);
        assert_eq!(
            remove_index_lock_older_than(&repo, STALE_INDEX_LOCK_AGE).unwrap(),
            IndexLockCleanup::NoLock
        );

        write_in(&repo, ".git/index.lock", b"");
        assert_eq!(
            remove_index_lock_older_than(&repo, STALE_INDEX_LOCK_AGE).unwrap(),
            IndexLockCleanup::LeftAlone
        );
        assert!(lock.exists(), "a fresh lock may belong to a running git");

        set_age(&lock, hour);
        assert!(matches!(
            remove_index_lock_older_than(&repo, STALE_INDEX_LOCK_AGE).unwrap(),
            IndexLockCleanup::Removed { age } if age >= hour
        ));
        assert!(!lock.exists());
    }

    #[test]
    fn a_lock_dated_in_the_future_is_not_taken_for_old() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        write_in(&repo, ".git/index.lock", b"");
        fs::File::options()
            .write(true)
            .open(repo.join(".git/index.lock"))
            .unwrap()
            .set_modified(
                std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
            )
            .unwrap();

        assert_eq!(
            remove_index_lock_older_than(&repo, STALE_INDEX_LOCK_AGE).unwrap(),
            IndexLockCleanup::LeftAlone
        );
    }

    #[test]
    fn an_old_index_lock_is_cleared_for_the_holder_of_the_job_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        write_in(&repo, "game/slot.sav", b"1");
        write_in(&repo, ".git/index.lock", b"");
        set_age(&repo.join(".git/index.lock"), STALE_INDEX_LOCK_AGE * 2);
        assert!(commit_all_if_changed(&repo, "blocked").is_err());
        let job_lock =
            crate::instance::JobLock::try_acquire_at(&tmp.path().join("job.lock"))
                .unwrap();

        let cleanup = clear_stale_index_lock(&repo, &job_lock).unwrap();

        assert!(matches!(cleanup, IndexLockCleanup::Removed { .. }));
        assert!(commit_all_if_changed(&repo, "saved").unwrap().is_some());
    }

    #[test]
    fn a_discard_that_git_refuses_is_reported() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_or_open_local_repo(&repo, None).unwrap();
        write_in(&repo, "steam/zzz/z.sav", b"z");
        commit_all_if_changed(&repo, "first").unwrap();
        write_in(&repo, "steam/zzz/z.sav", b"half written");
        write_in(&repo, ".git/index.lock", b"");

        let err = discard_uncommitted_under(&repo, &[PathBuf::from("steam/zzz")])
            .unwrap_err();

        assert!(format!("{err:#}").contains("index.lock"), "{err:#}");
    }
}

// ---- History compaction ----------------------------------------------------------------

/// What [`compact_history`] did.
#[derive(Debug, Clone, Default)]
pub struct CompactionReport {
    /// Snapshots folded into the first snapshot of the new history.
    pub removed_snapshots: usize,
    /// Snapshots that are still there individually.
    pub kept_snapshots: usize,
    /// Complete copy of the repository as it was, restorable with `git clone <file>`.
    pub backup_bundle: PathBuf,
    pub generation: u64,
    /// Old commit id -> its replacement, for everything that survived.
    pub remap: std::collections::HashMap<String, String>,
}

struct RawCommit {
    hash: String,
    tree: String,
    parents: Vec<String>,
    author: (String, String, String),
    committer: (String, String, String),
    message: String,
}

fn read_commits(repo_path: &Path, range: &[&str]) -> Result<Vec<RawCommit>> {
    let mut cmd = git_base(repo_path);
    cmd.args([
        "log",
        "--topo-order",
        "--reverse",
        "--format=%H%x1f%T%x1f%P%x1f%ct%x1f%an%x1f%ae%x1f%aI%x1f%cn%x1f%ce%x1f%cI%x1f%B%x1e",
    ]);
    cmd.args(range);
    let raw = run_git_checked(cmd, "log")?;
    let mut out = Vec::new();
    for record in raw.split('\x1e') {
        let record = record.trim_start_matches('\n');
        if record.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = record.splitn(11, '\x1f').collect();
        if f.len() < 11 {
            continue;
        }
        out.push(RawCommit {
            hash: f[0].to_string(),
            tree: f[1].to_string(),
            parents: f[2].split_whitespace().map(str::to_string).collect(),
            author: (f[4].to_string(), f[5].to_string(), f[6].to_string()),
            committer: (f[7].to_string(), f[8].to_string(), f[9].to_string()),
            message: f[10].trim_end().to_string(),
        });
    }
    Ok(out)
}

/// Creates a commit with `tree_hash`, `original`'s message, author and dates on top of `parents`.
fn recommit_tree(
    repo_path: &Path,
    tree_hash: &str,
    original: &RawCommit,
    parents: &[String],
) -> Result<String> {
    let mut cmd = git_base(repo_path);
    cmd.arg("commit-tree").arg(tree_hash);
    for parent in parents {
        cmd.arg("-p").arg(parent);
    }
    cmd.arg("-m").arg(&original.message);
    cmd.env("GIT_AUTHOR_NAME", &original.author.0)
        .env("GIT_AUTHOR_EMAIL", &original.author.1)
        .env("GIT_AUTHOR_DATE", &original.author.2)
        .env("GIT_COMMITTER_NAME", &original.committer.0)
        .env("GIT_COMMITTER_EMAIL", &original.committer.1)
        .env("GIT_COMMITTER_DATE", &original.committer.2);
    Ok(run_git_checked(cmd, "commit-tree")?.trim().to_string())
}

/// Creates a commit with `original`'s tree, message, author and dates on top of `parents`.
fn recommit(
    repo_path: &Path,
    original: &RawCommit,
    parents: &[String],
) -> Result<String> {
    recommit_tree(repo_path, &original.tree, original, parents)
}

/// Puts `marker` into the tree of the rewritten history's tip as one more commit, and moves
/// the branch from `old_head` to it in one step. Marker and history are never apart: a stop
/// before the move leaves the old history, a stop after it leaves the finished one.
fn publish_rewrite(
    repo_path: &Path,
    old_head: &str,
    new_tip: &str,
    marker: &HistoryMarker,
    message: &str,
) -> Result<()> {
    let tree = tree_with_file(
        repo_path,
        &tree_of(repo_path, new_tip)?,
        HISTORY_FILE,
        serde_json::to_string_pretty(marker)?.as_bytes(),
    )?;
    publish_head(
        repo_path,
        NewHead {
            tree: &tree,
            parents: &[new_tip.to_string()],
            message,
            replaces: Some(old_head),
        },
    )?;
    Ok(())
}

/// Publishes the rewritten history `new_head`, with the generation raised by one and a new
/// `rewrite_id` (keeping `kept_since`), and prunes unreachable objects when local-only.
fn finalize_history_rewrite(
    repo_path: &Path,
    old_head: &str,
    new_head: &str,
    machine: &str,
    subject: &str,
) -> Result<u64> {
    let old_marker = read_history_marker(repo_path, old_head);
    let generation = old_marker.generation + 1;
    let marker = HistoryMarker {
        generation,
        compacted_at: Some(chrono::Utc::now()),
        compacted_by: Some(machine.to_string()),
        kept_since: old_marker.kept_since,
        rewrite_id: Some(new_rewrite_id(machine)),
    };
    let msg = if machine.trim().is_empty() {
        subject.to_string()
    } else {
        format!("{subject}\n\nMachine: {machine}")
    };
    publish_rewrite(repo_path, old_head, new_head, &marker, &msg)?;
    if !has_origin_remote(repo_path) {
        // Without a remote, nothing else needs the old history as a merge base: drop it now.
        let _ = git_ok(repo_path, &["update-ref", "-d", SYNC_BASE_REF]);
        prune_unreachable(repo_path);
    }
    Ok(generation)
}

/// Folds every snapshot older than `cutoff` into one starting snapshot, keeping the pinned
/// ones (`is_pinned(commit id, message)`) and everything newer exactly as they were.
///
/// Nothing is lost by this call: before the history is touched, the whole repository is
/// written to a bundle file in `backup_dir`. Returns `None` when there is nothing to fold.
pub fn compact_history(
    repo_path: &Path,
    cutoff: chrono::DateTime<chrono::Utc>,
    machine: &str,
    backup_dir: &Path,
    is_pinned: &dyn Fn(&str, &str) -> bool,
) -> Result<Option<CompactionReport>> {
    let Some(head) = head_commit(repo_path) else {
        return Ok(None);
    };
    ensure_save_attributes(repo_path)?;
    let mut reset = git_base(repo_path);
    reset.args(["reset", "-q", "--hard", "HEAD"]);
    run_git_checked(reset, "reset --hard")?;

    // The newest snapshot on the main line that is older than the cutoff becomes the start of
    // the new history; its files are exactly what the folded snapshots led up to.
    let mut first_parent = git_base(repo_path);
    first_parent.args(["log", "--first-parent", "--format=%H %ct", &head]);
    let base = run_git_checked(first_parent, "log --first-parent")?
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(_, time)| {
            time.trim()
                .parse::<i64>()
                .is_ok_and(|t| t < cutoff.timestamp())
        })
        .map(|(hash, _)| hash.to_string());
    let Some(base) = base else {
        return Ok(None);
    };

    let old = read_commits(repo_path, &[&base])?;
    let pinned: Vec<&RawCommit> = old
        .iter()
        .filter(|c| c.hash != base && is_pinned(&c.hash, &c.message))
        .collect();
    let removed = old.len().saturating_sub(1 + pinned.len());
    if removed == 0 {
        return Ok(None);
    }
    let kept = read_commits(repo_path, &[&format!("{base}..{head}")])?;

    // Safety net first: a single file holding every snapshot as it is now.
    fs::create_dir_all(backup_dir)
        .with_context(|| format!("Failed to create {}", backup_dir.display()))?;
    let bundle = backup_dir.join(format!(
        "history-before-compaction-{}.bundle",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
    ));
    write_history_bundle(repo_path, &bundle).context(
        "The safety copy of the history could not be written; nothing was changed",
    )?;

    let mut remap: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut tip: Option<String> = None;
    for commit in pinned {
        let new = recommit(repo_path, commit, tip.as_slice())?;
        remap.insert(commit.hash.clone(), new.clone());
        tip = Some(new);
    }
    let base_commit = old
        .iter()
        .find(|c| c.hash == base)
        .context("base snapshot vanished")?;
    let new_base = recommit(repo_path, base_commit, tip.as_slice())?;
    remap.insert(base.clone(), new_base.clone());

    for commit in &kept {
        let mut parents: Vec<String> = Vec::new();
        for parent in &commit.parents {
            // A parent that was folded away is now represented by the new starting snapshot.
            let mapped = remap
                .get(parent)
                .cloned()
                .unwrap_or_else(|| new_base.clone());
            if !parents.contains(&mapped) {
                parents.push(mapped);
            }
        }
        let new = recommit(repo_path, commit, &parents)?;
        remap.insert(commit.hash.clone(), new);
    }
    let new_head = remap
        .get(&head)
        .cloned()
        .context("new history has no tip")?;

    let generation = history_generation(repo_path, &head) + 1;
    let marker = HistoryMarker {
        generation,
        compacted_at: Some(chrono::Utc::now()),
        compacted_by: Some(machine.to_string()),
        kept_since: Some(cutoff),
        rewrite_id: Some(new_rewrite_id(machine)),
    };
    publish_rewrite(
        repo_path,
        &head,
        &new_head,
        &marker,
        &format!(
            "Compact history older than {}\n\nMachine: {machine}",
            cutoff.format("%Y-%m-%d")
        ),
    )?;
    if !has_origin_remote(repo_path) {
        // With a remote, the old history is still referenced until the upload replaces it.
        prune_unreachable(repo_path);
    }
    Ok(Some(CompactionReport {
        removed_snapshots: removed,
        kept_snapshots: remap.len(),
        backup_bundle: bundle,
        generation,
        remap,
    }))
}

// ---- Selective history deletion --------------------------------------------------------

/// Subset of repository paths targeted by [`delete_snapshot_from_history`] or
/// [`purge_path_from_history`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryScope {
    /// An entire game folder (`<provider>/<slug>` or `<slug>`), including all profiles and roots.
    Subtree(PathBuf),
    /// A single profile of a game (`""` = main profile, excluding `@sgm_profiles/`).
    Profile {
        game_dir: PathBuf,
        profile_id: String,
    },
}

impl HistoryScope {
    fn ls_tree_prefix(&self) -> String {
        match self {
            HistoryScope::Subtree(dir) => normalize_rel_path(dir),
            HistoryScope::Profile {
                game_dir,
                profile_id,
            } => {
                let g = normalize_rel_path(game_dir);
                if profile_id.is_empty() {
                    g
                } else {
                    format!("{g}/{PROFILES_DIR}/{profile_id}")
                }
            }
        }
    }

    /// True if repository-relative `path` (forward-slash normalized) belongs to this scope.
    pub fn matches_path(&self, path: &str) -> bool {
        match self {
            HistoryScope::Subtree(dir) => {
                let norm = normalize_rel_path(dir);
                !norm.is_empty()
                    && (path == norm || path.starts_with(&format!("{norm}/")))
            }
            HistoryScope::Profile {
                game_dir,
                profile_id,
            } => {
                let g = normalize_rel_path(game_dir);
                if g.is_empty() {
                    return false;
                }
                if profile_id.is_empty() {
                    (path == g || path.starts_with(&format!("{g}/")))
                        && !path.starts_with(&format!("{g}/{PROFILES_DIR}/"))
                } else {
                    let p = format!("{g}/{PROFILES_DIR}/{profile_id}");
                    path == p || path.starts_with(&format!("{p}/"))
                }
            }
        }
    }
}

/// Summary of rewriting git history to delete a snapshot or purge a game's backup subtree.
#[derive(Debug, Clone, Default)]
pub struct HistoryRewriteReport {
    pub rewritten_commits: usize,
    pub dropped_commits: usize,
    pub generation: u64,
    /// Original commit hash -> rewritten commit hash, only for commits that still exist.
    pub emitted_remap: HashMap<String, String>,
    /// Original commit hash -> surviving replacement commit hash (including collapsed commits
    /// mapped to their surviving ancestor).
    pub parent_remap: HashMap<String, String>,
}

type TreeRecord = (String, Vec<u8>);

fn raw_path_bytes(record: &[u8]) -> &[u8] {
    match record.iter().position(|&b| b == b'\t') {
        Some(tab) => &record[tab + 1..],
        None => record,
    }
}

/// Lists `(path, raw ls-tree record)` for entries at `rev` inside `scope`.
/// Passes only the positive prefix to `git ls-tree` (since `:(exclude)` is unsupported there)
/// and filters `@sgm_profiles/` in Rust.
fn ls_tree_scope(
    repo_path: &Path,
    rev: &str,
    scope: &HistoryScope,
) -> Result<Vec<TreeRecord>> {
    let prefix = scope.ls_tree_prefix();
    if prefix.is_empty() {
        return Ok(Vec::new());
    }
    let mut cmd = git_base(repo_path);
    cmd.args(["ls-tree", "-r", "-z", rev, "--"]);
    cmd.arg(literal_pathspec(&prefix));
    let out = cmd.output().context("Failed to run git ls-tree")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("git ls-tree failed: {}", stderr.trim());
    }
    let mut entries = Vec::new();
    for record in out.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let path = String::from_utf8_lossy(raw_path_bytes(record)).into_owned();
        if scope.matches_path(&path) {
            entries.push((path, record.to_vec()));
        }
    }
    Ok(entries)
}

fn cached_scope_entries(
    repo_path: &Path,
    rev: &str,
    scope: &HistoryScope,
    cache: &mut HashMap<String, Vec<TreeRecord>>,
) -> Result<Vec<TreeRecord>> {
    if let Some(existing) = cache.get(rev) {
        return Ok(existing.clone());
    }
    let entries = ls_tree_scope(repo_path, rev, scope)?;
    cache.insert(rev.to_string(), entries.clone());
    Ok(entries)
}

/// Builds a new git tree starting from `base_rev`, removing `remove_entries` and adding
/// `replacement_entries` using an isolated temporary `GIT_INDEX_FILE`.
fn build_tree_with_scope_replaced(
    repo_path: &Path,
    tmp_index: &Path,
    base_rev: &str,
    remove_entries: &[TreeRecord],
    replacement_entries: &[TreeRecord],
    zero_oid: &str,
) -> Result<String> {
    if tmp_index.exists() {
        let _ = fs::remove_file(tmp_index);
    }

    let mut read_cmd = git_base(repo_path);
    read_cmd.env("GIT_INDEX_FILE", tmp_index);
    read_cmd.args(["read-tree", base_rev]);
    run_git_checked(read_cmd, "read-tree")?;

    let mut input = Vec::new();
    for (_, record) in remove_entries {
        input.extend_from_slice(format!("0 {zero_oid}\t").as_bytes());
        input.extend_from_slice(raw_path_bytes(record));
        input.push(0);
    }
    for (_, record) in replacement_entries {
        input.extend_from_slice(record);
        input.push(0);
    }

    if !input.is_empty() {
        let mut child = git_base(repo_path)
            .env("GIT_INDEX_FILE", tmp_index)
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
        let write_res = writer
            .join()
            .map_err(|_| anyhow::anyhow!("update-index writer panicked"))?;
        write_res.context("Failed to write index entries to git update-index")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            bail!(
                "git update-index failed: {} {}",
                stderr.trim(),
                stdout.trim()
            );
        }
    }

    let mut write_cmd = git_base(repo_path);
    write_cmd.env("GIT_INDEX_FILE", tmp_index);
    write_cmd.arg("write-tree");
    Ok(run_git_checked(write_cmd, "write-tree")?.trim().to_string())
}

fn remap_parents(
    parents: &[String],
    parent_remap: &HashMap<String, String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for p in parents {
        if let Some(mapped) = parent_remap.get(p)
            && !out.contains(mapped)
        {
            out.push(mapped.clone());
        }
    }
    out
}

struct RewriteTracker {
    orig_tree_of: HashMap<String, String>,
    new_tree_of: HashMap<String, String>,
    emitted_remap: HashMap<String, String>,
    parent_remap: HashMap<String, String>,
    rewritten_commits: usize,
    dropped_commits: usize,
}

impl RewriteTracker {
    fn new() -> Self {
        Self {
            orig_tree_of: HashMap::new(),
            new_tree_of: HashMap::new(),
            emitted_remap: HashMap::new(),
            parent_remap: HashMap::new(),
            rewritten_commits: 0,
            dropped_commits: 0,
        }
    }

    fn record_original(&mut self, commit: &RawCommit) {
        self.orig_tree_of
            .insert(commit.hash.clone(), commit.tree.clone());
    }

    fn keep_unchanged(&mut self, commit: &RawCommit) {
        self.new_tree_of
            .insert(commit.hash.clone(), commit.tree.clone());
        self.emitted_remap
            .insert(commit.hash.clone(), commit.hash.clone());
        self.parent_remap
            .insert(commit.hash.clone(), commit.hash.clone());
    }

    fn emit_or_collapse(
        &mut self,
        repo_path: &Path,
        c: &RawCommit,
        new_parents: &[String],
        new_tree: String,
        changed_in_rewrite: bool,
    ) -> Result<()> {
        if c.parents.is_empty() && new_tree == EMPTY_TREE {
            self.dropped_commits += 1;
            return Ok(());
        }
        if new_parents.len() == 1
            && self.new_tree_of.get(&new_parents[0]).map(String::as_str)
                == Some(new_tree.as_str())
        {
            let orig_p1_diff = c
                .parents
                .first()
                .and_then(|p| self.orig_tree_of.get(p))
                .is_some_and(|t| t != &c.tree);
            if changed_in_rewrite || orig_p1_diff {
                self.parent_remap
                    .insert(c.hash.clone(), new_parents[0].clone());
                self.dropped_commits += 1;
                return Ok(());
            }
        }
        let emitted = recommit_tree(repo_path, &new_tree, c, new_parents)?;
        self.new_tree_of.insert(emitted.clone(), new_tree);
        self.emitted_remap.insert(c.hash.clone(), emitted.clone());
        self.parent_remap.insert(c.hash.clone(), emitted);
        self.rewritten_commits += 1;
        Ok(())
    }

    fn into_report(self, generation: u64) -> HistoryRewriteReport {
        HistoryRewriteReport {
            rewritten_commits: self.rewritten_commits,
            dropped_commits: self.dropped_commits,
            generation,
            emitted_remap: self.emitted_remap,
            parent_remap: self.parent_remap,
        }
    }
}

fn resolve_rewritten_head(
    repo_path: &Path,
    commits: &[RawCommit],
    head: &str,
    parent_remap: &HashMap<String, String>,
) -> Result<String> {
    if let Some(mapped) = parent_remap.get(head) {
        return Ok(mapped.clone());
    }
    let head_commit = commits
        .iter()
        .find(|c| c.hash == head)
        .context("HEAD commit missing during history rewrite")?;
    recommit_tree(repo_path, EMPTY_TREE, head_commit, &[])
}

/// Permanently removes a single snapshot (`target_rev`) for `scope` from git history by
/// rewriting the affected commits and collapsing redundant ones, leaving all other games and
/// profiles untouched.
pub fn delete_snapshot_from_history(
    repo_path: &Path,
    target_rev: &str,
    scope: &HistoryScope,
    machine: &str,
) -> Result<HistoryRewriteReport> {
    let _branch = current_branch(repo_path)?;
    let head = head_commit(repo_path).context("Repository has no snapshots yet.")?;
    reset_working_tree(repo_path)?;

    let target_hash = rev_parse(repo_path, target_rev).with_context(|| {
        format!("Snapshot {target_rev} does not exist in this repository.")
    })?;
    let commits = read_commits(repo_path, &["HEAD"])?;
    let target_commit = commits
        .iter()
        .find(|c| c.hash == target_hash)
        .with_context(|| {
            format!("Snapshot {target_rev} is not on the active branch.")
        })?;

    let target_entries = ls_tree_scope(repo_path, &target_hash, scope)?;
    let before_entries = match target_commit.parents.first() {
        Some(parent) => ls_tree_scope(repo_path, parent, scope)?,
        None => Vec::new(),
    };
    if target_entries == before_entries {
        bail!("Snapshot {target_rev} did not change any files for this game/profile.");
    }

    let tmp_dir = tempfile::TempDir::new()?;
    let tmp_index = tmp_dir.path().join("index");
    let zero_oid = "0".repeat(head.len().max(40));

    let mut affected: HashSet<String> = HashSet::new();
    let mut scope_cache: HashMap<String, Vec<TreeRecord>> = HashMap::new();
    let mut tracker = RewriteTracker::new();

    for c in &commits {
        tracker.record_original(c);
        let is_affected = if c.hash == target_hash {
            scope_cache.insert(c.hash.clone(), target_entries.clone());
            true
        } else if c.parents.iter().any(|p| affected.contains(p)) {
            let c_entries =
                cached_scope_entries(repo_path, &c.hash, scope, &mut scope_cache)?;
            let mut any_eq_affected = false;
            let mut all_eq_are_affected = true;
            for p in &c.parents {
                let p_entries =
                    cached_scope_entries(repo_path, p, scope, &mut scope_cache)?;
                if p_entries == c_entries {
                    if affected.contains(p) {
                        any_eq_affected = true;
                    } else {
                        all_eq_are_affected = false;
                        break;
                    }
                }
            }
            any_eq_affected && all_eq_are_affected
        } else {
            false
        };
        if is_affected {
            affected.insert(c.hash.clone());
        }

        let new_parents = remap_parents(&c.parents, &tracker.parent_remap);
        if !is_affected && new_parents == c.parents {
            tracker.keep_unchanged(c);
            continue;
        }

        let new_tree = if is_affected {
            let c_entries =
                cached_scope_entries(repo_path, &c.hash, scope, &mut scope_cache)?;
            build_tree_with_scope_replaced(
                repo_path,
                &tmp_index,
                &c.tree,
                &c_entries,
                &before_entries,
                &zero_oid,
            )?
        } else {
            c.tree.clone()
        };

        tracker.emit_or_collapse(repo_path, c, &new_parents, new_tree, is_affected)?;
    }

    let new_head =
        resolve_rewritten_head(repo_path, &commits, &head, &tracker.parent_remap)?;
    let short = &target_hash[..target_hash.len().min(7)];
    let subject = format!("Delete snapshot {short} for {}", scope.ls_tree_prefix());
    let generation =
        finalize_history_rewrite(repo_path, &head, &new_head, machine, &subject)?;

    Ok(tracker.into_report(generation))
}

/// Permanently strips every commit entry matching `scope` across the entire git history.
/// Returns `Ok(None)` when `scope` never appeared in history.
pub fn purge_path_from_history(
    repo_path: &Path,
    scope: &HistoryScope,
    machine: &str,
) -> Result<Option<HistoryRewriteReport>> {
    let Some(head) = head_commit(repo_path) else {
        return Ok(None);
    };
    let _branch = current_branch(repo_path)?;
    reset_working_tree(repo_path)?;

    let prefix = scope.ls_tree_prefix();
    if prefix.is_empty() {
        return Ok(None);
    }
    let mut check_cmd = git_base(repo_path);
    check_cmd.args(["log", "-n", "1", "--format=%H", "HEAD", "--"]);
    check_cmd.arg(literal_pathspec(&prefix));
    if run_git_checked(check_cmd, "log check scope")?
        .trim()
        .is_empty()
    {
        return Ok(None);
    }

    let commits = read_commits(repo_path, &["HEAD"])?;
    let tmp_dir = tempfile::TempDir::new()?;
    let tmp_index = tmp_dir.path().join("index");
    let zero_oid = "0".repeat(head.len().max(40));

    let mut tracker = RewriteTracker::new();

    for c in &commits {
        tracker.record_original(c);
        let c_entries = ls_tree_scope(repo_path, &c.hash, scope)?;
        let new_parents = remap_parents(&c.parents, &tracker.parent_remap);

        if c_entries.is_empty() && new_parents == c.parents {
            tracker.keep_unchanged(c);
            continue;
        }

        let new_tree = if c_entries.is_empty() {
            c.tree.clone()
        } else {
            build_tree_with_scope_replaced(
                repo_path,
                &tmp_index,
                &c.tree,
                &c_entries,
                &[],
                &zero_oid,
            )?
        };

        tracker.emit_or_collapse(
            repo_path,
            c,
            &new_parents,
            new_tree,
            !c_entries.is_empty(),
        )?;
    }

    if tracker.rewritten_commits == 0 && tracker.dropped_commits == 0 {
        return Ok(None);
    }

    let new_head =
        resolve_rewritten_head(repo_path, &commits, &head, &tracker.parent_remap)?;
    let subject = format!("Purge {} from save history", prefix);
    let generation =
        finalize_history_rewrite(repo_path, &head, &new_head, machine, &subject)?;

    Ok(Some(tracker.into_report(generation)))
}
