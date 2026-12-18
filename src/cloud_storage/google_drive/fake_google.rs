//! Google as far as SaveVault talks to it, on a port of this PC: the whole adapter is tested
//! over real HTTP, with the answers (and refusals) Google documents.

use super::api::DriveApi;
use super::store::DriveStore;
use super::{
    DriveCredential, Endpoints, GoogleDrive, OAuthClient, PROVIDER, SCOPE,
    StorageError, StorageProvider,
};
use crate::cloud_storage::testing::UNWATCHED;
use crate::cloud_storage::{
    BackupDetails, BackupStore, NewBackup, SignInSession, TransferWatch,
};
use crate::models::Secret;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};

const PART: u64 = 1000;

#[derive(Clone, Default)]
struct StoredFile {
    metadata: Value,
    bytes: Vec<u8>,
    trashed: bool,
}

#[derive(Default)]
struct Google {
    files: Vec<StoredFile>,
    /// The upload in progress.
    upload: Option<StoredFile>,
    tokens_given: usize,
    /// How many of the next parts are answered with an error.
    failing_parts: usize,
    /// The next failing parts are stored all the same, as when only the answer gets lost.
    failing_parts_arrive: bool,
    /// Access tokens before this one are no longer accepted.
    oldest_valid_token: usize,
    sign_in_revoked: bool,
    storage_full: bool,
    damages_uploads: bool,
    granted_scope: String,
    part_requests: usize,
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.to_string().into_bytes(),
        }
    }

    fn refusal(status: u16, reason: &str) -> Self {
        Self::json(
            status,
            json!({ "error": { "code": status, "message": format!("refused: {reason}"), "errors": [{ "reason": reason }] } }),
        )
    }

    fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn with_header(mut self, name: &str, value: String) -> Self {
        self.headers.push((name.into(), value));
        self
    }
}

struct FakeGoogle {
    google: Arc<Mutex<Google>>,
    address: String,
}

impl FakeGoogle {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let google = Arc::new(Mutex::new(Google {
            granted_scope: SCOPE.into(),
            ..Default::default()
        }));
        let (shared, own_address) = (Arc::clone(&google), address.clone());
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let (shared, address) = (Arc::clone(&shared), own_address.clone());
                std::thread::spawn(move || {
                    let _ = answer_connection(connection, &shared, &address);
                });
            }
        });
        Self { google, address }
    }

    fn state(&self) -> MutexGuard<'_, Google> {
        self.google.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn endpoints(&self) -> Endpoints {
        Endpoints {
            authorize: format!("{}/consent", self.address),
            token: format!("{}/token", self.address),
            api: self.address.clone(),
        }
    }

    fn store(&self) -> DriveStore {
        let credential = DriveCredential {
            client_id: "client".into(),
            client_secret: Secret::new("secret"),
            refresh_token: Secret::new("refresh"),
        };
        DriveStore::new(DriveApi::new(credential, self.endpoints()))
            .with_small_quick_parts(PART)
    }

    fn provider(&self) -> GoogleDrive {
        GoogleDrive {
            client: OAuthClient {
                id: "client".into(),
                secret: Secret::new("secret"),
            },
            endpoints: self.endpoints(),
        }
    }
}

fn answer_connection(
    connection: TcpStream,
    google: &Mutex<Google>,
    address: &str,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(connection.try_clone()?);
    let mut writer = connection;
    while let Some(request) = read_request(&mut reader)? {
        let answer = google
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .answer(&request, address);
        write!(writer, "HTTP/1.1 {} Answer\r\n", answer.status)?;
        for (name, value) in &answer.headers {
            write!(writer, "{name}: {value}\r\n")?;
        }
        write!(writer, "Content-Length: {}\r\n\r\n", answer.body.len())?;
        writer.write_all(&answer.body)?;
        writer.flush()?;
    }
    Ok(())
}

