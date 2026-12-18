pub use crate::kbm::keys::{
    KbmAction, KbmProfile, RetroArchGameMeta, RetroArchHotkey, default_kbm_bindings,
    default_kbm_hotkeys, default_mouse_deadzone, default_mouse_dpi,
    default_mouse_sensitivity,
};
use crate::steam_accounts::SteamAccountId;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use zeroize::Zeroize;

/// A tracked game's id, `<provider>:<slug>` (for example `steam:elden_ring`). Its own type so
/// it cannot be swapped with a profile id, a revision or a name; serializes as a plain string.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct GameId(String);

impl GameId {
    pub fn new(id: impl Into<String>) -> Self {
        GameId(id.into())
    }

    /// `<provider>:<slug>`.
    pub fn for_slug(provider: Provider, slug: &str) -> Self {
        GameId(format!("{}:{slug}", provider.slug()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for GameId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for GameId {
    fn from(id: &str) -> Self {
        GameId(id.to_string())
    }
}

impl From<String> for GameId {
    fn from(id: String) -> Self {
        GameId(id)
    }
}

/// Lets sets and maps keyed by `GameId` be searched with a plain `&str`.
impl std::borrow::Borrow<str> for GameId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for GameId {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for GameId {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<&GameId> for GameId {
    fn eq(&self, other: &&GameId) -> bool {
        self == *other
    }
}

/// Supported game storefronts / launchers.
#[derive(
    Debug, Clone, Copy, Serialize, PartialEq, Eq, Hash, PartialOrd, Ord, Default,
)]
pub enum Provider {
    Steam,
    Gog,
    EpicGames,
    Amazon,
    Lutris,
    Bottles,
    RetroArch,
    /// EA app (formerly Origin).
    Ea,
    /// Ubisoft Connect.
    Ubisoft,
    /// Microsoft Store / Xbox app.
    Microsoft,
    /// Rockstar Games Launcher.
    Rockstar,
    /// Battle.net (Blizzard).
    BattleNet,
    /// Humble app.
    Humble,
    /// Standalone installs, sideloaded Heroic apps, non-Steam shortcuts, emulators, and
    /// anything the user added by hand.
    #[default]
    Other,
}

impl Provider {
    /// Stable lowercase directory slug used inside the sync repository.
    pub fn slug(&self) -> &'static str {
        match self {
            Provider::Steam => "steam",
            Provider::Gog => "gog",
            Provider::EpicGames => "epic_games",
            Provider::Amazon => "amazon",
            Provider::Lutris => "lutris",
            Provider::Bottles => "bottles",
            Provider::RetroArch => "retroarch",
            Provider::Ea => "ea",
            Provider::Ubisoft => "ubisoft",
            Provider::Microsoft => "microsoft",
            Provider::Rockstar => "rockstar",
            Provider::BattleNet => "battlenet",
            Provider::Humble => "humble",
            Provider::Other => "other",
        }
    }

    /// Human-friendly provider display name.
    pub fn display_name(&self) -> &'static str {
        match self {
            Provider::Steam => "Steam",
            Provider::Gog => "GOG",
            Provider::EpicGames => "Epic Games",
            Provider::Amazon => "Amazon Games",
            Provider::Lutris => "Lutris",
            Provider::Bottles => "Bottles",
            Provider::RetroArch => "RetroArch",
            Provider::Ea => "EA app",
            Provider::Ubisoft => "Ubisoft Connect",
            Provider::Microsoft => "Microsoft Store",
            Provider::Rockstar => "Rockstar Games Launcher",
            Provider::BattleNet => "Battle.net",
            Provider::Humble => "Humble App",
            Provider::Other => "Other",
        }
    }

    /// All supported game providers in canonical order.
    pub fn all() -> &'static [Provider] {
        &[
            Provider::Steam,
            Provider::Gog,
            Provider::EpicGames,
            Provider::Amazon,
            Provider::Lutris,
            Provider::Bottles,
            Provider::RetroArch,
            Provider::Ea,
            Provider::Ubisoft,
            Provider::Microsoft,
            Provider::Rockstar,
            Provider::BattleNet,
            Provider::Humble,
            Provider::Other,
        ]
    }

    /// Store identifier used by the PCGamingWiki / Ludusavi manifest `when.store` constraint.
    pub fn manifest_store(&self) -> Option<&'static str> {
        match self {
            Provider::Steam => Some("steam"),
            Provider::Gog => Some("gog"),
            Provider::EpicGames => Some("epic"),
            Provider::Ea => Some("ea"),
            Provider::Ubisoft => Some("uplay"),
            Provider::Microsoft => Some("microsoft"),
            Provider::Amazon
            | Provider::Lutris
            | Provider::Bottles
            | Provider::RetroArch
            | Provider::Rockstar
            | Provider::BattleNet
            | Provider::Humble
            | Provider::Other => None,
        }
    }
}

/// A store name this build does not know (written by a newer SaveVault on another PC) reads as
/// `Other` instead of making the whole config or repository catalog unreadable. Game ids keep
/// their own text, so the entry still matches across PCs.
impl<'de> Deserialize<'de> for Provider {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(Provider::from_serialized_name(&name))
    }
}

impl Provider {
    /// The provider whose serialized name (its variant name) is `name`, or `Other`.
    pub fn from_serialized_name(name: &str) -> Provider {
        Provider::all()
            .iter()
            .copied()
            .find(|provider| format!("{provider:?}") == name)
            .unwrap_or(Provider::Other)
    }
}

/// Host operating system used for default game library discovery.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Windows,
    MacOs,
}

impl Platform {
    /// Detects the platform for which the application was compiled.
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }

    /// Human-friendly platform name.
    pub fn display_name(&self) -> &'static str {
        match self {
            Platform::Linux => "Linux",
            Platform::Windows => "Windows",
            Platform::MacOs => "macOS",
        }
    }
}

/// A password, passphrase or token. `Debug` prints `***`, so a stray `{:?}` never leaks it;
/// wiped from memory on drop; serialization is unchanged (a plain JSON string).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// For text fields that edit the secret in place.
    pub fn expose_mut(&mut self) -> &mut String {
        &mut self.0
    }

    pub fn is_blank(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.is_blank() {
            "Secret(<empty>)"
        } else {
            "Secret(***)"
        })
    }
}

/// A custom git remote URL or filesystem path. `Debug` and `Display` redact embedded URL
/// credentials so stray formatting never leaks them; JSON serialization stays a plain string.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RemoteUrl(String);

impl RemoteUrl {
    pub fn new(value: impl Into<String>) -> Self {
        RemoteUrl(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl Drop for RemoteUrl {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl From<&str> for RemoteUrl {
    fn from(value: &str) -> Self {
        RemoteUrl(value.to_string())
    }
}

impl From<String> for RemoteUrl {
    fn from(value: String) -> Self {
        RemoteUrl(value)
    }
}

impl PartialEq<str> for RemoteUrl {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for RemoteUrl {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl std::fmt::Debug for RemoteUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted = crate::config::redact_url_credentials(&self.0);
        write!(f, "RemoteUrl({redacted:?})")
    }
}

impl std::fmt::Display for RemoteUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::config::redact_url_credentials(&self.0))
    }
}

/// Authentication mechanism used to connect to GitHub and manage the remote repository.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum AuthMethod {
    ExistingSshKey {
        private_key_path: PathBuf,
        public_key_path: Option<PathBuf>,
        passphrase: Secret,
        github_username: String,
        pat_for_api: Option<Secret>,
    },
    NewSshKey {
        private_key_path: PathBuf,
        public_key_path: PathBuf,
        passphrase: Secret,
        github_username: String,
        pat_for_api: Option<Secret>,
        key_generated: bool,
    },
    PersonalAccessToken {
        token: Secret,
        github_username: String,
    },
}

