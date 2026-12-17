//! An in-memory storage provider for testing callers of the ports.

use super::{
    BackupStore, NewBackup, SignInSession, StorageAccount, StorageError,
    StorageProvider, StorageProviderKind, StoredBackup, TransferProgress,
    TransferWatch,
};
use crate::models::Secret;
use chrono::Utc;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

/// Nobody is listening, and nobody stops it.
pub const UNWATCHED: TransferWatch<'static> = TransferWatch {
    on_progress: &|_| {},
    stop_requested: &|| false,
};

#[derive(Default)]
struct Contents {
    files: Vec<(StoredBackup, Vec<u8>)>,
    uploads: usize,
    trash_refused: bool,
}

/// Clones share what is stored, as two sign-ins to one account do.
#[derive(Clone, Default)]
pub struct FakeStorage {
    contents: Arc<Mutex<Contents>>,
}

impl FakeStorage {
    fn contents(&self) -> MutexGuard<'_, Contents> {
        self.contents.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn refuse_trash(&self) {
        self.contents().trash_refused = true;
    }

    pub fn damage_contents(&self) {
        for (_, bytes) in &mut self.contents().files {
            bytes.reverse();
        }
    }

    pub fn account() -> StorageAccount {
        StorageAccount {
            provider: StorageProviderKind::GoogleDrive,
            label: "player@example.com".into(),
            credential: Secret::new("fake-credential"),
        }
    }
}

impl StorageProvider for FakeStorage {
    fn kind(&self) -> StorageProviderKind {
        StorageProviderKind::GoogleDrive
    }

    fn sign_in(
        &self,
        session: &SignInSession<'_>,
    ) -> Result<StorageAccount, StorageError> {
        (session.open_page)("http://127.0.0.1:1/start");
        if (session.stop_requested)() {
            return Err(StorageError::SignInCancelled {
                provider: self.kind(),
            });
        }
        Ok(Self::account())
    }

    fn open(
        &self,
        _account: &StorageAccount,
    ) -> Result<Box<dyn BackupStore>, StorageError> {
        Ok(Box::new(self.clone()))
    }
}

impl BackupStore for FakeStorage {
    fn upload(
        &self,
        backup: &NewBackup<'_>,
        watch: &TransferWatch<'_>,
    ) -> Result<StoredBackup, StorageError> {
        watch.check()?;
        let bytes =
            fs::read(backup.file).map_err(StorageError::local_file(backup.file))?;
        let mut contents = self.contents();
        contents.uploads += 1;
        let stored = StoredBackup {
            id: format!("file-{}", contents.uploads),
            created_at: Utc::now(),
            details: backup.details.clone(),
        };
        (watch.on_progress)(TransferProgress {
            done_bytes: bytes.len() as u64,
            total_bytes: bytes.len() as u64,
        });
        contents.files.push((stored.clone(), bytes));
        Ok(stored)
    }

    fn list(&self) -> Result<Vec<StoredBackup>, StorageError> {
        let contents = self.contents();
        Ok(contents
            .files
            .iter()
            .rev()
            .map(|(stored, _)| stored.clone())
            .collect())
    }

    fn download(
        &self,
        backup: &StoredBackup,
        destination: &Path,
        watch: &TransferWatch<'_>,
    ) -> Result<(), StorageError> {
        watch.check()?;
        let contents = self.contents();
        let (_, bytes) = contents
            .files
            .iter()
            .find(|(stored, _)| stored.id == backup.id)
            .ok_or_else(|| StorageError::BackupNotFound {
                wanted: backup.id.clone(),
            })?;
        fs::write(destination, bytes).map_err(StorageError::local_file(destination))
    }

    fn move_to_trash(&self, backup: &StoredBackup) -> Result<(), StorageError> {
        let mut contents = self.contents();
        if contents.trash_refused {
            return Err(StorageError::Rejected {
                provider: self.kind(),
                step: "moving a backup to the trash",
                status: 403,
                reason: "not allowed".into(),
            });
        }
        contents.files.retain(|(stored, _)| stored.id != backup.id);
        Ok(())
    }
}
