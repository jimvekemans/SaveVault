//! What a plugin's module may ask of SaveVault (`docs/PLUGINS.md`, section 4), each request
//! checked against the permissions in its signed manifest before anything is touched.

use super::runtime::PluginHost;
use crate::files::{FileAccess, write_file_atomically};
use crate::models::{AppConfig, GameEntry, GameId};
use base64::Engine;
use savevault_plugin_api::{
    Event, GameInfo, Permissions, Reply, Request, SaveAccess, SaveFile,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

const MAX_SAVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_LISTED_FILES: usize = 5000;
const MAX_STORAGE_BYTES: usize = 1024 * 1024;
const MAX_NET_BYTES: u64 = 16 * 1024 * 1024;

/// What the app shows plugins of itself, refreshed by the app before it calls a module.
#[derive(Debug, Clone)]
pub struct HostView {
    pub config: Arc<AppConfig>,
    pub selected: Option<GameId>,
    pub running: BTreeSet<GameId>,
}

impl Default for HostView {
    fn default() -> Self {
        Self {
            config: Arc::new(crate::config::default_config()),
            selected: None,
            running: BTreeSet::new(),
        }
    }
}

/// What a plugin sends the app outside a call.
#[derive(Debug, Clone, PartialEq)]
pub enum HostMessage {
    /// A line for Activity.
    Log { plugin: String, text: String },
    /// For the module of `plugin`.
    Deliver { plugin: String, event: Event },
}

/// The app's answer to one plugin's requests.
pub struct AppHost {
    id: String,
    name: String,
    permissions: Permissions,
    storage_dir: PathBuf,
    view: Arc<Mutex<HostView>>,
    outbox: Sender<HostMessage>,
    next_request: u64,
}

impl AppHost {
    pub fn new(
        manifest: &savevault_plugin_api::Manifest,
        storage_dir: PathBuf,
        view: Arc<Mutex<HostView>>,
        outbox: Sender<HostMessage>,
    ) -> Self {
        Self {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            permissions: manifest.permissions.clone(),
            storage_dir,
            view,
            outbox,
            next_request: 0,
        }
    }

    fn view(&self) -> HostView {
        self.view.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn needs(&self, access: SaveAccess) -> Result<(), String> {
        if self.permissions.saves >= access {
            Ok(())
        } else {
            Err(format!(
                "{} did not ask for permission to {} save files",
                self.name,
                if access == SaveAccess::ReadWrite {
                    "change"
                } else {
                    "read"
                }
            ))
        }
    }

    fn answer(&mut self, request: Request) -> Result<serde_json::Value, String> {
        match request {
            Request::GamesList => {
                let view = self.view();
                let games: Vec<GameInfo> = view
                    .config
                    .games
                    .iter()
                    .map(|g| game_info(g, &view.running))
                    .collect();
                to_value(&games)
            }
            Request::GamesSelected => Ok(self
                .view()
                .selected
                .map(|id| serde_json::Value::String(id.to_string()))
                .unwrap_or(serde_json::Value::Null)),
            Request::SavesList { game } => {
                self.needs(SaveAccess::Read)?;
                let view = self.view();
                let game = find_game(&view.config, &game)?;
                to_value(&list_saves(game))
            }
            Request::SavesRead { game, folder, path } => {
                self.needs(SaveAccess::Read)?;
                let view = self.view();
                let game = find_game(&view.config, &game)?;
                let file = save_path(game, folder, &path)?;
                let size = std::fs::metadata(&file).map_err(|e| e.to_string())?.len();
                if size > MAX_SAVE_BYTES {
                    return Err(format!("{path} is larger than 64 MiB"));
                }
                let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
                Ok(serde_json::Value::String(
                    base64::engine::general_purpose::STANDARD.encode(bytes),
                ))
            }
            Request::SavesWrite {
                game,
                folder,
                path,
                data,
            } => {
                self.needs(SaveAccess::ReadWrite)?;
                let view = self.view();
                let entry = find_game(&view.config, &game)?;
                if view.running.contains(&entry.id) {
                    return Err(format!(
                        "{} is running; save files are changed only while it is closed",
                        entry.name
                    ));
                }
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|e| format!("the data is not base64: {e}"))?;
                let file = save_path(entry, folder, &path)?;
                crate::safety::create_safety_backup(
                    &view.config,
                    entry,
                    &format!("Before {} changed a save", self.name),
                )
                .map_err(|e| {
                    format!("no safety copy could be made, so nothing was changed: {e}")
                })?;
                write_file_atomically(&file, &bytes, FileAccess::KeepExisting)
                    .map_err(|e| e.to_string())?;
                let _ = self.outbox.send(HostMessage::Log {
                    plugin: self.name.clone(),
                    text: format!("changed {path} of {}", entry.name),
                });
                Ok(serde_json::Value::Null)
            }
            Request::StorageGet { key } => Ok(self
                .storage()
                .remove(&key)
                .unwrap_or(serde_json::Value::Null)),
            Request::StorageSet { key, value } => {
                if key.len() > 200 {
                    return Err("the key is longer than 200 characters".into());
                }
                let mut all = self.storage();
                if value.is_null() {
                    all.remove(&key);
                } else {
                    all.insert(key, value);
                }
                let bytes = serde_json::to_vec(&all).map_err(|e| e.to_string())?;
                if bytes.len() > MAX_STORAGE_BYTES {
                    return Err("a plugin may keep at most 1 MiB".into());
                }
                write_file_atomically(
                    &self.storage_dir.join("storage.json"),
                    &bytes,
                    FileAccess::OwnerOnly,
                )
                .map_err(|e| e.to_string())?;
                Ok(serde_json::Value::Null)
            }
            Request::NetFetch {
                url,
                http_method,
                body,
            } => {
                allowed_url(&url, &self.permissions.network)?;
                let body = body
                    .map(|b| base64::engine::general_purpose::STANDARD.decode(b))
                    .transpose()
                    .map_err(|e| format!("the body is not base64: {e}"))?;
                self.next_request += 1;
                let id = self.next_request;
                let outbox = self.outbox.clone();
                let plugin = self.id.clone();
                let _ = std::thread::Builder::new()
                    .name("savevault-plugin-net".into())
                    .spawn(move || {
                        let event = fetch(id, &url, &http_method, body);
                        let _ = outbox.send(HostMessage::Deliver { plugin, event });
                    });
                Ok(serde_json::json!(id))
            }
            Request::Log { text } => {
                let text: String = text.chars().take(500).collect();
                let _ = self.outbox.send(HostMessage::Log {
                    plugin: self.name.clone(),
                    text,
                });
                Ok(serde_json::Value::Null)
            }
        }
    }

    fn storage(&self) -> BTreeMap<String, serde_json::Value> {
        std::fs::read(self.storage_dir.join("storage.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
}

impl PluginHost for AppHost {
    fn call(&mut self, request: Request) -> Reply {
        match self.answer(request) {
            Ok(value) => Reply::Ok(value),
            Err(err) => Reply::Error(err),
        }
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> Result<serde_json::Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn game_info(game: &GameEntry, running: &BTreeSet<GameId>) -> GameInfo {
    GameInfo {
        id: game.id.to_string(),
        name: game.name.clone(),
        store: game.provider.slug().to_string(),
        save_folders: game
            .active_roots()
            .iter()
            .map(|r| r.path.display().to_string())
            .collect(),
        running: running.contains(&game.id),
    }
}

fn find_game<'a>(config: &'a AppConfig, id: &str) -> Result<&'a GameEntry, String> {
    config
        .games
        .iter()
        .find(|g| g.id.as_str() == id)
        .ok_or_else(|| format!("there is no game {id}"))
}

fn list_saves(game: &GameEntry) -> Vec<SaveFile> {
    let mut files = Vec::new();
    for (folder, root) in game.active_roots().iter().enumerate() {
        for entry in walkdir::WalkDir::new(&root.path)
            .follow_links(false)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
        {
            if files.len() >= MAX_LISTED_FILES {
                return files;
            }
            let Ok(relative) = entry.path().strip_prefix(&root.path) else {
                continue;
            };
            let meta = entry.metadata().ok();
            files.push(SaveFile {
                folder,
                path: relative
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
                size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: meta
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64),
            });
        }
    }
    files
}

/// `path` inside save folder `folder` of `game`, refusing anything that would lead outside it.
fn save_path(game: &GameEntry, folder: usize, path: &str) -> Result<PathBuf, String> {
    let roots = game.active_roots();
    let root = roots
        .get(folder)
        .ok_or_else(|| format!("{} has no save folder {folder}", game.name))?;
    let relative = Path::new(path);
    if path.is_empty()
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("{path} is not a path inside the save folder"));
    }
    let full = root.path.join(relative);
    // A link inside the folder must not lead out of it either.
    let base = root
        .path
        .canonicalize()
        .map_err(|e| format!("the save folder cannot be read: {e}"))?;
    let existing = full
        .ancestors()
        .find(|a| a.exists())
        .and_then(|a| a.canonicalize().ok())
        .unwrap_or_else(|| base.clone());
    if !existing.starts_with(&base) {
        return Err(format!("{path} leads outside the save folder"));
    }
    Ok(full)
}

/// `url` is HTTPS to one of `hosts`.
fn allowed_url(url: &str, hosts: &[String]) -> Result<(), String> {
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| format!("{url} is not an address"))?;
    if uri.scheme_str() != Some("https") {
        return Err("plugins may only use HTTPS".into());
    }
    let host = uri.host().unwrap_or_default().to_ascii_lowercase();
    if hosts.iter().any(|h| h.eq_ignore_ascii_case(&host)) {
        Ok(())
    } else {
        Err(format!("this plugin did not say it would use {host}"))
    }
}

