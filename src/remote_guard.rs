//! Keeps saves out of a public GitHub repository unless the player said they want them there.
//!
//! Every snapshot ever made is uploaded, so a public repository shows the saves, the game
//! list and the whole history to anyone, and what was public once cannot be called back.
//! Before saves are uploaded the repository's `private` flag is read through the GitHub API.
//! A repository that cannot be checked (offline, a token without the right scope) is not
//! refused: it is used with a warning.

use crate::config::strip_http_url_credentials;
use crate::models::{AppConfig, RemoteMode};
use serde_json::Value;
use std::fmt;

/// A repository on github.com.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRepo {
    pub owner: String,
    pub name: String,
}

impl fmt::Display for GitHubRepo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

impl GitHubRepo {
    /// The repository named `owner/name`.
    pub fn from_slug(slug: &str) -> Self {
        let (owner, name) = slug.split_once('/').unwrap_or(("", slug));
        Self {
            owner: owner.to_string(),
            name: name.to_string(),
        }
    }

    /// `owner/name`, any case difference ignored.
    fn same_as(&self, slug: &str) -> bool {
        self.to_string().eq_ignore_ascii_case(slug.trim())
    }
}

/// What GitHub says about who can read a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoVisibility {
    Private,
    Public,
    /// It could not be found out: offline, rate limited, a token that cannot see it.
    Unknown(String),
}

/// The one question asked of GitHub.
pub trait RepoVisibilityApi {
    fn visibility_of(&self, repo: &GitHubRepo) -> RepoVisibility;
}

/// What to do about the remote before saves are uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCheck {
    /// Private, confirmed as public by the player, or not a GitHub repository.
    Allowed,
    /// Visibility could not be read: upload, and say so.
    Unverified { repo: GitHubRepo, why: String },
    /// Public and not confirmed: do not upload until the player agrees.
    PublicNeedsConfirmation { repo: GitHubRepo },
}

impl RemoteCheck {
    /// The warning to show when the check could not tell, if that is the case.
    pub fn warning(&self) -> Option<String> {
        match self {
            RemoteCheck::Unverified { repo, why } => Some(format!(
                "Could not check whether the GitHub repository {repo} is private ({why}). Saves are uploaded anyway; make sure only you can read it."
            )),
            _ => None,
        }
    }
}

/// What a public repository means, for the message that refuses it and the dialog that asks.
pub fn public_repository_warning(repo: &GitHubRepo) -> String {
    format!(
        "The GitHub repository {repo} is public: anyone can read your save files, the list of your games and every earlier version of them, and what was public once cannot be taken back. Nothing was uploaded."
    )
}

/// The refusal shown where the player can act on it: what is at stake and the two ways on.
pub fn public_repository_refusal(repo: &GitHubRepo) -> String {
    format!(
        "{} Make it private on GitHub, or confirm that you want to use it anyway (Settings > Cloud in the app, or `--sync-all --allow-public-repo` once on the command line). Backups are still made on this PC.",
        public_repository_warning(repo)
    )
}

/// True when the player confirmed that `repo` may stay public.
pub fn is_confirmed_public(config: &AppConfig, repo: &GitHubRepo) -> bool {
    config
        .public_remote_confirmed
        .as_deref()
        .is_some_and(|confirmed| repo.same_as(confirmed))
}

/// The GitHub repository saves are uploaded to, if that is where they go.
pub fn github_repo_of(config: &AppConfig) -> Option<GitHubRepo> {
    if let Some(url) = config.custom_remote() {
        return github_repo_in_url(url);
    }
    if !config.remote_configured() {
        return None;
    }
    let name = config.repo_name.trim();
    Some(GitHubRepo {
        owner: config.auth.github_username().trim().to_string(),
        name: if name.is_empty() {
            "save_game_manager".to_string()
        } else {
            name.to_string()
        },
    })
}

/// The hosts that serve GitHub repositories (`ssh.github.com` is the SSH-over-443 address).
fn is_github_host(host: &str) -> bool {
    ["github.com", "www.github.com", "ssh.github.com"]
        .iter()
        .any(|known| host.eq_ignore_ascii_case(known))
}