impl Default for AuthMethod {
    fn default() -> Self {
        let ssh_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".ssh");
        AuthMethod::ExistingSshKey {
            private_key_path: ssh_dir.join("id_ed25519"),
            public_key_path: Some(ssh_dir.join("id_ed25519.pub")),
            passphrase: Secret::default(),
            github_username: String::new(),
            pat_for_api: None,
        }
    }
}

impl AuthMethod {
    /// Returns the configured GitHub username, if any.
    pub fn github_username(&self) -> &str {
        match self {
            AuthMethod::ExistingSshKey {
                github_username, ..
            }
            | AuthMethod::NewSshKey {
                github_username, ..
            }
            | AuthMethod::PersonalAccessToken {
                github_username, ..
            } => github_username,
        }
    }

    /// Returns a GitHub personal access token when available for API calls.
    pub fn pat_token(&self) -> Option<&str> {
        match self {
            AuthMethod::ExistingSshKey { pat_for_api, .. }
            | AuthMethod::NewSshKey { pat_for_api, .. } => pat_for_api
                .as_ref()
                .map(|pat| pat.expose().trim())
                .filter(|s| !s.is_empty()),
            AuthMethod::PersonalAccessToken { token, .. } => {
                let trimmed = token.expose().trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                }
            }
        }
    }

    /// Returns the SSH private key path when using an SSH authentication method.
    pub fn ssh_private_key_path(&self) -> Option<&PathBuf> {
        match self {
            AuthMethod::ExistingSshKey {
                private_key_path, ..
            }
            | AuthMethod::NewSshKey {
                private_key_path, ..
            } => Some(private_key_path),
            AuthMethod::PersonalAccessToken { .. } => None,
        }
    }

    /// Why this sign-in cannot reach GitHub, in a sentence; `None` when it can.
    pub fn unusable_reason(&self) -> Option<String> {
        if self.github_username().trim().is_empty() {
            return Some("no GitHub username is set".to_string());
        }
        match self {
            AuthMethod::ExistingSshKey {
                private_key_path, ..
            } if !private_key_path.exists() => Some(format!(
                "the SSH key {} does not exist",
                private_key_path.display()
            )),
            AuthMethod::NewSshKey {
                private_key_path,
                key_generated,
                ..
            } if !*key_generated || !private_key_path.exists() => {
                Some("the SSH key has not been created yet".to_string())
            }
            AuthMethod::PersonalAccessToken { token, .. } if token.is_blank() => {
                Some("no personal access token is saved".to_string())
            }
            _ => None,
        }
    }

    /// Returns true if enough credentials are provided to target a GitHub remote.
    pub fn has_remote_credentials(&self) -> bool {
        if self.github_username().trim().is_empty() {
            return false;
        }
        match self {
            AuthMethod::ExistingSshKey {
                private_key_path, ..
            } => private_key_path.exists(),
            AuthMethod::NewSshKey {
                private_key_path,
                key_generated,
                ..
            } => *key_generated && private_key_path.exists(),
            AuthMethod::PersonalAccessToken { token, .. } => !token.is_blank(),
        }
    }
}

/// Sync schedule policy, configurable globally and optionally overridden per game.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum SyncRate {
    #[default]
    OnStartup,
    Manual,
    EveryMinutes(u32),
}

impl SyncRate {
    /// Human-readable description for UI display.
    pub fn display_label(&self) -> String {
        match self {
            SyncRate::OnStartup => "On Startup".to_string(),
            SyncRate::Manual => "Manual Only".to_string(),
            SyncRate::EveryMinutes(m) => format!("Every {m} min"),
        }
    }
}

/// Controls whether a game syncs its entire save directory or only chosen relative paths.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum SyncSelectionMode {
    #[default]
    EntireFolder,
    SelectedFiles(Vec<String>),
}

/// Theme color mode inspired by the jizihub Smoked Obsidian (dark) and Warm Sandstone (light) palettes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    /// Human-friendly theme colorway label.
    pub fn display_name(&self) -> &'static str {
        match self {
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
        }
    }

    /// Returns the opposite theme mode.
    pub fn toggle(&self) -> Self {
        match self {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        }
    }
}

/// Severity level for entries in the application activity log.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warning,
    Error,
}

impl LogLevel {
    /// Short uppercase badge text for a log level.
    pub fn label(&self) -> &'static str {
        match self {
            LogLevel::Info => "INFO",
            LogLevel::Success => "OK",
            LogLevel::Warning => "WARN",
            LogLevel::Error => "ERR",
        }
    }
}

/// Timestamped entry rendered in the Logs tab and persisted to the local log file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: LogLevel,
    pub source: String,
    pub message: String,
}

/// Opaque comparison key for one installed game version (e.g. Steam build id or version tag).
/// Serializes as a plain string.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct VersionKey(String);

impl VersionKey {
    pub fn new(key: impl Into<String>) -> Self {
        VersionKey(key.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Display for VersionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for VersionKey {
    fn from(key: &str) -> Self {
        VersionKey(key.to_string())
    }
}

impl From<String> for VersionKey {
    fn from(key: String) -> Self {
        VersionKey(key)
    }
}

impl std::borrow::Borrow<str> for VersionKey {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for VersionKey {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for VersionKey {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

/// Whether SaveVault records which game version each snapshot was made on.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum VersionTracking {
    #[default]
    Off,
    /// Read the installed version from the launcher (manual value wins when set).
    Auto,
    /// Only use the version the player typed.
    Manual,
}

impl VersionTracking {
    pub fn is_off(&self) -> bool {
        *self == VersionTracking::Off
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            VersionTracking::Off => "Off",
            VersionTracking::Auto => "Automatic (from launcher)",
            VersionTracking::Manual => "Manual",
        }
    }
}

/// Where a game version came from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum VersionSource {
    SteamBuild,
    Legendary,
    HeroicGog,
    Nile,
    Manual,
}

impl VersionSource {
    pub fn display_name(&self) -> &'static str {
        match self {
            VersionSource::SteamBuild => "Steam build",
            VersionSource::Legendary => "Legendary",
            VersionSource::HeroicGog => "Heroic GOG",
            VersionSource::Nile => "Amazon (Nile)",
            VersionSource::Manual => "Manual",
        }
    }
}

/// One build of a game, as reported by its launcher or typed by the player.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameVersion {
    /// Stable comparison key (launcher build id, else the trimmed name).
    pub key: VersionKey,
    /// What the player sees: "0.7.2", "build 15234567 · beta: experimental".
    pub name: String,
    pub source: VersionSource,
}

impl GameVersion {
    /// Matches a user query case-insensitively against the version key or display name.
    pub fn matches_query(&self, query: &str) -> bool {
        let needle = query.trim();
        !needle.is_empty()
            && (self.key.as_str().eq_ignore_ascii_case(needle)
                || self.name.eq_ignore_ascii_case(needle))
    }
}

/// The last save of a version, protected from compaction and offered for restore.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionCheckpoint {
    pub game_id: GameId,
    pub profile_id: String,
    pub version: GameVersion,
    pub commit_hash: String,
    pub pinned_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

/// This PC's view of a game's installed version (never shared).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GameVersionState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<GameVersion>,
    /// Version the live saves are attributed to (stays on the old version until the game
    /// runs on the new build or a save file is newer than the update).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saves_written_by: Option<GameVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_seen_at: Option<DateTime<Utc>>,
}

impl GameVersionState {
    pub fn is_empty(&self) -> bool {
        self.installed.is_none()
            && self.saves_written_by.is_none()
            && self.installed_seen_at.is_none()
    }
}

