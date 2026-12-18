//! Composition root (`AppContext`), startup path resolution, and `ConfigStore` port.

use crate::cloud_storage::StorageProviders;
use crate::config::{
    ConfigEdits, Owner, SettingsChange, WindowConfig, default_config,
    default_config_path, default_data_dir, load_config, load_config_for_window,
    load_config_read_only, redact_url_credentials, save_config, save_settings_change,
    update_config,
};
use crate::files::{FileAccess, write_file_atomically};
use crate::models::AppConfig;
use crate::plugins::Plugins;
use anyhow::Result;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Startup-resolved filesystem locations used across CLI commands and domain services.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub db_dir: PathBuf,
    pub log_dir: PathBuf,
}

impl AppPaths {
    /// Where a backup for cloud storage is packed before it is sent.
    pub fn storage_staging_dir(&self) -> PathBuf {
        self.data_dir.join("cloud_storage").join("outgoing")
    }

    /// Where the window puts a backup it fetched to restore from.
    pub fn storage_download_dir(&self) -> PathBuf {
        self.data_dir.join("cloud_storage").join("downloads")
    }
}

/// The user's own folders on this PC, read from the system once at startup and passed to
/// whatever looks for games, so a test can stand in a folder of its own for the real ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDirs {
    pub home: PathBuf,
    /// `~/.config`, `%APPDATA%`, `~/Library/Application Support`.
    pub config: PathBuf,
    /// `~/.local/share`, `%APPDATA%`, `~/Library/Application Support`.
    pub data: PathBuf,
    /// `~/.local/share`, `%LOCALAPPDATA%`, `~/Library/Application Support`.
    pub data_local: PathBuf,
    pub documents: PathBuf,
}

impl HostDirs {
    /// Asks the system. A folder it cannot name falls back to the usual place under home.
    pub fn from_environment() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            config: dirs::config_dir().unwrap_or_else(|| home.join(".config")),
            data: dirs::data_dir().unwrap_or_else(|| home.join(".local/share")),
            data_local: dirs::data_local_dir()
                .unwrap_or_else(|| home.join(".local/share")),
            documents: dirs::document_dir().unwrap_or_else(|| home.join("Documents")),
            home,
        }
    }

    /// The Linux layout beneath `home`, for tests and for running against a copy of a home.
    pub fn under(home: &Path) -> Self {
        Self {
            config: home.join(".config"),
            data: home.join(".local/share"),
            data_local: home.join(".local/share"),
            documents: home.join("Documents"),
            home: home.to_path_buf(),
        }
    }
}

/// Where a path setting originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathSource {
    Default,
    EnvVar(&'static str),
    CliFlag,
}

impl PathSource {
    pub fn label(self) -> String {
        match self {
            PathSource::Default => "default".to_string(),
            PathSource::EnvVar(name) => format!("env:{name}"),
            PathSource::CliFlag => "cli:--config".to_string(),
        }
    }
}

/// Resolved startup paths paired with provenance for `--explain-config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAppPaths {
    pub paths: AppPaths,
    pub config_source: PathSource,
    pub data_dir_source: PathSource,
}

impl ResolvedAppPaths {
    /// Resolves paths once at startup from `SAVEVAULT_DATA_DIR` and `SAVEVAULT_CONFIG`.
    pub fn resolve_from_env() -> Self {
        let data_from_env =
            std::env::var_os("SAVEVAULT_DATA_DIR").filter(|d| !d.is_empty());
        let (data_dir, data_dir_source) = match data_from_env {
            Some(val) => (PathBuf::from(val), PathSource::EnvVar("SAVEVAULT_DATA_DIR")),
            None => (default_data_dir(), PathSource::Default),
        };
        let config_from_env =
            std::env::var_os("SAVEVAULT_CONFIG").filter(|c| !c.is_empty());
        let (config_path, config_source) = match config_from_env {
            Some(val) => (PathBuf::from(val), PathSource::EnvVar("SAVEVAULT_CONFIG")),
            None => (default_config_path(), PathSource::Default),
        };
        let db_dir = data_dir.join("detection");
        let log_dir = data_dir.join("logs");
        Self {
            paths: AppPaths {
                config_path,
                data_dir,
                db_dir,
                log_dir,
            },
            config_source,
            data_dir_source,
        }
    }

