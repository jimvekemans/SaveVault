//! What SaveVault remembers about the player's cloud storage.

use crate::models::Secret;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

pub const DEFAULT_KEEP: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageProviderKind {
    GoogleDrive,
}

impl StorageProviderKind {
    pub const ALL: [Self; 1] = [Self::GoogleDrive];

    /// How the command line names it.
    pub fn slug(self) -> &'static str {
        match self {
            Self::GoogleDrive => "google-drive",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::GoogleDrive => "Google Drive",
        }
    }

    /// Where the player sees, and can withdraw, SaveVault's access.
    pub fn manage_access_url(self) -> &'static str {
        match self {
            Self::GoogleDrive => "https://myaccount.google.com/connections",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        let wanted = slug.trim().to_lowercase().replace(['_', ' '], "-");
        Self::ALL.into_iter().find(|kind| kind.slug() == wanted)
    }
}

impl std::fmt::Display for StorageProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_name())
    }
}

/// A signed-in storage account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageAccount {
    pub provider: StorageProviderKind,
    /// Whose it is, for people: an e-mail address for Google Drive.
    pub label: String,
    /// What the provider needs to open it again, in a form only the provider reads. Kept in
    /// `secrets.json`, never in `config.json`.
    #[serde(default, skip_serializing_if = "Secret::is_blank")]
    pub credential: Secret,
}

/// A registration with an OAuth provider (for Google, a client of the type "Desktop app").
/// Either built into SaveVault or made by the player and pasted in Settings > Cloud. Google
/// does not treat the secret of a desktop client as confidential: it opens nothing without
/// the player's own sign-in. It is still kept in `secrets.json`, never in `config.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthClient {
    pub id: String,
    #[serde(default, skip_serializing_if = "Secret::is_blank")]
    pub secret: Secret,
}

impl OAuthClient {
    pub fn is_complete(&self) -> bool {
        !self.id.trim().is_empty() && !self.secret.is_blank()
    }
}

/// Why a pasted Google key was not saved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GoogleKeyProblem {
    #[error("Paste both the client ID and the client secret.")]
    Incomplete,
    #[error(
        "That is not a client ID: Google's end in \"{GOOGLE_CLIENT_ID_SUFFIX}\". Copy it again from the key's page."
    )]
    NotAClientId,
    #[error(
        "The client ID and the secret look swapped: the ID is the one ending in \"{GOOGLE_CLIENT_ID_SUFFIX}\"."
    )]
    Swapped,
}

/// How every Google OAuth client ID ends.
pub const GOOGLE_CLIENT_ID_SUFFIX: &str = ".apps.googleusercontent.com";

/// Turns what the player pasted into a Google key, or says what is wrong with it.
pub fn standardize_google_key(
    client_id: &str,
    client_secret: &str,
) -> Result<OAuthClient, GoogleKeyProblem> {
    // Pasting from a web page often brings spaces or a line break along.
    let id: String = client_id.split_whitespace().collect();
    let secret: String = client_secret.split_whitespace().collect();
    if id.is_empty() || secret.is_empty() {
        return Err(GoogleKeyProblem::Incomplete);
    }
    if secret.ends_with(GOOGLE_CLIENT_ID_SUFFIX) {
        return Err(GoogleKeyProblem::Swapped);
    }
    if !id.ends_with(GOOGLE_CLIENT_ID_SUFFIX) {
        return Err(GoogleKeyProblem::NotAClientId);
    }
    Ok(OAuthClient {
        id,
        secret: Secret::new(secret),
    })
}

/// When the desktop app makes a backup by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupSchedule {
    #[default]
    Manual,
    Daily,
    Weekly,
}

impl BackupSchedule {
    pub const ALL: [Self; 3] = [Self::Manual, Self::Daily, Self::Weekly];

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Manual => "Only when I click",
            Self::Daily => "Every day",
            Self::Weekly => "Every week",
        }
    }

    fn interval(self) -> Option<Duration> {
        match self {
            Self::Manual => None,
            Self::Daily => Some(Duration::days(1)),
            Self::Weekly => Some(Duration::weeks(1)),
        }
    }
}

/// The newest backup this PC made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastBackup {
    pub name: String,
    pub revision: String,
    pub size_bytes: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudStorageSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<StorageAccount>,
    #[serde(default)]
    pub schedule: BackupSchedule,
    /// How many backups of this PC stay in the storage.
    #[serde(default = "default_keep")]
    pub keep: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup: Option<LastBackup>,
    /// When a backup was last made, or found not to be needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<DateTime<Utc>>,
    /// The Google key the player made, used to sign in instead of the built-in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_client: Option<OAuthClient>,
}

fn default_keep() -> u32 {
    DEFAULT_KEEP
}

impl Default for CloudStorageSettings {
    fn default() -> Self {
        Self {
            account: None,
            schedule: BackupSchedule::default(),
            keep: DEFAULT_KEEP,
            last_backup: None,
            last_checked_at: None,
            google_client: None,
        }
    }
}

