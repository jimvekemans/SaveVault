mod edits;

pub use edits::{ConfigEdits, Owner};

use crate::cloud_storage::CloudStorageSettings;
use crate::models::{
    AppConfig, AuthMethod, CONFIG_SCHEMA_VERSION, ConflictPolicy, KbmProfile,
    MouseKeyboardControls, Platform, Provider, RemoteUrl, Secret, SyncRate,
    default_retroarch_binary,
};
use crate::providers::{default_provider_libraries, scan_provider_libraries};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

/// Returns the platform-standard configuration file path (`.../save_game_manager/config.json`).
pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("save_game_manager")
        .join("config.json")
}

/// Returns the platform-standard local git clone directory (`.../save_game_manager/repo`).
pub fn default_local_repo_path() -> PathBuf {
    default_data_dir().join("repo")
}

/// Constructs a fresh `AppConfig` populated with platform-specific provider library defaults.
pub fn default_config() -> AppConfig {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let platform = Platform::current();
    AppConfig {
        repo_name: "save_game_manager".to_string(),
        local_repo_path: default_local_repo_path(),
        auth: AuthMethod::default(),
        separate_folder_per_provider: true,
        global_sync_rate: SyncRate::OnStartup,
        split_large_saves: true,
        lfs_warning_threshold_mb: 95,
        chunk_size_mb: 45,
        provider_libraries: default_provider_libraries(platform, &home),
        games: Vec::new(),
        theme_mode: None,
        sync_enabled: false,
        run_on_system_startup: false,
        save_state_labels: Vec::new(),
        schema_version: CONFIG_SCHEMA_VERSION,
        machine_name: default_machine_name(),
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
        layout: crate::models::LayoutChoices::default(),
        find_declined_games: crate::models::DeclinedGames::Skip,
        steam_account_labels: BTreeMap::new(),
        ui_scale: crate::models::DEFAULT_UI_SCALE,
        categories: Vec::new(),
        version_checkpoints: Vec::new(),
        public_remote_confirmed: None,
        cloud_storage: CloudStorageSettings::default(),
    }
}

/// Folder for SaveVault's own data (repository clone, safety backups, detection database).
pub fn default_data_dir() -> PathBuf {
    // `SAVEVAULT_DATA_DIR` moves SaveVault's own data (used by the tests and portable setups).
    if let Some(dir) = std::env::var_os("SAVEVAULT_DATA_DIR").filter(|d| !d.is_empty())
    {
        return PathBuf::from(dir);
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("save_game_manager")
}

/// Hostname-based default for `AppConfig::machine_name`.
pub fn default_machine_name() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "this-pc".to_string())
}

/// Typed errors returned when loading or saving SaveVault configuration and secrets.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Failed to read config file {path}: {source}")]
    ReadConfig {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Failed to parse config JSON {path}: {source}")]
    ParseConfig {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("{}", format_corrupt_secrets_message(.path, .archived.as_deref()))]
    CorruptSecrets {
        path: PathBuf,
        archived: Option<PathBuf>,
    },
    #[error(
        "The settings file {path} was written by a newer SaveVault (settings format {found}; this version reads up to {supported}). It was left exactly as it is and nothing will be saved over it. Install the newer SaveVault to use it."
    )]
    NewerSchema {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
    #[error(
        "The settings file {path} is in use by another SaveVault window or command. Try again in a moment."
    )]
    InUse { path: PathBuf },
}

fn format_corrupt_secrets_message(path: &Path, archived: Option<&Path>) -> String {
    match archived {
        Some(kept) => format!(
            "Could not read credentials file {}. It was kept aside as {}. Re-enter your token or passphrase in Settings.",
            path.display(),
            kept.display()
        ),
        None => format!(
            "Could not read credentials file {}. Re-enter your token or passphrase in Settings.",
            path.display()
        ),
    }
}

/// Secrets are kept out of `config.json` in a sibling file readable only by the user.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct SecretStore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    github_token: Option<Secret>,
    /// A custom remote whose URL embeds a password or token (`https://user:secret@host/...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_remote_url: Option<RemoteUrl>,
    /// The sign-in of the cloud storage that holds backups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_storage_credential: Option<Secret>,
    /// The secret of the Google key the player made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    google_client_secret: Option<Secret>,
}

/// True when `url` carries a password or token in its user-info part.
pub fn url_has_credentials(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let Some((user_info, _)) = authority.rsplit_once('@') else {
        return false;
    };
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        !user_info.is_empty()
    } else {
        user_info.contains(':')
    }
}