    pub fn with_config_override(mut self, path: PathBuf) -> Self {
        self.paths.config_path = path;
        self.config_source = PathSource::CliFlag;
        self
    }
}

/// Persistence port for `AppConfig`, swapped at the composition root for `--preview` / `--detect`
/// or read-only screenshot verification runs.
pub trait ConfigStore: Send + Sync {
    fn load(&self, path: &Path) -> Result<AppConfig>;
    fn load_read_only(&self, path: &Path) -> Result<AppConfig> {
        self.load(path)
    }
    fn load_or_archive(&self, path: &Path) -> (AppConfig, Option<String>) {
        match self.load(path) {
            Ok(cfg) => (cfg, None),
            Err(err) => (
                default_config(),
                Some(format!(
                    "Could not read your settings, using defaults: {err}"
                )),
            ),
        }
    }
    /// What the desktop app opens with. A store that can tell a file from a newer SaveVault
    /// from a broken one answers [`WindowConfig::Locked`] for it.
    fn load_for_window(&self, path: &Path) -> WindowConfig {
        let (config, notice) = self.load_or_archive(path);
        WindowConfig::Ready { config, notice }
    }
    fn save(&self, path: &Path, config: &AppConfig) -> Result<()>;
    /// Reads the settings as they are now, lets `change` edit them and saves the result. A
    /// store on a real file keeps other writers out meanwhile, so nobody's save is lost.
    fn update(
        &self,
        path: &Path,
        change: &mut dyn FnMut(&mut AppConfig),
    ) -> Result<AppConfig> {
        let mut current = self.load(path)?;
        change(&mut current);
        self.save(path, &current)?;
        Ok(current)
    }
    /// Saves what `change` changed onto the settings as they are now: what anyone saved in
    /// the meantime stays (see [`ConfigEdits`] for who wins when both changed a field). A
    /// store on a real file saves the edited copy whole when there is no file.
    fn save_change(
        &self,
        path: &Path,
        change: &SettingsChange<'_>,
    ) -> Result<AppConfig> {
        let edits = ConfigEdits::between(change.base, change.edited);
        self.update(path, &mut |current| edits.apply_as(change.author, current))
    }
    /// A command's edits: where both it and someone else changed a field the player owns,
    /// the file keeps what is there.
    fn save_edits(
        &self,
        path: &Path,
        base: &AppConfig,
        edited: &AppConfig,
    ) -> Result<AppConfig> {
        self.save_change(
            path,
            &SettingsChange {
                base,
                edited,
                author: Owner::Job,
            },
        )
    }
    /// What the player typed in a window: where both it and a command changed a field the
    /// player owns, what was typed stays.
    fn save_typed_edits(
        &self,
        path: &Path,
        base: &AppConfig,
        edited: &AppConfig,
    ) -> Result<AppConfig> {
        self.save_change(
            path,
            &SettingsChange {
                base,
                edited,
                author: Owner::User,
            },
        )
    }
    fn describe_save(&self, config: &AppConfig) -> String;
    fn preview_artifact(&self) -> Option<&Path> {
        None
    }
    fn is_read_only(&self) -> bool {
        false
    }
}

/// Production `ConfigStore` that writes `config.json` and `secrets.json` atomically.
#[derive(Debug, Default)]
pub struct LiveConfigStore;

impl ConfigStore for LiveConfigStore {
    fn load(&self, path: &Path) -> Result<AppConfig> {
        load_config(path)
    }

    fn load_read_only(&self, path: &Path) -> Result<AppConfig> {
        load_config_read_only(path)
    }

    fn load_or_archive(&self, path: &Path) -> (AppConfig, Option<String>) {
        crate::config::load_config_or_archive(path)
    }

