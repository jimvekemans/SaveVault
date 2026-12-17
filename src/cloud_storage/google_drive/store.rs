//! Backups as files in the player's Google Drive.
//!
//! SaveVault's files are recognised by a property only SaveVault can see, not by their name,
//! so the player may rename or move them.

use super::PROVIDER;
use super::api::{ApiCall, DriveApi, Method, Reply, read_json, refusal, unreachable};
use crate::cloud_storage::{
    BackupDetails, BackupStore, NewBackup, StorageError, StoredBackup,
    TransferProgress, TransferWatch,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

const FOLDER_NAME: &str = "SaveVault Backups";
const FOLDER_TYPE: &str = "application/vnd.google-apps.folder";
const FILE_TYPE: &str = "application/octet-stream";
const FILE_FIELDS: &str = "id,name,size,createdTime,sha256Checksum,appProperties";
const THIS_FOLDER: &str =
    "appProperties has { key='savevault' and value='folder' } and trashed = false";
const BACKUP_FILES: &str =
    "appProperties has { key='savevault' and value='history' } and trashed = false";

/// Drive takes parts in multiples of 256 KiB. Larger parts are faster and cost more memory
/// and more to send again after a failure.
const PART_BYTES: u64 = 8 * 1024 * 1024;
const ATTEMPTS: u32 = 5;
/// Drive refuses a property whose name and value together pass 124 bytes.
const LONGEST_PROPERTY: usize = 100;

pub(super) struct DriveStore {
    api: DriveApi,
    part_bytes: u64,
    first_retry_wait: Duration,
}

impl DriveStore {
    pub(super) fn new(api: DriveApi) -> Self {
        Self {
            api,
            part_bytes: PART_BYTES,
            first_retry_wait: Duration::from_secs(1),
        }
    }

    #[cfg(test)]
    pub(super) fn with_small_quick_parts(mut self, part_bytes: u64) -> Self {
        self.part_bytes = part_bytes;
        self.first_retry_wait = Duration::from_millis(1);
        self
    }

    /// Runs `attempt` until it works, the problem is one that will not pass, or the patience
    /// is used up. Waits twice as long each time.
    fn with_retries<T>(
        &self,
        watch: &TransferWatch<'_>,
        mut attempt: impl FnMut() -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let mut wait = self.first_retry_wait;
        for _ in 1..ATTEMPTS {
            watch.check()?;
            match attempt() {
                Err(problem) if problem.is_passing() => std::thread::sleep(wait),
                outcome => return outcome,
            }
            wait *= 2;
        }
        attempt()
    }

    fn find_or_create_folder(&self) -> Result<String, StorageError> {
        const STEP: &str = "preparing the backup folder";
        #[derive(Deserialize)]
        struct Folder {
            id: String,
        }
        #[derive(Deserialize)]
        struct Found {
            files: Vec<Folder>,
        }
        let found: Found = self.api.fetch(&ApiCall {
            step: STEP,
            method: Method::Get,
            path: "/drive/v3/files",
            query: &[
                ("q", THIS_FOLDER),
                ("orderBy", "createdTime"),
                ("pageSize", "1"),
                ("fields", "files(id)"),
            ],
            headers: &[],
            json: None,
        })?;
        if let Some(folder) = found.files.into_iter().next() {
            return Ok(folder.id);
        }
        let created: Folder = self.api.fetch(&ApiCall {
            step: STEP,
            method: Method::Post,
            path: "/drive/v3/files",
            query: &[("fields", "id")],
            headers: &[],
            json: Some(serde_json::json!({
                "name": FOLDER_NAME,
                "mimeType": FOLDER_TYPE,
                "appProperties": { "savevault": "folder" },
            })),
        })?;
        Ok(created.id)
    }

    /// Announces the file and returns the address its parts go to. The address alone gives
    /// access to this one upload, so it is never logged.
    fn open_upload(
        &self,
        details: &BackupDetails,
        folder_id: &str,
    ) -> Result<String, StorageError> {
        const STEP: &str = "starting the upload";
        let size = details.size_bytes.to_string();
        let reply = self.api.send(&ApiCall {
            step: STEP,
            method: Method::Post,
            path: "/upload/drive/v3/files",
            query: &[("uploadType", "resumable"), ("fields", FILE_FIELDS)],
            headers: &[
                ("X-Upload-Content-Type", FILE_TYPE),
                ("X-Upload-Content-Length", &size),
            ],
            json: Some(serde_json::json!({
                "name": details.name,
                "mimeType": FILE_TYPE,
                "parents": [folder_id],
                "appProperties": {
                    "savevault": "history",
                    "machine": shorten(&details.machine),
                    "revision": shorten(&details.revision),
                },
            })),
        })?;
        header(&reply, "Location").ok_or(StorageError::Unreachable {
            provider: PROVIDER,
            step: STEP,
            reason: "Google gave no address to send the file to".into(),
        })
    }

    fn send_parts(
        &self,
        upload: &Upload<'_>,
        watch: &TransferWatch<'_>,
    ) -> Result<DriveFile, StorageError> {
        let mut file =
            File::open(upload.file).map_err(StorageError::local_file(upload.file))?;
        let total_bytes = upload.total_bytes;
        let mut sent = 0;
        loop {
            (watch.on_progress)(TransferProgress {
                done_bytes: sent,
                total_bytes,
            });
            let part = read_part(&mut file, sent, self.part_bytes)
                .map_err(StorageError::local_file(upload.file))?;
            let mut is_retry = false;
            let state = self.with_retries(watch, || {
                // A part whose answer got lost may have arrived: Drive knows how much it has.
                if std::mem::replace(&mut is_retry, true) {
                    self.ask_upload_state(upload)
                } else {
                    self.send_part(upload, sent, &part)
                }
            })?;
            match state {
                UploadState::Finished(stored) => return Ok(*stored),
                UploadState::Has { bytes } => sent = bytes,
            }
        }
    }

    fn send_part(
        &self,
        upload: &Upload<'_>,
        from: u64,
        part: &[u8],
    ) -> Result<UploadState, StorageError> {
        let range = format!(
            "bytes {from}-{}/{}",
            from + part.len() as u64 - 1,
            upload.total_bytes
        );
        self.put(upload, &range, part)
    }

    fn ask_upload_state(
        &self,
        upload: &Upload<'_>,
    ) -> Result<UploadState, StorageError> {
        self.put(upload, &format!("bytes */{}", upload.total_bytes), &[])
    }

    fn put(
        &self,
        upload: &Upload<'_>,
        range: &str,
        part: &[u8],
    ) -> Result<UploadState, StorageError> {
        const STEP: &str = "uploading the backup";
        let mut reply = self
            .api
            .agent
            .put(upload.address)
            .header("Content-Range", range)
            .send(part)
            .map_err(unreachable(STEP))?;
        match reply.status().as_u16() {
            200 | 201 => Ok(UploadState::Finished(Box::new(read_json(
                &mut reply, STEP,
            )?))),
            // "bytes=0-1048575"; no header at all when nothing has arrived yet.
            308 => Ok(UploadState::Has {
                bytes: header(&reply, "Range")
                    .and_then(|range| range.rsplit_once('-')?.1.parse::<u64>().ok())
                    .map_or(0, |last_byte| last_byte + 1),
            }),
            _ => Err(refusal(&mut reply, STEP)),
        }
    }
}

/// An upload Drive has agreed to.
struct Upload<'a> {
    address: &'a str,
    file: &'a Path,
    total_bytes: u64,
}