/// `url` with its password or token replaced by `***`, for showing on screen or in logs.
pub fn redact_url_credentials(url: &str) -> String {
    if !url_has_credentials(url) {
        return url.to_string();
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let Some((user_info, host)) = authority.rsplit_once('@') else {
        return url.to_string();
    };
    match user_info.split_once(':') {
        Some((user, _)) => format!("{scheme}://{user}:***@{host}{path}"),
        None => format!("{scheme}://***@{host}{path}"),
    }
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let n_bytes = needle.as_bytes();
    let h_bytes = haystack.as_bytes();
    if h_bytes.len() < n_bytes.len() {
        return None;
    }
    for i in 0..=(h_bytes.len() - n_bytes.len()) {
        if haystack.is_char_boundary(i)
            && h_bytes[i..i + n_bytes.len()].eq_ignore_ascii_case(n_bytes)
        {
            return Some(i);
        }
    }
    None
}

/// Replaces embedded credentials in any URL inside `text` with `***`.
pub fn scrub_credentials_in_text(text: &str) -> String {
    const SCHEMES: [&str; 4] = ["https://", "http://", "ssh://", "git://"];
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let next_match = SCHEMES
            .iter()
            .filter_map(|scheme| find_ascii_case_insensitive(rest, scheme))
            .min();
        let Some(rel_start) = next_match else {
            out.push_str(rest);
            break;
        };
        let abs_start = cursor + rel_start;
        out.push_str(&text[cursor..abs_start]);
        let after_start = &text[abs_start..];
        let token_len = after_start
            .char_indices()
            .find(|&(_, ch)| {
                ch.is_whitespace()
                    || matches!(ch, '\'' | '"' | '<' | '>' | '(' | ')' | '[' | ']')
            })
            .map(|(idx, _)| idx)
            .unwrap_or(after_start.len());
        let token = &after_start[..token_len];
        let trimmed = token.trim_end_matches(['.', ',', ';', ':']);
        if url_has_credentials(trimmed) {
            out.push_str(&redact_url_credentials(trimmed));
            out.push_str(&token[trimmed.len()..]);
        } else {
            out.push_str(token);
        }
        cursor = abs_start + token_len;
    }
    out
}

/// Splits embedded HTTP(S) basic-auth credentials from `url`, returning the credential-free URL
/// and `(username, password)` when present. Non-HTTP(S) URLs are returned untouched.
pub fn strip_http_url_credentials(url: &str) -> (String, Option<(String, String)>) {
    let Some((scheme, rest)) = url.split_once("://") else {
        return (url.to_string(), None);
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return (url.to_string(), None);
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(authority_end);
    let Some((user_info, host)) = authority.rsplit_once('@') else {
        return (url.to_string(), None);
    };
    if user_info.is_empty() {
        return (url.to_string(), None);
    }
    let creds = match user_info.split_once(':') {
        Some((user, pass)) => (user.to_string(), pass.to_string()),
        None => (user_info.to_string(), String::new()),
    };
    (format!("{scheme}://{host}{suffix}"), Some(creds))
}

/// Returns the `scheme://host/` prefix for an HTTP(S) URL so git `http.<prefix>.extraheader`
/// matches the remote without leaking path details.
pub fn http_origin_prefix(url: &str) -> Option<String> {
    let (clean, _) = strip_http_url_credentials(url);
    let (scheme, rest) = clean.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..authority_end];
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}/"))
}

fn redact_config_json_secrets(raw: &str) -> Option<String> {
    let mut value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = value.as_object_mut()?;
    if let Some(url) = obj.get("custom_remote_url").and_then(|v| v.as_str())
        && url_has_credentials(url)
    {
        obj.insert(
            "custom_remote_url".to_string(),
            serde_json::Value::String(redact_url_credentials(url)),
        );
    }
    if let Some(credential) = obj
        .get_mut("cloud_storage")
        .and_then(|storage| storage.get_mut("account"))
        .and_then(|account| account.get_mut("credential"))
    {
        *credential = serde_json::Value::String(String::new());
    }
    if let Some(auth_obj) = obj.get_mut("auth").and_then(|v| v.as_object_mut()) {
        for variant in ["PersonalAccessToken", "ExistingSshKey", "NewSshKey"] {
            if let Some(inner) =
                auth_obj.get_mut(variant).and_then(|v| v.as_object_mut())
            {
                for field in ["token", "pat_for_api", "passphrase"] {
                    if let Some(val) = inner.get_mut(field)
                        && !val.is_null()
                    {
                        *val = serde_json::Value::String(String::new());
                    }
                }
            }
        }
    }
    serde_json::to_string_pretty(&value).ok()
}

