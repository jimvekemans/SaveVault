//! The two ports a storage provider implements, and the registry of the ones there are.

use super::google_drive::GoogleDrive;
use super::{OAuthClient, StorageAccount, StorageError, StorageProviderKind};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;

/// A cloud storage service: signs the player in and opens their storage.
pub trait StorageProvider: Send + Sync {
    fn kind(&self) -> StorageProviderKind;

    /// Whether this copy of SaveVault can sign in without a key the player made.
    fn has_built_in_client(&self) -> bool {
        true
    }

    /// Lets the player sign in (in their browser) and returns the account to remember.
    fn sign_in(
        &self,
        session: &SignInSession<'_>,
    ) -> Result<StorageAccount, StorageError>;

    /// Cheap: nothing is sent until the store is used.
    fn open(
        &self,
        account: &StorageAccount,
    ) -> Result<Box<dyn BackupStore>, StorageError>;
}

/// What signing in needs from whoever started it.
pub struct SignInSession<'a> {
    /// Shows the player this address, in their browser.
    pub open_page: &'a dyn Fn(&str),
    pub stop_requested: &'a dyn Fn() -> bool,
    /// The key the player made for this provider, if they made one. It wins over the
    /// built-in one.
    pub own_client: Option<&'a OAuthClient>,
}

/// The backups in one storage account. Only files SaveVault put there are ever seen.
pub trait BackupStore: Send + Sync {
    /// Returns once the provider holds the whole file and it is the one that was sent.
    fn upload(
        &self,
        backup: &NewBackup<'_>,
        watch: &TransferWatch<'_>,
    ) -> Result<StoredBackup, StorageError>;

    /// Every backup, from every PC, newest first.
    fn list(&self) -> Result<Vec<StoredBackup>, StorageError>;

    /// Writes the backup's contents to `destination`, replacing what is there.
    fn download(
        &self,
        backup: &StoredBackup,
        destination: &Path,
        watch: &TransferWatch<'_>,
    ) -> Result<(), StorageError>;

    /// Puts the backup where the player can still get it back for a while.
    fn move_to_trash(&self, backup: &StoredBackup) -> Result<(), StorageError>;
}

/// What is recorded with a backup, wherever it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupDetails {
    pub name: String,
    /// The PC that made it; each PC only cleans up its own.
    pub machine: String,
    /// The newest snapshot in it.
    pub revision: String,
    pub size_bytes: u64,
    /// SHA-256 in lowercase hex; `None` when the provider does not say.
    pub sha256: Option<String>,
}

/// A file on this PC, about to be uploaded.
pub struct NewBackup<'a> {
    pub file: &'a Path,
    pub details: &'a BackupDetails,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoredBackup {
    /// The provider's own name for the file.
    pub id: String,
    pub created_at: DateTime<Utc>,
    #[serde(flatten)]
    pub details: BackupDetails,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransferProgress {
    pub done_bytes: u64,
    pub total_bytes: u64,
}

impl TransferProgress {
    pub fn fraction(self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.done_bytes as f64 / self.total_bytes as f64) as f32
    }
}

/// Whoever waits for a transfer: hears how far it is, and may call it off.
pub struct TransferWatch<'a> {
    pub on_progress: &'a dyn Fn(TransferProgress),
    pub stop_requested: &'a dyn Fn() -> bool,
}

impl TransferWatch<'_> {
    /// `Err(Stopped)` once the transfer was called off.
    pub fn check(&self) -> Result<(), StorageError> {
        if (self.stop_requested)() {
            return Err(StorageError::Stopped);
        }
        Ok(())
    }
}

/// The providers this copy of SaveVault can use.
#[derive(Clone)]
pub struct StorageProviders {
    providers: Vec<Arc<dyn StorageProvider>>,
}

impl StorageProviders {
    pub fn new(providers: Vec<Arc<dyn StorageProvider>>) -> Self {
        Self { providers }
    }

    /// The real services.
    pub fn live() -> Self {
        Self::new(vec![Arc::new(GoogleDrive::from_environment())])
    }

    pub fn get(
        &self,
        kind: StorageProviderKind,
    ) -> Result<&dyn StorageProvider, StorageError> {
        self.providers
            .iter()
            .find(|provider| provider.kind() == kind)
            .map(AsRef::as_ref)
            .ok_or(StorageError::NotSetUp {
                provider: kind,
                missing: "support for it",
            })
    }

    /// The storage the player connected.
    pub fn open(
        &self,
        account: Option<&StorageAccount>,
    ) -> Result<Box<dyn BackupStore>, StorageError> {
        let account = account.ok_or(StorageError::NotConnected)?;
        if account.credential.is_blank() {
            return Err(StorageError::SignInExpired {
                provider: account.provider,
                reason: "it is missing from secrets.json".into(),
            });
        }
        self.get(account.provider)?.open(account)
    }
}