impl CloudStorageSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Signing in to the same account again keeps what is known about its backups.
    pub fn connect(&mut self, account: StorageAccount) {
        let is_same_account = self.account.as_ref().is_some_and(|known| {
            known.provider == account.provider && known.label == account.label
        });
        if !is_same_account {
            self.forget_backups();
        }
        self.account = Some(account);
    }

    /// Forgets the account on this PC. The backups stay in the storage.
    pub fn disconnect(&mut self) -> Option<StorageAccount> {
        self.forget_backups();
        self.account.take()
    }

    fn forget_backups(&mut self) {
        self.last_backup = None;
        self.last_checked_at = None;
    }

    pub fn record_backup(&mut self, backup: LastBackup) {
        self.last_checked_at = Some(backup.created_at);
        self.last_backup = Some(backup);
    }

    /// A clock that was set back does not postpone the next backup.
    pub fn is_due(&self, now: DateTime<Utc>) -> bool {
        let (Some(_), Some(interval)) = (&self.account, self.schedule.interval())
        else {
            return false;
        };
        self.last_checked_at
            .is_none_or(|checked| checked > now || now - checked >= interval)
    }

    /// Why a connected account cannot be used, if it cannot.
    pub fn missing_sign_in(&self) -> Option<String> {
        let account = self.account.as_ref()?;
        account.credential.is_blank().then(|| {
            format!(
                "{} is connected for backups, but its sign-in is missing. Connect it again in Settings > Cloud or with --storage-connect {}.",
                account.provider,
                account.provider.slug()
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT_ID: &str = "1234-abc.apps.googleusercontent.com";

    #[test]
    fn a_pasted_google_key_is_trimmed_and_kept() {
        let key =
            standardize_google_key(&format!("  {CLIENT_ID}\n"), " GOCSPX-s3cret ")
                .unwrap();
        assert_eq!(key.id, CLIENT_ID);
        assert_eq!(key.secret.expose(), "GOCSPX-s3cret");
        assert!(key.is_complete());
    }

    #[test]
    fn a_google_key_that_is_half_pasted_swapped_or_not_an_id_is_refused() {
        assert_eq!(
            standardize_google_key(CLIENT_ID, "  "),
            Err(GoogleKeyProblem::Incomplete)
        );
        assert_eq!(
            standardize_google_key("GOCSPX-s3cret", CLIENT_ID),
            Err(GoogleKeyProblem::Swapped)
        );
        assert_eq!(
            standardize_google_key("my-project", "GOCSPX-s3cret"),
            Err(GoogleKeyProblem::NotAClientId)
        );
    }

    fn account(label: &str) -> StorageAccount {
        StorageAccount {
            provider: StorageProviderKind::GoogleDrive,
            label: label.into(),
            credential: Secret::new("token"),
        }
    }

    fn backup_at(created_at: DateTime<Utc>) -> LastBackup {
        LastBackup {
            name: "a.bundle".into(),
            revision: "abc".into(),
            size_bytes: 1,
            created_at,
        }
    }

    #[test]
    fn a_backup_is_due_once_the_interval_has_passed_and_only_with_an_account() {
        let now = Utc::now();
        let mut settings = CloudStorageSettings {
            schedule: BackupSchedule::Daily,
            ..Default::default()
        };
        assert!(!settings.is_due(now), "nothing is connected");

        settings.connect(account("me"));
        assert!(settings.is_due(now), "never backed up");

        settings.record_backup(backup_at(now));
        assert!(!settings.is_due(now + Duration::hours(23)));
        assert!(settings.is_due(now + Duration::hours(24)));
        assert!(settings.is_due(now - Duration::days(3)), "clock set back");

        settings.schedule = BackupSchedule::Manual;
        assert!(!settings.is_due(now + Duration::days(400)));
    }

    #[test]
    fn another_account_forgets_the_last_backup_and_the_same_one_keeps_it() {
        let mut settings = CloudStorageSettings::default();
        settings.connect(account("me"));
        settings.record_backup(backup_at(Utc::now()));

        settings.connect(account("me"));
        assert!(settings.last_backup.is_some());

        settings.connect(account("someone else"));
        assert!(settings.last_backup.is_none());
        assert!(settings.last_checked_at.is_none());
    }

    #[test]
    fn an_account_without_its_credential_says_how_to_connect_again() {
        let mut settings = CloudStorageSettings::default();
        assert_eq!(settings.missing_sign_in(), None);

        settings.connect(StorageAccount {
            credential: Secret::default(),
            ..account("me")
        });

        let problem = settings.missing_sign_in().unwrap();
        assert!(
            problem.contains("--storage-connect google-drive"),
            "{problem}"
        );
    }

    #[test]
    fn provider_names_are_read_forgivingly() {
        for name in ["google-drive", "Google Drive", "GOOGLE_DRIVE "] {
            assert_eq!(
                StorageProviderKind::from_slug(name),
                Some(StorageProviderKind::GoogleDrive),
                "{name}"
            );
        }
        assert_eq!(StorageProviderKind::from_slug("dropbox"), None);
    }
}