/// Moves a file that could not be read or parsed out of the way instead of letting the next
/// save overwrite it. Returns where it went.
pub fn archive_unreadable(path: &Path) -> Option<PathBuf> {
    if !path.exists() {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let target = path.with_file_name(format!("{name}.unreadable-{stamp}"));
    fs::rename(path, &target).ok()?;
    Some(target)
}

pub fn secrets_path_for(config_path: &Path) -> PathBuf {
    config_path.with_file_name("secrets.json")
}

/// Removes credentials from `cfg`, returning them for separate storage.
fn take_secrets(cfg: &mut AppConfig) -> SecretStore {
    let mut store = SecretStore::default();
    if cfg
        .custom_remote_url
        .as_ref()
        .is_some_and(|u| url_has_credentials(u.expose()))
    {
        store.custom_remote_url = cfg.custom_remote_url.take();
    }
    if let Some(account) = &mut cfg.cloud_storage.account
        && !account.credential.is_blank()
    {
        store.cloud_storage_credential = Some(std::mem::take(&mut account.credential));
    }
    if let Some(client) = &mut cfg.cloud_storage.google_client
        && !client.secret.is_blank()
    {
        store.google_client_secret = Some(std::mem::take(&mut client.secret));
    }
    match &mut cfg.auth {
        AuthMethod::PersonalAccessToken { token, .. } => {
            if !token.is_blank() {
                store.github_token = Some(std::mem::take(token));
            }
        }
        AuthMethod::ExistingSshKey {
            pat_for_api,
            passphrase,
            ..
        }
        | AuthMethod::NewSshKey {
            pat_for_api,
            passphrase,
            ..
        } => {
            store.github_token = pat_for_api.take().filter(|pat| !pat.is_blank());
            // Only needed while generating a key; never written to disk.
            *passphrase = Secret::default();
        }
    }
    store
}

fn put_secrets(cfg: &mut AppConfig, store: SecretStore) {
    if cfg.custom_remote_url.is_none() {
        cfg.custom_remote_url = store.custom_remote_url;
    }
    if let Some(account) = &mut cfg.cloud_storage.account
        && account.credential.is_blank()
    {
        account.credential = store.cloud_storage_credential.unwrap_or_default();
    }
    if let Some(client) = &mut cfg.cloud_storage.google_client
        && client.secret.is_blank()
    {
        client.secret = store.google_client_secret.unwrap_or_default();
    }
    let Some(tok) = store.github_token else {
        return;
    };
    match &mut cfg.auth {
        AuthMethod::PersonalAccessToken { token, .. } => {
            if token.is_blank() {
                *token = tok;
            }
        }
        AuthMethod::ExistingSshKey { pat_for_api, .. }
        | AuthMethod::NewSshKey { pat_for_api, .. } => {
            if pat_for_api.as_ref().is_none_or(Secret::is_blank) {
                *pat_for_api = Some(tok);
            }
        }
    }
}

/// Writes `contents` to `path` atomically (temp file + rename) with user-only permissions.
pub fn write_private_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    crate::files::write_file_atomically(
        path,
        contents,
        crate::files::FileAccess::OwnerOnly,
    )?;
    Ok(())
}

/// Brings a configuration written by an older version up to the current schema.
/// Returns true when anything changed.
fn migrate_loaded_config(cfg: &mut AppConfig) -> bool {
    let mut changed = false;
    if cfg.machine_name.trim().is_empty() {
        cfg.machine_name = default_machine_name();
        changed = true;
    }
    if cfg.safety_backup_keep == 0 {
        cfg.safety_backup_keep = 10;
        changed = true;
    }
    // Launchers added after the config was first written.
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    for lib in default_provider_libraries(Platform::current(), &home) {
        if !cfg
            .provider_libraries
            .iter()
            .any(|l| l.provider == lib.provider)
        {
            cfg.provider_libraries.push(lib);
            changed = true;
        }
    }
    if cfg.schema_version < CONFIG_SCHEMA_VERSION {
        if cfg.schema_version == 0 && !cfg.games.is_empty() {
            // An existing setup has already been through first-run, and its game list was
            // curated by hand: newly found games are offered, not added silently.
            cfg.onboarding_done = true;
            cfg.auto_track_new_games = false;
        }
        if cfg.schema_version < 3 {
            // Keyboard capture by the mouse-look bridge became opt-in. Profiles that already
            // use key combos keep working; an untouched default template moves to the new
            // single-key hotkeys so future games start without keyboard capture.
            if cfg.default_kbm_profile.hotkeys
                == crate::kbm::keys::legacy_combo_default_hotkeys()
            {
                cfg.default_kbm_profile.hotkeys =
                    crate::kbm::keys::default_kbm_hotkeys();
            }
            // Faugus Launcher support arrived with this version: add its folders to setups
            // that were created before it.
            if Platform::current() == Platform::Linux
                && let Some(other) = cfg
                    .provider_libraries
                    .iter_mut()
                    .find(|l| l.provider == Provider::Other)
            {
                for path in crate::providers::faugus_library_paths(&home) {
                    if !other.library_paths.contains(&path) {
                        other.library_paths.push(path);
                    }
                }
            }
            cfg.default_kbm_profile.capture_keyboard =
                cfg.default_kbm_profile.has_combo_hotkeys();
            for meta in cfg.games.iter_mut().filter_map(|g| g.retroarch.as_mut()) {
                meta.kbm_profile.capture_keyboard =
                    meta.kbm_profile.has_combo_hotkeys();
            }
        }
        if cfg.schema_version < 4 {
            // Mouse & keyboard controls became opt-in. A setup that already uses them keeps them.
            cfg.mouse_keyboard_controls = if uses_mouse_keyboard_controls(cfg) {
                MouseKeyboardControls::On
            } else {
                MouseKeyboardControls::Off
            };
        }
        cfg.schema_version = CONFIG_SCHEMA_VERSION;
        changed = true;
    }
    changed
}

