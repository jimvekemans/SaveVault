//! What can go wrong between this PC and a storage provider, in words that say what to do.

use super::StorageProviderKind;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error(
        "This copy of SaveVault cannot sign in to {provider}: it was built without {missing}. \"Signing in to Google Drive\" in the README says how to set it."
    )]
    NotSetUp {
        provider: StorageProviderKind,
        missing: &'static str,
    },
    #[error(
        "Signing in to {provider} needs a Google key (a client ID and secret). Make one and paste it in Settings > Cloud; the command line also reads {id_variable} and {secret_variable}."
    )]
    KeyNeeded {
        provider: StorageProviderKind,
        id_variable: &'static str,
        secret_variable: &'static str,
    },
    #[error(
        "No cloud storage is connected. Connect one in Settings > Cloud or with --storage-connect."
    )]
    NotConnected,
    #[error("Signing in to {provider} was cancelled.")]
    SignInCancelled { provider: StorageProviderKind },
    #[error(
        "Signing in to {provider} was not finished within {minutes} minutes. Start it again when you are ready."
    )]
    SignInTimedOut {
        provider: StorageProviderKind,
        minutes: u64,
    },
    #[error("{provider} did not let SaveVault in: {reason}")]
    SignInRefused {
        provider: StorageProviderKind,
        reason: String,
    },
    #[error(
        "The sign-in for {provider} no longer works ({reason}). Connect it again in Settings > Cloud or with --storage-connect."
    )]
    SignInExpired {
        provider: StorageProviderKind,
        reason: String,
    },
    #[error("Your {provider} is full. Free some space there, or keep fewer backups.")]
    StorageFull { provider: StorageProviderKind },
    #[error("{provider} could not be reached ({step}): {reason}")]
    Unreachable {
        provider: StorageProviderKind,
        step: &'static str,
        reason: String,
    },
    #[error("{provider} refused {step} (HTTP {status}): {reason}")]
    Rejected {
        provider: StorageProviderKind,
        step: &'static str,
        status: u16,
        reason: String,
    },
    #[error(
        "There is no backup called '{wanted}' in your cloud storage. --storage-list shows them."
    )]
    BackupNotFound { wanted: String },
    #[error(
        "'{name}' did not arrive the way it was sent, so it is not used. Try again."
    )]
    Damaged { name: String },
    #[error("{path} already exists. Choose another file name; nothing is overwritten.")]
    DestinationExists { path: PathBuf },
    #[error("{path} could not be read or written: {source}")]
    LocalFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("The snapshot history could not be packed into one file: {0:#}")]
    History(anyhow::Error),
    #[error("Stopped before it was finished; nothing was recorded.")]
    Stopped,
}

impl StorageError {
    pub(super) fn local_file(
        path: &std::path::Path,
    ) -> impl FnOnce(std::io::Error) -> Self {
        let path = path.to_path_buf();
        move |source| Self::LocalFile { path, source }
    }

    /// Trying the same request again in a moment may work.
    pub(super) fn is_passing(&self) -> bool {
        match self {
            Self::Unreachable { .. } => true,
            Self::Rejected { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}
