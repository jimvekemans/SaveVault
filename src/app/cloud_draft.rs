//! Cloud settings as they are typed, decided without any window. What the player types into
//! the repository, address and sign-in fields stays in a draft; only a value that is
//! complete and makes sense is put into the settings, and only when the player has left the
//! field. Until then nothing is saved, no git command runs for it, and no job can pick it up:
//! a half-typed address must never be where the next backup is pushed to.

use crate::models::{AppConfig, AuthMethod, RemoteUrl};
use std::path::PathBuf;

/// The cloud fields the window lets the player type into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CloudFields {
    pub repo_name: String,
    pub local_repo_path: PathBuf,
    /// As typed; empty means no custom remote.
    pub custom_remote_url: String,
    pub auth: AuthMethod,
}

impl CloudFields {
    fn of(config: &AppConfig) -> Self {
        Self {
            repo_name: config.repo_name.clone(),
            local_repo_path: config.local_repo_path.clone(),
            custom_remote_url: config
                .custom_remote_url
                .as_ref()
                .map(|url| url.expose().to_string())
                .unwrap_or_default(),
            auth: config.auth.clone(),
        }
    }
}

/// What a commit of the draft did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct CloudCommit {
    /// The settings changed and should be saved.
    pub changed: bool,
    /// The repository or its remote changed: sizes and cloud facts are read again.
    pub repository_changed: bool,
    /// The sign-in changed: the public key preview is read again.
    pub sign_in_changed: bool,
    /// Typed values that were not taken, each with what to do about it.
    pub problems: Vec<String>,
}

#[derive(Debug)]
pub(super) struct CloudDraft {
    /// The settings as they were when the draft began, to tell what the player changed from
    /// what changed behind the draft (a job that learned the GitHub user name, say).
    base: CloudFields,
    /// What the fields show and edit.
    pub edited: CloudFields,
    /// What was last offered to [`commit`](Self::commit): a refused value is not offered
    /// (and complained about) again until it is edited.
    offered: CloudFields,
}

impl CloudDraft {
    pub(super) fn start(config: &AppConfig) -> Self {
        let fields = CloudFields::of(config);
        Self {
            base: fields.clone(),
            offered: fields.clone(),
            edited: fields,
        }
    }

    /// True when there is something typed that has not been offered to the settings yet.
    pub(super) fn has_news(&self) -> bool {
        self.edited != self.offered
    }

    /// True when the fields show what the settings hold: the draft can be dropped. (A
    /// refused value is kept, so the player sees it and can fix it.)
    pub(super) fn is_unchanged(&self) -> bool {
        self.edited == self.base
    }

    /// Puts the values that are complete and make sense into `config`. A value that does not
    /// is left out and named in the result; the player's text stays in the field.
    pub(super) fn commit(&mut self, config: &mut AppConfig) -> CloudCommit {
        let mut result = CloudCommit::default();
        if self.edited.repo_name != self.base.repo_name {
            self.commit_repo_name(config, &mut result);
        }
        if self.edited.custom_remote_url != self.base.custom_remote_url {
            self.commit_remote_url(config, &mut result);
        }
        if self.edited.local_repo_path != self.base.local_repo_path {
            self.commit_repo_folder(config, &mut result);
        }
        if self.edited.auth != self.base.auth {
            config.auth = self.edited.auth.clone();
            self.base.auth = self.edited.auth.clone();
            result.changed = true;
            result.sign_in_changed = true;
        }
        self.offered = self.edited.clone();
        result
    }

    fn commit_repo_name(&mut self, config: &mut AppConfig, result: &mut CloudCommit) {
        match check_repo_name(&self.edited.repo_name) {
            Ok(name) => {
                config.repo_name = name;
                self.base.repo_name = self.edited.repo_name.clone();
                result.changed = true;
                result.repository_changed = true;
            }
            Err(problem) => result.problems.push(problem),
        }
    }