/// Whether a game already has mouse & keyboard controls, or the player changed their template.
fn uses_mouse_keyboard_controls(cfg: &AppConfig) -> bool {
    cfg.default_kbm_profile != KbmProfile::default()
        || cfg
            .games
            .iter()
            .filter_map(|g| g.retroarch.as_ref())
            .any(|meta| meta.kbm_enabled || meta.kbm_customized)
}

/// Repairs legacy/broken entries (such as Heroic/Legendary metadata dirs, `save_dir == install_dir`,
/// or stale missing save dirs) and reports whether any change was made.
fn repair_loaded_config(cfg: &mut AppConfig) -> bool {
    let mut changed = false;

    // Drop bogus `epic_games:metadata` entry produced by older scans of `~/.config/heroic/.../legendary/metadata`.
    let prev_len = cfg.games.len();
    cfg.games.retain(|g| {
        !(g.id == "epic_games:metadata"
            && g.save_dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "metadata")
            && g.save_dir
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "legendary"))
    });
    if cfg.games.len() != prev_len {
        changed = true;
    }

    // Narrow any Rocket League folder pointing at root wrapper down to TAGame/SaveData if present.
    for g in cfg.games.iter_mut().filter(|g| !g.is_placeholder()) {
        let rl_savedata = g.save_dir.join("TAGame").join("SaveData");
        if rl_savedata.is_dir() {
            g.save_dir = rl_savedata;
            changed = true;
        }
    }

    let needs_rescan = cfg.games.iter().any(|g| {
        !g.is_placeholder() && g.install_dir.as_deref() == Some(g.save_dir.as_path())
    });
    if !needs_rescan {
        return changed;
    }

    let discovered: HashMap<(Provider, String), PathBuf> =
        scan_provider_libraries(&cfg.provider_libraries)
            .into_iter()
            .map(|d| ((d.provider, d.game_slug), d.save_dir))
            .collect();

    for g in &mut cfg.games {
        if g.install_dir.as_deref() == Some(g.save_dir.as_path()) {
            if let Some(better) = discovered.get(&(g.provider, g.game_slug.clone())) {
                g.save_dir = better.clone();
            } else {
                g.save_dir = g.save_dir.join("saves");
            }
            if g.last_sync_status
                .as_deref()
                .is_some_and(|s| s.starts_with("Skipped:") || s.starts_with("Synced"))
            {
                g.last_sync_status = None;
            }
            g.last_synced_at = None;
            changed = true;
        }
    }

    changed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PersistMigrations {
    Yes,
    No,
}

fn load_config_inner(
    path: &Path,
    persist: PersistMigrations,
) -> std::result::Result<(AppConfig, Option<ConfigError>), ConfigError> {
    if !path.exists() {
        return Ok((default_config(), None));
    }
    let raw = fs::read_to_string(path).map_err(|source| ConfigError::ReadConfig {
        path: path.to_path_buf(),
        source,
    })?;
    let mut cfg: AppConfig = match serde_json::from_str(&raw) {
        Ok(cfg) => cfg,
        // A newer version may have changed a field this one cannot read.
        Err(source) => {
            return Err(newer_schema_of(path, &raw).unwrap_or(
                ConfigError::ParseConfig {
                    path: path.to_path_buf(),
                    source,
                },
            ));
        }
    };
    if cfg.schema_version > CONFIG_SCHEMA_VERSION {
        return Err(ConfigError::NewerSchema {
            path: path.to_path_buf(),
            found: cfg.schema_version,
            supported: CONFIG_SCHEMA_VERSION,
        });
    }
    if cfg.repo_name.trim().is_empty() {
        tracing::info!(
            key = "repo_name",
            "Normalized blank repo_name to default 'save_game_manager'"
        );
        cfg.repo_name = "save_game_manager".to_string();
    }
    if cfg.lfs_warning_threshold_mb == 0 {
        tracing::info!(
            key = "lfs_warning_threshold_mb",
            "Normalized zero lfs_warning_threshold_mb to default 95"
        );
        cfg.lfs_warning_threshold_mb = 95;
    }
    if cfg.chunk_size_mb == 0 {
        tracing::info!(
            key = "chunk_size_mb",
            "Normalized zero chunk_size_mb to default 45"
        );
        cfg.chunk_size_mb = 45;
    }
    let clamped_scale = crate::models::clamp_ui_scale(cfg.ui_scale);
    if !cfg.ui_scale.is_finite() || (clamped_scale - cfg.ui_scale).abs() > 0.0001 {
        tracing::info!(
            key = "ui_scale",
            clamped_scale,
            "Normalized out-of-range ui_scale"
        );
        cfg.ui_scale = clamped_scale;
    }

    let old_schema = cfg.schema_version;
    // Inline credentials from older versions are picked up here and moved out on save.
    let had_inline_secret = {
        let mut probe = cfg.clone();
        take_secrets(&mut probe) != SecretStore::default()
    };
    let secrets_path = secrets_path_for(path);
    let mut secrets_err = None;
    if secrets_path.exists() {
        match fs::read_to_string(&secrets_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<SecretStore>(&raw).ok())
        {
            Some(store) => put_secrets(&mut cfg, store),
            // Keep the corrupt file aside (in read-write mode) and surface an explicit error naming both paths.
            None => {
                let archived = if persist == PersistMigrations::Yes {
                    archive_unreadable(&secrets_path)
                } else {
                    None
                };
                secrets_err = Some(ConfigError::CorruptSecrets {
                    path: secrets_path,
                    archived,
                });
            }
        }
    }

    let migrated = migrate_loaded_config(&mut cfg);
    let repaired = repair_loaded_config(&mut cfg);
    if migrated {
        tracing::info!(
            old_schema,
            new_schema = CONFIG_SCHEMA_VERSION,
            path = %path.display(),
            "Migrated loaded configuration schema"
        );
    }
    if repaired {
        tracing::info!(path = %path.display(), "Repaired legacy configuration entries");
    }
    if had_inline_secret {
        tracing::info!(
            path = %path.display(),
            "Moved inline secrets out of config.json into secrets.json"
        );
    }
    if persist == PersistMigrations::Yes
        && secrets_err.is_none()
        && (migrated || repaired || had_inline_secret)
    {
        if old_schema < CONFIG_SCHEMA_VERSION {
            let backup = path.with_file_name(format!(
                "{}.v{old_schema}.bak",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("config.json")
            ));
            if !backup.exists() {
                let bak_res = if had_inline_secret {
                    if let Some(redacted) = redact_config_json_secrets(&raw) {
                        write_private_atomic(&backup, redacted.as_bytes())
                    } else {
                        Ok(())
                    }
                } else {
                    write_private_atomic(&backup, raw.as_bytes())
                };
                if let Err(err) = bak_res {
                    tracing::warn!(
                        backup = %backup.display(),
                        error = %err,
                        "Failed to write pre-migration config backup"
                    );
                }
            }
        }
        if let Err(err) = save_config(path, &cfg) {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "Failed to persist migrated configuration"
            );
        }
    }
    Ok((cfg, secrets_err))
}