/// User-assigned label attached to a specific game save state commit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SaveStateLabel {
    pub game_id: GameId,
    pub commit_hash: String,
    pub label: String,
    pub created_at: DateTime<Utc>,
}

/// Minimum supported UI zoom scale factor (75%).
pub const MIN_UI_SCALE: f32 = 0.75;
/// Maximum supported UI zoom scale factor (200%).
pub const MAX_UI_SCALE: f32 = 2.0;
/// Default UI zoom scale factor (100%).
pub const DEFAULT_UI_SCALE: f32 = 1.0;

/// Default UI scale value used by serde when `ui_scale` is absent.
pub fn default_ui_scale() -> f32 {
    DEFAULT_UI_SCALE
}

fn is_default_ui_scale(scale: &f32) -> bool {
    (*scale - DEFAULT_UI_SCALE).abs() < 0.001
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Clamps and rounds a UI zoom factor to 1% precision within `[MIN_UI_SCALE, MAX_UI_SCALE]`,
/// falling back to `DEFAULT_UI_SCALE` for non-finite inputs.
pub fn clamp_ui_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        return DEFAULT_UI_SCALE;
    }
    (scale.clamp(MIN_UI_SCALE, MAX_UI_SCALE) * 100.0).round() / 100.0
}

/// Whether a game belongs to a given category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategoryMembership {
    Assigned,
    Unassigned,
}

/// Normalizes a category label by trimming and collapsing whitespace runs, returning `None` if blank.
pub fn normalize_category_name(raw: &str) -> Option<String> {
    let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

pub(crate) fn categories_match(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn sort_categories(list: &mut [String]) {
    list.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
}

pub(crate) fn deduplicate_and_sort_categories(list: &mut Vec<String>) {
    let mut unique: Vec<String> = Vec::with_capacity(list.len());
    for item in list.drain(..) {
        if let Some(clean) = normalize_category_name(&item)
            && !unique.iter().any(|u| categories_match(u, &clean))
        {
            unique.push(clean);
        }
    }
    sort_categories(&mut unique);
    *list = unique;
}

/// Portable catalog entry stored inside `sgm_repo_metadata.json` so a repository can
/// reconstruct games, providers, and labels after a system reset or when shared.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct RepoGameCatalogEntry {
    pub id: GameId,
    pub name: String,
    pub game_slug: String,
    pub provider: Provider,
    pub app_id: Option<String>,
    pub repo_subpath: String,
    pub sync_selection: SyncSelectionMode,
    pub sync_across_providers: bool,
    /// Only read, from catalogs older versions wrote: the shown label is per PC now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_save_label: Option<String>,
    #[serde(default)]
    pub save_dir_template: Option<String>,
    #[serde(default)]
    pub extra_roots: Vec<CatalogRoot>,
    #[serde(default)]
    pub exclude_globs: Vec<String>,
    #[serde(default)]
    pub profiles: Vec<SaveProfile>,
    #[serde(default)]
    pub main_profile_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_profile_renamed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub favorite: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(default, skip_serializing_if = "VersionTracking::is_off")]
    pub version_tracking: VersionTracking,
}

/// Machine-independent description of an extra root, stored in the repository catalog.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct CatalogRoot {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub kind: RootKind,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub shared_across_profiles: bool,
}

/// Root portable metadata file stored in the save repository (`sgm_repo_metadata.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct RepoMetadataManifest {
    /// 3 since tombstones (`removed`); every PC that shares the repository needs a SaveVault
    /// that knows them, or a deletion is undone by the next PC that still has the item.
    pub version: u32,
    pub separate_folder_per_provider: bool,
    pub games: Vec<RepoGameCatalogEntry>,
    pub save_state_labels: Vec<SaveStateLabel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version_checkpoints: Vec<VersionCheckpoint>,
    /// Games, profiles, labels and version pins that were deleted, and when.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<crate::tombstones::Tombstone>,
}

/// The version of the repository catalog this SaveVault writes.
pub const CATALOG_VERSION: u32 = 3;

/// Tracked game entry with save directory, provider metadata, and sync options.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameEntry {
    pub id: GameId,
    pub name: String,
    pub game_slug: String,
    pub provider: Provider,
    pub app_id: Option<String>,
    pub install_dir: Option<PathBuf>,
    pub save_dir: PathBuf,
    pub enabled: bool,
    pub sync_selection: SyncSelectionMode,
    pub sync_rate_override: Option<SyncRate>,
    pub sync_across_providers: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub last_sync_status: Option<String>,
    #[serde(default)]
    pub active_save_label: Option<String>,

    // ---- v2 -----------------------------------------------------------------
    /// Wine / Proton prefix root (the folder that contains `drive_c`), when the game runs
    /// through a compatibility layer.
    #[serde(default)]
    pub prefix_dir: Option<PathBuf>,
    /// Root of the launcher library the game was found in (for Steam: the folder that
    /// contains `steamapps` and `userdata`).
    #[serde(default)]
    pub library_root: Option<PathBuf>,
    /// Portable form of `save_dir` (for example `<winAppData>/EldenRing`) so another machine
    /// can resolve the same location inside its own prefix / home.
    #[serde(default)]
    pub save_dir_template: Option<String>,
    /// Additional tracked folders (config, mod lists, secondary save locations).
    #[serde(default)]
    pub extra_roots: Vec<SaveRoot>,
    /// Glob patterns (relative to each root) that are never backed up for this game.
    #[serde(default)]
    pub exclude_globs: Vec<String>,
    /// How the save location was determined, and how sure SaveVault is about it.
    #[serde(default)]
    pub detection: Option<DetectionInfo>,
    /// Extra save profiles (characters / playthroughs) besides the implicit main profile.
    #[serde(default)]
    pub profiles: Vec<SaveProfile>,
    /// Id of the profile whose saves are currently live in the game folder ("" = main profile).
    #[serde(default)]
    pub active_profile: String,
    /// Display name of the implicit main profile.
    #[serde(default)]
    pub main_profile_name: Option<String>,
    /// When `main_profile_name` was last changed (see [`SaveProfile::renamed_at`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_profile_renamed_at: Option<DateTime<Utc>>,
    /// Places SaveVault reads the installed mod list from, recorded with every snapshot.
    #[serde(default)]
    pub mod_sources: Vec<ModSource>,
    /// Per-machine bookkeeping used for two-way sync and conflict detection.
    #[serde(default)]
    pub sync_state: GameSyncState,
    /// Per-game override for "snapshot when the game closes" (`None` = follow global setting).
    #[serde(default)]
    pub backup_on_exit: Option<bool>,
    /// Windows registry keys this game keeps saves in (from the save database), if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registry_keys: Vec<String>,
    /// RetroArch launcher, core, save-state, and per-game Mouse & Keyboard override settings.
    #[serde(default)]
    pub retroarch: Option<RetroArchGameMeta>,
    /// Canonical Steam 32-bit account ID associated with `save_dir` (if per-account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_steam_account_id: Option<SteamAccountId>,
    /// Whether the primary save folder (`save_dir`) participates in backup/sync (can be turned
    /// off per account for multi-account Steam partial sync).
    #[serde(default = "default_true")]
    pub primary_root_enabled: bool,
    /// A snapshot being used temporarily on this PC (never shared through the repository).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<TrialSession>,
    /// Recently finished temporary trials that kept a change log (this PC only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trial_history: Vec<FinishedTrial>,
    /// Whether the player starred this game as a favourite.
    #[serde(default, skip_serializing_if = "is_false")]
    pub favorite: bool,
    /// User-defined category labels attached to this game.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Whether SaveVault tags snapshots and pins checkpoints across updates for this game.
    #[serde(default, skip_serializing_if = "VersionTracking::is_off")]
    pub version_tracking: VersionTracking,
    /// Player-supplied version override or fallback (wins over launcher detection when non-empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_version: Option<String>,
    /// Local bookkeeping for the currently installed build and live save attribution.
    #[serde(default, skip_serializing_if = "GameVersionState::is_empty")]
    pub version_state: GameVersionState,
}

