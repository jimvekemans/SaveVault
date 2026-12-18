//! Plugins: finding, trusting, installing and updating them (`docs/PLUGINS.md`).
//!
//! - [`index`]: the signed list of releases, the only thing that says which files to trust;
//! - this module: installing a release from it into `<data_dir>/plugins/<id>/`, checking it
//!   again before it is used, and removing it;
//! - [`runtime`]: running a plugin's WebAssembly module in a sandbox;
//! - [`host`]: what a module may ask of SaveVault, checked against its permissions.

pub mod host;
pub mod index;
pub mod runtime;

use crate::files::{FileAccess, write_file_atomically};
use index::{INDEX_URL, SignedIndex, TrustKey};
use savevault_plugin_api::{
    MODULE_FILE, Manifest, Release, ReleaseFile, SUPPORTED_APIS, SaveAccess,
    is_valid_id,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The plugin that brings the RetroArch mouse-look helper.
pub const MOUSE_LOOK: &str = "mouse-look";
pub const MOUSE_LOOK_PROGRAM: &str = "retroarch-mkb-bridge";

const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 16 * 1024;
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// `<os>-<arch>`, such as `linux-x86_64`: the system a helper is built for.
pub fn this_system() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum PluginError {
    #[error(
        "This build of SaveVault has no key to check plugins with, so it offers none."
    )]
    NoKey,
    #[error("No plugins have been published yet.")]
    NoListYet,
    #[error("{url} is not there.")]
    NotFound { url: String },
    #[error(
        "The plugin list's signature does not match the key built into SaveVault, so it was not used."
    )]
    BadSignature,
    #[error("The plugin list could not be read: {0}")]
    BadIndex(String),
    #[error(
        "The plugin list (number {got}) is older than one SaveVault has already seen (number \
         {seen}), so it was not used."
    )]
    Replayed { seen: u64, got: u64 },
    #[error("There is no plugin called '{0}'.")]
    Unknown(String),
    #[error("{name} is not available for this system ({system}).")]
    NotForThisSystem { name: String, system: String },
    #[error("{name} needs a newer version of SaveVault.")]
    NeedsNewerApp { name: String },
    #[error("Could not download {url}: {reason}")]
    Download { url: String, reason: String },
    #[error(
        "The file from {url} is not the one the plugin list names ({found} bytes, expected \
         {expected}), so it was not installed."
    )]
    WrongSize {
        url: String,
        expected: u64,
        found: u64,
    },
    #[error(
        "The file from {url} is not the one the plugin list names (its SHA-256 differs), so it \
         was not installed."
    )]
    WrongFingerprint { url: String },
    #[error("Could not change {path}: {reason}")]
    Write { path: PathBuf, reason: String },
    #[error("{0} is not installed.")]
    NotInstalled(String),
    #[error(
        "The installed copy of {id} does not check out ({reason}). Install it again."
    )]
    Damaged { id: String, reason: String },
}

/// Where an installed plugin came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Installed from the signed index; checked again each time it is used.
    Signed,
    /// Loaded unsigned from `SAVEVAULT_PLUGIN_DEV`, for its author.
    Development,
}

/// A plugin on this PC whose files check out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub release: Release,
    /// Where its files are.
    pub dir: PathBuf,
    pub origin: Origin,
}

impl InstalledPlugin {
    pub fn manifest(&self) -> &Manifest {
        &self.release.manifest
    }

    pub fn module_path(&self) -> Option<PathBuf> {
        self.manifest().module.then(|| self.dir.join(MODULE_FILE))
    }
}

/// What the index offers for one plugin, next to what is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    Install(Release),
    /// A newer release; `asks_more` are the permissions it adds, in words for the player.
    Update {
        to: Release,
        asks_more: Vec<String>,
    },
    UpToDate,
    /// Every release in the index needs a newer contract than this SaveVault runs.
    NeedsNewerApp,
    NotForThisSystem,
}

/// What removing a plugin did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    Removed,
    NothingToRemove,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct IndexState {
    /// The highest index sequence number seen.
    sequence: u64,
}

const SOURCE_FILE: &str = "source.json";
const INSTALLED_FILE: &str = "installed.txt";
const DATA_DIR: &str = "data";