/// `owner/name` of a GitHub URL in any of the forms git accepts: `https://`, `ssh://` and
/// `git://` URLs, and the short form `[user@]host:owner/name`.
fn github_repo_in_url(url: &str) -> Option<GitHubRepo> {
    let (clean, _) = strip_http_url_credentials(url.trim());
    let path = match clean.split_once("://") {
        Some((_, after_scheme)) => {
            let (authority, path) = after_scheme.split_once('/')?;
            let host = authority.rsplit('@').next()?.split(':').next()?;
            is_github_host(host).then_some(path)?
        }
        None => {
            let (host, path) = clean.split_once(':')?;
            is_github_host(host.rsplit('@').next()?).then_some(path)?
        }
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    (!owner.is_empty() && !name.is_empty() && !name.contains('/')).then(|| GitHubRepo {
        owner: owner.to_string(),
        name: name.to_string(),
    })
}

/// Reads the visibility of the repository the saves go to and decides what happens next.
pub fn check_remote(config: &AppConfig, api: &dyn RepoVisibilityApi) -> RemoteCheck {
    let Some(repo) = github_repo_of(config) else {
        return RemoteCheck::Allowed;
    };
    if is_confirmed_public(config, &repo) {
        return RemoteCheck::Allowed;
    }
    match api.visibility_of(&repo) {
        RepoVisibility::Private => RemoteCheck::Allowed,
        RepoVisibility::Public => RemoteCheck::PublicNeedsConfirmation { repo },
        RepoVisibility::Unknown(why) => RemoteCheck::Unverified { repo, why },
    }
}

/// What a job that may upload does about the cloud (see [`gate_upload`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadGate {
    /// The mode the job runs in: local only when the repository is public and the player did
    /// not confirm that.
    pub remote: RemoteMode,
    /// The public repository the job was kept away from.
    pub refused: Option<GitHubRepo>,
    /// The repository could not be checked and the job uploads anyway: what to tell.
    pub warning: Option<String>,
}

/// Decides, before any job that may upload (a sync, a restore, a rewritten history, a
/// deleted snapshot, an import), whether it may use the cloud. `remote` is what the settings
/// ask for; a job that was not going to upload anyway is left as it is.
pub fn gate_upload(
    config: &AppConfig,
    remote: RemoteMode,
    api: &dyn RepoVisibilityApi,
) -> UploadGate {
    if remote != RemoteMode::PushAndPull {
        return UploadGate {
            remote,
            refused: None,
            warning: None,
        };
    }
    match check_remote(config, api) {
        RemoteCheck::PublicNeedsConfirmation { repo } => UploadGate {
            remote: RemoteMode::LocalOnly,
            refused: Some(repo),
            warning: None,
        },
        other => UploadGate {
            remote,
            refused: None,
            warning: other.warning(),
        },
    }
}

/// What GitHub's answer to `GET /repos/{owner}/{name}` means.
pub fn visibility_from_response(
    status: u16,
    signed_in: bool,
    body: &str,
) -> RepoVisibility {
    match status {
        200 => match serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|json| json.get("private").and_then(Value::as_bool))
        {
            Some(true) => RepoVisibility::Private,
            Some(false) => RepoVisibility::Public,
            None => RepoVisibility::Unknown("GitHub's answer did not say".to_string()),
        },
        // Without a token a private repository does not exist as far as GitHub shows.
        404 if !signed_in => RepoVisibility::Private,
        404 => RepoVisibility::Unknown(
            "GitHub does not show it to this token; it may lack the repository scope"
                .to_string(),
        ),
        401 | 403 => RepoVisibility::Unknown(format!(
            "GitHub refused the check (status {status}): a missing token scope or too many requests"
        )),
        other => {
            RepoVisibility::Unknown(format!("GitHub answered with status {other}"))
        }
    }
}

const GITHUB_API: &str = "https://api.github.com";

/// The real GitHub API, with the token the app already uses for it.
pub struct GitHubApi {
    base_url: String,
    token: Option<String>,
}

impl GitHubApi {
    pub fn for_config(config: &AppConfig) -> Self {
        Self::at(GITHUB_API, config.auth.pat_token())
    }

    /// The API served at `base_url` (a stand-in server in tests).
    pub fn at(base_url: &str, token: Option<&str>) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.map(str::to_string),
        }
    }
}