    fn load_for_window(&self, path: &Path) -> WindowConfig {
        load_config_for_window(path)
    }

    fn save(&self, path: &Path, config: &AppConfig) -> Result<()> {
        save_config(path, config)
    }

    fn update(
        &self,
        path: &Path,
        change: &mut dyn FnMut(&mut AppConfig),
    ) -> Result<AppConfig> {
        update_config(path, change)
    }

    fn save_change(
        &self,
        path: &Path,
        change: &SettingsChange<'_>,
    ) -> Result<AppConfig> {
        save_settings_change(path, change)
    }

    fn describe_save(&self, config: &AppConfig) -> String {
        format!("Saved. {} game(s) tracked.", config.games.len())
    }
}

/// Read-only `ConfigStore` adapter used for `SAVEVAULT_SCREENSHOT` captures so no
/// config or secret files on disk are archived, migrated, or rewritten.
#[derive(Debug, Default)]
pub struct ReadOnlyConfigStore;

impl ConfigStore for ReadOnlyConfigStore {
    fn load(&self, path: &Path) -> Result<AppConfig> {
        load_config_read_only(path)
    }

    fn load_read_only(&self, path: &Path) -> Result<AppConfig> {
        load_config_read_only(path)
    }

    fn save(&self, _path: &Path, _config: &AppConfig) -> Result<()> {
        Ok(())
    }

    fn describe_save(&self, config: &AppConfig) -> String {
        format!(
            "Read-only mode: {} game(s) active in memory.",
            config.games.len()
        )
    }

    fn is_read_only(&self) -> bool {
        true
    }
}

#[derive(Debug, Serialize)]
struct PreviewConfigPlan {
    mode: &'static str,
    target_config_path: PathBuf,
    tracked_games: usize,
    enabled_games: usize,
    sync_enabled: bool,
    remote: String,
    game_ids: Vec<String>,
}

/// Dry-run `ConfigStore` adapter: reads live state, captures intended saves to a JSON plan file,
/// and never mutates `config.json` or `secrets.json`.
#[derive(Debug, Clone)]
pub struct PreviewConfigStore {
    preview_path: PathBuf,
}

impl PreviewConfigStore {
    pub fn new(preview_path: PathBuf) -> Self {
        Self { preview_path }
    }
}

impl ConfigStore for PreviewConfigStore {
    fn load(&self, path: &Path) -> Result<AppConfig> {
        load_config_read_only(path)
    }

    fn save(&self, path: &Path, config: &AppConfig) -> Result<()> {
        let remote = match config.custom_remote() {
            Some(url) => redact_url_credentials(url),
            None => format!(
                "github:{}/{}",
                config.auth.github_username(),
                config.repo_name
            ),
        };
        let plan = PreviewConfigPlan {
            mode: "preview",
            target_config_path: path.to_path_buf(),
            tracked_games: config.games.len(),
            enabled_games: config.games.iter().filter(|g| g.enabled).count(),
            sync_enabled: config.sync_enabled,
            remote,
            game_ids: config.games.iter().map(|g| g.id.to_string()).collect(),
        };
        let json = serde_json::to_string_pretty(&plan)?;
        write_file_atomically(
            &self.preview_path,
            json.as_bytes(),
            FileAccess::KeepExisting,
        )?;
        crate::log::info(
            "preview",
            &format!(
                "Captured config plan ({} tracked games) to {} without modifying {}",
                plan.tracked_games,
                self.preview_path.display(),
                path.display()
            ),
        );
        Ok(())
    }

    fn describe_save(&self, config: &AppConfig) -> String {
        format!(
            "Dry run: {} game(s) planned at {} (nothing was changed).",
            config.games.len(),
            self.preview_path.display()
        )
    }

    fn preview_artifact(&self) -> Option<&Path> {
        Some(&self.preview_path)
    }

    fn is_read_only(&self) -> bool {
        true
    }
}

/// Errors returned when assembling [`AppContext`].
#[derive(Debug, thiserror::Error)]
pub enum ContextError {
    #[error("AppContextBuilder needs .paths(...) before .build()")]
    MissingPaths,
    #[error("AppContextBuilder needs .config_store(...) before .build()")]
    MissingConfigStore,
}