fn read_request(reader: &mut BufReader<TcpStream>) -> std::io::Result<Option<Request>> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut words = line.split_whitespace().map(str::to_string);
    let (method, target) = (words.next().unwrap(), words.next().unwrap());
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        headers.insert(name.to_lowercase(), value.trim().to_string());
    }
    let length = headers
        .get("content-length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(Request {
        method,
        path: path.to_string(),
        query: query.to_string(),
        headers,
        body,
    }))
}

impl Google {
    fn answer(&mut self, request: &Request, address: &str) -> Answer {
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/token") => return self.give_token(request),
            // The address of an upload is its own permission.
            ("PUT", "/upload-session") => return self.take_part(request),
            _ => {}
        }
        if !self.accepts_token(request) {
            return Answer::refusal(401, "authError");
        }
        let file_id = request.path.strip_prefix("/drive/v3/files/");
        match (request.method.as_str(), request.path.as_str(), file_id) {
            ("GET", "/drive/v3/about", _) => Answer::json(
                200,
                json!({ "user": { "emailAddress": "player@example.com" } }),
            ),
            ("GET", "/drive/v3/files", _) => self.list(request),
            ("POST", "/drive/v3/files", _) => {
                let metadata = serde_json::from_slice(&request.body).unwrap();
                self.keep(StoredFile {
                    metadata,
                    ..Default::default()
                })
            }
            ("POST", "/upload/drive/v3/files", _) if self.storage_full => {
                Answer::refusal(403, "storageQuotaExceeded")
            }
            ("POST", "/upload/drive/v3/files", _) => {
                self.upload = Some(StoredFile {
                    metadata: serde_json::from_slice(&request.body).unwrap(),
                    ..Default::default()
                });
                Answer::empty(200)
                    .with_header("Location", format!("{address}/upload-session"))
            }
            ("GET", _, Some(id)) => self.give_part(id, request),
            ("PATCH", _, Some(id)) => {
                let file = self.file(id);
                file.trashed = true;
                Answer::json(200, json!({ "id": id }))
            }
            other => panic!("SaveVault sent something Google does not know: {other:?}"),
        }
    }

    fn give_token(&mut self, request: &Request) -> Answer {
        let form = String::from_utf8_lossy(&request.body).into_owned();
        if self.sign_in_revoked {
            return Answer::json(
                400,
                json!({ "error": "invalid_grant", "error_description": "Token has been expired or revoked." }),
            );
        }
        // A player's own key may sign in; a stored account refreshes with the built-in one.
        assert!(
            form.contains("client_id=client") || form.contains("client_id=mine"),
            "{form}"
        );
        self.tokens_given += 1;
        let mut reply = json!({
            "access_token": format!("access-{}", self.tokens_given),
            "expires_in": 3600,
            "scope": self.granted_scope,
        });
        if form.contains("grant_type=authorization_code") {
            assert!(form.contains("code=the%2Fcode"), "{form}");
            assert!(form.contains("code_verifier="), "{form}");
            reply["refresh_token"] = json!("refresh");
        } else {
            assert!(form.contains("refresh_token=refresh"), "{form}");
        }
        Answer::json(200, reply)
    }

    fn accepts_token(&self, request: &Request) -> bool {
        request
            .headers
            .get("authorization")
            .and_then(|value| value.strip_prefix("Bearer access-"))
            .and_then(|number| number.parse::<usize>().ok())
            .is_some_and(|number| number >= self.oldest_valid_token)
    }

    fn file(&mut self, id: &str) -> &mut StoredFile {
        let index: usize = id.strip_prefix("id-").unwrap().parse().unwrap();
        &mut self.files[index]
    }

    fn keep(&mut self, mut file: StoredFile) -> Answer {
        if self.damages_uploads {
            file.bytes.reverse();
        }
        self.files.push(file);
        Answer::json(200, self.describe(self.files.len() - 1))
    }

    fn describe(&self, index: usize) -> Value {
        let file = &self.files[index];
        let sha256: String = Sha256::digest(&file.bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        json!({
            "id": format!("id-{index}"),
            "name": file.metadata["name"],
            "size": file.bytes.len().to_string(),
            "createdTime": format!("2026-12-17T10:00:{index:02}.000Z"),
            "sha256Checksum": sha256,
            "appProperties": file.metadata["appProperties"],
        })
    }

    /// Two files a page, so paging is always exercised.
    fn list(&self, request: &Request) -> Answer {
        let wants_folder = request.query.contains("folder");
        let wanted = if wants_folder { "folder" } else { "history" };
        let matching: Vec<Value> = (0..self.files.len())
            .filter(|index| !self.files[*index].trashed)
            .filter(|index| {
                self.files[*index].metadata["appProperties"]["savevault"] == wanted
            })
            .map(|index| self.describe(index))
            .collect();
        let start: usize = request
            .query
            .split('&')
            .find_map(|pair| pair.strip_prefix("pageToken="))
            .map_or(0, |token| token.parse().unwrap());
        let end = (start + 2).min(matching.len());
        let mut page = json!({ "files": matching[start..end] });
        if end < matching.len() {
            page["nextPageToken"] = json!(end.to_string());
        }
        Answer::json(200, page)
    }

    fn take_part(&mut self, request: &Request) -> Answer {
        let range = &request.headers["content-range"];
        let (span, total) = range
            .strip_prefix("bytes ")
            .unwrap()
            .split_once('/')
            .unwrap();
        let total: usize = total.parse().unwrap();
        let fails = self.failing_parts > 0 && span != "*";
        if span != "*" {
            self.part_requests += 1;
            let from: usize = span.split_once('-').unwrap().0.parse().unwrap();
            let upload = self.upload.as_mut().unwrap();
            assert_eq!(from, upload.bytes.len(), "a part was skipped or repeated");
            if !fails || self.failing_parts_arrive {
                upload.bytes.extend_from_slice(&request.body);
            }
        }
        if fails {
            self.failing_parts -= 1;
            return Answer::refusal(503, "backendError");
        }
        let received = self.upload.as_ref().unwrap().bytes.len();
        if received == total {
            let finished = self.upload.take().unwrap();
            return self.keep(finished);
        }
        let more = Answer::empty(308);
        if received == 0 {
            return more;
        }
        more.with_header("Range", format!("bytes=0-{}", received - 1))
    }

    fn give_part(&mut self, id: &str, request: &Request) -> Answer {
        let range = request.headers["range"].strip_prefix("bytes=").unwrap();
        let (from, last) = range.split_once('-').unwrap();
        let (from, last): (usize, usize) =
            (from.parse().unwrap(), last.parse().unwrap());
        Answer {
            status: 206,
            headers: Vec::new(),
            body: self.file(id).bytes[from..=last].to_vec(),
        }
    }
}