impl RepoVisibilityApi for GitHubApi {
    fn visibility_of(&self, repo: &GitHubRepo) -> RepoVisibility {
        let url = format!("{}/repos/{}/{}", self.base_url, repo.owner, repo.name);
        let mut request = crate::net::quick_http_agent()
            .get(&url)
            .header(
                "User-Agent",
                concat!("savevault/", env!("CARGO_PKG_VERSION")),
            )
            .header("Accept", "application/vnd.github+json");
        if let Some(token) = &self.token {
            request = request.header("Authorization", &format!("Bearer {token}"));
        }
        let signed_in = self.token.is_some();
        match request.call() {
            Ok(mut response) => {
                let body = response.body_mut().read_to_string().unwrap_or_default();
                visibility_from_response(response.status().as_u16(), signed_in, &body)
            }
            Err(ureq::Error::StatusCode(status)) => {
                visibility_from_response(status, signed_in, "")
            }
            Err(err) => RepoVisibility::Unknown(
                crate::config::scrub_credentials_in_text(&err.to_string()),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_config;
    use crate::models::{AuthMethod, RemoteUrl, Secret};

    struct FakeGitHub(RepoVisibility);

    impl RepoVisibilityApi for FakeGitHub {
        fn visibility_of(&self, _repo: &GitHubRepo) -> RepoVisibility {
            self.0.clone()
        }
    }

    /// A config that uploads to `octocat/saves` on GitHub with a token.
    fn github_config() -> AppConfig {
        let mut config = default_config();
        config.repo_name = "saves".to_string();
        config.sync_enabled = true;
        config.auth = AuthMethod::PersonalAccessToken {
            token: Secret::new("ghp_never_shown"),
            github_username: "octocat".to_string(),
        };
        config
    }

    #[test]
    fn a_private_repository_is_allowed_and_a_public_one_needs_a_yes() {
        let config = github_config();

        let private = check_remote(&config, &FakeGitHub(RepoVisibility::Private));
        let public = check_remote(&config, &FakeGitHub(RepoVisibility::Public));

        assert_eq!(private, RemoteCheck::Allowed);
        let RemoteCheck::PublicNeedsConfirmation { repo } = public else {
            panic!("a public repository must need confirmation");
        };
        assert_eq!(repo.to_string(), "octocat/saves");
    }

    #[test]
    fn a_public_repository_the_player_confirmed_is_allowed_again() {
        let mut config = github_config();
        config.public_remote_confirmed = Some("OctoCat/Saves".to_string());

        let check = check_remote(&config, &FakeGitHub(RepoVisibility::Public));

        assert_eq!(check, RemoteCheck::Allowed);
    }

    #[test]
    fn a_confirmation_for_another_repository_does_not_count() {
        let mut config = github_config();
        config.public_remote_confirmed = Some("octocat/other".to_string());

        let check = check_remote(&config, &FakeGitHub(RepoVisibility::Public));

        assert!(matches!(check, RemoteCheck::PublicNeedsConfirmation { .. }));
    }

    #[test]
    fn a_repository_that_cannot_be_checked_is_used_with_a_warning_not_blocked() {
        let config = github_config();

        let check = check_remote(
            &config,
            &FakeGitHub(RepoVisibility::Unknown("offline".to_string())),
        );

        let warning = check.warning().expect("a warning");
        assert!(warning.contains("octocat/saves"), "{warning}");
        assert!(warning.contains("offline"), "{warning}");
        assert!(!warning.contains("ghp_never_shown"), "never prints a token");
    }

    #[test]
    fn a_remote_that_is_not_on_github_is_not_checked() {
        let mut config = github_config();
        config.custom_remote_url = Some(RemoteUrl::new("/mnt/nas/saves.git"));

        let check = check_remote(&config, &FakeGitHub(RepoVisibility::Public));

        assert_eq!(check, RemoteCheck::Allowed);
        assert_eq!(github_repo_of(&config), None);
    }

    #[test]
    fn github_urls_in_every_form_name_their_repository() {
        for url in [
            "https://github.com/octocat/saves.git",
            "https://ghp_x@github.com/octocat/saves",
            "git@github.com:octocat/saves.git",
            "ssh://git@github.com/octocat/saves.git",
            "https://github.com/octocat/saves/",
        ] {
            let mut config = github_config();
            config.custom_remote_url = Some(RemoteUrl::new(url));

            let repo = github_repo_of(&config).unwrap_or_else(|| panic!("{url}"));

            assert_eq!(repo.to_string(), "octocat/saves", "{url}");
        }
        let mut elsewhere = github_config();
        elsewhere.custom_remote_url =
            Some(RemoteUrl::new("https://gitlab.com/octocat/saves.git"));
        assert_eq!(github_repo_of(&elsewhere), None);
    }

    /// A remote that git reaches on GitHub is a GitHub repository however its address is
    /// spelled; one that slipped through here would be uploaded to without the check.
    #[test]
    fn github_addresses_in_other_spellings_name_their_repository_too() {
        for url in [
            "git@GitHub.com:octocat/saves.git",
            "ssh://git@ssh.github.com:443/octocat/saves.git",
            "git@ssh.github.com:octocat/saves.git",
            "github.com:octocat/saves.git",
            "org-1234@github.com:octocat/saves.git",
            "https://www.github.com/octocat/saves",
            "git://github.com/octocat/saves.git",
        ] {
            let mut config = github_config();
            config.custom_remote_url = Some(RemoteUrl::new(url));

            let repo = github_repo_of(&config).unwrap_or_else(|| panic!("{url}"));

            assert_eq!(repo.to_string(), "octocat/saves", "{url}");
        }
        for elsewhere in [
            "C:\\saves\\repo.git",
            "git@gitlab.com:octocat/saves.git",
            "git@github.com.example.org:octocat/saves.git",
            "/mnt/nas/github.com:octocat/saves.git",
        ] {
            let mut config = github_config();
            config.custom_remote_url = Some(RemoteUrl::new(elsewhere));
            assert_eq!(github_repo_of(&config), None, "{elsewhere}");
        }
    }

    #[test]
    fn github_answers_are_read_as_visibility() {
        let private = r#"{"private": true}"#;
        let public = r#"{"private": false}"#;

        assert_eq!(
            visibility_from_response(200, true, private),
            RepoVisibility::Private
        );
        assert_eq!(
            visibility_from_response(200, false, public),
            RepoVisibility::Public
        );
        assert_eq!(
            visibility_from_response(404, false, ""),
            RepoVisibility::Private
        );
        for unclear in [
            visibility_from_response(200, true, "{}"),
            visibility_from_response(404, true, ""),
            visibility_from_response(403, true, ""),
            visibility_from_response(500, false, ""),
        ] {
            assert!(matches!(unclear, RepoVisibility::Unknown(_)), "{unclear:?}");
        }
    }

    /// Serves one canned answer on a local port and hands back what was asked.
    fn stand_in_github(
        status_line: &'static str,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut asked = Vec::new();
            let mut chunk = [0u8; 1024];
            while !asked.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                asked.extend_from_slice(&chunk[..n]);
            }
            let answer = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).unwrap();
            String::from_utf8_lossy(&asked).to_lowercase()
        });
        (url, served)
    }

    #[test]
    fn the_real_client_reads_the_private_flag_and_sends_the_token_only_to_github() {
        let repo = GitHubRepo::from_slug("octocat/saves");
        let (url, public_request) =
            stand_in_github("200 OK", r#"{"name": "saves", "private": false}"#);
        let (private_url, _) =
            stand_in_github("200 OK", r#"{"name": "saves", "private": true}"#);
        let (hidden_url, hidden_request) = stand_in_github("404 Not Found", "{}");

        let public = GitHubApi::at(&url, Some("tok_abc")).visibility_of(&repo);
        let private = GitHubApi::at(&private_url, Some("tok_abc")).visibility_of(&repo);
        let hidden = GitHubApi::at(&hidden_url, None).visibility_of(&repo);

        assert_eq!(public, RepoVisibility::Public);
        assert_eq!(private, RepoVisibility::Private);
        assert_eq!(hidden, RepoVisibility::Private, "invisible without a token");
        let sent = public_request.join().unwrap();
        assert!(sent.starts_with("get /repos/octocat/saves "), "{sent}");
        assert!(sent.contains("authorization: bearer tok_abc"), "{sent}");
        assert!(!hidden_request.join().unwrap().contains("authorization"));
    }

    #[test]
    fn a_server_that_is_not_there_is_unknown_and_the_error_carries_no_token() {
        let repo = GitHubRepo::from_slug("octocat/saves");
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };

        let visibility =
            GitHubApi::at(&closed, Some("tok_secret")).visibility_of(&repo);

        let RepoVisibility::Unknown(why) = visibility else {
            panic!("expected unknown, got {visibility:?}");
        };
        assert!(!why.contains("tok_secret"), "{why}");
    }

    #[test]
    fn a_job_that_may_upload_runs_on_this_pc_only_when_the_repository_is_public_and_unconfirmed()
     {
        let config = github_config();

        let public = gate_upload(
            &config,
            RemoteMode::PushAndPull,
            &FakeGitHub(RepoVisibility::Public),
        );
        let private = gate_upload(
            &config,
            RemoteMode::PushAndPull,
            &FakeGitHub(RepoVisibility::Private),
        );
        let unknown = gate_upload(
            &config,
            RemoteMode::PushAndPull,
            &FakeGitHub(RepoVisibility::Unknown("offline".to_string())),
        );
        let local = gate_upload(
            &config,
            RemoteMode::LocalOnly,
            &FakeGitHub(RepoVisibility::Public),
        );

        assert_eq!(public.remote, RemoteMode::LocalOnly);
        assert_eq!(
            public.refused.map(|r| r.to_string()).as_deref(),
            Some("octocat/saves")
        );
        assert_eq!(private.remote, RemoteMode::PushAndPull);
        assert_eq!(private.refused, None);
        assert_eq!(unknown.remote, RemoteMode::PushAndPull);
        assert!(unknown.warning.is_some_and(|w| w.contains("offline")));
        assert_eq!(local.remote, RemoteMode::LocalOnly);
        assert_eq!(
            local.refused, None,
            "nothing to refuse when nothing is uploaded"
        );
    }

    #[test]
    fn a_confirmed_public_repository_keeps_the_job_uploading() {
        let mut config = github_config();
        config.public_remote_confirmed = Some("octocat/saves".to_string());

        let gate = gate_upload(
            &config,
            RemoteMode::PushAndPull,
            &FakeGitHub(RepoVisibility::Public),
        );

        assert_eq!(gate.remote, RemoteMode::PushAndPull);
        assert_eq!(gate.refused, None);
    }

    /// Every place that hands a cloud mode to the engine asks `gate_upload` first (through
    /// the window's `upload_mode` or the command line's `remote_for_upload`): a rewritten
    /// history or a restore uploads every snapshot made so far, not only the new one.
    #[test]
    fn every_job_that_may_upload_checks_the_repository_before_it_does() {
        const SOURCES: [(&str, &str); 7] = [
            ("app/mod.rs", include_str!("app/mod.rs")),
            ("app/trial_ui.rs", include_str!("app/trial_ui.rs")),
            ("cli/history.rs", include_str!("cli/history.rs")),
            ("cli/import.rs", include_str!("cli/import.rs")),
            ("cli/sync.rs", include_str!("cli/sync.rs")),
            ("cli/trial.rs", include_str!("cli/trial.rs")),
            ("cli/mod.rs", include_str!("cli/mod.rs")),
        ];
        const CHECKS: [&str; 5] = [
            "upload_mode(",
            "gate_public_repository(",
            "remote_for_upload(",
            "check_remote(",
            "gate_upload(",
        ];
        let mut unchecked = Vec::new();
        for (file, text) in SOURCES {
            let mut current: Option<(String, bool, bool)> = None;
            let mut finish = |entry: Option<(String, bool, bool)>| {
                if let Some((name, takes_mode, checks)) = entry
                    && takes_mode
                    && !checks
                {
                    unchecked.push(format!("{file}: {name}"));
                }
            };
            for line in text.lines() {
                let trimmed = line.trim_start();
                let starts_function =
                    ["fn ", "pub fn ", "pub(super) fn ", "pub(crate) fn "]
                        .iter()
                        .any(|start| trimmed.starts_with(start));
                if starts_function {
                    finish(current.take());
                    current = Some((trimmed.to_string(), false, false));
                }
                if let Some((_, takes_mode, checks)) = current.as_mut() {
                    *takes_mode |= line.contains(".remote_mode()");
                    *checks |= CHECKS.iter().any(|check| line.contains(check));
                }
            }
            finish(current.take());
        }

        assert!(
            unchecked.is_empty(),
            "these hand the configured cloud mode to the engine without checking the repository:\n{}",
            unchecked.join("\n")
        );
    }

    #[test]
    fn the_public_warning_says_what_is_at_stake_and_that_nothing_was_uploaded() {
        let text = public_repository_warning(&GitHubRepo {
            owner: "octocat".into(),
            name: "saves".into(),
        });

        assert!(text.contains("octocat/saves"));
        assert!(text.contains("anyone can read"));
        assert!(text.contains("every earlier version"));
        assert!(text.contains("Nothing was uploaded"));
    }
}