/// The plugins on this PC: where they are kept, which key their index must be signed with, and
/// where it comes from. Part of [`crate::context::AppContext`].
#[derive(Debug, Clone)]
pub struct Plugins {
    dir: PathBuf,
    key: Option<TrustKey>,
    index_url: String,
    system: String,
    bundled_dir: Option<PathBuf>,
    development: Option<PathBuf>,
}

impl Plugins {
    /// Plugins kept in `dir`, trusting no key yet, the published index, nothing bundled: start
    /// here and change what a test needs.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            key: None,
            index_url: INDEX_URL.to_string(),
            system: this_system(),
            bundled_dir: None,
            development: None,
        }
    }

    /// This program's plugins: kept in `<data_dir>/plugins`, trusting the key built into it,
    /// with helpers bundled next to it. `SAVEVAULT_PLUGIN_INDEX` reads the index from elsewhere
    /// (it must still be signed with that key); `SAVEVAULT_PLUGIN_DEV` loads one unsigned
    /// plugin from a folder, for its author.
    pub fn live(data_dir: &Path) -> Self {
        let beside_program = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let mut plugins =
            Self::new(data_dir.join("plugins")).bundled_beside(beside_program);
        plugins.key = TrustKey::built_in();
        if let Some(url) = env_value("SAVEVAULT_PLUGIN_INDEX") {
            plugins = plugins.index_from(url);
        }
        if let Some(dir) = env_value("SAVEVAULT_PLUGIN_DEV") {
            plugins = plugins.developing(Some(PathBuf::from(dir)));
        }
        plugins
    }

    pub fn trusting(mut self, key: TrustKey) -> Self {
        self.key = Some(key);
        self
    }

    pub fn index_from(mut self, url: impl Into<String>) -> Self {
        self.index_url = url.into();
        self
    }

    /// The folder SaveVault's own program is in, where a package may have put helpers.
    pub fn bundled_beside(mut self, dir: Option<PathBuf>) -> Self {
        self.bundled_dir = dir;
        self
    }

    /// A plugin folder (`plugin.json`, `plugin.wasm`) loaded unsigned.
    pub fn developing(mut self, dir: Option<PathBuf>) -> Self {
        self.development = dir;
        self
    }

    pub fn system(&self) -> &str {
        &self.system
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    fn plugin_dir(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    /// A plugin's own folder for what it keeps (`storage.get` / `storage.set`).
    pub fn storage_dir(&self, id: &str) -> PathBuf {
        self.plugin_dir(id).join(DATA_DIR)
    }

    fn index_cache(&self) -> PathBuf {
        self.dir.join("index.json")
    }

    // -- the index -----------------------------------------------------------------------

    /// Downloads the index and its signature, checks them, refuses one older than the newest
    /// seen, and keeps it for when SaveVault is offline.
    pub fn fetch_index(&self) -> Result<SignedIndex, PluginError> {
        let key = self.key.as_ref().ok_or(PluginError::NoKey)?;
        let bytes =
            fetch(&self.index_url, MAX_INDEX_BYTES).map_err(|err| match err {
                PluginError::NotFound { .. } => PluginError::NoListYet,
                other => other,
            })?;
        let sig_url = format!("{}.minisig", self.index_url);
        let signature = String::from_utf8_lossy(&fetch(&sig_url, MAX_SIGNATURE_BYTES)?)
            .into_owned();
        let signed = SignedIndex::verify(bytes, signature, key)?;
        self.remember(&signed)?;
        Ok(signed)
    }

    /// The index kept from the last fetch, checked again.
    pub fn cached_index(&self) -> Option<SignedIndex> {
        let key = self.key.as_ref()?;
        let path = self.index_cache();
        let bytes = fs::read(&path).ok()?;
        let signature = fs::read_to_string(sig_path(&path)).ok()?;
        SignedIndex::verify(bytes, signature, key).ok()
    }

    /// When the index was last fetched.
    pub fn index_checked_at(&self) -> Option<SystemTime> {
        fs::metadata(self.index_cache())
            .and_then(|m| m.modified())
            .ok()
    }

    fn remember(&self, signed: &SignedIndex) -> Result<(), PluginError> {
        let state_path = self.dir.join("index-state.json");
        let state: IndexState = fs::read(&state_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if signed.index.sequence < state.sequence {
            return Err(PluginError::Replayed {
                seen: state.sequence,
                got: signed.index.sequence,
            });
        }
        let cache = self.index_cache();
        write(&cache, signed.bytes(), FileAccess::OwnerOnly)?;
        write(
            &sig_path(&cache),
            signed.signature().as_bytes(),
            FileAccess::OwnerOnly,
        )?;
        let state = IndexState {
            sequence: signed.index.sequence,
        };
        let state_json = serde_json::to_vec(&state).unwrap_or_default();
        write(&state_path, &state_json, FileAccess::OwnerOnly)
    }

    /// What `index` offers for plugin `id` here.
    pub fn offer(&self, index: &savevault_plugin_api::Index, id: &str) -> Offer {
        let Some(plugin) = index.plugin(id) else {
            return Offer::UpToDate;
        };
        let Some(newest) = plugin.newest_for(SUPPORTED_APIS) else {
            return Offer::NeedsNewerApp;
        };
        if files_for(newest, &self.system).is_empty() {
            return Offer::NotForThisSystem;
        }
        match self.installed_version(id) {
            None => Offer::Install(newest.clone()),
            Some(version)
                if savevault_plugin_api::compare_versions(
                    &newest.manifest.version,
                    &version,
                )
                .is_gt() =>
            {
                let before = index
                    .release(id, &version)
                    .map(|r| permission_lines(&r.manifest))
                    .unwrap_or_default();
                let asks_more = permission_lines(&newest.manifest)
                    .into_iter()
                    .filter(|line| !before.contains(line))
                    .collect();
                Offer::Update {
                    to: newest.clone(),
                    asks_more,
                }
            }
            Some(_) => Offer::UpToDate,
        }
    }

    // -- installing ----------------------------------------------------------------------

    /// Installs (or updates to) the newest release of `id` in `signed` that runs here.
    pub fn install(
        &self,
        signed: &SignedIndex,
        id: &str,
    ) -> Result<InstalledPlugin, PluginError> {
        if !is_valid_id(id) {
            return Err(PluginError::Unknown(id.to_string()));
        }
        let plugin = signed
            .index
            .plugin(id)
            .ok_or_else(|| PluginError::Unknown(id.to_string()))?;
        let release = plugin.newest_for(SUPPORTED_APIS).ok_or_else(|| {
            PluginError::NeedsNewerApp {
                name: plugin
                    .releases
                    .last()
                    .map(|r| r.manifest.name.clone())
                    .unwrap_or_else(|| id.to_string()),
            }
        })?;
        let files = files_for(release, &self.system);
        if files.is_empty() {
            return Err(PluginError::NotForThisSystem {
                name: release.manifest.name.clone(),
                system: self.system.clone(),
            });
        }
        let version = &release.manifest.version;
        let home = self.plugin_dir(id);
        let staging = home.join(format!("{version}.partial"));
        let _ = fs::remove_dir_all(&staging);
        for file in &files {
            let bytes = fetch(&file.url, file.size.min(MAX_FILE_BYTES))?;
            check_file(file, &bytes)?;
            let path = staging.join(safe_name(&file.name)?);
            write(&path, &bytes, FileAccess::OwnerOnly)?;
            if file.system.is_some() {
                make_runnable(&path)?;
            }
        }
        let final_dir = home.join(version);
        let _ = fs::remove_dir_all(&final_dir);
        fs::rename(&staging, &final_dir).map_err(|err| PluginError::Write {
            path: final_dir.clone(),
            reason: err.to_string(),
        })?;
        let source = home.join(SOURCE_FILE);
        write(&source, signed.bytes(), FileAccess::OwnerOnly)?;
        write(
            &sig_path(&source),
            signed.signature().as_bytes(),
            FileAccess::OwnerOnly,
        )?;
        write(
            &home.join(INSTALLED_FILE),
            version.as_bytes(),
            FileAccess::OwnerOnly,
        )?;
        // Older versions go once the new one is in place.
        if let Ok(entries) = fs::read_dir(&home) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let keep =
                    name == *version || name == DATA_DIR || !entry.path().is_dir();
                if !keep {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
        Ok(InstalledPlugin {
            release: release.clone(),
            dir: final_dir,
            origin: Origin::Signed,
        })
    }

    /// Deletes plugin `id`, its files and what it kept. A helper bundled with SaveVault stays.
    pub fn remove(&self, id: &str) -> Result<Removal, PluginError> {
        if !is_valid_id(id) {
            return Err(PluginError::Unknown(id.to_string()));
        }
        let home = self.plugin_dir(id);
        match fs::remove_dir_all(&home) {
            Ok(()) => Ok(Removal::Removed),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(Removal::NothingToRemove)
            }
            Err(err) => Err(PluginError::Write {
                path: home,
                reason: err.to_string(),
            }),
        }
    }

    fn installed_version(&self, id: &str) -> Option<String> {
        fs::read_to_string(self.plugin_dir(id).join(INSTALLED_FILE))
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// The ids of the plugins installed here, checked or not.
    pub fn installed_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().join(INSTALLED_FILE).is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|id| is_valid_id(id))
            .collect();
        ids.sort();
        ids
    }

    /// Plugin `id` as installed, after checking the signed index it came from and the files.
    pub fn verify_installed(&self, id: &str) -> Result<InstalledPlugin, PluginError> {
        let version = self
            .installed_version(id)
            .ok_or_else(|| PluginError::NotInstalled(id.to_string()))?;
        let key = self.key.as_ref().ok_or(PluginError::NoKey)?;
        let damaged = |reason: &str| PluginError::Damaged {
            id: id.to_string(),
            reason: reason.to_string(),
        };
        let home = self.plugin_dir(id);
        let source = home.join(SOURCE_FILE);
        let bytes =
            fs::read(&source).map_err(|_| damaged("its plugin list is missing"))?;
        let signature = fs::read_to_string(sig_path(&source))
            .map_err(|_| damaged("its signature is missing"))?;
        let signed = SignedIndex::verify(bytes, signature, key)
            .map_err(|_| damaged("its plugin list's signature does not match"))?;
        let release = signed
            .index
            .release(id, &version)
            .ok_or_else(|| damaged("its version is not in its plugin list"))?;
        let dir = home.join(&version);
        for file in files_for(release, &self.system) {
            let path = dir.join(safe_name(&file.name)?);
            let bytes = fs::read(&path).map_err(|_| damaged("a file is missing"))?;
            if check_file(&file, &bytes).is_err() {
                return Err(damaged("a file was changed"));
            }
        }
        Ok(InstalledPlugin {
            release: release.clone(),
            dir,
            origin: Origin::Signed,
        })
    }

    /// The development plugin from `SAVEVAULT_PLUGIN_DEV`, if one is set.
    pub fn development(&self) -> Option<Result<InstalledPlugin, PluginError>> {
        let dir = self.development.as_ref()?;
        let manifest_path = dir.join("plugin.json");
        let read = fs::read(&manifest_path)
            .map_err(|err| err.to_string())
            .and_then(|b| {
                serde_json::from_slice::<Manifest>(&b).map_err(|e| e.to_string())
            });
        Some(match read {
            Ok(manifest) if is_valid_id(&manifest.id) => Ok(InstalledPlugin {
                release: Release {
                    manifest,
                    files: Vec::new(),
                },
                dir: dir.clone(),
                origin: Origin::Development,
            }),
            Ok(manifest) => Err(PluginError::Unknown(manifest.id)),
            Err(reason) => Err(PluginError::Damaged {
                id: manifest_path.display().to_string(),
                reason,
            }),
        })
    }

    /// The module's bytes, checked against the release once more for a signed plugin.
    pub fn read_module(
        &self,
        plugin: &InstalledPlugin,
    ) -> Result<Vec<u8>, PluginError> {
        let path = plugin
            .module_path()
            .ok_or_else(|| PluginError::NotInstalled(plugin.manifest().name.clone()))?;
        let bytes = fs::read(&path).map_err(|err| PluginError::Damaged {
            id: plugin.manifest().id.clone(),
            reason: err.to_string(),
        })?;
        if plugin.origin == Origin::Signed
            && let Some(file) =
                plugin.release.files.iter().find(|f| f.name == MODULE_FILE)
            && check_file(file, &bytes).is_err()
        {
            return Err(PluginError::Damaged {
                id: plugin.manifest().id.clone(),
                reason: "its module was changed".to_string(),
            });
        }
        Ok(bytes)
    }

    /// The helper `program` of plugin `id`: one bundled next to SaveVault, or the installed
    /// plugin's, checked just now. `None` when neither may run.
    pub fn helper(&self, id: &str, program: &str) -> Option<PathBuf> {
        let file = format!("{program}{}", std::env::consts::EXE_SUFFIX);
        if let Some(bundled) = self
            .bundled_dir
            .as_ref()
            .map(|dir| dir.join(&file))
            .filter(|p| p.is_file())
        {
            return Some(bundled);
        }
        let installed = self.verify_installed(id).ok()?;
        let path = installed.dir.join(&file);
        path.is_file().then_some(path)
    }

    /// Whether helper `program` of `id` came with SaveVault rather than as a download.
    pub fn helper_is_bundled(&self, program: &str) -> bool {
        let file = format!("{program}{}", std::env::consts::EXE_SUFFIX);
        self.bundled_dir
            .as_ref()
            .is_some_and(|dir| dir.join(file).is_file())
    }
}

/// A plugin's permissions as short lines for the player, in the order they matter.
pub fn permission_lines(manifest: &Manifest) -> Vec<String> {
    let mut lines = Vec::new();
    match manifest.permissions.saves {
        SaveAccess::None => {}
        SaveAccess::Read => {
            lines.push("Reads the save files of your games".to_string())
        }
        SaveAccess::ReadWrite => lines.push(
            "Changes save files of your games (SaveVault keeps a copy first)"
                .to_string(),
        ),
    }
    if !manifest.permissions.network.is_empty() {
        lines.push(format!(
            "Uses the internet: {}",
            manifest.permissions.network.join(", ")
        ));
    }
    for helper in &manifest.helpers {
        lines.push(format!(
            "Runs its own program on your PC: {}",
            helper.reason
        ));
    }
    lines
}

/// The files of `release` this system needs: the module, and helpers built for it.
fn files_for(release: &Release, system: &str) -> Vec<ReleaseFile> {
    release
        .files
        .iter()
        .filter(|f| match &f.system {
            None => f.name == MODULE_FILE,
            Some(s) => s == system,
        })
        .cloned()
        .collect()
}

fn check_file(file: &ReleaseFile, bytes: &[u8]) -> Result<(), PluginError> {
    if bytes.len() as u64 != file.size {
        return Err(PluginError::WrongSize {
            url: file.url.clone(),
            expected: file.size,
            found: bytes.len() as u64,
        });
    }
    if !sha256_hex(bytes).eq_ignore_ascii_case(&file.sha256) {
        return Err(PluginError::WrongFingerprint {
            url: file.url.clone(),
        });
    }
    Ok(())
}

fn safe_name(name: &str) -> Result<&str, PluginError> {
    crate::files::validate_file_name(name)
        .map_err(|err| PluginError::BadIndex(err.to_string()))?;
    Ok(name)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sig_path(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.minisig", path.display()))
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn write(path: &Path, bytes: &[u8], access: FileAccess) -> Result<(), PluginError> {
    write_file_atomically(path, bytes, access).map_err(|err| PluginError::Write {
        path: path.to_path_buf(),
        reason: err.to_string(),
    })
}

/// Reads at most `limit + 1` bytes, so a larger file is caught without reading it all.
fn fetch(url: &str, limit: u64) -> Result<Vec<u8>, PluginError> {
    let failed = |reason: String| PluginError::Download {
        url: url.to_string(),
        reason,
    };
    let not_found = || PluginError::NotFound {
        url: url.to_string(),
    };
    if let Some(path) = url.strip_prefix("file://") {
        let mut bytes = Vec::new();
        fs::File::open(path)
            .and_then(|f| f.take(limit + 1).read_to_end(&mut bytes))
            .map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => not_found(),
                _ => failed(err.to_string()),
            })?;
        return Ok(bytes);
    }
    let response = crate::net::download_agent()
        .get(url)
        .header(
            "User-Agent",
            concat!("savevault/", env!("CARGO_PKG_VERSION")),
        )
        .call()
        .map_err(|err| match err {
            ureq::Error::StatusCode(404) => not_found(),
            other => failed(other.to_string()),
        })?;
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| failed(err.to_string()))?;
    Ok(bytes)
}

#[cfg(unix)]
fn make_runnable(path: &Path) -> Result<(), PluginError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|err| {
        PluginError::Write {
            path: path.to_path_buf(),
            reason: err.to_string(),
        }
    })
}

#[cfg(not(unix))]
fn make_runnable(_path: &Path) -> Result<(), PluginError> {
    Ok(())
}

#[cfg(test)]
mod tests;