impl Default for GameEntry {
    fn default() -> Self {
        Self {
            id: GameId::default(),
            name: String::new(),
            game_slug: String::new(),
            provider: Provider::Other,
            app_id: None,
            install_dir: None,
            save_dir: PathBuf::new(),
            enabled: true,
            sync_selection: SyncSelectionMode::EntireFolder,
            sync_rate_override: None,
            sync_across_providers: false,
            last_synced_at: None,
            last_sync_status: None,
            active_save_label: None,
            prefix_dir: None,
            library_root: None,
            save_dir_template: None,
            extra_roots: Vec::new(),
            exclude_globs: Vec::new(),
            detection: None,
            profiles: Vec::new(),
            active_profile: String::new(),
            main_profile_name: None,
            main_profile_renamed_at: None,
            mod_sources: Vec::new(),
            sync_state: GameSyncState::default(),
            backup_on_exit: None,
            registry_keys: Vec::new(),
            retroarch: None,
            primary_steam_account_id: None,
            primary_root_enabled: true,
            trial: None,
            trial_history: Vec::new(),
            favorite: false,
            categories: Vec::new(),
            version_tracking: VersionTracking::Off,
            manual_version: None,
            version_state: GameVersionState::default(),
        }
    }
}

/// When a temporary trial of a snapshot goes back to the saves that were live before.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum TrialRevert {
    /// Only when the player asks for it.
    #[default]
    Manual,
    WhenGameCloses,
    WhenAppCloses,
}

impl TrialRevert {
    pub fn display_name(&self) -> &'static str {
        match self {
            TrialRevert::Manual => "when you press Revert",
            TrialRevert::WhenGameCloses => "when the game closes",
            TrialRevert::WhenAppCloses => "when SaveVault closes",
        }
    }
}

/// One moment where the files changed by the game during a trial were recorded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrialCheckpoint {
    pub n: u32,
    pub at: DateTime<Utc>,
    /// Why it was taken: `game closed`, `reverted`, `kept`.
    pub reason: String,
    pub added: u32,
    pub changed: u32,
    pub removed: u32,
}

/// A snapshot that is live in the game's save folder only for a while.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrialSession {
    /// Also the folder name under `trials/<game>/`.
    pub id: String,
    pub started_at: DateTime<Utc>,
    pub source_commit: String,
    /// Human readable description of the snapshot in use.
    pub source_label: String,
    pub revert: TrialRevert,
    pub track_changes: bool,
    /// SaveVault saw the game start during this trial.
    #[serde(default)]
    pub game_ran: bool,
    /// The player closed SaveVault while the game ran and chose to keep the trial active:
    /// it is reverted as soon as the game is not running at a later launch.
    #[serde(default)]
    pub deferred: bool,
    /// Live fingerprint right after the snapshot was put in place.
    pub baseline_fingerprint: String,
    /// Files in the zip of the saves that were live before the trial (0 = there were none).
    #[serde(default)]
    pub origin_files: usize,
    /// Ids of the save folders that existed when the trial began, and so were captured (empty
    /// ones too). Ending the trial puts back only these. `None`: a trial from before this was
    /// recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_roots: Option<Vec<String>>,
    #[serde(default)]
    pub checkpoints: Vec<TrialCheckpoint>,
}

/// Summary of a trial that has ended (kept for its change log).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinishedTrial {
    pub id: String,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub source_label: String,
    /// `reverted` or `kept`.
    pub outcome: String,
    #[serde(default)]
    pub checkpoints: Vec<TrialCheckpoint>,
}

/// Id of the primary root (backed by `GameEntry::save_dir`).
pub const PRIMARY_ROOT_ID: &str = "saves";
/// Display name used for the implicit main profile when the user has not renamed it.
pub const DEFAULT_MAIN_PROFILE_NAME: &str = "Main";

/// What a tracked folder holds; drives defaults and how it is presented.
#[derive(
    Debug,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    Default,
    Hash,
    PartialOrd,
    Ord,
)]
pub enum RootKind {
    #[default]
    Saves,
    Config,
    Mods,
}

impl RootKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            RootKind::Saves => "Saves",
            RootKind::Config => "Settings",
            RootKind::Mods => "Mod setup",
        }
    }
}

fn default_true() -> bool {
    true
}

/// One tracked folder of a game (saves, settings, or mod configuration).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SaveRoot {
    /// Stable id, unique within the game; used as the folder name inside the repository.
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub kind: RootKind,
    pub path: PathBuf,
    /// Glob patterns relative to `path`; empty means "everything".
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Shared roots are not swapped when switching profiles (e.g. graphics settings).
    #[serde(default)]
    pub shared_across_profiles: bool,
    /// Portable form of `path`.
    #[serde(default)]
    pub template: Option<String>,
    /// Canonical Steam 32-bit account ID owning this root, when a game separates saves by account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_account_id: Option<SteamAccountId>,
}

/// Whether one Steam account's saves of a game are backed up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountSync {
    On,
    Off,
}

/// Summary of one Steam-account-scoped root on a [`GameEntry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamAccountRoot {
    pub account: SteamAccountId,
    pub is_primary: bool,
    pub extra_index: Option<usize>,
    pub enabled: bool,
    pub path: PathBuf,
}

/// How a save location was found.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum DetectionSource {
    /// Matched the PCGamingWiki-derived save location database.
    Database,
    /// Steam Cloud `userdata/<user>/<appid>` folder.
    SteamCloud,
    /// Ranked guess from scanning the game's prefix / install folder.
    Heuristic,
    /// Learned by watching which files changed while the game was running.
    PlaySession,
    /// Chosen by the user.
    Manual,
    /// Carried over from a configuration written by an older SaveVault version.
    #[default]
    Legacy,
    /// Restored from the cloud catalog written by another machine.
    Cloud,
}

impl DetectionSource {
    pub fn display_name(&self) -> &'static str {
        match self {
            DetectionSource::Database => "Save database",
            DetectionSource::SteamCloud => "Steam Cloud folder",
            DetectionSource::Heuristic => "Smart scan",
            DetectionSource::PlaySession => "Learned while playing",
            DetectionSource::Manual => "Set by you",
            DetectionSource::Legacy => "Earlier version",
            DetectionSource::Cloud => "From your cloud catalog",
        }
    }
}

/// Provenance and confidence for a game's detected save location.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct DetectionInfo {
    pub source: DetectionSource,
    /// 0–100.
    pub confidence: u8,
    /// One plain-language sentence explaining the match.
    pub reason: String,
    #[serde(default)]
    pub database_title: Option<String>,
}

/// A named set of saves for one game (a character, a playthrough, a modded run…).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SaveProfile {
    /// Stable slug used as the folder name in the repository.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub note: String,
    pub created_at: DateTime<Utc>,
    /// When the name was last changed, so the newest name wins between PCs. `None` for a
    /// profile that was never renamed (or renamed by an older version).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renamed_at: Option<DateTime<Utc>>,
}

impl SaveProfile {
    /// When this profile's name was set: the rename, or the day it was made.
    pub fn named_at(&self) -> DateTime<Utc> {
        self.renamed_at.unwrap_or(self.created_at)
    }
}