enum UploadState {
    Finished(Box<DriveFile>),
    Has { bytes: u64 },
}

fn read_part(file: &mut File, from: u64, longest: u64) -> std::io::Result<Vec<u8>> {
    let mut part = Vec::new();
    file.seek(SeekFrom::Start(from))?;
    file.take(longest).read_to_end(&mut part)?;
    if part.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "the file became shorter while it was being sent",
        ));
    }
    Ok(part)
}

fn header(reply: &Reply, name: &str) -> Option<String> {
    reply
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

/// The start of `text`, as much as a property may hold.
fn shorten(text: &str) -> &str {
    &text[..text.floor_char_boundary(LONGEST_PROPERTY)]
}

/// A file as Drive describes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFile {
    id: String,
    name: String,
    /// Drive writes 64-bit numbers as text.
    #[serde(default)]
    size: String,
    created_time: DateTime<Utc>,
    #[serde(default)]
    sha256_checksum: Option<String>,
    #[serde(default)]
    app_properties: Properties,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Properties {
    machine: String,
    revision: String,
}

impl From<DriveFile> for StoredBackup {
    fn from(file: DriveFile) -> Self {
        Self {
            id: file.id,
            created_at: file.created_time,
            details: BackupDetails {
                name: file.name,
                machine: file.app_properties.machine,
                revision: file.app_properties.revision,
                size_bytes: file.size.parse().unwrap_or(0),
                sha256: file.sha256_checksum,
            },
        }
    }
}

/// True when Drive holds the file that was sent.
fn is_what_was_sent(stored: &BackupDetails, sent: &BackupDetails) -> bool {
    let same_contents = match (&stored.sha256, &sent.sha256) {
        (Some(stored), Some(sent)) => stored.eq_ignore_ascii_case(sent),
        _ => true,
    };
    stored.size_bytes == sent.size_bytes && same_contents
}

impl BackupStore for DriveStore {
    fn upload(
        &self,
        backup: &NewBackup<'_>,
        watch: &TransferWatch<'_>,
    ) -> Result<StoredBackup, StorageError> {
        watch.check()?;
        let folder_id = self.find_or_create_folder()?;
        let address = self.open_upload(backup.details, &folder_id)?;
        let stored = self.send_parts(
            &Upload {
                address: &address,
                file: backup.file,
                total_bytes: backup.details.size_bytes,
            },
            watch,
        )?;
        let stored = StoredBackup::from(stored);
        if !is_what_was_sent(&stored.details, backup.details) {
            let _ = self.move_to_trash(&stored);
            return Err(StorageError::Damaged {
                name: backup.details.name.clone(),
            });
        }
        Ok(stored)
    }

    fn list(&self) -> Result<Vec<StoredBackup>, StorageError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Page {
            files: Vec<DriveFile>,
            #[serde(default)]
            next_page_token: Option<String>,
        }
        let fields = format!("nextPageToken,files({FILE_FIELDS})");
        let mut backups: Vec<StoredBackup> = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut query = vec![
                ("q", BACKUP_FILES),
                ("pageSize", "100"),
                ("fields", fields.as_str()),
            ];
            if let Some(token) = &page_token {
                query.push(("pageToken", token));
            }
            let page: Page = self.api.fetch(&ApiCall {
                step: "listing the backups",
                method: Method::Get,
                path: "/drive/v3/files",
                query: &query,
                headers: &[],
                json: None,
            })?;
            backups.extend(page.files.into_iter().map(StoredBackup::from));
            page_token = page.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        backups.sort_by_key(|backup| std::cmp::Reverse(backup.created_at));
        Ok(backups)
    }

    fn download(
        &self,
        backup: &StoredBackup,
        destination: &Path,
        watch: &TransferWatch<'_>,
    ) -> Result<(), StorageError> {
        const STEP: &str = "downloading the backup";
        let mut file =
            File::create(destination).map_err(StorageError::local_file(destination))?;
        let path = format!("/drive/v3/files/{}", backup.id);
        let total_bytes = backup.details.size_bytes;
        let mut done = 0;
        while done < total_bytes {
            (watch.on_progress)(TransferProgress {
                done_bytes: done,
                total_bytes,
            });
            let last = (done + self.part_bytes).min(total_bytes) - 1;
            let range = format!("bytes={done}-{last}");
            let wanted = last + 1 - done;
            let part = self.with_retries(watch, || {
                let reply = self.api.send(&ApiCall {
                    step: STEP,
                    method: Method::Get,
                    path: &path,
                    query: &[("alt", "media")],
                    headers: &[("Range", &range)],
                    json: None,
                })?;
                let part = reply
                    .into_body()
                    .into_with_config()
                    .limit(wanted + 1)
                    .read_to_vec()
                    .map_err(unreachable(STEP))?;
                if part.len() as u64 != wanted {
                    return Err(StorageError::Unreachable {
                        provider: PROVIDER,
                        step: STEP,
                        reason: "a part arrived incomplete".into(),
                    });
                }
                Ok(part)
            })?;
            file.write_all(&part)
                .map_err(StorageError::local_file(destination))?;
            done += wanted;
        }
        file.sync_all()
            .map_err(StorageError::local_file(destination))
    }

    fn move_to_trash(&self, backup: &StoredBackup) -> Result<(), StorageError> {
        self.api
            .send(&ApiCall {
                step: "moving an old backup to the trash",
                method: Method::Patch,
                path: &format!("/drive/v3/files/{}", backup.id),
                query: &[("fields", "id")],
                headers: &[],
                json: Some(serde_json::json!({ "trashed": true })),
            })
            .map(|_| ())
    }
}
