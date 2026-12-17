//! Keeps saves out of a public GitHub repository unless the player said they want them there.
//!
//! Every snapshot ever made is uploaded, so a public repository shows the saves, the game
//! list and the whole history to anyone, and what was public once cannot be called back.
//! Before saves are uploaded the repository's `private` flag is read through the GitHub API.
//! A repository that cannot be checked (offline, a token without the right scope) is not
//! refused: it is used with a warning.

use crate::config::strip_http_url_credentials;
use crate::models::AppConfig;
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
        "{} Make it private on GitHub, or confirm that you want to use it anyway (Settings > Cloud in the app, or --allow-public-repo on the command line). Backups are still made on this PC.",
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

/// `owner/name` of a `github.com` URL in any of the forms git accepts.
fn github_repo_in_url(url: &str) -> Option<GitHubRepo> {
    let (clean, _) = strip_http_url_credentials(url.trim());
    let path = if let Some(rest) = clean.strip_prefix("git@github.com:") {
        rest.to_string()
    } else {
        let (_, after_scheme) = clean.split_once("://")?;
        let (authority, path) = after_scheme.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        let host = host.split(':').next()?;
        if !host.eq_ignore_ascii_case("github.com")
            && !host.eq_ignore_ascii_case("www.github.com")
        {
            return None;
        }
        path.to_string()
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