/// Composition root passed from binary entrypoints to CLI handlers.
pub struct AppContext {
    resolved: ResolvedAppPaths,
    config_store: Arc<dyn ConfigStore>,
    host_dirs: HostDirs,
    storage_providers: StorageProviders,
    plugins: Plugins,
}

impl AppContext {
    pub fn builder() -> AppContextBuilder {
        AppContextBuilder::default()
    }

    /// Standard live composition root resolving paths from process environment.
    pub fn live() -> Self {
        let resolved = ResolvedAppPaths::resolve_from_env();
        Self {
            plugins: Plugins::live(&resolved.paths.data_dir),
            resolved,
            config_store: Arc::new(LiveConfigStore),
            host_dirs: HostDirs::from_environment(),
            storage_providers: StorageProviders::live(),
        }
    }

    /// The cloud storage services backups can go to.
    pub fn storage_providers(&self) -> &StorageProviders {
        &self.storage_providers
    }

    pub fn host_dirs(&self) -> &HostDirs {
        &self.host_dirs
    }

    /// The optional helper programs (see [`crate::plugins`]).
    pub fn plugins(&self) -> &Plugins {
        &self.plugins
    }

    pub fn resolved_paths(&self) -> &ResolvedAppPaths {
        &self.resolved
    }

    pub fn paths(&self) -> &AppPaths {
        &self.resolved.paths
    }

    pub fn config_store(&self) -> &dyn ConfigStore {
        self.config_store.as_ref()
    }

    pub fn preview_artifact(&self) -> Option<&Path> {
        self.config_store.preview_artifact()
    }

    pub fn is_read_only(&self) -> bool {
        self.config_store.is_read_only()
    }
}

#[derive(Default)]
pub struct AppContextBuilder {
    resolved: Option<ResolvedAppPaths>,
    config_store: Option<Arc<dyn ConfigStore>>,
    host_dirs: Option<HostDirs>,
    storage_providers: Option<StorageProviders>,
    plugins: Option<Plugins>,
}

impl AppContextBuilder {
    pub fn paths(mut self, resolved: ResolvedAppPaths) -> Self {
        self.resolved = Some(resolved);
        self
    }

    pub fn config_store(mut self, store: Arc<dyn ConfigStore>) -> Self {
        self.config_store = Some(store);
        self
    }

    /// The user's folders; the system's own when this is left out.
    pub fn host_dirs(mut self, host_dirs: HostDirs) -> Self {
        self.host_dirs = Some(host_dirs);
        self
    }

    /// The cloud storage services; the real ones when this is left out.
    pub fn storage_providers(mut self, providers: StorageProviders) -> Self {
        self.storage_providers = Some(providers);
        self
    }

    /// The optional helper programs; this program's own (kept in the data folder, checked
    /// against the lock it was built with) when this is left out.
    pub fn plugins(mut self, plugins: Plugins) -> Self {
        self.plugins = Some(plugins);
        self
    }

    pub fn build(self) -> std::result::Result<AppContext, ContextError> {
        let resolved = self.resolved.ok_or(ContextError::MissingPaths)?;
        let config_store = self.config_store.ok_or(ContextError::MissingConfigStore)?;
        Ok(AppContext {
            plugins: self
                .plugins
                .unwrap_or_else(|| Plugins::live(&resolved.paths.data_dir)),
            resolved,
            config_store,
            host_dirs: self.host_dirs.unwrap_or_else(HostDirs::from_environment),
            storage_providers: self
                .storage_providers
                .unwrap_or_else(StorageProviders::live),
        })
    }
}

/// Hand-written in-memory fakes for testing callers of [`ConfigStore`].
pub mod testing {
    use super::*;
    use crate::config::default_config;

    #[derive(Debug, Default)]
    pub struct FakeConfigStore {
        stored: Mutex<Option<AppConfig>>,
        pub save_calls: Mutex<usize>,
    }