/// Where to read a game's installed-mod list from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ModSourceKind {
    /// Text file with one entry per line (`plugins.txt`, `modlist.txt`, `loadorder.txt`).
    ListFile,
    /// Folder whose direct children are mods (`Mods/`, `BepInEx/plugins/`).
    #[default]
    Folder,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ModSource {
    pub label: String,
    pub path: PathBuf,
    #[serde(default)]
    pub kind: ModSourceKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Summary of the mods installed when a snapshot was taken.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ModFingerprint {
    /// SHA-256 over the sorted entry list.
    pub hash: String,
    pub entries: Vec<String>,
}

/// Unresolved difference between this machine's saves and the cloud copy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConflictInfo {
    pub detected_at: DateTime<Utc>,
    /// Commit that holds the cloud side.
    pub cloud_commit: String,
    #[serde(default)]
    pub cloud_machine: Option<String>,
    #[serde(default)]
    pub cloud_time: Option<String>,
}

/// A restore of this game's saves was interrupted and could not be undone, so its files may be
/// a mix of old and new. Backups of the game wait until the user restores a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InterruptedRestore {
    pub noticed_at: DateTime<Utc>,
    /// What happened and what to do, in plain words.
    pub message: String,
}

/// Per-machine sync bookkeeping for the active profile of a game.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct GameSyncState {
    /// Cheap stat-based fingerprint of the live save files after the last sync / restore.
    #[serde(default)]
    pub live_fingerprint: Option<String>,
    /// Content digest of the repository copy after the last sync / restore.
    #[serde(default)]
    pub mirror_digest: Option<String>,
    #[serde(default)]
    pub conflict: Option<ConflictInfo>,
    /// Last time SaveVault saw the game process exit.
    #[serde(default)]
    pub last_played_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_restore: Option<InterruptedRestore>,
}

/// What to do when both this machine and the cloud changed a game's saves.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    /// Keep both, leave live saves untouched, and ask.
    #[default]
    Ask,
    /// This machine wins; the cloud version stays in history.
    PreferLocal,
    /// The cloud wins; this machine's saves go to a safety backup first.
    PreferCloud,
}

impl ConflictPolicy {
    pub fn display_name(&self) -> &'static str {
        match self {
            ConflictPolicy::Ask => "Ask me",
            ConflictPolicy::PreferLocal => "Keep this PC's saves",
            ConflictPolicy::PreferCloud => "Use the cloud saves",
        }
    }
}

impl GameEntry {
    /// The primary root expressed as a `SaveRoot`.
    pub fn primary_root(&self) -> SaveRoot {
        SaveRoot {
            id: PRIMARY_ROOT_ID.to_string(),
            label: match &self.primary_steam_account_id {
                Some(account) => account.root_label(),
                None => "Saves".to_string(),
            },
            kind: RootKind::Saves,
            path: self.save_dir.clone(),
            include: match &self.sync_selection {
                SyncSelectionMode::EntireFolder => Vec::new(),
                SyncSelectionMode::SelectedFiles(list) => list.clone(),
            },
            exclude: Vec::new(),
            enabled: self.primary_root_enabled,
            shared_across_profiles: false,
            template: self.save_dir_template.clone(),
            steam_account_id: self.primary_steam_account_id.clone(),
        }
    }

    /// All enabled roots, primary first.
    pub fn active_roots(&self) -> Vec<SaveRoot> {
        let mut out = Vec::new();
        if self.primary_root_enabled {
            out.push(self.primary_root());
        }
        out.extend(self.extra_roots.iter().filter(|r| r.enabled).cloned());
        out
    }

    /// Every root (primary + extra) associated with a specific Steam account ID.
    pub fn steam_account_roots(&self) -> Vec<SteamAccountRoot> {
        let mut out = Vec::new();
        if let Some(account) = &self.primary_steam_account_id {
            out.push(SteamAccountRoot {
                account: account.clone(),
                is_primary: true,
                extra_index: None,
                enabled: self.primary_root_enabled,
                path: self.save_dir.clone(),
            });
        }
        for (idx, root) in self.extra_roots.iter().enumerate() {
            if let Some(account) = &root.steam_account_id {
                out.push(SteamAccountRoot {
                    account: account.clone(),
                    is_primary: false,
                    extra_index: Some(idx),
                    enabled: root.enabled,
                    path: root.path.clone(),
                });
            }
        }
        out
    }

    /// Turns backing up `account`'s save folders of this game on or off. Returns whether the
    /// game has any folder of that account.
    pub fn set_steam_account_sync(
        &mut self,
        account: &SteamAccountId,
        sync: AccountSync,
    ) -> bool {
        let enabled = sync == AccountSync::On;
        let mut matched = false;
        if self.primary_steam_account_id.as_ref() == Some(account) {
            self.primary_root_enabled = enabled;
            matched = true;
        }
        for root in self
            .extra_roots
            .iter_mut()
            .filter(|r| r.steam_account_id.as_ref() == Some(account))
        {
            root.enabled = enabled;
            matched = true;
        }
        matched
    }

    /// Display name of the profile with `id` ("" = main).
    pub fn profile_name(&self, id: &str) -> String {
        if id.is_empty() {
            return self
                .main_profile_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_MAIN_PROFILE_NAME.to_string());
        }
        self.profiles
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| id.to_string())
    }

    /// Ids of every profile, main ("") first.
    pub fn profile_ids(&self) -> Vec<String> {
        let mut ids = vec![String::new()];
        ids.extend(self.profiles.iter().map(|p| p.id.clone()));
        ids
    }

    /// True when the game has no usable save location on this machine yet.
    pub fn is_placeholder(&self) -> bool {
        self.save_dir.as_os_str().is_empty()
    }

    /// Resolves the effective sync rate by applying a per-game override over the global rate.
    pub fn effective_sync_rate(&self, global: &SyncRate) -> SyncRate {
        self.sync_rate_override.unwrap_or(*global)
    }

    /// True if this game belongs to `category` (case-insensitive).
    pub fn has_category(&self, category: &str) -> bool {
        let Some(clean) = normalize_category_name(category) else {
            return false;
        };
        self.categories.iter().any(|c| categories_match(c, &clean))
    }

    /// Assigns or removes `category` on this game, returning whether its list changed.
    pub fn set_category(
        &mut self,
        category: &str,
        membership: CategoryMembership,
    ) -> bool {
        let Some(clean) = normalize_category_name(category) else {
            return false;
        };
        match membership {
            CategoryMembership::Assigned => {
                if self.categories.iter().any(|c| categories_match(c, &clean)) {
                    return false;
                }
                self.categories.push(clean);
                deduplicate_and_sort_categories(&mut self.categories);
                true
            }
            CategoryMembership::Unassigned => {
                let before = self.categories.len();
                self.categories.retain(|c| !categories_match(c, &clean));
                self.categories.len() != before
            }
        }
    }
}

/// Configured game library directories for a single provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderLibraryConfig {
    pub provider: Provider,
    pub library_paths: Vec<PathBuf>,
    pub enabled: bool,
}

/// Warning emitted when a save file exceeds the GitHub / LFS threshold.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LargeFileWarning {
    pub game_name: String,
    pub provider: Provider,
    pub file_path: PathBuf,
    pub relative_path: String,
    pub size_bytes: u64,
    pub threshold_bytes: u64,
    pub split_applied: bool,
    pub message: String,
}

/// Git commit metadata for rollback inspection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitInfo {
    pub commit_hash: String,
    pub short_hash: String,
    pub timestamp: String,
    pub message: String,
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub label: Option<String>,
    /// Machine that produced the snapshot, parsed from the commit trailer.
    #[serde(default)]
    pub machine: Option<String>,
    /// Seconds since the Unix epoch (for "3 hours ago" style display).
    #[serde(default)]
    pub unix_time: i64,
    /// Total uncompressed save bytes stored in this snapshot for the active game/profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Game version recorded in `@sgm_snapshot.json` when this snapshot was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_version: Option<GameVersion>,
    /// Version key if this commit is currently pinned as a version checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_of: Option<VersionKey>,
}

