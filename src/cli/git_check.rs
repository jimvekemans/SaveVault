//! `--check-git [<URL>]`: proves the git SaveVault uses works on this system, with SaveVault's
//! own repository code, in a temporary folder. Release builds run it to show their bundled git
//! works without a system git.

use super::{CliResult, Exit};
use crate::config::{
    redact_url_credentials, scrub_credentials_in_text, strip_http_url_credentials,
};
use crate::git_ops::{
    apply_remote_auth, commit_all_if_changed, fetch_remote, git_command,
    init_or_open_local_repo, push_to_remote, run_remote_git,
};
use crate::git_program::git_program;
use crate::models::{AuthMethod, Secret};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::Path;

pub(super) fn run_check_git(args: &[String]) -> CliResult<Exit> {
    let program = git_program();
    outln!("Git: {}", program.describe());
    if program.version().is_none() {
        return Err(anyhow::anyhow!(
            "SaveVault cannot run git ({})",
            program.path.display()
        )
        .into());
    }
    let dir = tempfile::tempdir().context("Could not create a temporary folder")?;
    check_snapshot_round_trip(dir.path())?;
    outln!("Local snapshot, upload and download: ok");
    if let Some(url) = args.get(1) {
        check_remote_reachable(url)?;
        outln!("Reaching {}: ok", redact_url_credentials(url));
    }
    Ok(Exit::Success)
}

/// Commits a file, pushes it to a bare repository and fetches it into a second one, the way a
/// sync between two PCs does (through a folder instead of GitHub).
fn check_snapshot_round_trip(dir: &Path) -> Result<()> {
    let remote = dir.join("remote.git");
    let mut init_bare = git_command();
    init_bare
        .args(["init", "-q", concat!("--", "bare")])
        .arg(&remote);
    ensure_success(init_bare, "init bare")?;

    let remote_url = remote.to_string_lossy().to_string();
    let no_credentials = AuthMethod::PersonalAccessToken {
        token: Secret::default(),
        github_username: String::new(),
    };
    let this_pc = dir.join("this-pc");
    init_or_open_local_repo(&this_pc, Some(&remote_url))?;
    fs::write(this_pc.join("check.sav"), b"SaveVault git check")?;
    commit_all_if_changed(&this_pc, "SaveVault git check")?
        .context("git made no commit")?;
    push_to_remote(&this_pc, &no_credentials)?;

    let other_pc = dir.join("other-pc");
    init_or_open_local_repo(&other_pc, Some(&remote_url))?;
    if !fetch_remote(&other_pc, &no_credentials)? {
        bail!("the pushed snapshot did not arrive in the second repository");
    }
    Ok(())
}

fn check_remote_reachable(url: &str) -> Result<()> {
    let (clean_url, _) = strip_http_url_credentials(url);
    let redacted = redact_url_credentials(url);
    let no_credentials = AuthMethod::PersonalAccessToken {
        token: Secret::default(),
        github_username: String::new(),
    };
    let mut ls_remote = git_command();
    apply_remote_auth(&mut ls_remote, &no_credentials, Some(url));
    ls_remote.args(["ls-remote", concat!("--", "exit-code"), &clean_url, "HEAD"]);
    run_remote_git(ls_remote, &format!("ls-remote {redacted}")).map(|_| ())
}

fn ensure_success(mut cmd: std::process::Command, desc: &str) -> Result<()> {
    let out = cmd
        .output()
        .with_context(|| format!("Failed to run git {desc}"))?;
    if !out.status.success() {
        let stderr =
            scrub_credentials_in_text(String::from_utf8_lossy(&out.stderr).trim());
        bail!("git {desc} failed: {stderr}");
    }
    Ok(())
}