    fn commit_remote_url(&mut self, config: &mut AppConfig, result: &mut CloudCommit) {
        match check_remote_url(&self.edited.custom_remote_url) {
            Ok(url) => {
                config.custom_remote_url = url;
                self.base.custom_remote_url = self.edited.custom_remote_url.clone();
                result.changed = true;
                result.repository_changed = true;
            }
            Err(problem) => result.problems.push(problem),
        }
    }

    fn commit_repo_folder(&mut self, config: &mut AppConfig, result: &mut CloudCommit) {
        let path = &self.edited.local_repo_path;
        if path.as_os_str().is_empty() {
            result
                .problems
                .push("Type the folder SaveVault keeps its repository in.".to_string());
            return;
        }
        // A git project that is not SaveVault's is never taken, so nothing is saved.
        match crate::repo_folder::check_folder(path) {
            Ok(_) => {
                config.local_repo_path = path.clone();
                self.base.local_repo_path = path.clone();
                result.changed = true;
                result.repository_changed = true;
            }
            Err(refusal) => result.problems.push(refusal.to_string()),
        }
    }
}

/// A GitHub repository name: letters, digits, `-`, `_` and `.`. Empty means the default.
fn check_repo_name(typed: &str) -> Result<String, String> {
    let name = typed.trim();
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() {
        return Ok(String::new());
    }
    if name == "." || name == ".." || name.len() > 100 || !name.chars().all(allowed) {
        return Err(format!(
            "\"{name}\" is not a GitHub repository name. Use letters, numbers, - _ and . only (at most 100)."
        ));
    }
    Ok(name.to_string())
}

/// What a custom remote address typed by the player is, or why it cannot be one. Empty
/// clears it. The shapes git takes: `https://`, `http://`, `ssh://`, `git://` and `file://`
/// addresses, `user@host:path`, and a full path to a folder.
fn check_remote_url(typed: &str) -> Result<Option<RemoteUrl>, String> {
    let url = typed.trim();
    if url.is_empty() {
        return Ok(None);
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("A repository address has no spaces in it.".to_string());
    }
    if url.starts_with('-') {
        return Err("A repository address cannot start with a dash.".to_string());
    }
    if let Some((helper, _)) = url.split_once("::")
        && helper.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Err(
            "Addresses that name a git helper (like ext::) are not accepted."
                .to_string(),
        );
    }
    let accepted = match url.split_once("://") {
        Some((scheme, rest)) => check_url_with_scheme(scheme, rest),
        None if is_full_path(url) => Ok(()),
        None => check_scp_like(url),
    };
    accepted.map(|()| Some(RemoteUrl::new(url)))
}

fn check_url_with_scheme(scheme: &str, rest: &str) -> Result<(), String> {
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "https" | "http" | "ssh" | "git" | "file") {
        return Err(format!(
            "\"{scheme}://\" is not an address SaveVault can use. Start it with https://, ssh://, git:// or file://."
        ));
    }
    if scheme == "file" {
        return if rest.trim_start_matches('/').is_empty() {
            Err("The address names no folder after file://.".to_string())
        } else {
            Ok(())
        };
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    if host.is_empty() || host.starts_with(':') {
        return Err("The address has no host name after //.".to_string());
    }
    if path.trim_matches('/').is_empty() {
        return Err(
            "The address stops after the host name. Add the repository, like /you/saves.git."
                .to_string(),
        );
    }
    Ok(())
}

fn check_scp_like(url: &str) -> Result<(), String> {
    let wrong_shape = || {
        "That is not a repository address. Use https://host/you/saves.git, git@host:you/saves.git, or the full path of a folder."
            .to_string()
    };
    let Some((host, path)) = url.split_once(':') else {
        return Err(wrong_shape());
    };
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    if host.is_empty() || host.contains('/') {
        return Err(wrong_shape());
    }
    if path.trim_matches('/').is_empty() {
        return Err(
            "The address stops after the host name. Add the repository, like host:you/saves.git."
                .to_string(),
        );
    }
    Ok(())
}