/// Root persisted configuration for Save Game Manager.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    pub repo_name: String,
    pub local_repo_path: PathBuf,
    pub auth: AuthMethod,
    pub separate_folder_per_provider: bool,
    pub global_sync_rate: SyncRate,
    pub split_large_saves: bool,
    pub lfs_warning_threshold_mb: u64,
    pub chunk_size_mb: u64,
    pub provider_libraries: Vec<ProviderLibraryConfig>,
    pub games: Vec<GameEntry>,
    /// The theme the user picked; `None` follows the system (light when it has no preference).
    /// Left out of the file when `None`, so older versions read it as their own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_mode: Option<ThemeMode>,
    #[serde(default)]
    pub sync_enabled: bool,
    #[serde(default)]
    pub run_on_system_startup: bool,
    #[serde(default)]
    pub save_state_labels: Vec<SaveStateLabel>,

    // ---- v2 -----------------------------------------------------------------
    #[serde(default)]
    pub schema_version: u32,
    /// Friendly name of this computer, recorded with every snapshot.
    #[serde(default)]
    pub machine_name: String,
    /// Download and refresh the PCGamingWiki-derived save location database automatically.
    #[serde(default = "default_true")]
    pub auto_update_detection_db: bool,
    /// Add newly installed games with known save locations without asking.
    #[serde(default = "default_true")]
    pub auto_track_new_games: bool,
    /// Take a snapshot when a tracked game closes.
    #[serde(default = "default_true")]
    pub backup_on_game_exit: bool,
    /// Keep a zipped copy of the live saves before anything overwrites them.
    #[serde(default = "default_true")]
    pub safety_backups: bool,
    #[serde(default = "default_safety_keep")]
    pub safety_backup_keep: u32,
    /// Glob patterns never backed up for any game.
    #[serde(default)]
    pub global_exclude_globs: Vec<String>,
    #[serde(default)]
    pub conflict_policy: ConflictPolicy,
    /// Also track settings folders reported by the save database.
    #[serde(default)]
    pub include_config_roots: bool,
    #[serde(default)]
    pub onboarding_done: bool,
    /// Any git remote (URL or folder, e.g. a NAS share or USB drive) used instead of GitHub.
    #[serde(default)]
    pub custom_remote_url: Option<RemoteUrl>,
    /// Games the user removed or declined; scans do not add them again.
    #[serde(default)]
    pub ignored_game_ids: Vec<GameId>,
    /// Whether the Find games button offers the games in `ignored_game_ids` again.
    #[serde(default, skip_serializing_if = "DeclinedGames::is_skip")]
    pub find_declined_games: DeclinedGames,
    /// What was deleted here or on another PC, kept so a catalog written by an older
    /// SaveVault (which drops it) cannot bring the item back (see [`crate::tombstones`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalog_tombstones: Vec<crate::tombstones::Tombstone>,
    /// Default Mouse & Keyboard override settings seeded when enabling KBM on a new game.
    #[serde(default)]
    pub default_kbm_profile: KbmProfile,
    /// RetroArch binary name or full path used by the RetroArch game launcher.
    #[serde(default = "default_retroarch_binary")]
    pub retroarch_binary: String,
    /// Whether SaveVault may add mouse & keyboard controls to RetroArch games. Off (the
    /// default) leaves RetroArch's files alone and never starts the mouse-look helper.
    #[serde(default, skip_serializing_if = "MouseKeyboardControls::is_off")]
    pub mouse_keyboard_controls: MouseKeyboardControls,
    /// Global user-defined labels for Steam accounts, keyed by canonical 32-bit Steam AccountID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub steam_account_labels: BTreeMap<SteamAccountId, String>,
    /// How the player arranged the window: sidebar collapsed or not, and the widths they
    /// dragged. Kept per PC.
    #[serde(default, skip_serializing_if = "LayoutChoices::is_default")]
    pub layout: LayoutChoices,
    /// Global UI scale factor (`0.75..=2.0`, default `1.0`).
    #[serde(
        default = "default_ui_scale",
        skip_serializing_if = "is_default_ui_scale"
    )]
    pub ui_scale: f32,
    /// User-defined game categories available in filters and game assignment menus.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Protected "last save on version X" checkpoints shared across synced machines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version_checkpoints: Vec<VersionCheckpoint>,
    /// The public GitHub repository (`owner/name`) the player chose to keep saves in anyway.
    /// Without it, saves are not uploaded to a repository anyone can read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_remote_confirmed: Option<String>,
    /// Backups of the whole history in the player's own cloud storage.
    #[serde(
        default,
        skip_serializing_if = "crate::cloud_storage::CloudStorageSettings::is_default"
    )]
    pub cloud_storage: crate::cloud_storage::CloudStorageSettings,
}

fn default_safety_keep() -> u32 {
    10
}

pub fn default_retroarch_binary() -> String {
    "retroarch".to_string()
}

/// Whether a store's switch in Settings is on. Off stops discovering its games and pauses the
/// ones already tracked (kept, not deleted) in automatic and bulk backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreState {
    On,
    Off,
}

/// Whether the optional mouse & keyboard controls for RetroArch games are on. They write lines
/// into RetroArch's per-game settings and run a helper that reads the mouse, so they are opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseKeyboardControls {
    #[default]
    Off,
    On,
}

impl MouseKeyboardControls {
    pub fn is_on(self) -> bool {
        self == MouseKeyboardControls::On
    }

    pub fn is_off(&self) -> bool {
        *self == MouseKeyboardControls::Off
    }
}

/// What Find games does with games the player said not to offer again. Automatic scans always
/// skip them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclinedGames {
    #[default]
    Skip,
    Offer,
}

impl DeclinedGames {
    pub fn is_skip(&self) -> bool {
        *self == Self::Skip
    }
}

/// Whether the sidebar shows labels and the games list, or only page icons. A narrow window
/// shows icons whatever this says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarChoice {
    #[default]
    Full,
    Icons,
}

/// What the player chose for the window's layout. Widths are in points and only set once the
/// player dragged a divider; until then each part uses its own default.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LayoutChoices {
    #[serde(default)]
    pub sidebar: SidebarChoice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<f32>,
    /// The file list of the save editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor_files_width: Option<f32>,
    /// The games list on the Games page, when it is not in the sidebar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub games_list_width: Option<f32>,
}

impl LayoutChoices {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// How tracked games are laid out inside the save repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoLayout {
    /// `<provider>/<game_slug>`, for example `steam/metro_exodus`.
    FolderPerProvider,
    /// `<game_slug>`: one folder per game, whichever provider it came from.
    FolderPerGame,
}

/// Whether an operation also pulls from and pushes to the configured remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RemoteMode {
    PushAndPull,
    #[default]
    LocalOnly,
}

impl RemoteMode {
    pub fn uses_remote(self) -> bool {
        self == RemoteMode::PushAndPull
    }
}

impl AppConfig {
    pub fn config_roots(&self) -> crate::detect::ConfigRoots {
        if self.include_config_roots {
            crate::detect::ConfigRoots::Track
        } else {
            crate::detect::ConfigRoots::Skip
        }
    }

    /// A store missing from the list (added in a newer version) counts as on.
    pub fn store_state(&self, provider: Provider) -> StoreState {
        let turned_off = self
            .provider_libraries
            .iter()
            .any(|library| library.provider == provider && !library.enabled);
        if turned_off {
            StoreState::Off
        } else {
            StoreState::On
        }
    }

