//! Backups of the whole save history in the player's own cloud storage.
//!
//! Independent of cloud sync: sync keeps two PCs the same through a git repository, this puts
//! a complete copy of the history in one file in a storage account. Nothing here knows which
//! provider it talks to: a provider is an adapter behind [`StorageProvider`] (signing in) and
//! [`BackupStore`] (the files). To add one, implement both, add its [`StorageProviderKind`]
//! and register it in [`StorageProviders::live`].

mod backup;
mod error;
pub mod google_drive;
mod provider;
mod settings;
pub mod testing;

pub use backup::{
    Preparation, PreparedBackup, SendReport, SendRequest, WhenUnchanged,
    download_backup, expired_backups, find_backup, prepare_backup,
};
pub use error::StorageError;
pub use provider::{
    BackupDetails, BackupStore, NewBackup, SignInSession, StorageProvider,
    StorageProviders, StoredBackup, TransferProgress, TransferWatch,
};
pub use settings::{
    BackupSchedule, CloudStorageSettings, DEFAULT_KEEP, GOOGLE_CLIENT_ID_SUFFIX,
    GoogleKeyProblem, LastBackup, OAuthClient, StorageAccount, StorageProviderKind,
    standardize_google_key,
};