/// The error for a file whose `schema_version` is newer than this version understands, even
/// when the rest of it does not parse.
fn newer_schema_of(path: &Path, raw: &str) -> Option<ConfigError> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let found = u32::try_from(value.get("schema_version")?.as_u64()?).ok()?;
    (found > CONFIG_SCHEMA_VERSION).then(|| ConfigError::NewerSchema {
        path: path.to_path_buf(),
        found,
        supported: CONFIG_SCHEMA_VERSION,
    })
}

/// Loads `AppConfig` from `path`, returning `default_config()` if the file does not exist yet.
///
/// Older configurations are migrated in place; the pre-migration file is kept once as
/// `config.json.v<old>.bak`. Returns an error naming `secrets.json` if the secrets file exists
/// but cannot be read or parsed.
pub fn load_config(path: &Path) -> Result<AppConfig> {
    let (cfg, secrets_err) = load_config_inner(path, PersistMigrations::Yes)?;
    if let Some(err) = secrets_err {
        return Err(err.into());
    }
    Ok(cfg)
}

/// Loads `AppConfig` and secrets without persisting migrations or archiving files on disk.
///
/// Used by dry-run (`--detect`, `--preview-file`) and read-only diagnostics (`--doctor`,
/// `--explain-config`, `--status`).
pub fn load_config_read_only(path: &Path) -> Result<AppConfig> {
    let (cfg, secrets_err) = load_config_inner(path, PersistMigrations::No)?;
    if let Some(err) = secrets_err {
        return Err(err.into());
    }
    Ok(cfg)
}

/// What the desktop app starts with.
#[derive(Debug)]
pub enum WindowConfig {
    /// The settings, or defaults after a problem the `notice` explains.
    Ready {
        config: AppConfig,
        notice: Option<String>,
    },
    /// The file was written by a newer SaveVault. The window opens on defaults and says so,
    /// but saves nothing and runs no job: the file stays exactly as it is.
    Locked { config: AppConfig, notice: String },
}

/// Loads the configuration for the desktop app, which must start even when the file is broken.
///
/// A broken `config.json` is moved aside (never overwritten) and defaults are used; if only
/// `secrets.json` is broken, the valid settings and games list are preserved and the user is
/// warned. A file from a newer version is neither moved nor read as broken: see
/// [`WindowConfig::Locked`].
pub fn load_config_for_window(path: &Path) -> WindowConfig {
    match load_config_inner(path, PersistMigrations::Yes) {
        Ok((config, None)) => WindowConfig::Ready {
            config,
            notice: None,
        },
        Ok((config, Some(secrets_err))) => WindowConfig::Ready {
            config,
            notice: Some(secrets_err.to_string()),
        },
        Err(err @ ConfigError::NewerSchema { .. }) => WindowConfig::Locked {
            config: default_config(),
            notice: err.to_string(),
        },
        Err(err) => {
            let note = match archive_unreadable(path) {
                Some(kept) => format!(
                    "Could not read your settings ({err}). The file was kept as {} and SaveVault started with defaults.",
                    kept.display()
                ),
                None => format!("Could not read your settings, using defaults: {err}"),
            };
            WindowConfig::Ready {
                config: default_config(),
                notice: Some(note),
            }
        }
    }
}