    pub fn repo_layout(&self) -> RepoLayout {
        if self.separate_folder_per_provider {
            RepoLayout::FolderPerProvider
        } else {
            RepoLayout::FolderPerGame
        }
    }

    /// `PushAndPull` when automatic cloud sync is on and a remote is configured.
    pub fn remote_mode(&self) -> RemoteMode {
        if self.sync_enabled && self.remote_configured() {
            RemoteMode::PushAndPull
        } else {
            RemoteMode::LocalOnly
        }
    }

    /// The custom remote, if one is set and non-empty.
    pub fn custom_remote(&self) -> Option<&str> {
        self.custom_remote_url
            .as_ref()
            .map(RemoteUrl::expose)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// True when a cloud / remote copy can be used (custom remote or GitHub credentials).
    pub fn remote_configured(&self) -> bool {
        self.custom_remote().is_some() || self.auth.has_remote_credentials()
    }

    /// Cloud sync is switched on but nothing to sign in with is usable: why. Backups still
    /// happen on this PC, and nothing reaches the cloud.
    pub fn missing_sign_in(&self) -> Option<String> {
        if !self.sync_enabled || self.remote_configured() {
            return None;
        }
        Some(format!(
            "Cloud sync is switched on, but there is no usable sign-in: {}. Open Settings > Cloud to sign in, or switch cloud sync off. Backups are still made on this PC; nothing is uploaded.",
            self.auth
                .unusable_reason()
                .unwrap_or_else(|| "the sign-in is incomplete".to_string())
        ))
    }

    /// The label the user gave this Steam account, if any.
    pub fn steam_account_label(&self, account: &SteamAccountId) -> Option<&str> {
        self.steam_account_labels
            .get(account)
            .map(String::as_str)
            .filter(|label| !label.trim().is_empty())
    }

    /// Sets the account's label; a blank label removes it.
    pub fn set_steam_account_label(&mut self, account: &SteamAccountId, label: &str) {
        let label = label.trim();
        if label.is_empty() {
            self.steam_account_labels.remove(account);
        } else {
            self.steam_account_labels
                .insert(account.clone(), label.to_string());
        }
    }

    /// "Label (111)", else "Persona (111)", else "Steam 111".
    pub fn format_steam_account(
        &self,
        account: &SteamAccountId,
        persona_hint: Option<&str>,
    ) -> String {
        if let Some(label) = self.steam_account_label(account) {
            format!("{label} ({account})")
        } else if let Some(persona) =
            persona_hint.map(str::trim).filter(|s| !s.is_empty())
        {
            format!("{persona} ({account})")
        } else {
            format!("Steam {account}")
        }
    }

    /// Every category defined globally or attached to any tracked game, deduplicated
    /// case-insensitively (preferring `self.categories` spellings) and sorted.
    pub fn all_categories(&self) -> Vec<String> {
        let mut all = Vec::new();
        for cat in &self.categories {
            if let Some(clean) = normalize_category_name(cat)
                && !all.iter().any(|c: &String| categories_match(c, &clean))
            {
                all.push(clean);
            }
        }
        for game in &self.games {
            for cat in &game.categories {
                if let Some(clean) = normalize_category_name(cat)
                    && !all.iter().any(|c| categories_match(c, &clean))
                {
                    all.push(clean);
                }
            }
        }
        sort_categories(&mut all);
        all
    }

    /// Registers a category (or returns its existing canonical spelling).
    pub fn add_category(&mut self, name: &str) -> Option<String> {
        let clean = normalize_category_name(name)?;
        if let Some(existing) = self
            .categories
            .iter()
            .find(|c| categories_match(c, &clean))
            .cloned()
        {
            return Some(existing);
        }
        self.categories.push(clean.clone());
        deduplicate_and_sort_categories(&mut self.categories);
        Some(clean)
    }

    /// Renames `old_name` to `new_name` across `self.categories` and all tracked games, merging
    /// cleanly if `new_name` matches another existing category case-insensitively.
    pub fn rename_category(
        &mut self,
        old_name: &str,
        new_name: &str,
    ) -> Option<String> {
        let old_clean = normalize_category_name(old_name)?;
        let new_clean = normalize_category_name(new_name)?;
        let all = self.all_categories();
        let old_canonical = all
            .iter()
            .find(|c| categories_match(c, &old_clean))?
            .clone();
        if old_canonical == new_clean {
            return None;
        }
        let target_name = all
            .iter()
            .find(|c| {
                categories_match(c, &new_clean) && !categories_match(c, &old_canonical)
            })
            .cloned()
            .unwrap_or(new_clean);

        self.categories
            .retain(|c| !categories_match(c, &old_canonical));
        if !self
            .categories
            .iter()
            .any(|c| categories_match(c, &target_name))
        {
            self.categories.push(target_name.clone());
        }
        deduplicate_and_sort_categories(&mut self.categories);

        for game in &mut self.games {
            let mut touched = false;
            for cat in &mut game.categories {
                if categories_match(cat, &old_canonical) {
                    *cat = target_name.clone();
                    touched = true;
                }
            }
            if touched {
                deduplicate_and_sort_categories(&mut game.categories);
            }
        }
        Some(target_name)
    }

    /// Removes `name` (case-insensitively) from `self.categories` and every tracked game.
    pub fn delete_category(&mut self, name: &str) -> bool {
        let Some(clean) = normalize_category_name(name) else {
            return false;
        };
        let before = self.categories.len();
        self.categories.retain(|c| !categories_match(c, &clean));
        let mut changed = self.categories.len() != before;
        for game in &mut self.games {
            let game_before = game.categories.len();
            game.categories.retain(|c| !categories_match(c, &clean));
            if game.categories.len() != game_before {
                changed = true;
            }
        }
        changed
    }

    /// Assigns or removes `category` on `game_id`, ensuring newly assigned categories are
    /// registered in `self.categories`.
    pub fn set_game_category(
        &mut self,
        game_id: &GameId,
        category: &str,
        membership: CategoryMembership,
    ) -> bool {
        let Some(idx) = self.games.iter().position(|g| g.id == *game_id) else {
            return false;
        };
        match membership {
            CategoryMembership::Assigned => {
                let Some(clean) = normalize_category_name(category) else {
                    return false;
                };
                let already_registered =
                    self.categories.iter().any(|c| categories_match(c, &clean));
                let Some(canonical) = self.add_category(&clean) else {
                    return false;
                };
                let game_changed = self.games[idx]
                    .set_category(&canonical, CategoryMembership::Assigned);
                !already_registered || game_changed
            }
            CategoryMembership::Unassigned => {
                self.games[idx].set_category(category, CategoryMembership::Unassigned)
            }
        }
    }

    /// Toggles `favorite` on `game_id`, returning the new state if the game exists.
    pub fn toggle_game_favorite(&mut self, game_id: &GameId) -> Option<bool> {
        let game = self.games.iter_mut().find(|g| g.id == *game_id)?;
        game.favorite = !game.favorite;
        Some(game.favorite)
    }
}

/// Current on-disk configuration schema.
pub const CONFIG_SCHEMA_VERSION: u32 = 4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_add_deduplicates_case_insensitively_and_sorts() {
        let mut cfg = AppConfig {
            repo_name: "r".into(),
            local_repo_path: PathBuf::from("."),
            auth: AuthMethod::default(),
            separate_folder_per_provider: true,
            global_sync_rate: SyncRate::OnStartup,
            split_large_saves: true,
            lfs_warning_threshold_mb: 95,
            chunk_size_mb: 45,
            provider_libraries: Vec::new(),
            games: Vec::new(),
            theme_mode: None,
            sync_enabled: false,
            run_on_system_startup: false,
            save_state_labels: Vec::new(),
            schema_version: CONFIG_SCHEMA_VERSION,
            machine_name: "pc".into(),
            auto_update_detection_db: true,
            auto_track_new_games: true,
            backup_on_game_exit: true,
            safety_backups: true,
            safety_backup_keep: 10,
            global_exclude_globs: Vec::new(),
            conflict_policy: ConflictPolicy::Ask,
            include_config_roots: false,
            onboarding_done: false,
            custom_remote_url: None,
            ignored_game_ids: Vec::new(),
            catalog_tombstones: Vec::new(),
            default_kbm_profile: KbmProfile::default(),
            retroarch_binary: default_retroarch_binary(),
            mouse_keyboard_controls: MouseKeyboardControls::Off,
            layout: LayoutChoices::default(),
            find_declined_games: DeclinedGames::Skip,
            steam_account_labels: BTreeMap::new(),
            ui_scale: DEFAULT_UI_SCALE,
            categories: Vec::new(),
            version_checkpoints: Vec::new(),
            public_remote_confirmed: None,
            cloud_storage: Default::default(),
        };

        assert_eq!(cfg.add_category("   "), None);
        assert_eq!(
            cfg.add_category("  RPG   Classics ").as_deref(),
            Some("RPG Classics")
        );
        assert_eq!(
            cfg.add_category("rpg classics").as_deref(),
            Some("RPG Classics")
        );
        assert_eq!(cfg.add_category("Action").as_deref(), Some("Action"));
        assert_eq!(cfg.add_category("co-op").as_deref(), Some("co-op"));
        assert_eq!(
            cfg.all_categories(),
            vec!["Action", "co-op", "RPG Classics"]
        );
    }