/// A file to back up, and what SaveVault knows about it.
struct Sample {
    file: tempfile::NamedTempFile,
    bytes: Vec<u8>,
    details: BackupDetails,
}

fn sample(name: &str, size: usize) -> Sample {
    let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&bytes).unwrap();
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Sample {
        details: BackupDetails {
            name: name.into(),
            machine: "attic".into(),
            revision: "abc123".into(),
            size_bytes: size as u64,
            sha256: Some(sha256),
        },
        file,
        bytes,
    }
}

fn upload(
    store: &DriveStore,
    sample: &Sample,
) -> Result<crate::cloud_storage::StoredBackup, StorageError> {
    store.upload(
        &NewBackup {
            file: sample.file.path(),
            details: &sample.details,
        },
        &UNWATCHED,
    )
}

#[test]
fn a_backup_goes_up_in_parts_and_comes_back_byte_for_byte() {
    let google = FakeGoogle::start();
    let store = google.store();
    let sample = sample("a.bundle", 3500);

    let stored = upload(&store, &sample).unwrap();
    let back = tempfile::NamedTempFile::new().unwrap();
    store.download(&stored, back.path(), &UNWATCHED).unwrap();

    assert_eq!(std::fs::read(back.path()).unwrap(), sample.bytes);
    assert_eq!(google.state().part_requests, 4);
    assert_eq!(stored.details, sample.details);
    assert_eq!(google.state().tokens_given, 1, "the access token is reused");
}