/// Like [`load_config_for_window`], for a caller that only wants the settings and a message.
pub fn load_config_or_archive(path: &Path) -> (AppConfig, Option<String>) {
    match load_config_for_window(path) {
        WindowConfig::Ready { config, notice } => (config, notice),
        WindowConfig::Locked { config, notice } => (config, Some(notice)),
    }
}

/// How long [`update_config`] waits for another writer of the settings file.
const CONFIG_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Held while the settings file is read, changed and written back.
#[derive(Debug)]
pub struct ConfigFileLock {
    _file: Option<fs::File>,
}

/// Takes the lock that keeps two writers of `path` from reading the same file and each
/// writing back their own version. The lock file sits beside the settings; a folder that
/// cannot hold it is no reason to refuse (the write itself will say what is wrong).
pub fn lock_config_file(
    path: &Path,
) -> std::result::Result<ConfigFileLock, ConfigError> {
    use crate::instance::{LockError, lock_at};
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.json");
    let lock_path = path.with_file_name(format!("{name}.lock"));
    let deadline = std::time::Instant::now() + CONFIG_LOCK_WAIT;
    loop {
        match lock_at(&lock_path) {
            Ok(file) => return Ok(ConfigFileLock { _file: Some(file) }),
            Err(LockError::Unavailable { .. }) => {
                return Ok(ConfigFileLock { _file: None });
            }
            Err(LockError::Held { .. }) if std::time::Instant::now() >= deadline => {
                return Err(ConfigError::InUse {
                    path: path.to_path_buf(),
                });
            }
            Err(LockError::Held { .. }) => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    }
}

/// Reads the settings as they are now, lets `change` edit them and saves the result, all
/// while no other SaveVault process writes the file. Returns what was saved.
pub fn update_config(
    path: &Path,
    change: &mut dyn FnMut(&mut AppConfig),
) -> Result<AppConfig> {
    let _lock = lock_config_file(path)?;
    let mut current = load_config(path)?;
    change(&mut current);
    save_config(path, &current)?;
    Ok(current)
}

/// What one writer changed in the settings: its copy as it read them, its copy now, and whose
/// changes they are (see [`ConfigEdits::apply_as`]).
#[derive(Clone, Copy)]
pub struct SettingsChange<'a> {
    pub base: &'a AppConfig,
    pub edited: &'a AppConfig,
    pub author: Owner,
}

/// Saves what `change` changed onto the settings as they are now, all while no other
/// SaveVault process writes the file. Returns what was saved.
///
/// A file that is not there has nothing to keep: the edited copy is saved whole. Reading a
/// missing file as defaults and putting the edits on those would leave out everything the
/// writer holds but did not change, and the writer would then adopt that.
pub fn save_settings_change(
    path: &Path,
    change: &SettingsChange<'_>,
) -> Result<AppConfig> {
    let _lock = lock_config_file(path)?;
    if matches!(path.try_exists(), Ok(false)) {
        save_config(path, change.edited)?;
        return Ok(change.edited.clone());
    }
    let mut current = load_config(path)?;
    ConfigEdits::between(change.base, change.edited)
        .apply_as(change.author, &mut current);
    save_config(path, &current)?;
    Ok(current)
}