    #[test]
    fn categories_rename_updates_all_games_and_merges_into_existing_target() {
        let mut cfg = AppConfig {
            repo_name: "r".into(),
            local_repo_path: PathBuf::from("."),
            auth: AuthMethod::default(),
            separate_folder_per_provider: true,
            global_sync_rate: SyncRate::OnStartup,
            split_large_saves: true,
            lfs_warning_threshold_mb: 95,
            chunk_size_mb: 45,
            provider_libraries: Vec::new(),
            games: vec![
                GameEntry {
                    id: GameId::new("steam:elden_ring"),
                    name: "Elden Ring".into(),
                    ..Default::default()
                },
                GameEntry {
                    id: GameId::new("steam:hades"),
                    name: "Hades".into(),
                    ..Default::default()
                },
            ],
            theme_mode: None,
            sync_enabled: false,
            run_on_system_startup: false,
            save_state_labels: Vec::new(),
            schema_version: CONFIG_SCHEMA_VERSION,
            machine_name: "pc".into(),
            auto_update_detection_db: true,
            auto_track_new_games: true,
            backup_on_game_exit: true,
            safety_backups: true,
            safety_backup_keep: 10,
            global_exclude_globs: Vec::new(),
            conflict_policy: ConflictPolicy::Ask,
            include_config_roots: false,
            onboarding_done: false,
            custom_remote_url: None,
            ignored_game_ids: Vec::new(),
            catalog_tombstones: Vec::new(),
            default_kbm_profile: KbmProfile::default(),
            retroarch_binary: default_retroarch_binary(),
            mouse_keyboard_controls: MouseKeyboardControls::Off,
            layout: LayoutChoices::default(),
            find_declined_games: DeclinedGames::Skip,
            steam_account_labels: BTreeMap::new(),
            ui_scale: DEFAULT_UI_SCALE,
            categories: Vec::new(),
            version_checkpoints: Vec::new(),
            public_remote_confirmed: None,
            cloud_storage: Default::default(),
        };

        let er = GameId::new("steam:elden_ring");
        let hades = GameId::new("steam:hades");
        assert!(cfg.set_game_category(&er, "Co-op", CategoryMembership::Assigned));
        assert!(cfg.set_game_category(&er, "RPG", CategoryMembership::Assigned));
        assert!(cfg.set_game_category(&hades, "Co-op", CategoryMembership::Assigned));

        // Case-only rename on the same category changes its canonical spelling.
        assert_eq!(
            cfg.rename_category("rpg", "Action RPG").as_deref(),
            Some("Action RPG")
        );
        assert_eq!(cfg.games[0].categories, vec!["Action RPG", "Co-op"]);

        // Renaming "Co-op" onto existing "action rpg" merges without duplicating.
        assert_eq!(
            cfg.rename_category("Co-op", "action rpg").as_deref(),
            Some("Action RPG")
        );
        assert_eq!(cfg.categories, vec!["Action RPG"]);
        assert_eq!(cfg.games[0].categories, vec!["Action RPG"]);
        assert_eq!(cfg.games[1].categories, vec!["Action RPG"]);
    }

    #[test]
    fn categories_delete_removes_from_config_and_every_game() {
        let mut cfg = AppConfig {
            repo_name: "r".into(),
            local_repo_path: PathBuf::from("."),
            auth: AuthMethod::default(),
            separate_folder_per_provider: true,
            global_sync_rate: SyncRate::OnStartup,
            split_large_saves: true,
            lfs_warning_threshold_mb: 95,
            chunk_size_mb: 45,
            provider_libraries: Vec::new(),
            games: vec![GameEntry {
                id: GameId::new("steam:elden_ring"),
                name: "Elden Ring".into(),
                ..Default::default()
            }],
            theme_mode: None,
            sync_enabled: false,
            run_on_system_startup: false,
            save_state_labels: Vec::new(),
            schema_version: CONFIG_SCHEMA_VERSION,
            machine_name: "pc".into(),
            auto_update_detection_db: true,
            auto_track_new_games: true,
            backup_on_game_exit: true,
            safety_backups: true,
            safety_backup_keep: 10,
            global_exclude_globs: Vec::new(),
            conflict_policy: ConflictPolicy::Ask,
            include_config_roots: false,
            onboarding_done: false,
            custom_remote_url: None,
            ignored_game_ids: Vec::new(),
            catalog_tombstones: Vec::new(),
            default_kbm_profile: KbmProfile::default(),
            retroarch_binary: default_retroarch_binary(),
            mouse_keyboard_controls: MouseKeyboardControls::Off,
            layout: LayoutChoices::default(),
            find_declined_games: DeclinedGames::Skip,
            steam_account_labels: BTreeMap::new(),
            ui_scale: DEFAULT_UI_SCALE,
            categories: Vec::new(),
            version_checkpoints: Vec::new(),
            public_remote_confirmed: None,
            cloud_storage: Default::default(),
        };

        let er = GameId::new("steam:elden_ring");
        assert!(cfg.set_game_category(&er, "Soulslike", CategoryMembership::Assigned));
        assert!(cfg.set_game_category(&er, "RPG", CategoryMembership::Assigned));
        assert!(cfg.delete_category("soulslike"));
        assert_eq!(cfg.categories, vec!["RPG"]);
        assert_eq!(cfg.games[0].categories, vec!["RPG"]);
        assert!(!cfg.delete_category("missing"));
    }

    #[test]
    fn ui_scale_clamps_out_of_range_and_non_finite_values() {
        assert_eq!(clamp_ui_scale(f32::NAN), DEFAULT_UI_SCALE);
        assert_eq!(clamp_ui_scale(f32::INFINITY), DEFAULT_UI_SCALE);
        assert_eq!(clamp_ui_scale(f32::NEG_INFINITY), DEFAULT_UI_SCALE);
        assert_eq!(clamp_ui_scale(0.1), MIN_UI_SCALE);
        assert_eq!(clamp_ui_scale(5.0), MAX_UI_SCALE);
        assert_eq!(clamp_ui_scale(1.246), 1.25);
        assert_eq!(clamp_ui_scale(1.0), 1.0);
    }
}