#[test]
fn a_file_that_is_exactly_whole_parts_is_sent_once() {
    let google = FakeGoogle::start();

    upload(&google.store(), &sample("a.bundle", 2 * PART as usize)).unwrap();

    assert_eq!(google.state().part_requests, 2);
}

#[test]
fn a_part_that_fails_is_sent_again_and_one_that_arrived_is_not() {
    for arrives in [false, true] {
        let google = FakeGoogle::start();
        google.state().failing_parts = 1;
        google.state().failing_parts_arrive = arrives;
        let sample = sample("a.bundle", 2500);

        // The fake panics when a byte is skipped or sent twice.
        upload(&google.store(), &sample).unwrap();

        assert_eq!(google.state().files.last().unwrap().bytes, sample.bytes);
    }
}

#[test]
fn every_backup_goes_into_the_one_folder_and_the_list_is_complete_and_newest_first() {
    let google = FakeGoogle::start();
    let store = google.store();
    for name in ["1", "2", "3", "4", "5"] {
        upload(&store, &sample(name, 10)).unwrap();
    }

    let names: Vec<String> = store
        .list()
        .unwrap()
        .into_iter()
        .map(|backup| backup.details.name)
        .collect();

    assert_eq!(names, ["5", "4", "3", "2", "1"]);
    let state = google.state();
    let folders = state
        .files
        .iter()
        .filter(|file| file.metadata["name"] == "SaveVault Backups")
        .count();
    assert_eq!(folders, 1);
    assert_eq!(state.files[1].metadata["parents"], json!(["id-0"]));
}

#[test]
fn a_backup_in_the_trash_is_no_longer_listed() {
    let google = FakeGoogle::start();
    let store = google.store();
    let stored = upload(&store, &sample("a", 10)).unwrap();

    store.move_to_trash(&stored).unwrap();

    assert!(store.list().unwrap().is_empty());
}

#[test]
fn an_access_token_google_stops_accepting_is_renewed_once() {
    let google = FakeGoogle::start();
    let store = google.store();
    store.list().unwrap();
    google.state().oldest_valid_token = 2;

    store.list().unwrap();
    assert_eq!(google.state().tokens_given, 2);

    google.state().oldest_valid_token = 99;
    assert!(matches!(
        store.list(),
        Err(StorageError::SignInExpired { .. })
    ));
}

#[test]
fn a_withdrawn_sign_in_and_a_full_drive_say_what_to_do() {
    let google = FakeGoogle::start();
    google.state().storage_full = true;
    let full = upload(&google.store(), &sample("a", 10)).unwrap_err();
    google.state().sign_in_revoked = true;
    let revoked = google.store().list().unwrap_err();

    assert!(matches!(
        full,
        StorageError::StorageFull { provider: PROVIDER }
    ));
    assert!(matches!(revoked, StorageError::SignInExpired { .. }));
    assert!(
        revoked.to_string().contains("Connect it again"),
        "{revoked}"
    );
}