/// Persists `AppConfig` as pretty-printed JSON (atomically, user-readable only). Credentials
/// are written to a separate `secrets.json` next to it, never into the config itself.
pub fn save_config(path: &Path, config: &AppConfig) -> Result<()> {
    let mut public = config.clone();
    let secrets = take_secrets(&mut public);
    let serialized =
        serde_json::to_string_pretty(&public).context("Failed to serialize config")?;
    write_private_atomic(path, serialized.as_bytes())
        .with_context(|| format!("Failed to write config file {}", path.display()))?;

    let secrets_path = secrets_path_for(path);
    if secrets == SecretStore::default() {
        if secrets_path.exists() {
            let _ = fs::remove_file(&secrets_path);
        }
    } else {
        let raw = serde_json::to_string_pretty(&secrets)
            .context("Failed to serialize secrets")?;
        write_private_atomic(&secrets_path, raw.as_bytes())
            .with_context(|| format!("Failed to write {}", secrets_path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_players_google_key_keeps_its_secret_out_of_config_json() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let mut config = default_config();
        config.cloud_storage.google_client = Some(crate::cloud_storage::OAuthClient {
            id: "1234-abc.apps.googleusercontent.com".into(),
            secret: Secret::new("GOCSPX-s3cret"),
        });

        save_config(&path, &config).unwrap();

        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("1234-abc.apps.googleusercontent.com"));
        assert!(!on_disk.contains("GOCSPX-s3cret"));
        let secrets = std::fs::read_to_string(secrets_path_for(&path)).unwrap();
        assert!(secrets.contains("GOCSPX-s3cret"));
        let loaded = load_config(&path).unwrap();
        let key = loaded.cloud_storage.google_client.unwrap();
        assert_eq!(key.secret.expose(), "GOCSPX-s3cret");
    }

    #[test]
    fn username_only_http_tokens_are_detected_and_redacted() {
        assert!(url_has_credentials("https://ghp_token@github.com/u/r.git"));
        assert!(url_has_credentials("http://token@example.com/r.git"));
        assert!(!url_has_credentials("ssh://git@github.com/u/r.git"));
        assert!(!url_has_credentials("https://@github.com/u/r.git"));
        assert_eq!(
            redact_url_credentials("https://ghp_token@github.com/u/r.git"),
            "https://***@github.com/u/r.git"
        );
    }

    #[test]
    fn migration_backup_redacts_inline_secrets() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let legacy = serde_json::json!({
            "repo_name": "save_game_manager",
            "local_repo_path": tmp.path().join("repo"),
            "auth": {"PersonalAccessToken": {"token": "ghp_inline_secret", "github_username": "someone"}},
            "separate_folder_per_provider": true,
            "global_sync_rate": "OnStartup",
            "split_large_saves": true,
            "lfs_warning_threshold_mb": 95,
            "chunk_size_mb": 45,
            "provider_libraries": [],
            "games": [],
            "custom_remote_url": "https://ghp_url_token@git.example.org/saves.git"
        });
        fs::write(&path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.auth.pat_token(), Some("ghp_inline_secret"));
        assert_eq!(
            loaded.custom_remote(),
            Some("https://ghp_url_token@git.example.org/saves.git")
        );

        let bak = fs::read_to_string(tmp.path().join("config.json.v0.bak")).unwrap();
        assert!(!bak.contains("ghp_inline_secret"));
        assert!(!bak.contains("ghp_url_token"));
        assert!(bak.contains("someone"));
    }

    #[test]
    fn a_new_config_follows_the_system_theme_and_old_choices_are_kept() {
        let fresh = default_config();
        assert_eq!(fresh.theme_mode, None);
        let written = serde_json::to_value(&fresh).unwrap();
        assert!(
            written.get("theme_mode").is_none(),
            "older versions then use their own default"
        );

        let mut old = serde_json::to_value(&fresh).unwrap();
        old["theme_mode"] = serde_json::json!("Dark");
        let read: AppConfig = serde_json::from_value(old).unwrap();
        assert_eq!(read.theme_mode, Some(crate::models::ThemeMode::Dark));
    }

    #[test]
    fn remote_url_debug_and_display_redact_embedded_credentials() {
        let url =
            RemoteUrl::new("https://alice:s3cret-pass@git.example.org/team/saves.git");
        let debug_str = format!("{url:?}");
        let display_str = format!("{url}");
        assert!(!debug_str.contains("s3cret-pass"), "{debug_str}");
        assert!(!display_str.contains("s3cret-pass"), "{display_str}");
        assert!(debug_str.contains("https://alice:***@git.example.org/team/saves.git"));
        assert_eq!(
            display_str,
            "https://alice:***@git.example.org/team/saves.git"
        );
        assert_eq!(
            url.expose(),
            "https://alice:s3cret-pass@git.example.org/team/saves.git"
        );
    }

    #[test]
    fn scrub_credentials_in_text_redacts_multiple_urls_in_git_stderr() {
        let raw = "fatal: unable to access 'https://u:tok1@git.example.org/r.git/': Failed\n\
                   also tried ssh://bob:pass2@host.local:2222/repo.git and https://tok3@github.com/a/b.git.";
        let scrubbed = scrub_credentials_in_text(raw);
        assert!(!scrubbed.contains("tok1"), "{scrubbed}");
        assert!(!scrubbed.contains("pass2"), "{scrubbed}");
        assert!(!scrubbed.contains("tok3"), "{scrubbed}");
        assert!(scrubbed.contains("'https://u:***@git.example.org/r.git/'"));
        assert!(scrubbed.contains("ssh://bob:***@host.local:2222/repo.git"));
        assert!(scrubbed.contains("https://***@github.com/a/b.git."));
    }

    #[test]
    fn load_config_errors_naming_path_when_secrets_file_is_corrupt() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = default_config();
        cfg.custom_remote_url =
            Some(RemoteUrl::new("https://me:secret@git.example.org/r.git"));
        save_config(&cfg_path, &cfg).unwrap();

        let secrets_path = tmp.path().join("secrets.json");
        fs::write(&secrets_path, "{corrupt json").unwrap();

        let err = load_config(&cfg_path).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("secrets.json"), "{msg}");
        assert!(msg.contains("secrets.json.unreadable-"), "{msg}");
        assert!(!secrets_path.exists());
    }

    #[test]
    fn load_config_or_archive_preserves_games_when_only_secrets_file_is_corrupt() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = default_config();
        cfg.games.push(crate::models::GameEntry {
            id: crate::models::GameId::new("steam:elden_ring"),
            name: "Elden Ring".to_string(),
            game_slug: "elden_ring".to_string(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("saves"),
            ..Default::default()
        });
        save_config(&cfg_path, &cfg).unwrap();
        fs::write(tmp.path().join("secrets.json"), "garbage").unwrap();

        let (loaded, note) = load_config_or_archive(&cfg_path);
        assert_eq!(
            loaded.games.len(),
            1,
            "valid games list must not be discarded"
        );
        assert!(cfg_path.exists(), "valid config.json must not be archived");
        let msg = note.expect("user should be warned about corrupt secrets");
        assert!(msg.contains("secrets.json"), "{msg}");
        assert!(msg.contains("secrets.json.unreadable-"), "{msg}");
    }

    fn newer_config(path: &Path, extra: serde_json::Value) -> Vec<u8> {
        let mut value = serde_json::to_value(default_config()).unwrap();
        value["schema_version"] = serde_json::json!(CONFIG_SCHEMA_VERSION + 1);
        value["setting_from_the_future"] = serde_json::json!({"keep": "me"});
        if let (Some(target), Some(more)) = (value.as_object_mut(), extra.as_object()) {
            target.extend(more.clone());
        }
        let raw = serde_json::to_vec_pretty(&value).unwrap();
        fs::write(path, &raw).unwrap();
        raw
    }

    #[test]
    fn a_config_from_a_newer_version_is_refused_and_left_exactly_as_it_is() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let raw = newer_config(&path, serde_json::json!({}));

        for result in [load_config(&path), load_config_read_only(&path)] {
            let err = result.unwrap_err();
            assert!(
                matches!(
                    err.downcast_ref::<ConfigError>(),
                    Some(ConfigError::NewerSchema { .. })
                ),
                "{err:#}"
            );
            assert!(format!("{err:#}").contains("newer SaveVault"), "{err:#}");
        }
        assert_eq!(fs::read(&path).unwrap(), raw);
        let names: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["config.json"],
            "nothing archived, no backup written"
        );
    }

    #[test]
    fn a_newer_config_that_no_longer_parses_is_still_called_newer_not_broken() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let raw = newer_config(&path, serde_json::json!({"games": {"now": "a map"}}));

        let err = load_config(&path).unwrap_err();

        assert!(matches!(
            err.downcast_ref::<ConfigError>(),
            Some(ConfigError::NewerSchema { .. })
        ));
        assert_eq!(fs::read(&path).unwrap(), raw);
    }

    #[test]
    fn the_window_opens_on_defaults_for_a_newer_config_without_moving_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let raw = newer_config(&path, serde_json::json!({}));

        let window = load_config_for_window(&path);
        let (config, note) = load_config_or_archive(&path);

        let WindowConfig::Locked { notice, .. } = window else {
            panic!("expected a locked window, got {window:?}");
        };
        assert!(notice.contains("newer SaveVault"), "{notice}");
        assert!(config.games.is_empty());
        assert!(note.is_some());
        assert_eq!(
            fs::read(&path).unwrap(),
            raw,
            "never archived, never rewritten"
        );
    }

    #[test]
    fn an_older_config_still_migrates_and_a_current_one_is_read() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        let mut old = default_config();
        old.schema_version = 1;
        fs::write(&path, serde_json::to_string_pretty(&old).unwrap()).unwrap();

        let loaded = load_config(&path).unwrap();

        assert_eq!(loaded.schema_version, CONFIG_SCHEMA_VERSION);
    }

    #[test]
    fn game_favorite_categories_and_ui_scale_omit_defaults_and_round_trip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = default_config();
        cfg.games.push(crate::models::GameEntry {
            id: crate::models::GameId::new("steam:elden_ring"),
            name: "Elden Ring".to_string(),
            game_slug: "elden_ring".to_string(),
            provider: Provider::Steam,
            save_dir: tmp.path().join("saves"),
            ..Default::default()
        });

        let default_json = serde_json::to_value(&cfg).unwrap();
        assert!(default_json.get("ui_scale").is_none());
        assert!(default_json.get("categories").is_none());
        assert!(default_json["games"][0].get("favorite").is_none());
        assert!(default_json["games"][0].get("categories").is_none());

        cfg.ui_scale = 1.35;
        assert!(cfg.set_game_category(
            &crate::models::GameId::new("steam:elden_ring"),
            "RPG",
            crate::models::CategoryMembership::Assigned,
        ));
        assert_eq!(
            cfg.toggle_game_favorite(&crate::models::GameId::new("steam:elden_ring")),
            Some(true)
        );
        save_config(&cfg_path, &cfg).unwrap();

        let reloaded = load_config(&cfg_path).unwrap();
        assert!((reloaded.ui_scale - 1.35).abs() < 0.001);
        assert_eq!(reloaded.categories, vec!["RPG"]);
        assert!(reloaded.games[0].favorite);
        assert_eq!(reloaded.games[0].categories, vec!["RPG"]);

        // Out-of-range ui_scale values in config JSON normalize into [0.75, 2.0].
        for (raw_scale, expected) in [(0.1, 0.75), (9.0, 2.0)] {
            let mut raw_val: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
            raw_val["ui_scale"] = serde_json::json!(raw_scale);
            fs::write(&cfg_path, serde_json::to_string_pretty(&raw_val).unwrap())
                .unwrap();
            let clamped = load_config(&cfg_path).unwrap();
            assert!((clamped.ui_scale - expected).abs() < 0.001);
        }
    }
}