fn fetch(id: u64, url: &str, method: &str, body: Option<Vec<u8>>) -> Event {
    use std::io::Read;
    let agent = crate::net::http_agent();
    let request = ureq::http::Request::builder()
        .method(method)
        .uri(url)
        .header(
            "User-Agent",
            concat!("savevault-plugin/", env!("CARGO_PKG_VERSION")),
        )
        .body(body.unwrap_or_default());
    let outcome = request
        .map_err(|e| e.to_string())
        .and_then(|req| agent.run(req).map_err(|e| e.to_string()))
        .and_then(|response| {
            let status = response.status().as_u16();
            let mut bytes = Vec::new();
            response
                .into_body()
                .into_reader()
                .take(MAX_NET_BYTES)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            Ok((status, bytes))
        });
    match outcome {
        Ok((status, bytes)) => Event::NetDone {
            id,
            status,
            body: base64::engine::general_purpose::STANDARD.encode(bytes),
            error: None,
        },
        Err(error) => Event::NetDone {
            id,
            status: 0,
            body: String::new(),
            error: Some(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Provider;
    use savevault_plugin_api::Manifest;
    use std::sync::mpsc;
    use tempfile::TempDir;

    fn manifest(saves: SaveAccess, network: &[&str]) -> Manifest {
        Manifest {
            id: "test".into(),
            name: "Test plugin".into(),
            version: "1.0.0".into(),
            summary: String::new(),
            api: 1,
            module: true,
            tab: None,
            permissions: Permissions {
                saves,
                network: network.iter().map(|h| h.to_string()).collect(),
            },
            helpers: Vec::new(),
        }
    }

    fn setup(
        tmp: &TempDir,
        saves: SaveAccess,
    ) -> (AppHost, mpsc::Receiver<HostMessage>) {
        let save_dir = tmp.path().join("saves");
        std::fs::create_dir_all(save_dir.join("slot")).unwrap();
        std::fs::write(save_dir.join("slot/game.sav"), b"level 3").unwrap();
        std::fs::write(tmp.path().join("secret.txt"), b"not a save").unwrap();
        let mut config = crate::config::default_config();
        config.local_repo_path = tmp.path().join("repo");
        config.games = vec![GameEntry {
            id: "steam:test".into(),
            name: "Test Game".into(),
            game_slug: "test".into(),
            provider: Provider::Steam,
            save_dir: save_dir.clone(),
            ..Default::default()
        }];
        let view = Arc::new(Mutex::new(HostView {
            config: Arc::new(config),
            selected: Some("steam:test".into()),
            running: BTreeSet::new(),
        }));
        let (tx, rx) = mpsc::channel();
        let host = AppHost::new(
            &manifest(saves, &["api.example.com"]),
            tmp.path().join("data"),
            view,
            tx,
        );
        (host, rx)
    }

    fn ok(reply: Reply) -> serde_json::Value {
        match reply {
            Reply::Ok(value) => value,
            Reply::Error(err) => panic!("expected an answer, got: {err}"),
        }
    }

    fn refused(reply: Reply) -> String {
        match reply {
            Reply::Error(err) => err,
            Reply::Ok(value) => panic!("expected a refusal, got {value}"),
        }
    }

    #[test]
    fn a_plugin_without_save_access_sees_the_games_but_not_their_files() {
        let tmp = TempDir::new().unwrap();
        let (mut host, _rx) = setup(&tmp, SaveAccess::None);

        let games = ok(host.call(Request::GamesList));
        assert_eq!(games[0]["name"], "Test Game");
        let err = refused(host.call(Request::SavesList {
            game: "steam:test".into(),
        }));
        assert!(err.contains("permission"), "{err}");
    }

    #[test]
    fn a_reading_plugin_lists_and_reads_saves_but_cannot_change_them() {
        let tmp = TempDir::new().unwrap();
        let (mut host, _rx) = setup(&tmp, SaveAccess::Read);

        let files = ok(host.call(Request::SavesList {
            game: "steam:test".into(),
        }));
        assert_eq!(files[0]["path"], "slot/game.sav");
        let data = ok(host.call(Request::SavesRead {
            game: "steam:test".into(),
            folder: 0,
            path: "slot/game.sav".into(),
        }));
        assert_eq!(
            data,
            base64::engine::general_purpose::STANDARD.encode("level 3")
        );
        refused(host.call(Request::SavesWrite {
            game: "steam:test".into(),
            folder: 0,
            path: "slot/game.sav".into(),
            data: String::new(),
        }));
    }

    #[test]
    fn a_path_that_leads_out_of_the_save_folder_is_refused() {
        let tmp = TempDir::new().unwrap();
        let (mut host, _rx) = setup(&tmp, SaveAccess::ReadWrite);
        for path in ["../secret.txt", "/etc/passwd", "slot/../../secret.txt", ""] {
            let err = refused(host.call(Request::SavesRead {
                game: "steam:test".into(),
                folder: 0,
                path: path.into(),
            }));
            assert!(err.contains("save folder"), "{path}: {err}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path(), tmp.path().join("saves/out"))
                .unwrap();
            let err = refused(host.call(Request::SavesRead {
                game: "steam:test".into(),
                folder: 0,
                path: "out/secret.txt".into(),
            }));
            assert!(err.contains("outside"), "{err}");
        }
    }

    #[test]
    fn a_writing_plugin_changes_a_save_after_a_safety_copy_and_never_while_it_runs() {
        let tmp = TempDir::new().unwrap();
        let (mut host, _rx) = setup(&tmp, SaveAccess::ReadWrite);
        let write = |host: &mut AppHost| {
            host.call(Request::SavesWrite {
                game: "steam:test".into(),
                folder: 0,
                path: "slot/game.sav".into(),
                data: base64::engine::general_purpose::STANDARD.encode("level 9"),
            })
        };

        host.view
            .lock()
            .unwrap()
            .running
            .insert("steam:test".into());
        assert!(refused(write(&mut host)).contains("running"));
        host.view.lock().unwrap().running.clear();
        ok(write(&mut host));

        let save = tmp.path().join("saves/slot/game.sav");
        assert_eq!(std::fs::read(save).unwrap(), b"level 9");
        let config = host.view().config;
        let backups = crate::safety::list_safety_backups(&config, &config.games[0]);
        assert_eq!(backups.len(), 1, "a safety copy was made first");
    }

    #[test]
    fn a_plugin_keeps_its_own_settings() {
        let tmp = TempDir::new().unwrap();
        let (mut host, _rx) = setup(&tmp, SaveAccess::None);

        ok(host.call(Request::StorageSet {
            key: "theme".into(),
            value: serde_json::json!({"compact": true}),
        }));

        assert_eq!(
            ok(host.call(Request::StorageGet {
                key: "theme".into()
            })),
            serde_json::json!({"compact": true})
        );
        assert_eq!(
            ok(host.call(Request::StorageGet {
                key: "other".into()
            })),
            serde_json::Value::Null
        );
    }

    #[test]
    fn the_internet_is_reachable_only_over_https_to_hosts_the_plugin_named() {
        assert!(
            allowed_url("https://api.example.com/v1", &["api.example.com".into()])
                .is_ok()
        );
        assert!(
            allowed_url("https://API.example.com/", &["api.example.com".into()])
                .is_ok()
        );
        assert!(
            allowed_url("http://api.example.com/", &["api.example.com".into()])
                .is_err()
        );
        assert!(
            allowed_url("https://evil.example.com/", &["api.example.com".into()])
                .is_err()
        );
        assert!(
            allowed_url(
                "https://api.example.com.evil.test/",
                &["api.example.com".into()]
            )
            .is_err()
        );
        assert!(allowed_url("https://api.example.com/", &[]).is_err());
    }

    #[test]
    fn a_log_line_reaches_the_app_with_the_plugins_name() {
        let tmp = TempDir::new().unwrap();
        let (mut host, rx) = setup(&tmp, SaveAccess::None);

        ok(host.call(Request::Log {
            text: "hello".into(),
        }));

        assert_eq!(
            rx.try_recv().unwrap(),
            HostMessage::Log {
                plugin: "Test plugin".into(),
                text: "hello".into()
            }
        );
    }
}