#[test]
fn an_upload_that_arrives_damaged_is_an_error_and_does_not_stay() {
    let google = FakeGoogle::start();
    let store = google.store();
    google.state().damages_uploads = true;

    let outcome = upload(&store, &sample("a", 500));

    assert!(matches!(outcome, Err(StorageError::Damaged { .. })));
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn a_transfer_that_is_called_off_stops_between_parts() {
    let google = FakeGoogle::start();
    let sample = sample("a", 5000);
    let sent_bytes = std::cell::Cell::new(0);

    let outcome = google.store().upload(
        &NewBackup {
            file: sample.file.path(),
            details: &sample.details,
        },
        &TransferWatch {
            on_progress: &|progress| sent_bytes.set(progress.done_bytes),
            stop_requested: &|| sent_bytes.get() >= 2 * PART,
        },
    );

    assert!(matches!(outcome, Err(StorageError::Stopped)));
    assert_eq!(google.state().part_requests, 2);
}

#[test]
fn a_server_that_is_not_there_is_reported_as_unreachable() {
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let mut google = FakeGoogle::start();
    google.address = format!("http://{closed_port}");

    assert!(matches!(
        google.store().list(),
        Err(StorageError::Unreachable { .. })
    ));
}

/// A browser whose player answers Google's question with `answer`.
fn browser_that_answers(answer: &'static str) -> impl Fn(&str) {
    move |start_page: &str| {
        let start_page = start_page.to_string();
        std::thread::spawn(move || {
            let browser: ureq::Agent = ureq::Agent::config_builder()
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false)
                .build()
                .into();
            let reply = browser.get(&start_page).call().unwrap();
            let consent = reply.headers()["location"].to_str().unwrap().to_string();
            let state = consent
                .split('&')
                .find_map(|pair| pair.strip_prefix("state="))
                .unwrap();
            let home = start_page.trim_end_matches("/start");
            // Another page guessing at the address changes nothing.
            let forged = browser
                .get(format!("{home}/?state=forged&code=evil"))
                .call()
                .unwrap();
            assert_eq!(forged.status(), 404);
            browser
                .get(format!("{home}/?state={state}&{answer}"))
                .call()
                .unwrap();
        });
    }
}

#[test]
fn signing_in_ends_with_an_account_that_opens_the_storage() {
    let google = FakeGoogle::start();
    let provider = google.provider();

    let account = provider
        .sign_in(&SignInSession {
            open_page: &browser_that_answers("code=the%2Fcode&scope=x"),
            stop_requested: &|| false,
            own_client: None,
        })
        .unwrap();

    assert_eq!(account.label, "player@example.com");
    assert!(provider.open(&account).unwrap().list().unwrap().is_empty());
}

#[test]
fn a_copy_without_a_key_signs_in_with_the_one_the_player_made() {
    let google = FakeGoogle::start();
    let mut provider = google.provider();
    provider.client = OAuthClient::default();
    assert!(!provider.has_built_in_client());
    let own = OAuthClient {
        id: "mine".into(),
        secret: Secret::new("my-secret"),
    };

    let account = provider
        .sign_in(&SignInSession {
            open_page: &browser_that_answers("code=the%2Fcode&scope=x"),
            stop_requested: &|| false,
            own_client: Some(&own),
        })
        .unwrap();

    // The account keeps the key it was made with, so it opens again without it.
    let credential = DriveCredential::from_secret(&account.credential).unwrap();
    assert_eq!(credential.client_id, "mine");
    assert_eq!(credential.client_secret.expose(), "my-secret");
}

#[test]
fn a_player_who_says_no_or_leaves_the_permission_unticked_is_told_so() {
    let google = FakeGoogle::start();
    let sign_in = |answer| {
        google
            .provider()
            .sign_in(&SignInSession {
                open_page: &browser_that_answers(answer),
                stop_requested: &|| false,
                own_client: None,
            })
            .unwrap_err()
            .to_string()
    };

    assert!(sign_in("error=access_denied").contains("access was not given"));
    google.state().granted_scope = "openid".into();
    assert!(sign_in("code=the%2Fcode").contains("not ticked"));
}

#[test]
fn waiting_for_the_browser_can_be_called_off() {
    let outcome = FakeGoogle::start().provider().sign_in(&SignInSession {
        open_page: &|_| {},
        stop_requested: &|| true,
        own_client: None,
    });

    assert!(matches!(outcome, Err(StorageError::SignInCancelled { .. })));
}