    impl FakeConfigStore {
        pub fn with_config(config: AppConfig) -> Self {
            Self {
                stored: Mutex::new(Some(config)),
                save_calls: Mutex::new(0),
            }
        }

        pub fn snapshot(&self) -> Option<AppConfig> {
            self.stored
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        }
    }

    impl ConfigStore for FakeConfigStore {
        fn load(&self, _path: &Path) -> Result<AppConfig> {
            Ok(self
                .stored
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
                .unwrap_or_else(default_config))
        }

        fn save(&self, _path: &Path, config: &AppConfig) -> Result<()> {
            *self.stored.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(config.clone());
            *self.save_calls.lock().unwrap_or_else(|p| p.into_inner()) += 1;
            Ok(())
        }

        fn describe_save(&self, config: &AppConfig) -> String {
            format!("Fake saved. {} game(s).", config.games.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_config;
    use crate::models::{GameEntry, GameId, Provider};
    use tempfile::TempDir;

    #[test]
    fn preview_config_store_records_scan_plan_without_mutating_config_file() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let plan_path = tmp.path().join("preview/scan.plan.json");

        let mut initial = default_config();
        save_config(&cfg_path, &initial).unwrap();
        let before_raw = std::fs::read_to_string(&cfg_path).unwrap();

        let store = PreviewConfigStore::new(plan_path.clone());
        let mut updated = store.load(&cfg_path).unwrap();
        updated.games.push(GameEntry {
            id: GameId::new("steam:elden_ring"),
            name: "Elden Ring".into(),
            game_slug: "elden_ring".into(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("saves"),
            enabled: true,
            ..Default::default()
        });
        initial.games.clear();
        store.save(&cfg_path, &updated).unwrap();

        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), before_raw);
        let plan: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&plan_path).unwrap())
                .unwrap();
        assert_eq!(plan["mode"], "preview");
        assert_eq!(plan["tracked_games"], 1);
        assert_eq!(plan["game_ids"][0], "steam:elden_ring");
    }

    #[test]
    fn saving_what_a_command_changed_keeps_what_another_window_saved_meanwhile() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let mut on_disk = default_config();
        on_disk.games.push(GameEntry {
            id: GameId::new("steam:alpha"),
            name: "Alpha".into(),
            game_slug: "alpha".into(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("alpha"),
            ..Default::default()
        });
        save_config(&path, &on_disk).unwrap();
        let store = LiveConfigStore;
        let base = store.load(&path).unwrap();
        let mut command = base.clone();
        command.games[0].last_sync_status = Some("Synced".into());
        // The desktop app saves while the command runs.
        let mut window = base.clone();
        window.sync_enabled = true;
        window.games[0].save_dir = tmp.path().join("moved");
        window.games.push(GameEntry {
            id: GameId::new("steam:beta"),
            name: "Beta".into(),
            game_slug: "beta".into(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("beta"),
            ..Default::default()
        });
        save_config(&path, &window).unwrap();

        store.save_edits(&path, &base, &command).unwrap();

        let saved = store.load(&path).unwrap();
        assert!(saved.sync_enabled);
        assert_eq!(saved.games.len(), 2);
        assert_eq!(saved.games[0].save_dir, tmp.path().join("moved"));
        assert_eq!(saved.games[0].last_sync_status.as_deref(), Some("Synced"));
    }

    /// A command's first run: there is no settings file, and what it saves is the whole.
    #[test]
    fn a_command_saving_before_any_settings_file_exists_writes_what_it_holds() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let store = LiveConfigStore;
        let base = store.load(&path).unwrap();
        let mut edited = base.clone();
        edited.games.push(GameEntry {
            id: GameId::new("steam:alpha"),
            name: "Alpha".into(),
            game_slug: "alpha".into(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("alpha"),
            ..Default::default()
        });

        let saved = store.save_edits(&path, &base, &edited).unwrap();

        assert_eq!(saved.games.len(), 1);
        assert_eq!(store.load(&path).unwrap().games.len(), 1);
    }

    /// A settings file that vanishes while a command works (deleted, or briefly replaced by
    /// a sync tool) leaves nothing to keep: the command's own copy is the best there is.
    #[test]
    fn a_command_whose_settings_file_vanished_meanwhile_saves_its_whole_copy() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let mut on_disk = default_config();
        on_disk.games.push(GameEntry {
            id: GameId::new("steam:alpha"),
            name: "Alpha".into(),
            game_slug: "alpha".into(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("alpha"),
            ..Default::default()
        });
        save_config(&path, &on_disk).unwrap();
        let store = LiveConfigStore;
        let base = store.load(&path).unwrap();
        let mut command = base.clone();
        command.games[0].last_sync_status = Some("Synced".into());
        std::fs::remove_file(&path).unwrap();

        store.save_edits(&path, &base, &command).unwrap();

        let saved = store.load(&path).unwrap();
        assert_eq!(saved.games.len(), 1, "the game the command knew stays");
        assert_eq!(saved.games[0].last_sync_status.as_deref(), Some("Synced"));
    }

    #[test]
    fn updates_from_several_writers_at_once_all_land() {
        let tmp = TempDir::new().unwrap();
        let path = std::sync::Arc::new(tmp.path().join("config.json"));
        save_config(&path, &default_config()).unwrap();

        let writers: Vec<_> = (0..8)
            .map(|n| {
                let path = std::sync::Arc::clone(&path);
                std::thread::spawn(move || {
                    LiveConfigStore
                        .update(&path, &mut |config| {
                            config.categories.push(format!("category {n}"))
                        })
                        .unwrap();
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }

        let saved = LiveConfigStore.load(&path).unwrap();
        assert_eq!(saved.categories.len(), 8, "{:?}", saved.categories);
    }

    #[test]
    fn a_preview_store_saves_the_edits_as_a_plan_and_leaves_the_file_alone() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        save_config(&path, &default_config()).unwrap();
        let before = std::fs::read(&path).unwrap();
        let store = PreviewConfigStore::new(tmp.path().join("plan.json"));
        let base = store.load(&path).unwrap();
        let mut edited = base.clone();
        edited.sync_enabled = true;

        store.save_edits(&path, &base, &edited).unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), before);
        let plan: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(tmp.path().join("plan.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(plan["sync_enabled"], true);
    }

    #[test]
    fn builder_names_missing_clause_when_incomplete() {
        let err = AppContext::builder().build().err().unwrap().to_string();
        assert!(err.contains(".paths("), "{err}");
    }

    #[test]
    fn preview_config_store_load_does_not_mutate_legacy_config_on_disk() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut legacy = default_config();
        legacy.schema_version = 2;
        legacy.provider_libraries.clear();
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&legacy).unwrap())
            .unwrap();
        let before_raw = std::fs::read(&cfg_path).unwrap();

        let store = PreviewConfigStore::new(tmp.path().join("preview/plan.json"));
        let loaded = store.load(&cfg_path).unwrap();
        assert_eq!(loaded.schema_version, crate::models::CONFIG_SCHEMA_VERSION);
        assert_eq!(
            std::fs::read(&cfg_path).unwrap(),
            before_raw,
            "PreviewConfigStore::load must not rewrite config.json"
        );
        assert!(
            !tmp.path().join("config.json.v2.bak").exists(),
            "PreviewConfigStore::load must not create migration backup files"
        );
    }

    #[test]
    fn read_only_config_store_leaves_malformed_and_saved_configs_untouched() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        std::fs::write(&cfg_path, "{ not valid json").unwrap();

        let store = ReadOnlyConfigStore;
        assert!(store.is_read_only());
        let (_cfg, problem) = store.load_or_archive(&cfg_path);
        assert!(problem.is_some());
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            "{ not valid json",
            "ReadOnlyConfigStore::load_or_archive must not archive or overwrite config.json"
        );

        let mut custom = default_config();
        custom.repo_name = "changed".to_string();
        store.save(&cfg_path, &custom).unwrap();
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            "{ not valid json"
        );
    }
}