fn is_full_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    text.starts_with('/')
        || text.starts_with("~/")
        || text.starts_with("\\\\")
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_config;

    fn config_in(tmp: &std::path::Path) -> AppConfig {
        let mut config = default_config();
        config.local_repo_path = tmp.join("repo");
        config.custom_remote_url = Some(RemoteUrl::new("git@github.com:me/saves.git"));
        config.repo_name = "saves".into();
        config
    }

    #[test]
    fn nothing_is_taken_until_the_draft_is_committed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let config = config_in(tmp.path());

        let mut draft = CloudDraft::start(&config);
        draft.edited.custom_remote_url = "git@github.com:me/sa".into();
        draft.edited.repo_name = "sav".into();

        assert!(draft.has_news());
        assert_eq!(
            config.custom_remote_url,
            Some(RemoteUrl::new("git@github.com:me/saves.git")),
            "the settings, which every job copies, still say the old address"
        );
        assert_eq!(config.repo_name, "saves");
    }

    #[test]
    fn a_complete_address_is_taken_when_committed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let mut draft = CloudDraft::start(&config);
        draft.edited.custom_remote_url = " https://example.com/me/saves.git ".into();

        let committed = draft.commit(&mut config);

        assert!(committed.changed && committed.repository_changed);
        assert!(committed.problems.is_empty());
        assert_eq!(
            config.custom_remote_url,
            Some(RemoteUrl::new("https://example.com/me/saves.git"))
        );
    }

    #[test]
    fn a_half_typed_address_is_refused_and_the_old_one_stays() {
        let tmp = tempfile::TempDir::new().unwrap();
        let half_typed = [
            "htt",
            "https://",
            "https://github.com",
            "git@",
            "git@github.com:",
            "git@github.com",
            "ssh://git@",
            "ext::sh -c touch% /tmp/x",
            "ext::sh",
            "--upload-pack=x",
            "https://exa mple.com/x",
            "relative/folder",
            "ftp://example.com/x",
            "file://",
        ];

        for typed in half_typed {
            let mut config = config_in(tmp.path());
            let mut draft = CloudDraft::start(&config);
            draft.edited.custom_remote_url = typed.into();

            let committed = draft.commit(&mut config);

            assert_eq!(committed.problems.len(), 1, "{typed:?}: {committed:?}");
            assert!(!committed.changed, "{typed:?}");
            assert_eq!(
                config.custom_remote_url,
                Some(RemoteUrl::new("git@github.com:me/saves.git")),
                "{typed:?} replaced the address"
            );
        }
    }

    #[test]
    fn the_shapes_git_takes_are_accepted() {
        for typed in [
            "https://github.com/me/saves.git",
            "http://nas.local/me/saves",
            "ssh://git@nas.local:2222/srv/saves.git",
            "git://example.com/saves.git",
            "file:///mnt/nas/saves.git",
            "git@github.com:me/saves.git",
            "nas.local:/srv/saves.git",
            "/mnt/nas/saves.git",
            "~/saves.git",
            "C:\\Users\\me\\saves.git",
            "\\\\nas\\share\\saves.git",
        ] {
            assert!(check_remote_url(typed).is_ok(), "{typed}");
        }
    }

    #[test]
    fn an_emptied_address_clears_the_custom_remote() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let mut draft = CloudDraft::start(&config);
        draft.edited.custom_remote_url = "   ".into();

        let committed = draft.commit(&mut config);

        assert!(committed.changed);
        assert_eq!(config.custom_remote_url, None);
    }

    #[test]
    fn a_refused_value_is_not_complained_about_again_until_it_is_edited() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let mut draft = CloudDraft::start(&config);
        draft.edited.custom_remote_url = "htt".into();
        draft.commit(&mut config);

        assert!(!draft.has_news(), "nothing new to offer");
        assert!(!draft.is_unchanged(), "the refused text stays in the field");

        draft.edited.custom_remote_url = "https://".into();
        assert!(draft.has_news());
    }

    #[test]
    fn a_repository_name_is_checked_the_way_github_does() {
        assert_eq!(check_repo_name(" my-saves_2.0 "), Ok("my-saves_2.0".into()));
        assert_eq!(check_repo_name(""), Ok(String::new()));
        assert!(check_repo_name("my saves").is_err());
        assert!(check_repo_name("me/saves").is_err());
        assert!(check_repo_name("..").is_err());
        assert!(check_repo_name(&"a".repeat(101)).is_err());
    }

    #[test]
    fn a_changed_name_is_taken_and_a_bad_one_is_not() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let mut draft = CloudDraft::start(&config);
        draft.edited.repo_name = "my saves".into();

        let refused = draft.commit(&mut config);
        draft.edited.repo_name = "my-saves".into();
        let taken = draft.commit(&mut config);

        assert_eq!(refused.problems.len(), 1);
        assert!(taken.changed && taken.problems.is_empty());
        assert_eq!(config.repo_name, "my-saves");
    }

    #[test]
    fn a_folder_with_somebody_elses_files_is_not_taken_as_the_repository() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let documents = tmp.path().join("documents");
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(documents.join("tax-return.pdf"), "private").unwrap();
        let mut draft = CloudDraft::start(&config);
        draft.edited.local_repo_path = documents;

        let committed = draft.commit(&mut config);

        assert_eq!(committed.problems.len(), 1);
        assert_eq!(config.local_repo_path, tmp.path().join("repo"));
    }

    #[test]
    fn a_new_folder_for_the_repository_is_taken() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let mut draft = CloudDraft::start(&config);
        draft.edited.local_repo_path = tmp.path().join("elsewhere");

        let committed = draft.commit(&mut config);

        assert!(committed.repository_changed);
        assert_eq!(config.local_repo_path, tmp.path().join("elsewhere"));
    }

    #[test]
    fn only_what_the_player_changed_goes_onto_settings_that_moved_meanwhile() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let mut draft = CloudDraft::start(&config);
        // A job learned the GitHub user name while the player typed the repository name.
        match &mut config.auth {
            AuthMethod::ExistingSshKey {
                github_username, ..
            }
            | AuthMethod::NewSshKey {
                github_username, ..
            }
            | AuthMethod::PersonalAccessToken {
                github_username, ..
            } => *github_username = "found-by-job".into(),
        }
        draft.edited.repo_name = "renamed".into();

        let committed = draft.commit(&mut config);

        assert!(!committed.sign_in_changed, "the sign-in was not edited");
        assert_eq!(config.auth.github_username(), "found-by-job");
        assert_eq!(config.repo_name, "renamed");
    }

    #[test]
    fn a_changed_sign_in_is_taken_whole() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let mut draft = CloudDraft::start(&config);
        draft.edited.auth = AuthMethod::PersonalAccessToken {
            token: crate::models::Secret::new("ghp_example"),
            github_username: "me".into(),
        };

        let committed = draft.commit(&mut config);

        assert!(committed.sign_in_changed);
        assert_eq!(config.auth, draft.edited.auth);
    }

    #[test]
    fn the_cloud_view_edits_the_draft_and_never_the_settings_themselves() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/app/views/settings/cloud.rs");
        let source = std::fs::read_to_string(path).unwrap();
        let view = source.split("#[cfg(test)]").next().unwrap();

        for forbidden in [
            "&mut self.config.repo_name",
            "&mut self.config.auth",
            "self.config.local_repo_path =",
            "self.config.custom_remote_url =",
            "self.config.repo_name =",
            "self.config.auth =",
        ] {
            assert!(
                !view.contains(forbidden),
                "a field of the cloud view is edited in place: {forbidden}"
            );
        }
    }
}
