//! Desktop GUI.
//!
//! The UI thread never blocks on disk or network: every operation runs as a background job
//! on a copy of the configuration and reports back over a channel. A watcher thread reports
//! play sessions and save-file changes so snapshots happen on their own.

mod editor;
mod games;
mod import;
mod kbm_ui;
mod logs;
mod settings;
mod trial_ui;

use crate::models::GameId;
use kbm_ui::{KbmRebindScope, KbmRebindState, render_kbm_profile_editor};

use crate::auth::{
    RepoEnsureResult, ensure_remote_repo_exists, generate_ssh_keypair,
    public_key_path_for, read_public_key_for_private_key, remote_url_for_auth,
    upload_ssh_public_key_to_github, verify_github_token,
};
use crate::autostart::{Autostart, MenuEntry, set_system_autostart};
use crate::config::{default_config_path, load_config, save_config};
use crate::detect::db::{
    Refresh, SaveDb, UpdateOutcome, default_db_dir, update_database,
};
use crate::detect::heuristics::{Candidate, learn_from_session};
use crate::detect::mods::{ModDiff, diff_fingerprints, scan_mod_fingerprint};
use crate::detect::template::{PathContext, tokenize_path};
use crate::detect::{
    AUTO_ENABLE_CONFIDENCE, Detection, ScanSummary, apply_detection,
    merge_scan_results, scan_installed_games,
};
use crate::git_ops::{
    Revision, init_or_open_local_repo, list_commits_for_path, unpushed_commit_count,
};
use crate::logo::{APP_NAME, WINDOW_TITLE, build_app_icon, paint_logo_mark};
use crate::models::{
    AccountSync, AppConfig, AuthMethod, CommitInfo, ConflictPolicy, DetectionInfo,
    DetectionSource, GameEntry, LargeFileWarning, LogEntry, LogLevel, ModSource,
    ModSourceKind, Platform, Provider, ProviderLibraryConfig, RemoteUrl, RootKind,
    SaveRoot, Secret, StoreState, SyncRate, SyncSelectionMode, ThemeMode,
};
use crate::portability::{
    ExternalImportRequest, OnlineSaveImportRequest, RepoInspection,
    format_repo_entry_summary, import_game_from_external_repo, import_online_save,
    inspect_repository, prepare_external_repo, reinstate_full_structure,
};
use crate::profiles::{
    ProfileStart, ProfileSummary, create_profile, delete_profile, profile_summaries,
    rename_profile, switch_profile,
};
use crate::providers::{
    default_library_paths, find_multi_provider_groups, slugify_game_name,
};
use crate::safety::{
    BackupInfo, SafetyBackup, create_safety_backup, list_safety_backups,
    restore_roots_zip, safety_root, write_roots_zip,
};
use crate::save_editor::{
    EditBackup, LoadedSaveFile, SaveFileFormat, format_json_content, inspect_save_file,
    save_edited_file, validate_save_content,
};
use crate::steam_accounts::{SteamAccountId, display_name_of, gather_steam_accounts};
use crate::sync_engine::{
    GameHealth, GameStorageStats, GameTracking, HealthInputs, LiveState, ProcessState,
    RestorePreview, SkipReason, SnapshotFolder, StorePause, SyncOptions, SyncOutcome,
    compute_game_storage_stats, compute_snapshot_sizes, delete_snapshot, game_health,
    games_due_periodic, human_bytes, list_all_save_files, list_snapshots, live_state,
    preview_restore, pull_cloud_catalog, purge_game_backups, remove_game_entry,
    repo_subpath_for_game, resolve_conflict_keep_local, resolve_conflict_use_cloud,
    rollback_game_to_commit, set_save_state_label, sync_games,
};
use crate::theme::{
    self, BadgeStyle, JizihubPalette, accent_button, danger_button, glass_frame_1,
    glass_frame_2, glass_frame_3, horizontal_scroll_strip, outline_orange_button,
    paint_ambient_backdrop, render_badge, split_header_row,
};
use crate::watcher::{SessionEvent, WatchEvent, WatcherHandle, spawn_watcher};
use anyhow::Result;
use chrono::{Local, Utc};
use eframe::egui;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};
/// Wait after a game closes before snapshotting, so it (and Steam Cloud) finish writing.
const POST_SESSION_DELAY: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppTab {
    Games,
    Import,
    SaveEditor,
    Logs,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsHighlight {
    CloudSignIn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetailTab {
    Overview,
    Controls,
    Timeline,
    Profiles,
    Folders,
    Advanced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GameFilter {
    All,
    Attention,
    /// Games whose store is switched off.
    StorePaused,
    Store(Provider),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthKindChoice {
    ExistingSshKey,
    NewSshKey,
    PersonalAccessToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinaryViewMode {
    HexDump,
    Strings,
}

struct SaveEditorState {
    loaded: Option<LoadedSaveFile>,
    edit_buffer: String,
    dirty: bool,
    create_backup_on_save: bool,
    binary_view: BinaryViewMode,
    string_filter: String,
    last_message: Option<(String, bool)>,
}

impl Default for SaveEditorState {
    fn default() -> Self {
        Self {
            loaded: None,
            edit_buffer: String::new(),
            dirty: false,
            create_backup_on_save: true,
            binary_view: BinaryViewMode::HexDump,
            string_filter: String::new(),
            last_message: None,
        }
    }
}

/// What a finished background job hands back to the UI.
enum JobPayload {
    None,
    Sync(SyncOutcome),
    Scan(ScanSummary),
    Db(Option<Arc<SaveDb>>),
    RepoEnsure(RepoEnsureResult, Option<String>),
    TokenUser(String),
    Inspect(Box<(RepoInspection, HashMap<GameId, Vec<CommitInfo>>)>),
    Preview {
        game_id: GameId,
        commit: String,
        preview: Box<RestorePreview>,
        mod_diff: ModDiff,
    },
    Learned {
        game_id: GameId,
        found: Option<Candidate>,
    },
    /// Timeline / file lists for the selected game should be reloaded.
    Refresh,
}

struct JobOutput {
    message: String,
    is_error: bool,
    payload: JobPayload,
}

impl JobOutput {
    fn ok(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_error: false,
            payload: JobPayload::None,
        }
    }

    fn with(message: impl Into<String>, payload: JobPayload) -> Self {
        Self {
            message: message.into(),
            is_error: false,
            payload,
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum WorkerEvent {
    Log {
        level: LogLevel,
        source: String,
        message: String,
    },
    Done {
        title: String,
        config: Option<Box<AppConfig>>,
        result: Result<JobOutput>,
    },
}

/// Handed to job closures.
struct JobCtx {
    tx: Sender<WorkerEvent>,
    db: Option<Arc<SaveDb>>,
    running: BTreeSet<GameId>,
}

impl JobCtx {
    fn log(&self, level: LogLevel, source: &str, message: impl Into<String>) {
        let _ = self.tx.send(WorkerEvent::Log {
            level,
            source: source.to_string(),
            message: message.into(),
        });
    }
}

/// Who asked for a sync, which decides what it leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncKind {
    /// Startup, timed and after-play passes: running games and paused stores wait.
    Automatic,
    /// "Back up everything" and other many-game buttons: paused stores wait.
    Bulk,
    /// A button on one game: always runs.
    OneGame,
}

/// Work waiting for the current job to finish (or for a delay to pass).
enum Pending {
    Sync {
        not_before: Instant,
        ids: Vec<GameId>,
        title: String,
    },
    Learn {
        not_before: Instant,
        game_id: GameId,
        since: SystemTime,
    },
    Scan,
    /// A game in a temporary trial closed: record its changes, maybe revert.
    Trial {
        not_before: Instant,
        game_id: GameId,
    },
    /// Finish trials that are already over (startup).
    SettleTrials,
}

struct AddGameDraft {
    open: bool,
    name: String,
    provider: Provider,
    save_dir: String,
}

impl Default for AddGameDraft {
    fn default() -> Self {
        Self {
            open: false,
            name: String::new(),
            provider: Provider::Other,
            save_dir: String::new(),
        }
    }
}

#[derive(Default)]
struct NewProfileDraft {
    name: String,
    note: String,
    copy_current: bool,
    /// Branch from this snapshot instead (set from the timeline).
    from_commit: Option<(String, String)>,
    switch_after: bool,
}

struct RestoreDialog {
    game_id: GameId,
    commit: CommitInfo,
    preview: Option<RestorePreview>,
    mod_diff: ModDiff,
}

struct DeleteSnapshotDialog {
    game_id: GameId,
    profile_id: String,
    profile_name: String,
    commit: CommitInfo,
    is_latest: bool,
    is_only: bool,
}

struct ImportTabState {
    reinstate_source: String,
    reinstate_fallback_dir: String,

    ext_repo_source: String,
    ext_inspection: Option<RepoInspection>,
    ext_game_commits: HashMap<GameId, Vec<CommitInfo>>,
    ext_selected_game_id: Option<GameId>,
    ext_selected_commit: Option<String>,
    ext_target_provider: Provider,
    ext_target_save_dir: String,
    ext_custom_label: String,

    online_source_path: String,
    online_target_existing_id: Option<GameId>,
    online_game_name: String,
    online_provider: Provider,
    online_target_save_dir: String,
    online_label: String,
    online_backup_existing: bool,
}

impl Default for ImportTabState {
    fn default() -> Self {
        let default_fallback = crate::config::default_data_dir().join("restored_saves");
        Self {
            reinstate_source: String::new(),
            reinstate_fallback_dir: default_fallback.display().to_string(),
            ext_repo_source: String::new(),
            ext_inspection: None,
            ext_game_commits: HashMap::new(),
            ext_selected_game_id: None,
            ext_selected_commit: None,
            ext_target_provider: Provider::Steam,
            ext_target_save_dir: default_fallback
                .join("imported")
                .display()
                .to_string(),
            ext_custom_label: String::new(),
            online_source_path: String::new(),
            online_target_existing_id: None,
            online_game_name: String::new(),
            online_provider: Provider::Steam,
            online_target_save_dir: String::new(),
            online_label: "Online Import".to_string(),
            online_backup_existing: true,
        }
    }
}

type SnapshotSizesResult = ((GameId, String), HashMap<String, u64>);

/// Desktop GUI state for SaveVault.
pub struct SaveVaultApp {
    config: AppConfig,
    config_path: PathBuf,
    active_tab: AppTab,

    // Games view
    search: String,
    filter: GameFilter,
    selected_game_id: Option<GameId>,
    games_list_open: bool,
    games_layout_compact: Option<bool>,
    editor_files_open: bool,
    editor_layout_compact: Option<bool>,
    detail_tab: DetailTab,
    available_files_cache: Vec<String>,
    cached_files_for_game: Option<GameId>,
    sync_label_input: String,
    commits: Vec<CommitInfo>,
    commits_loaded_for: Option<(GameId, String)>,
    snapshot_sizes: HashMap<String, u64>,
    snapshot_sizes_needed: Option<(GameId, String)>,
    snapshot_sizes_rx: Option<Receiver<SnapshotSizesResult>>,
    commit_filter: String,
    editing_label_commit: Option<String>,
    editing_label_text: String,
    restore_dialog: Option<RestoreDialog>,
    delete_snapshot_dialog: Option<DeleteSnapshotDialog>,
    purge_game_dialog: Option<GameId>,
    trial_dialog: Option<trial_ui::TrialDialog>,
    trial_view: Option<trial_ui::TrialView>,
    close: trial_ui::CloseState,
    pending_remove_game_id: Option<GameId>,
    confirm_delete_safety: Option<PathBuf>,
    new_profile: NewProfileDraft,
    renaming_profile: Option<(String, String)>,
    profile_cache: Option<(GameId, Vec<ProfileSummary>)>,
    safety_cache: Option<(GameId, Vec<SafetyBackup>)>,
    mods_cache: Option<(GameId, Option<usize>)>,
    save_states_cache: Option<(GameId, Vec<PathBuf>)>,
    kbm_rebind: Option<KbmRebindState>,
    kbm_dirty_game_id: Option<GameId>,
    kbm_dirty_default: bool,
    kbm_last_live_sync: Instant,
    /// Cached result of `retroarch-mkb-bridge --check`; `None` until the Controls tab asks.
    bridge_setup: Option<crate::retroarch::BridgeSetup>,
    add_root_kind: RootKind,
    exclude_buffer: Option<(GameId, String)>,
    suggestions: HashMap<GameId, Detection>,
    alternatives: HashMap<GameId, Vec<Candidate>>,
    scan_banner: Option<String>,
    /// Installed games a scan found that are not tracked yet.
    untracked: Vec<GameEntry>,
    /// The local repository has a remote but no usable sign-in.
    cloud_needs_sign_in: bool,
    settings_highlight: Option<SettingsHighlight>,
    scroll_to_settings_highlight: bool,
    live_states: HashMap<GameId, LiveState>,
    storage_stats: HashMap<GameId, GameStorageStats>,
    storage_stats_loaded: bool,
    storage_rx: Option<Receiver<HashMap<GameId, GameStorageStats>>>,
    storage_refresh_needed: bool,
    running: BTreeSet<GameId>,
    add_game_draft: AddGameDraft,

    import_state: ImportTabState,
    save_editor: SaveEditorState,

    warnings: Vec<LargeFileWarning>,
    /// Whole folders tracked by more than one game (recomputed whenever the settings are saved).
    shared_folders: Vec<crate::sync_engine::SharedSaveFolder>,
    status_message: String,
    is_error_status: bool,

    logs: Vec<LogEntry>,
    log_filter_level: Option<LogLevel>,
    log_search: String,
    log_file_path: PathBuf,

    busy: bool,
    busy_title: String,
    rx: Option<Receiver<WorkerEvent>>,
    pending: Vec<Pending>,

    db: Option<Arc<SaveDb>>,
    /// The database load has finished (successfully or not), so scans may proceed.
    db_checked: bool,
    watcher: Option<WatcherHandle>,
    watch_rx: Option<Receiver<WatchEvent>>,
    egui_ctx: egui::Context,

    ssh_pub_key_preview: String,
    ssh_preview_rx: Option<Receiver<String>>,
    custom_minutes_buffer: u32,
    last_periodic_check: Instant,
    startup_sync_has_run: bool,
    start_window: StartWindow,
    first_frame: bool,
    /// The tab last scrolled into view in the top bar's tab strip.
    tab_in_view: Option<AppTab>,
    /// The desktop's light/dark preference where egui does not report one (Linux), and when it
    /// was last read; only read while the theme follows the system.
    desktop_theme: Option<egui::Theme>,
    desktop_theme_read: Instant,
    applied_theme: Option<ThemeMode>,
    unpushed: usize,
    /// Held by the one SaveVault window that runs automatic work; see [`Self::owns_background`].
    background_lock: Option<fs::File>,
    /// RetroArch settings of every game when the running job started, to tell edits made
    /// during the job apart from the job's own stale copy.
    job_base_retroarch: HashMap<GameId, Option<crate::models::RetroArchGameMeta>>,
    /// Cross-window job lock, held from job start until its result is merged and saved.
    job_lock: Option<fs::File>,
    /// Settings > History: age (days) beyond which snapshots are folded, and whether the user
    /// has been asked to confirm.
    compact_keep_days: u32,
    compact_confirming: bool,
    /// Discovered local Steam accounts (`loginusers.vdf` + `userdata/`), plus Settings drafts.
    discovered_steam_accounts: Vec<crate::steam_accounts::DiscoveredSteamAccount>,
    steam_account_drafts: std::collections::BTreeMap<SteamAccountId, String>,
    new_steam_account_id: String,
    new_steam_account_label: String,
    /// Import > Ludusavi: chosen backup folder and the games found in it with their match here.
    ludusavi_folder: Option<PathBuf>,
    ludusavi_games: Vec<(crate::ludusavi_import::LudusaviGame, Option<GameId>)>,
    ludusavi_error: Option<String>,
    config_mtime: Option<SystemTime>,
    /// Developer aid: capture the window to a PPM file and exit (see `SAVEVAULT_SCREENSHOT`).
    capture: Option<CaptureRequest>,
}

/// Set by `SAVEVAULT_SCREENSHOT=<file.ppm>`; optional `SAVEVAULT_VIEW=<tab>[:<detail tab>]`
/// and `SAVEVAULT_SELECT=<game id>` choose what is on screen. Used to check the UI in CI /
/// headless sessions without a desktop screenshot tool.
struct CaptureRequest {
    path: PathBuf,
    started: Instant,
    requested: bool,
    done: Arc<std::sync::atomic::AtomicBool>,
}

fn default_log_file_path() -> PathBuf {
    crate::config::default_data_dir().join("savevault.log")
}

/// Ensures an outbound browser URL uses HTTP(S) without control chars or shell metacharacters.
pub(crate) fn validate_external_url(url: &str) -> Result<&str> {
    if url.is_empty()
        || (!url.starts_with("https://") && !url.starts_with("http://"))
        || url.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '&' | '|' | '^' | '%' | '<' | '>' | '"' | '`')
        })
    {
        anyhow::bail!("Refusing unsafe external URL: {url}");
    }
    Ok(url)
}

fn open_external_url(url: &str) {
    let Ok(safe_url) = validate_external_url(url) else {
        crate::log::warn("ui", &format!("Blocked unsafe external URL: {url}"));
        return;
    };
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(safe_url).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(safe_url).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "", safe_url])
        .spawn();
}

fn open_folder(path: &Path) {
    let target = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| path.to_path_buf())
    };
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(&target).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(&target).spawn();
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg(&target).spawn();
}

fn render_external_link(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    label: &str,
    url: &str,
) {
    let resp = ui
        .add(
            egui::Button::new(
                egui::RichText::new(label)
                    .color(pal.accent_text)
                    .underline(),
            )
            .frame(false),
        )
        .on_hover_text(url)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        open_external_url(url);
    }
}

fn detect_existing_ssh_keys() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let ssh_dir = home.join(".ssh");
    let mut keys = Vec::new();
    for candidate in [
        "id_ed25519",
        "id_rsa",
        "id_ecdsa",
        "save_game_manager_ed25519",
    ] {
        let p = ssh_dir.join(candidate);
        if p.is_file() {
            keys.push(p);
        }
    }
    keys
}

/// "3 hours ago" style rendering of a Unix timestamp.
fn relative_time(unix: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let secs = (Utc::now().timestamp() - unix).max(0);
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        86_400..=2_591_999 => format!("{} day(s) ago", secs / 86_400),
        _ => format!("{} month(s) ago", secs / 2_592_000),
    }
}

impl SaveVaultApp {
    /// Initializes the GUI app, loads persisted settings, and starts background services.
    pub fn new(cc: &eframe::CreationContext<'_>, start_window: StartWindow) -> Self {
        let config_path = default_config_path();
        // A broken settings file is moved aside, never overwritten by the defaults below.
        let (config, load_problem) =
            crate::config::load_config_or_archive(&config_path);
        let config_mtime = fs::metadata(&config_path).and_then(|m| m.modified()).ok();
        let is_err = load_problem.is_some();
        let load_msg = load_problem.unwrap_or_else(|| "Ready.".to_string());

        let desktop_theme = if config.theme_mode.is_none() {
            theme::read_desktop_theme()
        } else {
            None
        };
        let start_theme = theme::resolve_theme(
            config.theme_mode,
            cc.egui_ctx.system_theme().or(desktop_theme),
        );
        theme::apply_jizihub_theme(&cc.egui_ctx, start_theme);

        let initial_probes = crate::watcher::probes_for(&config.games);
        let initial_running = crate::watcher::running_games(
            &initial_probes,
            &crate::watcher::ProcessLister::new().cmdlines(),
        );
        let selected_game_id = config.games.first().map(|g| g.id.clone());
        let custom_minutes_buffer = match config.global_sync_rate {
            SyncRate::EveryMinutes(m) => m.max(1),
            _ => 30,
        };

        let mut import_state = ImportTabState::default();
        if let Some(first) = config.games.first() {
            import_state.online_target_existing_id = Some(first.id.clone());
            import_state.online_game_name = first.name.clone();
            import_state.online_provider = first.provider;
            import_state.online_target_save_dir = first.save_dir.display().to_string();
        }

        let log_file_path = default_log_file_path();

        let (watch_tx, watch_rx) = mpsc::channel();
        let wake_ctx = cc.egui_ctx.clone();
        let watcher = spawn_watcher(
            &config,
            watch_tx,
            Box::new(move || wake_ctx.request_repaint()),
        );

        let discovered_steam_accounts =
            gather_steam_accounts(&config.provider_libraries);
        let steam_account_drafts = config.steam_account_labels.clone();
        let applied_theme = Some(start_theme);
        let mut app = Self {
            config,
            config_path,
            active_tab: AppTab::Games,
            search: String::new(),
            filter: GameFilter::All,
            selected_game_id,
            games_list_open: false,
            games_layout_compact: None,
            editor_files_open: false,
            editor_layout_compact: None,
            detail_tab: DetailTab::Overview,
            available_files_cache: Vec::new(),
            cached_files_for_game: None,
            sync_label_input: String::new(),
            commits: Vec::new(),
            commits_loaded_for: None,
            snapshot_sizes: HashMap::new(),
            snapshot_sizes_needed: None,
            snapshot_sizes_rx: None,
            commit_filter: String::new(),
            editing_label_commit: None,
            editing_label_text: String::new(),
            restore_dialog: None,
            delete_snapshot_dialog: None,
            purge_game_dialog: None,
            trial_dialog: None,
            trial_view: None,
            close: trial_ui::CloseState::default(),
            pending_remove_game_id: None,
            confirm_delete_safety: None,
            new_profile: NewProfileDraft::default(),
            renaming_profile: None,
            profile_cache: None,
            safety_cache: None,
            mods_cache: None,
            save_states_cache: None,
            kbm_rebind: None,
            kbm_dirty_game_id: None,
            kbm_dirty_default: false,
            kbm_last_live_sync: Instant::now() - Duration::from_secs(1),
            bridge_setup: None,
            add_root_kind: RootKind::Saves,
            exclude_buffer: None,
            suggestions: HashMap::new(),
            alternatives: HashMap::new(),
            scan_banner: None,
            untracked: Vec::new(),
            cloud_needs_sign_in: false,
            settings_highlight: None,
            scroll_to_settings_highlight: false,
            live_states: HashMap::new(),
            storage_stats: HashMap::new(),
            storage_stats_loaded: false,
            storage_rx: None,
            storage_refresh_needed: true,
            running: initial_running,
            add_game_draft: AddGameDraft::default(),
            import_state,
            save_editor: SaveEditorState::default(),
            warnings: Vec::new(),
            shared_folders: Vec::new(),
            status_message: load_msg.clone(),
            is_error_status: is_err,
            logs: Vec::new(),
            log_filter_level: None,
            log_search: String::new(),
            log_file_path,
            busy: false,
            busy_title: String::new(),
            rx: None,
            pending: Vec::new(),
            db: None,
            db_checked: false,
            watcher: Some(watcher),
            watch_rx: Some(watch_rx),
            egui_ctx: cc.egui_ctx.clone(),
            ssh_pub_key_preview: String::new(),
            ssh_preview_rx: None,
            custom_minutes_buffer,
            last_periodic_check: Instant::now(),
            startup_sync_has_run: false,
            start_window,
            first_frame: true,
            tab_in_view: None,
            desktop_theme,
            desktop_theme_read: Instant::now(),
            applied_theme,
            unpushed: 0,
            background_lock: crate::instance::try_lock(
                crate::instance::BACKGROUND_OWNER,
            ),
            job_base_retroarch: HashMap::new(),
            job_lock: None,
            compact_keep_days: 90,
            compact_confirming: false,
            discovered_steam_accounts,
            steam_account_drafts,
            new_steam_account_id: String::new(),
            new_steam_account_label: String::new(),
            ludusavi_folder: None,
            ludusavi_games: Vec::new(),
            ludusavi_error: None,
            config_mtime,
            capture: std::env::var_os("SAVEVAULT_SCREENSHOT").map(|p| CaptureRequest {
                path: PathBuf::from(p),
                started: Instant::now(),
                requested: false,
                done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }),
        };
        if app.capture.is_some() {
            if let Ok(sel) = std::env::var("SAVEVAULT_SELECT")
                && app.config.games.iter().any(|g| g.id == sel.as_str())
            {
                app.selected_game_id = Some(GameId::new(sel));
            }
            if let Ok(view) = std::env::var("SAVEVAULT_VIEW") {
                let mut parts = view.split(':');
                app.active_tab = match parts.next().unwrap_or("") {
                    "import" => AppTab::Import,
                    "editor" => AppTab::SaveEditor,
                    "logs" => AppTab::Logs,
                    "settings" => AppTab::Settings,
                    _ => AppTab::Games,
                };
                app.detail_tab = match parts.next().unwrap_or("") {
                    "controls" | "kbm" => DetailTab::Controls,
                    "timeline" => DetailTab::Timeline,
                    "profiles" => DetailTab::Profiles,
                    "folders" => DetailTab::Folders,
                    "more" => DetailTab::Advanced,
                    _ => DetailTab::Overview,
                };
            }
        }

        app.push_log(
            if is_err {
                LogLevel::Error
            } else {
                LogLevel::Info
            },
            "startup",
            format!(
                "SaveVault {} started. {load_msg}",
                env!("CARGO_PKG_VERSION")
            ),
        );
        let git = crate::git_program::git_program();
        app.push_log(
            if git.version().is_some() {
                LogLevel::Info
            } else {
                LogLevel::Error
            },
            "startup",
            format!("Snapshots use {}.", git.describe()),
        );
        app.shared_folders = crate::sync_engine::shared_save_folders(&app.config);
        app.refresh_ssh_preview();
        app.refresh_selected_game_files();
        app.refresh_cloud_facts();

        // Load (and if allowed refresh) the save location database, then look for games.
        app.start_db_load();
        if app.config.games.iter().any(|g| g.trial.is_some()) {
            app.pending.push(Pending::SettleTrials);
        }
        if app.config.onboarding_done {
            app.pending.push(Pending::Scan);
            let due = app.startup_ids();
            if !due.is_empty() {
                app.pending.push(Pending::Sync {
                    not_before: Instant::now(),
                    ids: due,
                    title: "Startup check".to_string(),
                });
            }
            app.startup_sync_has_run = true;
        }
        app
    }

    /// Enabled games scheduled for the startup pass.
    fn startup_ids(&self) -> Vec<GameId> {
        self.config
            .games
            .iter()
            .filter(|g| {
                g.enabled
                    && !g.is_placeholder()
                    && g.effective_sync_rate(&self.config.global_sync_rate)
                        == SyncRate::OnStartup
            })
            .map(|g| g.id.clone())
            .collect()
    }

    fn persist_config(&mut self) {
        if let Err(err) = save_config(&self.config_path, &self.config) {
            self.set_status(format!("Failed to save settings: {err}"), true);
        } else {
            self.config_mtime = fs::metadata(&self.config_path)
                .and_then(|m| m.modified())
                .ok();
            let _ = crate::retroarch::sync_kbm_registry_for_config(
                &self.config_path,
                &self.config,
            );
        }
        if let Some(w) = &self.watcher {
            w.update_config(&self.config);
        }
        self.shared_folders = crate::sync_engine::shared_save_folders(&self.config);
        self.refresh_cloud_facts();
    }

    fn check_external_config_reload(&mut self) {
        if self.busy
            || self.kbm_dirty_game_id.is_some()
            || self.kbm_dirty_default
            || self.kbm_rebind.is_some()
        {
            return;
        }
        if self.reload_config_if_changed_on_disk() {
            if self
                .selected_game_id
                .as_ref()
                .is_none_or(|sel| !self.config.games.iter().any(|g| g.id == sel))
            {
                self.selected_game_id = self.config.games.first().map(|g| g.id.clone());
            }
            self.invalidate_game_caches();
            self.refresh_selected_game_files();
            self.refresh_live_states();
            self.refresh_cloud_facts();
            if let Some(w) = &self.watcher {
                w.update_config(&self.config);
            }
        }
    }

    fn preview_live_kbm_game(&mut self, game_id: &GameId) {
        self.kbm_dirty_game_id = Some(game_id.clone());
        if self.kbm_last_live_sync.elapsed() >= Duration::from_millis(150) {
            self.kbm_last_live_sync = Instant::now();
            let _ = crate::retroarch::sync_kbm_registry_for_config(
                &self.config_path,
                &self.config,
            );
        }
    }

    fn commit_kbm_game(&mut self, game_id: &GameId, ensure_bridge: bool) {
        if self.kbm_dirty_game_id.as_ref() == Some(game_id) {
            self.kbm_dirty_game_id = None;
        }
        if let Some(game) = self.config.games.iter().find(|g| g.id == game_id).cloned()
            && let Err(err) = crate::retroarch::apply_kbm_profile_to_retroarch(&game)
        {
            self.set_status(
                format!("Saved in app, but RetroArch .cfg failed: {err}"),
                true,
            );
        }
        self.persist_config();
        // Only a running game needs the bridge now; otherwise it is started with the game.
        if ensure_bridge && self.running.contains(game_id) {
            let reg_path = crate::retroarch::kbm_profiles_path_for(&self.config_path);
            crate::retroarch::ensure_mkb_bridge_running(
                &reg_path,
                crate::retroarch::BridgeLifetime::EndsWithThisProcess,
            );
        }
    }

    fn launch_retroarch_game_action(&mut self, game_id: &GameId) {
        let Some(game) = self.config.games.iter().find(|g| g.id == game_id).cloned()
        else {
            return;
        };
        match crate::retroarch::launch_retroarch_game(
            &self.config_path,
            &self.config,
            &game,
            crate::retroarch::BridgeLifetime::EndsWithThisProcess,
        ) {
            Ok(pid) => {
                self.set_status(
                    format!("Launched {} in RetroArch (PID {pid}).", game.name),
                    false,
                );
            }
            Err(err) => {
                self.set_status(
                    format!("Failed to launch {}: {err:#}", game.name),
                    true,
                );
            }
        }
    }

    fn push_log(
        &mut self,
        level: LogLevel,
        source: impl Into<String>,
        message: impl Into<String>,
    ) {
        let source = source.into();
        let clean_message = crate::config::scrub_credentials_in_text(&message.into());
        let ts_short = Local::now().format("%H:%M:%S").to_string();
        let ts_full = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

        self.logs.push(LogEntry {
            timestamp: ts_short,
            level,
            source: source.clone(),
            message: clean_message.clone(),
        });
        if self.logs.len() > 2000 {
            let excess = self.logs.len() - 2000;
            self.logs.drain(0..excess);
        }

        let line =
            format!("[{ts_full}] [{}] [{source}] {clean_message}", level.label());
        crate::log::write_gui_log_line(&self.log_file_path, &line);
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        let clean = crate::config::scrub_credentials_in_text(&msg.into());
        self.push_log(
            if is_error {
                LogLevel::Error
            } else {
                LogLevel::Info
            },
            "status",
            clean.clone(),
        );
        self.status_message = clean;
        self.is_error_status = is_error;
    }

    fn selected_game(&self) -> Option<&GameEntry> {
        let id = self.selected_game_id.as_ref()?;
        self.config.games.iter().find(|g| g.id == id)
    }

    fn health_of(&self, game: &GameEntry) -> GameHealth {
        game_health(
            game,
            HealthInputs {
                process: ProcessState::of(&game.id, &self.running),
                store: self.config.store_state(game.provider),
                live: self.live_states.get(&game.id),
            },
        )
    }

    fn open_file_in_editor(&mut self, path: &Path) {
        match inspect_save_file(path) {
            Ok(loaded) => {
                self.save_editor.edit_buffer = loaded.text_content.clone();
                self.save_editor.dirty = false;
                let msg = format!(
                    "Loaded {} ({} bytes, {})",
                    loaded.path.display(),
                    loaded.size_bytes,
                    loaded.format.display_name()
                );
                self.save_editor.last_message = Some((msg.clone(), false));
                self.save_editor.loaded = Some(loaded);
                self.active_tab = AppTab::SaveEditor;
                self.set_status(msg, false);
            }
            Err(err) => {
                let err_msg = format!("Failed to open save file in editor: {err}");
                self.save_editor.last_message = Some((err_msg.clone(), true));
                self.set_status(err_msg, true);
            }
        }
    }

    fn refresh_ssh_preview(&mut self) {
        let key_path = match &self.config.auth {
            AuthMethod::ExistingSshKey {
                private_key_path, ..
            }
            | AuthMethod::NewSshKey {
                private_key_path, ..
            } => private_key_path.clone(),
            AuthMethod::PersonalAccessToken { .. } => {
                self.ssh_pub_key_preview.clear();
                self.ssh_preview_rx = None;
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        self.ssh_preview_rx = Some(rx);
        let wake_ctx = self.egui_ctx.clone();
        let _ = std::thread::Builder::new()
            .name("savevault-ssh-preview".into())
            .spawn(move || {
                let pub_key =
                    read_public_key_for_private_key(&key_path).unwrap_or_default();
                if tx.send(pub_key).is_ok() {
                    wake_ctx.request_repaint();
                }
            });
    }

    fn poll_ssh_preview(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.ssh_preview_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(pub_key) => {
                self.ssh_pub_key_preview = pub_key;
                ctx.request_repaint();
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.ssh_preview_rx = Some(rx);
            }
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }

    fn refresh_selected_game_files(&mut self) {
        let Some(id) = self.selected_game_id.clone() else {
            self.available_files_cache.clear();
            self.cached_files_for_game = None;
            return;
        };
        if let Some(game) = self.config.games.iter().find(|g| g.id == id) {
            self.available_files_cache = if game.is_placeholder() {
                Vec::new()
            } else {
                list_all_save_files(&game.save_dir)
            };
            self.cached_files_for_game = Some(id);
        }
    }

    fn invalidate_game_caches(&mut self) {
        self.commits_loaded_for = None;
        self.snapshot_sizes.clear();
        self.snapshot_sizes_needed = None;
        self.snapshot_sizes_rx = None;
        self.profile_cache = None;
        self.safety_cache = None;
        self.mods_cache = None;
        self.save_states_cache = None;
        self.cached_files_for_game = None;
    }

    fn select_game(&mut self, id: GameId) {
        if self.selected_game_id.as_ref() != Some(&id) {
            self.selected_game_id = Some(id);
            self.invalidate_game_caches();
            self.kbm_rebind = None;
            self.editing_label_commit = None;
            self.renaming_profile = None;
            self.confirm_delete_safety = None;
            self.exclude_buffer = None;
            self.sync_label_input.clear();
            self.refresh_selected_game_files();
        }
    }

    fn refresh_timeline(&mut self) {
        let Some(game) = self.selected_game().cloned() else {
            self.commits.clear();
            self.commits_loaded_for = None;
            self.snapshot_sizes.clear();
            self.snapshot_sizes_needed = None;
            self.snapshot_sizes_rx = None;
            return;
        };
        let key = (game.id.clone(), game.active_profile.clone());
        match list_snapshots(&self.config, &game.id, &game.active_profile, 200) {
            Ok(list) => self.commits = list,
            Err(err) => {
                self.commits.clear();
                self.set_status(
                    format!("Could not read the snapshot history: {err}"),
                    true,
                );
            }
        }
        self.commits_loaded_for = Some(key.clone());
        self.snapshot_sizes.clear();
        self.snapshot_sizes_rx = None;
        self.snapshot_sizes_needed = (!self.commits.is_empty()).then_some(key);
    }

    // ---- Background jobs --------------------------------------------------------------

    /// Runs `work` on a background thread with a copy of the configuration.
    /// Returns false (and does nothing) while another job is running.
    fn run_job<F>(&mut self, title: impl Into<String>, work: F) -> bool
    where
        F: FnOnce(&mut AppConfig, &JobCtx) -> Result<JobOutput> + Send + 'static,
    {
        if self.busy {
            return false;
        }
        let title = title.into();
        // One job at a time across every SaveVault window: they share the repository.
        let Some(job_lock) = crate::instance::try_lock(crate::instance::JOB) else {
            self.set_status(
                format!(
                    "{title}: another SaveVault window is busy. Try again in a moment."
                ),
                true,
            );
            return false;
        };
        // Pick up anything that window saved before working from our copy.
        self.reload_config_if_changed_on_disk();
        self.job_base_retroarch = self
            .config
            .games
            .iter()
            .map(|g| (g.id.clone(), g.retroarch.clone()))
            .collect();
        let mut cfg = self.config.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = JobCtx {
            tx: tx.clone(),
            db: self.db.clone(),
            running: self.running.clone(),
        };
        self.busy = true;
        self.busy_title = title.clone();
        self.rx = Some(rx);
        self.status_message = format!("{title}...");
        self.is_error_status = false;
        self.push_log(LogLevel::Info, "job", format!("{title}..."));

        std::thread::spawn(move || {
            let result = work(&mut cfg, &ctx);
            let _ = tx.send(WorkerEvent::Done {
                title,
                config: Some(Box::new(cfg)),
                result,
            });
        });
        self.job_lock = Some(job_lock);
        true
    }

    /// True for the single SaveVault window that runs automatic work (snapshots after a play
    /// session, scheduled sync). Two SaveVault windows can be open at once; without this both
    /// would react to the same game closing. Ownership moves to a surviving window
    /// when the owner exits.
    fn owns_background(&mut self) -> bool {
        if self.background_lock.is_none() {
            self.background_lock =
                crate::instance::try_lock(crate::instance::BACKGROUND_OWNER);
        }
        self.background_lock.is_some()
    }

    /// Replaces the in-memory config with the file on disk if another window saved it.
    /// Returns true when a reload happened.
    fn reload_config_if_changed_on_disk(&mut self) -> bool {
        let disk_mtime = fs::metadata(&self.config_path)
            .and_then(|m| m.modified())
            .ok();
        if disk_mtime.is_none() || disk_mtime == self.config_mtime {
            return false;
        }
        let Ok(fresh) = load_config(&self.config_path) else {
            return false;
        };
        self.config = fresh;
        self.config_mtime = disk_mtime;
        true
    }

    /// Takes the fields a job may have changed, keeping settings the user may have edited
    /// in the meantime.
    fn merge_job_config(&mut self, mut job: AppConfig) {
        // Settings saved by another window while the job ran win over our older copy.
        self.reload_config_if_changed_on_disk();
        // RetroArch / KBM settings edited during the job (here or in that window) must not be
        // rolled back by the job's stale copy of the game list.
        let base = std::mem::take(&mut self.job_base_retroarch);
        for g in &mut job.games {
            if let Some(current) = self.config.games.iter().find(|c| c.id == g.id)
                && base
                    .get(&g.id)
                    .is_some_and(|before| *before != current.retroarch)
            {
                g.retroarch = current.retroarch.clone();
            }
        }
        self.config.games = job.games;
        self.config.save_state_labels = job.save_state_labels;
        self.config.separate_folder_per_provider = job.separate_folder_per_provider;
        self.config.ignored_game_ids = job.ignored_game_ids;
        if self
            .selected_game_id
            .as_ref()
            .is_none_or(|sel| !self.config.games.iter().any(|g| g.id == sel))
        {
            self.selected_game_id = self.config.games.first().map(|g| g.id.clone());
        }
        self.persist_config();
        self.invalidate_game_caches();
        self.refresh_selected_game_files();
        // Health badges follow the new bookkeeping right away.
        for g in &self.config.games {
            if !g.is_placeholder() && !self.live_states.contains_key(&g.id) {
                self.live_states.insert(g.id.clone(), LiveState::default());
            }
        }
    }

    fn poll_jobs(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.rx.take() else {
            return;
        };
        let mut keep = true;
        loop {
            match rx.try_recv() {
                Ok(WorkerEvent::Log {
                    level,
                    source,
                    message,
                }) => {
                    let clean = crate::config::scrub_credentials_in_text(&message);
                    self.push_log(level, source, clean.clone());
                    self.status_message = clean;
                    self.is_error_status = level == LogLevel::Error;
                }
                Ok(WorkerEvent::Done {
                    title,
                    config,
                    result,
                }) => {
                    self.busy = false;
                    keep = false;
                    if let Some(cfg) = config {
                        self.merge_job_config(*cfg);
                    }
                    // Merged and saved: other windows may work on the repository again.
                    self.job_lock = None;
                    match result {
                        Ok(out) => {
                            self.handle_payload(out.payload);
                            if !out.message.is_empty() {
                                self.set_status(out.message, out.is_error);
                            }
                        }
                        Err(err) => {
                            // A failed database load must not hold back scanning.
                            self.db_checked = true;
                            self.set_status(format!("{title} failed: {err:#}"), true)
                        }
                    }
                    self.refresh_cloud_facts();
                    self.refresh_live_states();
                    self.request_storage_refresh();
                    ctx.request_repaint();
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(120));
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.busy = false;
                    self.job_lock = None;
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.rx = Some(rx);
        }
    }

    fn refresh_cloud_facts(&mut self) {
        let repo = &self.config.local_repo_path;
        self.unpushed = unpushed_commit_count(repo);
        self.cloud_needs_sign_in = !self.config.remote_configured()
            && repo.join(".git").exists()
            && crate::git_ops::has_origin_remote(repo);
    }

    fn refresh_live_states(&mut self) {
        // Cheap (stat only); keeps badges honest right after a job without waiting for the watcher.
        self.live_states = self
            .config
            .games
            .iter()
            .filter(|g| !g.is_placeholder())
            .map(|g| (g.id.clone(), live_state(&self.config, g)))
            .collect();
    }

    pub(super) fn is_tracking_enabled(&self, game: &GameEntry) -> bool {
        game.enabled
            && !game.is_placeholder()
            && self.config.store_state(game.provider) != StoreState::Off
    }

    pub(super) fn request_storage_refresh(&mut self) {
        self.storage_refresh_needed = true;
    }

    fn poll_storage_stats(&mut self, ctx: &egui::Context) {
        if let Some(rx) = self.storage_rx.take() {
            match rx.try_recv() {
                Ok(stats) => {
                    self.storage_stats = stats;
                    self.storage_stats_loaded = true;
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.storage_rx = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if self.storage_rx.is_none() && self.storage_refresh_needed {
            self.storage_refresh_needed = false;
            let (tx, rx) = mpsc::channel();
            self.storage_rx = Some(rx);
            let config = self.config.clone();
            let wake_ctx = ctx.clone();
            let _ = std::thread::Builder::new()
                .name("savevault-storage".into())
                .spawn(move || {
                    let stats = compute_game_storage_stats(&config);
                    if tx.send(stats).is_ok() {
                        wake_ctx.request_repaint();
                    }
                });
        }
    }

    fn poll_snapshot_sizes(&mut self, ctx: &egui::Context) {
        if let Some(rx) = self.snapshot_sizes_rx.take() {
            match rx.try_recv() {
                Ok((key, sizes)) => {
                    if self.commits_loaded_for.as_ref() == Some(&key) {
                        self.snapshot_sizes = sizes;
                        ctx.request_repaint();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.snapshot_sizes_rx = Some(rx);
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if self.snapshot_sizes_rx.is_none()
            && let Some((game_id, profile_id)) = self.snapshot_sizes_needed.take()
        {
            let (tx, rx) = mpsc::channel();
            self.snapshot_sizes_rx = Some(rx);
            let config = self.config.clone();
            let commits = self.commits.clone();
            let wake_ctx = ctx.clone();
            let _ = std::thread::Builder::new()
                .name("savevault-snap-sizes".into())
                .spawn(move || {
                    let sizes = compute_snapshot_sizes(
                        &config,
                        &game_id,
                        &profile_id,
                        &commits,
                    );
                    if tx.send(((game_id, profile_id), sizes)).is_ok() {
                        wake_ctx.request_repaint();
                    }
                });
        }
    }

    pub(super) fn steam_account_display(&self, account: &SteamAccountId) -> String {
        let persona = display_name_of(&self.discovered_steam_accounts, account);
        self.config.format_steam_account(account, persona)
    }

    /// One Activity line per account folder a scan attached, saying whether it starts off.
    fn log_added_account_folders(
        &mut self,
        added: &[crate::detect::AddedAccountFolder],
    ) {
        for folder in added {
            let game = self
                .config
                .games
                .iter()
                .find(|g| g.id == folder.game)
                .map_or_else(|| folder.game.to_string(), |g| g.name.clone());
            let note = match folder.sync {
                AccountSync::On => String::new(),
                AccountSync::Off => " It starts switched off because it is large; turn it on in the game's Folders tab.".to_string(),
            };
            let message = format!(
                "{game}: added the save folder of {} ({}).{note}",
                self.steam_account_display(&folder.account),
                folder.path.display()
            );
            self.push_log(LogLevel::Info, "scan", message);
        }
    }

    fn handle_payload(&mut self, payload: JobPayload) {
        match payload {
            JobPayload::None | JobPayload::Refresh => {}
            JobPayload::Sync(outcome) => {
                for note in &outcome.notes {
                    self.push_log(LogLevel::Info, "sync", note.clone());
                }
                for w in outcome.warnings {
                    if !self.warnings.iter().any(|e| {
                        e.file_path == w.file_path && e.game_name == w.game_name
                    }) {
                        self.warnings.push(w);
                    }
                }
                if !outcome.adopted_from_cloud.is_empty() {
                    self.scan_banner = Some(format!(
                        "{} game(s) from your other PC appeared. Install them here and their saves follow.",
                        outcome.adopted_from_cloud.len()
                    ));
                    self.pending.push(Pending::Scan);
                }
            }
            JobPayload::Scan(summary) => {
                self.discovered_steam_accounts =
                    gather_steam_accounts(&self.config.provider_libraries);
                for (id, det) in &summary.suggestions {
                    self.suggestions.insert(id.clone(), det.clone());
                }
                self.untracked = summary.untracked.clone();
                let mut parts = Vec::new();
                if !summary.added.is_empty() {
                    parts.push(format!("{} new game(s) found", summary.added.len()));
                }
                if !summary.located.is_empty() {
                    parts.push(format!("{} game(s) located", summary.located.len()));
                }
                if !self.suggestions.is_empty() {
                    parts.push(format!(
                        "{} game(s) have a more precise save location available",
                        self.suggestions.len()
                    ));
                }
                if !summary.needs_review.is_empty() {
                    parts.push(format!("{} need a look", summary.needs_review.len()));
                }
                if !self.untracked.is_empty() {
                    parts.push(format!(
                        "{} installed game(s) are not protected yet",
                        self.untracked.len()
                    ));
                }
                if !summary.account_folders_added.is_empty() {
                    parts.push(format!(
                        "{} new Steam account folder(s) added (see Activity)",
                        summary.account_folders_added.len()
                    ));
                    self.log_added_account_folders(&summary.account_folders_added);
                }
                self.scan_banner = if parts.is_empty() {
                    None
                } else {
                    Some(parts.join(" · "))
                };
                // Newly located games get their first snapshot / cloud restore right away.
                let mut ids = summary.located.clone();
                ids.extend(summary.added.iter().cloned());
                let ids: Vec<GameId> = ids
                    .into_iter()
                    .filter(|id| {
                        self.config
                            .games
                            .iter()
                            .any(|g| g.id == id && g.enabled && !g.is_placeholder())
                    })
                    .collect();
                if !ids.is_empty() && self.config.onboarding_done {
                    self.pending.push(Pending::Sync {
                        not_before: Instant::now(),
                        ids,
                        title: "Protecting newly found games".to_string(),
                    });
                }
            }
            JobPayload::Db(db) => {
                self.db_checked = true;
                if db.is_some() {
                    self.db = db;
                }
            }
            JobPayload::RepoEnsure(result, remote_url_opt) => match result {
                RepoEnsureResult::AlreadyExists { remote_url }
                | RepoEnsureResult::CreatedPrivate { remote_url } => {
                    let _ = init_or_open_local_repo(
                        &self.config.local_repo_path,
                        Some(&remote_url),
                    );
                }
                RepoEnsureResult::NeedsPatOrManual { .. } => {
                    if let Some(url) = remote_url_opt {
                        let _ = init_or_open_local_repo(
                            &self.config.local_repo_path,
                            Some(&url),
                        );
                    }
                }
            },
            JobPayload::TokenUser(username) => {
                match &mut self.config.auth {
                    AuthMethod::PersonalAccessToken {
                        github_username, ..
                    }
                    | AuthMethod::ExistingSshKey {
                        github_username, ..
                    }
                    | AuthMethod::NewSshKey {
                        github_username, ..
                    } => *github_username = username,
                }
                self.persist_config();
            }
            JobPayload::Inspect(boxed) => {
                let (inspection, commits_map) = *boxed;
                let first_game = inspection.games.first().cloned();
                self.import_state.ext_selected_game_id =
                    first_game.as_ref().map(|g| g.id.clone());
                self.import_state.ext_selected_commit = None;
                if let Some(fg) = &first_game {
                    self.import_state.ext_target_provider = fg.provider;
                    self.import_state.ext_target_save_dir =
                        PathBuf::from(self.import_state.reinstate_fallback_dir.trim())
                            .join(fg.provider.slug())
                            .join(&fg.game_slug)
                            .display()
                            .to_string();
                }
                self.import_state.ext_inspection = Some(inspection);
                self.import_state.ext_game_commits = commits_map;
            }
            JobPayload::Preview {
                game_id,
                commit,
                preview,
                mod_diff,
            } => {
                if let Some(dialog) = self.trial_dialog.as_mut()
                    && dialog.game_id == game_id
                    && dialog.commit.commit_hash == commit
                {
                    dialog.preview = Some((*preview).clone());
                    dialog.mod_diff = mod_diff.clone();
                }
                if let Some(dialog) = self.restore_dialog.as_mut()
                    && dialog.game_id == game_id
                    && dialog.commit.commit_hash == commit
                {
                    dialog.preview = Some(*preview);
                    dialog.mod_diff = mod_diff;
                }
            }
            JobPayload::Learned { game_id, found } => {
                if let Some(c) = found {
                    self.push_log(
                        LogLevel::Success,
                        "detect",
                        format!(
                            "Learned save location for {game_id}: {} ({})",
                            c.path.display(),
                            c.reason
                        ),
                    );
                    self.alternatives.remove(&game_id);
                    self.pending.push(Pending::Sync {
                        not_before: Instant::now(),
                        ids: vec![game_id],
                        title: "First snapshot".to_string(),
                    });
                }
            }
        }
    }

    fn poll_watcher(&mut self) {
        let Some(rx) = self.watch_rx.take() else {
            return;
        };
        while let Ok(event) = rx.try_recv() {
            match event {
                WatchEvent::LiveStates(states) => self.live_states = states,
                WatchEvent::Session(SessionEvent::Started { game_id }) => {
                    if let Some(name) = self
                        .config
                        .games
                        .iter()
                        .find(|g| g.id == game_id)
                        .map(|g| g.name.clone())
                    {
                        self.push_log(
                            LogLevel::Info,
                            "watch",
                            format!("{name} started."),
                        );
                    }
                    // A RetroArch game with mouse look was started outside SaveVault: bring up
                    // the bridge for this session (it exits again with RetroArch).
                    let wants_bridge = self.config.games.iter().any(|g| {
                        g.id == game_id
                            && g.retroarch.as_ref().is_some_and(|m| m.kbm_enabled)
                    });
                    if wants_bridge {
                        let reg_path =
                            crate::retroarch::kbm_profiles_path_for(&self.config_path);
                        let _ = crate::retroarch::sync_kbm_registry_for_config(
                            &self.config_path,
                            &self.config,
                        );
                        crate::retroarch::ensure_mkb_bridge_running(
                            &reg_path,
                            crate::retroarch::BridgeLifetime::EndsWithThisProcess,
                        );
                    }
                    self.mark_trial_game_ran(&game_id);
                    self.running.insert(game_id);
                }
                WatchEvent::Session(SessionEvent::Ended {
                    game_id,
                    started_at,
                }) => {
                    self.running.remove(&game_id);
                    let Some(game) =
                        self.config.games.iter_mut().find(|g| g.id == game_id)
                    else {
                        continue;
                    };
                    game.sync_state.last_played_at = Some(Utc::now());
                    let game = game.clone();
                    self.push_log(
                        LogLevel::Info,
                        "watch",
                        format!("{} closed.", game.name),
                    );
                    if game.trial.is_some() {
                        // A game in a trial is never snapshotted; its changes are recorded and,
                        // if asked, the saves from before the trial come back.
                        if self.owns_background() {
                            self.pending.push(Pending::Trial {
                                not_before: Instant::now() + POST_SESSION_DELAY,
                                game_id,
                            });
                        }
                        continue;
                    }
                    let unsure = game.is_placeholder()
                        || game.detection.as_ref().is_some_and(|d| {
                            d.source != DetectionSource::Manual
                                && d.confidence < AUTO_ENABLE_CONFIDENCE
                        });
                    let not_before = Instant::now() + POST_SESSION_DELAY;
                    if !self.owns_background() {
                        // Another SaveVault window handles the automatic snapshot.
                    } else if unsure {
                        self.pending.push(Pending::Learn {
                            not_before,
                            game_id,
                            since: started_at,
                        });
                    } else if game.enabled
                        && game
                            .backup_on_exit
                            .unwrap_or(self.config.backup_on_game_exit)
                    {
                        self.pending.push(Pending::Sync {
                            not_before,
                            ids: vec![game_id],
                            title: format!("Snapshot after playing {}", game.name),
                        });
                    }
                }
            }
        }
        self.watch_rx = Some(rx);
    }

    fn pump_pending(&mut self, ctx: &egui::Context) {
        if self.pending.is_empty() {
            return;
        }
        if self.busy {
            return;
        }
        if crate::instance::is_locked(crate::instance::JOB) {
            // Another window is working on the repository; keep the queue and look again soon.
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        }
        let now = Instant::now();
        let ready = self.pending.iter().position(|p| match p {
            Pending::Sync { not_before, .. }
            | Pending::Learn { not_before, .. }
            | Pending::Trial { not_before, .. } => *not_before <= now,
            Pending::Scan => self.db_checked,
            Pending::SettleTrials => true,
        });
        match ready.map(|i| self.pending.remove(i)) {
            Some(Pending::Sync { ids, title, .. }) => {
                self.start_sync(ids, None, title, SyncKind::Automatic)
            }
            Some(Pending::Learn { game_id, since, .. }) => {
                self.start_learn(game_id, since)
            }
            Some(Pending::Scan) => self.start_scan(true),
            Some(Pending::Trial { game_id, .. }) => {
                self.begin_trial_game_closed(game_id)
            }
            Some(Pending::SettleTrials) => self.begin_settle_trials(),
            None => ctx.request_repaint_after(Duration::from_millis(500)),
        }
    }

    fn check_periodic_sync(&mut self) {
        self.check_external_config_reload();
        if self.busy || self.last_periodic_check.elapsed() < Duration::from_secs(10) {
            return;
        }
        self.last_periodic_check = Instant::now();
        if !self.owns_background() {
            return;
        }
        // Schedules apply to local snapshots too; the cloud is only used when enabled.
        let mut probe = self.config.clone();
        probe.sync_enabled = true;
        let due: Vec<GameId> = games_due_periodic(&probe, Utc::now())
            .into_iter()
            .filter(|id| !self.running.contains(id))
            .collect();
        if !due.is_empty() {
            self.start_sync(
                due,
                None,
                "Scheduled check".to_string(),
                SyncKind::Automatic,
            );
        }
    }

    /// Snapshots `ids`. `automatic` passes leave running games for later.
    fn start_sync(
        &mut self,
        ids: Vec<GameId>,
        label: Option<String>,
        title: String,
        kind: SyncKind,
    ) {
        if ids.is_empty() {
            return;
        }
        let remote = self.config.remote_mode();
        self.run_job(title.clone(), move |cfg, ctx| {
            let progress = |level: LogLevel, msg: &str| ctx.log(level, "sync", msg);
            let outcome = sync_games(
                cfg,
                &ids,
                SyncOptions {
                    label: label.as_deref(),
                    remote,
                    progress: Some(&progress),
                    running: if kind == SyncKind::Automatic {
                        ctx.running.clone()
                    } else {
                        BTreeSet::new()
                    },
                    store_pause: if kind == SyncKind::OneGame {
                        StorePause::Ignore
                    } else {
                        StorePause::Respect
                    },
                    ..Default::default()
                },
            )?;
            let mut parts = Vec::new();
            if !outcome.uploaded.is_empty() {
                parts.push(format!("{} saved", outcome.uploaded.len()));
            }
            if !outcome.downloaded.is_empty() {
                parts.push(format!(
                    "{} updated from the cloud",
                    outcome.downloaded.len()
                ));
            }
            if !outcome.unchanged.is_empty() {
                parts.push(format!("{} already up to date", outcome.unchanged.len()));
            }
            if !outcome.conflicts.is_empty() {
                parts.push(format!("{} need your choice", outcome.conflicts.len()));
            }
            let paused = outcome
                .skipped
                .iter()
                .filter(|(_, why)| matches!(why, SkipReason::StoreTurnedOff(_)))
                .count();
            if paused > 0 {
                parts.push(format!("{paused} paused (store turned off)"));
            }
            if parts.is_empty() {
                parts.push("nothing to do".to_string());
            }
            let cloud = if outcome.pushed_to_remote {
                " Cloud copy is up to date.".to_string()
            } else if let Some(err) = &outcome.push_error {
                format!(" Cloud: {err}")
            } else {
                String::new()
            };
            Ok(JobOutput {
                message: format!("{title}: {}.{cloud}", parts.join(", ")),
                is_error: outcome.push_error.is_some() || !outcome.conflicts.is_empty(),
                payload: JobPayload::Sync(outcome),
            })
        });
    }

    fn start_scan(&mut self, quiet: bool) {
        self.run_job("Looking for games", move |cfg, ctx| {
            let scanned = scan_installed_games(
                &cfg.provider_libraries,
                ctx.db.as_deref(),
                cfg.config_roots(),
            );
            let summary = merge_scan_results(cfg, scanned);
            let message =
                if quiet && summary.added.is_empty() && summary.located.is_empty() {
                    String::new()
                } else {
                    format!(
                        "Found {} installed game(s): {} new, {} tracked in total.",
                        summary.installed,
                        summary.added.len(),
                        cfg.games.len()
                    )
                };
            Ok(JobOutput::with(message, JobPayload::Scan(summary)))
        });
    }

    fn scan_libraries_into_config(&mut self) {
        self.start_scan(false);
    }

    fn start_db_load(&mut self) {
        let allow_download = self.config.auto_update_detection_db;
        let started = self.run_job("Loading save location database", move |_, ctx| {
            let dir = default_db_dir();
            let mut refresh_failed = false;
            if allow_download {
                match update_database(&dir, Refresh::WhenStale) {
                    Ok(UpdateOutcome::Updated { games }) => {
                        ctx.log(LogLevel::Success, "detect", format!("Save location database updated ({games} games)."));
                    }
                    Ok(_) => {}
                    Err(err) => {
                        // Offline is normal; the details go to the Activity log, not the status line.
                        ctx.log(LogLevel::Warning, "detect", format!("Save location database not refreshed: {err:#}"));
                        refresh_failed = true;
                    }
                }
            }
            let db = SaveDb::load_from_dir(&dir).ok().flatten().map(Arc::new);
            let note = if refresh_failed && db.is_none() {
                "The save location database downloads when SaveVault can reach the internet; until then it uses its own scan."
            } else {
                ""
            };
            Ok(JobOutput {
                is_error: false,
                message: note.to_string(),
                payload: JobPayload::Db(db),
            })
        });
        if !started && !self.busy {
            // Another window is busy: use the database already on disk instead of waiting.
            self.db = SaveDb::load_from_dir(&default_db_dir())
                .ok()
                .flatten()
                .map(Arc::new);
            self.db_checked = true;
        }
    }

    fn start_db_update(&mut self) {
        self.run_job("Updating save location database", move |_, _| {
            let dir = default_db_dir();
            let outcome = update_database(&dir, Refresh::Now)?;
            let db = SaveDb::load_from_dir(&dir)?.map(Arc::new);
            let message = match outcome {
                UpdateOutcome::Updated { games } => {
                    format!("Save location database updated: {games} games.")
                }
                _ => "Save location database is already current.".to_string(),
            };
            Ok(JobOutput::with(message, JobPayload::Db(db)))
        });
    }

    fn start_learn(&mut self, game_id: GameId, since: SystemTime) {
        self.run_job("Learning where the game saves", move |cfg, _| {
            let Some(game) = cfg.games.iter_mut().find(|g| g.id == game_id) else {
                return Ok(JobOutput::ok(""));
            };
            let pctx = PathContext::for_game(game);
            let found = learn_from_session(game, &pctx, since);
            let message = match &found {
                Some(c) => {
                    game.save_dir = c.path.clone();
                    game.save_dir_template = tokenize_path(&c.path, &pctx);
                    game.sync_selection = SyncSelectionMode::EntireFolder;
                    game.detection = Some(DetectionInfo {
                        source: DetectionSource::PlaySession,
                        confidence: c.score,
                        reason: format!("Learned while you played: {}.", c.reason),
                        database_title: None,
                    });
                    game.enabled = true;
                    format!(
                        "Found where {} keeps its saves. It is now protected.",
                        game.name
                    )
                }
                None => String::new(),
            };
            Ok(JobOutput::with(
                message,
                JobPayload::Learned { game_id, found },
            ))
        });
    }

    fn start_restore_preview(&mut self, game_id: GameId, commit: CommitInfo) {
        let hash = commit.commit_hash.clone();
        self.restore_dialog = Some(RestoreDialog {
            game_id: game_id.clone(),
            commit,
            preview: None,
            mod_diff: ModDiff::default(),
        });
        self.spawn_preview_job(game_id, hash);
    }

    /// Compares snapshot `hash` with the live files; the result fills whichever dialog asked.
    fn spawn_preview_job(&mut self, game_id: GameId, hash: String) {
        self.run_job("Comparing snapshot", move |cfg, _| {
            let preview = preview_restore(cfg, &game_id, &Revision::new(&hash))?;
            let game = cfg.games.iter().find(|g| g.id == game_id);
            let current = game.and_then(|g| scan_mod_fingerprint(&g.mod_sources));
            let mod_diff = if preview.snapshot_mods.is_some() || current.is_some() {
                diff_fingerprints(preview.snapshot_mods.as_ref(), current.as_ref())
            } else {
                ModDiff::default()
            };
            Ok(JobOutput::with(
                "",
                JobPayload::Preview {
                    game_id,
                    commit: hash,
                    preview: Box::new(preview),
                    mod_diff,
                },
            ))
        });
    }

    fn start_rollback(&mut self, game_id: GameId, commit_hash: String) {
        let short = commit_hash[..commit_hash.len().min(7)].to_string();
        let remote = self.config.remote_mode();
        self.run_job(format!("Restoring snapshot {short}"), move |cfg, _| {
            let count = rollback_game_to_commit(cfg, &game_id, &Revision::new(&commit_hash), remote)?;
            Ok(JobOutput::with(
                format!("Restored {count} file(s). Your previous files are kept under Safety backups."),
                JobPayload::Refresh,
            ))
        });
    }

    fn start_resolve_conflict(&mut self, game_id: GameId, use_cloud: bool) {
        let remote = self.config.remote_mode();
        self.run_job("Resolving save conflict", move |cfg, _| {
            if use_cloud {
                let n = resolve_conflict_use_cloud(cfg, &game_id, remote)?;
                Ok(JobOutput::with(
                    format!("Now using the cloud saves ({n} file(s)). This PC's version is kept under Safety backups."),
                    JobPayload::Refresh,
                ))
            } else {
                resolve_conflict_keep_local(cfg, &game_id, remote)?;
                Ok(JobOutput::with(
                    "Kept this PC's saves. The other version stays in the timeline.",
                    JobPayload::Refresh,
                ))
            }
        });
    }

    fn start_switch_profile(&mut self, game_id: GameId, profile_id: String) {
        if self.running.contains(&game_id) {
            self.set_status("Close the game before switching profiles.", true);
            return;
        }
        let remote = self.config.remote_mode();
        self.run_job("Switching profile", move |cfg, _| {
            let n = switch_profile(cfg, &game_id, &profile_id, remote)?;
            let name = cfg
                .games
                .iter()
                .find(|g| g.id == game_id)
                .map(|g| g.profile_name(&profile_id))
                .unwrap_or_default();
            Ok(JobOutput::with(
                format!("Now playing as \"{name}\" ({n} file(s) put in place)."),
                JobPayload::Refresh,
            ))
        });
    }

    fn start_create_profile(&mut self, game_id: GameId) {
        let draft = std::mem::take(&mut self.new_profile);
        let start = match (&draft.from_commit, draft.copy_current) {
            (Some((profile, commit)), _) => ProfileStart::FromSnapshot {
                profile: profile.clone(),
                commit: commit.clone(),
            },
            (None, true) => ProfileStart::CopyOfCurrent,
            (None, false) => ProfileStart::Empty,
        };
        if draft.switch_after && self.running.contains(&game_id) {
            self.set_status("Close the game before switching profiles.", true);
            self.new_profile = draft;
            return;
        }
        let remote = self.config.remote_mode();
        self.run_job("Creating profile", move |cfg, _| {
            let id = create_profile(cfg, &game_id, &draft.name, &draft.note, start)?;
            if draft.switch_after {
                switch_profile(cfg, &game_id, &id, remote)?;
            }
            Ok(JobOutput::with(
                format!("Profile \"{}\" created.", draft.name.trim()),
                JobPayload::Refresh,
            ))
        });
    }

    fn start_delete_profile(&mut self, game_id: GameId, profile_id: String) {
        self.run_job("Deleting profile", move |cfg, _| {
            delete_profile(cfg, &game_id, &profile_id)?;
            Ok(JobOutput::with("Profile deleted.", JobPayload::Refresh))
        });
    }

    fn start_undo_from_safety(&mut self, game_id: GameId, zip: PathBuf) {
        if self.running.contains(&game_id) {
            self.set_status("Close the game first.", true);
            return;
        }
        self.run_job("Putting safety backup back", move |cfg, _| {
            let game = cfg
                .games
                .iter()
                .find(|g| g.id == game_id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Game not found"))?;
            crate::trial::ensure_not_in_trial(&game)?;
            create_safety_backup(cfg, &game, "before undo")?;
            let n = restore_roots_zip(&zip, &game.active_roots())?;
            crate::registry::apply_to_registry(&game)?;
            Ok(JobOutput::with(
                format!("Put back {n} file(s) from the safety backup."),
                JobPayload::Refresh,
            ))
        });
    }

    fn start_export_zip(&mut self, game_id: GameId, dst: PathBuf) {
        self.run_job("Exporting saves", move |cfg, _| {
            let game = cfg
                .games
                .iter()
                .find(|g| g.id == game_id)
                .ok_or_else(|| anyhow::anyhow!("Game not found"))?;
            let info = BackupInfo {
                game_id: game.id.clone(),
                game_name: game.name.clone(),
                profile: game.active_profile.clone(),
                created_at: Utc::now(),
                reason: "export".to_string(),
                machine: cfg.machine_name.clone(),
                roots: Vec::new(),
            };
            let n = write_roots_zip(
                &dst,
                &game.active_roots(),
                &game.exclude_globs,
                &cfg.global_exclude_globs,
                &info,
            )?;
            Ok(JobOutput::ok(format!(
                "Exported {n} file(s) to {}.",
                dst.display()
            )))
        });
    }

    fn confirm_remove_game(
        &mut self,
        game_id: GameId,
        snapshot_folder: SnapshotFolder,
    ) {
        self.pending_remove_game_id = None;
        let remote = self.config.remote_mode();
        self.run_job("Removing game", move |cfg, _| {
            let outcome = remove_game_entry(cfg, &game_id, snapshot_folder, remote)?;
            if !cfg.ignored_game_ids.contains(&game_id) {
                cfg.ignored_game_ids.push(game_id.clone());
            }
            let message = if outcome.removed_from_git {
                format!(
                    "Removed '{}' and its snapshots folder '{}'. Your save files on disk were not touched.",
                    outcome.game_name,
                    outcome.repo_subpath.display()
                )
            } else {
                format!(
                    "Removed '{}' from the list (its snapshots are kept).",
                    outcome.game_name
                )
            };
            Ok(JobOutput {
                is_error: outcome.push_error.is_some(),
                message,
                payload: JobPayload::Refresh,
            })
        });
    }

    fn start_delete_snapshot(
        &mut self,
        game_id: GameId,
        profile_id: String,
        commit_hash: String,
    ) {
        let short = commit_hash[..commit_hash.len().min(7)].to_string();
        let remote = self.config.remote_mode();
        self.run_job(format!("Deleting snapshot {short}"), move |cfg, _| {
            let outcome = delete_snapshot(cfg, &game_id, &profile_id, &Revision::new(&commit_hash), remote)?;
            let cloud = match (outcome.uploaded, &outcome.upload_error) {
                (Some(true), _) => " Cloud copy updated.".to_string(),
                (Some(false), Some(err)) => format!(" Cloud upload failed ({err}); it will retry on next sync."),
                _ => String::new(),
            };
            let message = format!(
                "Deleted snapshot {short} ({} remain; repo {} -> {}). Your save files on disk were not touched.{cloud}",
                outcome.remaining_snapshots,
                human_bytes(outcome.repository_bytes_before),
                human_bytes(outcome.repository_bytes_after),
            );
            Ok(JobOutput {
                is_error: outcome.upload_error.is_some(),
                message,
                payload: JobPayload::Refresh,
            })
        });
    }

    fn start_purge_game(&mut self, game_id: GameId, tracking: GameTracking) {
        self.pending_remove_game_id = None;
        self.purge_game_dialog = None;
        let remote = self.config.remote_mode();
        self.run_job("Deleting all game backups", move |cfg, _| {
            let outcome = purge_game_backups(cfg, &game_id, tracking, remote)?;
            let cloud = match (outcome.uploaded, &outcome.upload_error) {
                (Some(true), _) => " Cloud copy updated.".to_string(),
                (Some(false), Some(err)) => format!(" Cloud upload failed ({err}); it will retry on next sync."),
                _ => String::new(),
            };
            let removed_note = if outcome.removed_from_config {
                " Game removed from tracking."
            } else {
                ""
            };
            let message = format!(
                "Deleted all backups for '{}' ({} safety zip(s), {} trial log(s); repo {} -> {}).{removed_note} Your save files on disk were not touched.{cloud}",
                outcome.game_name,
                outcome.safety_backups_deleted,
                outcome.trials_deleted,
                human_bytes(outcome.repository_bytes_before),
                human_bytes(outcome.repository_bytes_after),
            );
            Ok(JobOutput {
                is_error: outcome.upload_error.is_some(),
                message,
                payload: JobPayload::Refresh,
            })
        });
    }

    /// Folds snapshots older than `keep_days` (labelled ones are kept) after a full safety copy.
    fn start_compact_history(&mut self, keep_days: u32) {
        let remote = self.config.remote_mode();
        self.run_job("Compacting snapshot history", move |cfg, _| {
            let message = match crate::sync_engine::compact_snapshot_history(cfg, keep_days, remote)? {
                None => format!("Nothing to compact: no unlabelled snapshots are older than {keep_days} days."),
                Some(s) => {
                    let cloud = match (s.uploaded, &s.upload_error) {
                        (Some(true), _) => " The cloud copy was replaced; other PCs follow on their next sync.".to_string(),
                        (Some(false), Some(err)) => format!(" Uploading failed ({err}); it will be retried on the next sync."),
                        _ => String::new(),
                    };
                    format!(
                        "Folded {} old snapshot(s); {} remain. Repository: {} -> {}. A full copy of the old history is in {} (delete it to free the space).{cloud}",
                        s.removed_snapshots,
                        s.kept_snapshots,
                        human_bytes(s.repository_bytes_before),
                        human_bytes(s.repository_bytes_after),
                        s.backup_file.display()
                    )
                }
            };
            Ok(JobOutput::with(message, JobPayload::Refresh))
        });
    }

    /// Lists the games in the chosen Ludusavi backup folder and pairs each with a tracked game.
    fn refresh_ludusavi_folder(&mut self) {
        self.ludusavi_games.clear();
        self.ludusavi_error = None;
        let Some(folder) = self.ludusavi_folder.clone() else {
            return;
        };
        match crate::ludusavi_import::list_games(&folder) {
            Ok(found) => {
                for game in found {
                    let wanted = crate::detect::db::title_key_variants(&game.name);
                    let tracked = self
                        .config
                        .games
                        .iter()
                        .find(|g| {
                            !g.is_placeholder()
                                && crate::detect::db::title_key_variants(&g.name)
                                    .iter()
                                    .any(|k| wanted.contains(k))
                        })
                        .map(|g| g.id.clone());
                    self.ludusavi_games.push((game, tracked));
                }
                if self.ludusavi_games.is_empty() {
                    self.ludusavi_error =
                        Some("No Ludusavi backups in that folder (it should contain one folder per game with a mapping.yaml).".to_string());
                }
            }
            Err(err) => self.ludusavi_error = Some(format!("{err:#}")),
        }
    }

    /// Lays a Ludusavi backup over a tracked game's saves (after a safety zip) and snapshots it.
    fn start_ludusavi_import(&mut self, backup_dir: PathBuf, game_id: GameId) {
        if self.running.contains(&game_id) {
            self.set_status("That game is running. Close it first, or it will overwrite the imported saves.", true);
            return;
        }
        let remote = self.config.remote_mode();
        self.run_job("Importing from Ludusavi", move |cfg, ctx| {
            let outcome = crate::ludusavi_import::import_into_game(cfg, &backup_dir, &game_id)?;
            let progress = |level: LogLevel, msg: &str| ctx.log(level, "import", msg);
            let synced = sync_games(
                cfg,
                std::slice::from_ref(&game_id),
                SyncOptions {
                    label: Some("Imported from Ludusavi"),
                    remote,
                    progress: Some(&progress),
                    ..Default::default()
                },
            )?;
            let left_out = if outcome.unmatched.is_empty() {
                String::new()
            } else {
                format!(" {} file(s) fit none of this game's folders and were left out.", outcome.unmatched.len())
            };
            Ok(JobOutput::with(
                format!(
                    "Imported {} file(s) from Ludusavi. The previous files are in the safety backups.{left_out}",
                    outcome.restored
                ),
                JobPayload::Sync(synced),
            ))
        });
    }

    fn start_pull_from_remote(&mut self) {
        self.run_job("Checking the cloud", move |cfg, _| {
            let added = pull_cloud_catalog(cfg)?;
            Ok(JobOutput::with(
                if added.is_empty() {
                    "Cloud checked. No games from other PCs are missing here."
                        .to_string()
                } else {
                    format!(
                        "{} game(s) saved on another PC were added to your list.",
                        added.len()
                    )
                },
                JobPayload::Refresh,
            ))
        });
    }

    fn start_reinstate(&mut self, source: Option<String>, fallback_dir: PathBuf) {
        self.run_job("Restoring everything from the repository", move |cfg, _| {
            let src_opt = source.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let out = reinstate_full_structure(cfg, src_opt, &fallback_dir)?;
            Ok(JobOutput::with(
                format!(
                    "Re-instated {} game(s), restored {} file(s), and imported {} save label(s).",
                    out.games_reinstated, out.files_restored, out.labels_restored
                ),
                JobPayload::Refresh,
            ))
        });
    }

    fn start_inspect_external(&mut self, source: String) {
        self.run_job("Inspecting shared repository", move |cfg, _| {
            let cache_dir =
                crate::config::default_data_dir().join("external_repo_cache");
            let repo_path = prepare_external_repo(&source, &cache_dir, &cfg.auth)?;
            let inspection = inspect_repository(&repo_path)?;
            let mut commits_map = HashMap::new();
            for g in &inspection.games {
                let mut list =
                    list_commits_for_path(&repo_path, Path::new(&g.repo_subpath))
                        .unwrap_or_default();
                for c in &mut list {
                    if c.label.is_none() {
                        c.label = inspection
                            .labels
                            .iter()
                            .find(|l| {
                                l.game_id == g.id
                                    && (l.commit_hash == c.commit_hash
                                        || c.commit_hash.starts_with(&l.commit_hash))
                            })
                            .map(|l| l.label.clone());
                    }
                }
                commits_map.insert(g.id.clone(), list);
            }
            let count = inspection.games.len();
            Ok(JobOutput::with(
                format!("Inspected shared repository: found {count} game(s)."),
                JobPayload::Inspect(Box::new((inspection, commits_map))),
            ))
        });
    }

    fn start_external_import(
        &mut self,
        ext_repo_path: PathBuf,
        req: ExternalImportRequest,
    ) {
        let title = format!("Import {} from shared repo", req.source_game.name);
        let remote = self.config.remote_mode();
        self.run_job(title.clone(), move |cfg, _| {
            let out =
                import_game_from_external_repo(cfg, &ext_repo_path, &req, remote)?;
            Ok(JobOutput::with(
                format!("{title}: done."),
                JobPayload::Sync(out),
            ))
        });
    }

    fn start_external_import_all(
        &mut self,
        ext_repo_path: PathBuf,
        inspection: RepoInspection,
    ) {
        let fallback_root =
            PathBuf::from(self.import_state.reinstate_fallback_dir.trim());
        let remote = self.config.remote_mode();
        self.run_job(
            "Importing all games from shared repository",
            move |cfg, _| {
                let mut imported = 0usize;
                for entry in inspection.games {
                    let target_dir = cfg
                        .games
                        .iter()
                        .find(|g| g.id == entry.id && !g.is_placeholder())
                        .map(|g| g.save_dir.clone())
                        .unwrap_or_else(|| {
                            fallback_root
                                .join(entry.provider.slug())
                                .join(&entry.game_slug)
                        });
                    let req = ExternalImportRequest {
                        target_provider: entry.provider,
                        target_save_dir: target_dir,
                        custom_label: entry.active_save_label.clone(),
                        source_game: entry,
                        commit_hash: None,
                    };
                    import_game_from_external_repo(cfg, &ext_repo_path, &req, remote)?;
                    imported += 1;
                }
                Ok(JobOutput::with(
                    format!("Imported {imported} game(s) from the shared repository."),
                    JobPayload::Refresh,
                ))
            },
        );
    }

    fn start_online_import(&mut self, req: OnlineSaveImportRequest) {
        let title = format!("Import save for {}", req.game_name);
        let remote = self.config.remote_mode();
        self.run_job(title.clone(), move |cfg, _| {
            let out = import_online_save(cfg, &req, remote)?;
            Ok(JobOutput::with(
                format!("{title}: done."),
                JobPayload::Sync(out),
            ))
        });
    }

    fn start_verify_token(&mut self, token: Secret) {
        self.run_job("Verifying GitHub token", move |_, _| {
            let user = verify_github_token(token.expose())?;
            Ok(JobOutput::with(
                format!("Token verified for GitHub user '{user}'."),
                JobPayload::TokenUser(user),
            ))
        });
    }

    fn start_upload_ssh_key(&mut self, token: Secret, pub_key: String) {
        self.run_job("Uploading SSH key to GitHub", move |_, _| {
            upload_ssh_public_key_to_github(token.expose(), "SaveVault", &pub_key)?;
            Ok(JobOutput::ok("Uploaded SSH public key to GitHub."))
        });
    }

    fn start_ensure_repo(&mut self) {
        self.settings_highlight = None;
        if let Some(custom) = self.config.custom_remote().map(str::to_string) {
            self.run_job("Testing the custom remote", move |cfg, _| {
                init_or_open_local_repo(&cfg.local_repo_path, Some(&custom))?;
                crate::git_ops::fetch_remote_with_url(
                    &cfg.local_repo_path,
                    &cfg.auth,
                    Some(&custom),
                )?;
                Ok(JobOutput::ok(format!(
                    "Connected to {}.",
                    crate::config::redact_url_credentials(&custom)
                )))
            });
            return;
        }
        let owner = self.config.auth.github_username().to_string();
        let repo_name = self.config.repo_name.clone();
        self.run_job(
            format!("Checking GitHub repository '{repo_name}'"),
            move |cfg, _| {
                let remote_url_opt = remote_url_for_auth(&owner, &repo_name, &cfg.auth);
                let res = ensure_remote_repo_exists(
                    &owner,
                    &repo_name,
                    cfg.auth.pat_token(),
                    &cfg.auth,
                )?;
                let (message, is_error) = match &res {
                    RepoEnsureResult::AlreadyExists { remote_url } => {
                        (format!("Connected. Repository found: {remote_url}"), false)
                    }
                    RepoEnsureResult::CreatedPrivate { remote_url } => (
                        format!("Created private GitHub repository: {remote_url}"),
                        false,
                    ),
                    RepoEnsureResult::NeedsPatOrManual { message, .. } => {
                        (message.clone(), true)
                    }
                };
                Ok(JobOutput {
                    message,
                    is_error,
                    payload: JobPayload::RepoEnsure(res, remote_url_opt),
                })
            },
        );
    }

    // ---- Chrome ------------------------------------------------------------------------

    /// Re-reads the desktop's light/dark preference every 10 s while the theme follows the
    /// system, so switching the desktop's theme carries over without a restart.
    fn refresh_desktop_theme(&mut self) {
        if self.config.theme_mode.is_some()
            || self.desktop_theme_read.elapsed() < Duration::from_secs(10)
        {
            return;
        }
        self.desktop_theme = theme::read_desktop_theme();
        self.desktop_theme_read = Instant::now();
    }

    /// The tab buttons in a strip that scrolls sideways (mouse wheel too) when it is wider than
    /// `width`. A tab chosen elsewhere (e.g. "Fix in Settings") is scrolled into view.
    fn render_tab_strip(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        width: f32,
    ) {
        horizontal_scroll_strip(ui, "top_bar_tabs", width, true, |ui| {
            self.render_tab_buttons(ui, pal);
        });
    }

    fn render_tab_buttons(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let attention = self
            .config
            .games
            .iter()
            .filter(|g| {
                matches!(
                    self.health_of(g),
                    GameHealth::Conflict | GameHealth::NeedsReview
                )
            })
            .count();
        let games_label = if attention > 0 {
            format!("Games ({attention} need you)")
        } else {
            "Games".to_string()
        };
        for (tab, label) in [
            (AppTab::Games, games_label.as_str()),
            (AppTab::Import, "Import & Restore"),
            (AppTab::SaveEditor, "Save Editor"),
            (AppTab::Logs, "Activity"),
            (AppTab::Settings, "Settings"),
        ] {
            let active = self.active_tab == tab;
            let text = egui::RichText::new(label).strong().color(if active {
                pal.accent_text
            } else {
                pal.text_2
            });
            let btn = egui::Button::new(text)
                .fill(if active {
                    pal.accent_soft
                } else {
                    egui::Color32::TRANSPARENT
                })
                .stroke(egui::Stroke::new(
                    1.0,
                    if active {
                        pal.accent_border
                    } else {
                        egui::Color32::TRANSPARENT
                    },
                ))
                .corner_radius(egui::CornerRadius::same(4));
            let response = ui.add(btn);
            if active && self.tab_in_view != Some(tab) {
                response.scroll_to_me(None);
                self.tab_in_view = Some(tab);
            }
            if response.clicked() {
                self.active_tab = tab;
                if tab != AppTab::Settings {
                    self.settings_highlight = None;
                    self.scroll_to_settings_highlight = false;
                }
            }
        }
    }

    /// "Back up everything", and the running job's title and spinner (laid out right to left).
    fn render_top_bar_actions(
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        busy: bool,
        busy_title: &str,
        can_backup: bool,
        backup_clicked: &mut bool,
    ) {
        if accent_button(ui, pal, !busy && can_backup, "Back up everything")
            .on_hover_text(
                "Snapshot every tracked game now (only what changed is stored)",
            )
            .clicked()
        {
            *backup_clicked = true;
        }
        if busy {
            let text = egui::RichText::new(busy_title)
                .small()
                .color(pal.accent_text);
            let galley_w = egui::WidgetText::from(text.clone())
                .into_galley(
                    ui,
                    Some(egui::TextWrapMode::Extend),
                    f32::INFINITY,
                    egui::TextStyle::Small,
                )
                .size()
                .x;
            let max_w = ui.available_width().clamp(0.0, 180.0);
            if galley_w > max_w {
                ui.add_sized([max_w, 18.0], egui::Label::new(text).truncate())
                    .on_hover_text(busy_title);
            } else {
                ui.label(text);
            }
            ui.spinner();
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        glass_frame_3(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let protectable: Vec<GameId> = self
                .config
                .games
                .iter()
                .filter(|g| g.enabled && !g.is_placeholder())
                .filter(|g| self.config.store_state(g.provider) == StoreState::On)
                .map(|g| g.id.clone())
                .collect();
            let busy = self.busy;
            let busy_title = self.busy_title.clone();
            let mut backup_clicked = false;
            ui.horizontal(|ui| {
                paint_logo_mark(ui, pal);
                ui.label(egui::RichText::new(APP_NAME).strong().size(16.0).color(pal.text_1));
                ui.separator();
                // The tabs scroll sideways when the window is narrow; the actions stay pinned
                // to the top right.
                egui::Sides::new().shrink_left().height(30.0).show(
                    ui,
                    |ui| {
                        self.render_tab_strip(ui, pal, ui.available_width());
                    },
                    |ui| {
                        Self::render_top_bar_actions(
                            ui,
                            pal,
                            busy,
                            &busy_title,
                            !protectable.is_empty(),
                            &mut backup_clicked,
                        );
                    },
                );
            });
            if backup_clicked {
                self.start_sync(protectable, None, "Back up everything".to_string(), SyncKind::Bulk);
            }

            ui.add_space(4.0);
            let (cloud_text, cloud_on) = if self.cloud_needs_sign_in {
                ("CLOUD: SIGN-IN NEEDED".to_string(), false)
            } else if !self.config.remote_configured() {
                ("ON THIS PC ONLY".to_string(), false)
            } else if !self.config.sync_enabled {
                ("CLOUD: PAUSED".to_string(), false)
            } else if self.unpushed > 0 {
                (format!("CLOUD: {} TO UPLOAD", self.unpushed), true)
            } else {
                ("CLOUD: IN SYNC".to_string(), true)
            };
            let protected = self
                .config
                .games
                .iter()
                .filter(|g| matches!(self.health_of(g), GameHealth::Protected))
                .count();
            let enabled_count = self.config.games.iter().filter(|g| g.enabled).count();
            let playing_count = self.running.len();
            let cloud_needs_sign_in = self.cloud_needs_sign_in;
            let mut open_cloud_settings = false;
            let render_status_badges = |ui: &mut egui::Ui, open_cloud_settings: &mut bool| {
                render_badge(
                    ui,
                    pal,
                    &cloud_text,
                    if cloud_on { BadgeStyle::Accent } else { BadgeStyle::Subtle },
                );
                if cloud_needs_sign_in
                    && ui
                        .small_button("Fix in Settings")
                        .on_hover_text("Your snapshots have a cloud repository, but SaveVault has no working sign-in for it. Snapshots are kept on this PC until that is fixed.")
                        .clicked()
                {
                    *open_cloud_settings = true;
                }
                render_badge(
                    ui,
                    pal,
                    &format!("{protected}/{enabled_count} PROTECTED"),
                    BadgeStyle::Subtle,
                );
                if playing_count > 0 {
                    render_badge(ui, pal, &format!("{playing_count} PLAYING"), BadgeStyle::Accent);
                }
            };

            let status_color = if self.is_error_status { pal.error_fg } else { pal.ok_fg };
            let row_w = ui.available_width();
            if row_w >= 500.0 {
                ui.horizontal(|ui| {
                    ui.set_width(row_w);
                    let max_badges_w = (row_w - 170.0).max(120.0);
                    horizontal_scroll_strip(ui, "top_bar_status_badges", max_badges_w, true, |ui| {
                        render_status_badges(ui, &mut open_cloud_settings);
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(&self.status_message).small().color(status_color))
                                .truncate(),
                        )
                        .on_hover_text(&self.status_message);
                    });
                });
            } else {
                horizontal_scroll_strip(ui, "top_bar_status_badges", row_w, true, |ui| {
                    render_status_badges(ui, &mut open_cloud_settings);
                });
                ui.horizontal(|ui| {
                    ui.set_width(row_w);
                    ui.add(
                        egui::Label::new(egui::RichText::new(&self.status_message).small().color(status_color))
                            .truncate(),
                    )
                    .on_hover_text(&self.status_message);
                });
            }
            if open_cloud_settings {
                self.active_tab = AppTab::Settings;
                self.settings_highlight = Some(SettingsHighlight::CloudSignIn);
                self.scroll_to_settings_highlight = true;
            }
        });
    }

    fn render_warnings_banner(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        if !self.shared_folders.is_empty() {
            egui::Frame::new()
                .fill(pal.accent_soft)
                .stroke(egui::Stroke::new(1.0, pal.warn_fg))
                .corner_radius(egui::CornerRadius::same(5))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.colored_label(
                        pal.warn_fg,
                        format!("Games sharing a save folder ({})", self.shared_folders.len()),
                    );
                    ui.label(
                        egui::RichText::new(
                            "These folders are tracked as a whole by more than one game, so restoring one game would roll the others back too. Open each game's Folders tab and limit it to its own files.",
                        )
                        .small(),
                    );
                    for shared in &self.shared_folders {
                        ui.label(
                            egui::RichText::new(format!("- {}: {}", shared.folder.display(), shared.games.join(", ")))
                                .small(),
                        );
                    }
                });
            ui.add_space(6.0);
        }
        if self.warnings.is_empty() {
            return;
        }
        egui::Frame::new()
            .fill(pal.accent_soft)
            .stroke(egui::Stroke::new(1.0, pal.warn_fg))
            .corner_radius(egui::CornerRadius::same(5))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let mut dismiss_warnings = false;
                let mut open_settings = false;
                let warn_count = self.warnings.len();
                split_header_row(
                    ui,
                    "warnings_banner_header",
                    28.0,
                    420.0,
                    true,
                    |ui| {
                        ui.colored_label(
                            pal.warn_fg,
                            format!("Files that need a look ({warn_count})"),
                        );
                    },
                    |ui| {
                        if ui.button("Dismiss").clicked() {
                            dismiss_warnings = true;
                        }
                        if ui.button("Splitting settings").clicked() {
                            open_settings = true;
                        }
                    },
                );
                if dismiss_warnings {
                    self.warnings.clear();
                }
                if open_settings {
                    self.active_tab = AppTab::Settings;
                }
                for w in &self.warnings {
                    ui.label(
                        egui::RichText::new(format!(
                            "- [{} / {}] {}",
                            w.provider.display_name(),
                            w.game_name,
                            w.message
                        ))
                        .small(),
                    );
                }
            });
        ui.add_space(6.0);
    }

    fn render_remove_game_prompt(&mut self, ctx: &egui::Context, pal: &JizihubPalette) {
        let Some(target_id) = self.pending_remove_game_id.clone() else {
            return;
        };
        let Some(game) = self
            .config
            .games
            .iter()
            .find(|g| g.id == target_id)
            .cloned()
        else {
            self.pending_remove_game_id = None;
            return;
        };
        let subpath = repo_subpath_for_game(&game, self.config.repo_layout());
        let in_trial = game.trial.is_some();

        enum RemoveChoice {
            KeepBackups,
            PurgeAll,
            Cancel,
        }
        let mut choice: Option<RemoveChoice> = None;
        egui::Window::new("Remove Game")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.strong(format!("Stop tracking {}?", game.name));
                ui.add_space(6.0);
                ui.label("Your save files on disk are never deleted by this.");
                ui.label(
                    egui::RichText::new(format!("Snapshots folder: {}", subpath.display()))
                        .monospace()
                        .small()
                        .color(pal.text_3),
                );
                ui.add_space(4.0);
                ui.small(
                    egui::RichText::new(
                        "Deleting all backups permanently erases this game's full git history (all profiles), safety backup zips, and trial logs locally and in the cloud.",
                    )
                    .color(pal.warn_fg),
                );
                if in_trial {
                    ui.colored_label(pal.warn_fg, "End the active temporary trial first before deleting backups.");
                }
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    if outline_orange_button(ui, pal, !self.busy, "Stop tracking, keep backups").clicked() {
                        choice = Some(RemoveChoice::KeepBackups);
                    }
                    if danger_button(
                        ui,
                        pal,
                        !self.busy && !in_trial,
                        "Stop tracking & delete all backups",
                    )
                    .clicked()
                    {
                        choice = Some(RemoveChoice::PurgeAll);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(RemoveChoice::Cancel);
                    }
                });
            });

        match choice {
            Some(RemoveChoice::KeepBackups) => {
                self.confirm_remove_game(target_id, SnapshotFolder::Keep)
            }
            Some(RemoveChoice::PurgeAll) => {
                self.start_purge_game(target_id, GameTracking::RemoveGame)
            }
            Some(RemoveChoice::Cancel) => self.pending_remove_game_id = None,
            None => {}
        }
    }

    fn render_delete_snapshot_dialog(
        &mut self,
        ctx: &egui::Context,
        pal: &JizihubPalette,
    ) {
        let Some(dialog) = self.delete_snapshot_dialog.as_ref() else {
            return;
        };
        let game_name = self
            .config
            .games
            .iter()
            .find(|g| g.id == dialog.game_id)
            .map(|g| g.name.clone())
            .unwrap_or_default();
        let in_trial = self
            .config
            .games
            .iter()
            .find(|g| g.id == dialog.game_id)
            .is_some_and(|g| g.trial.is_some());
        let mut confirm = false;
        let mut cancel = false;

        egui::Window::new("Delete snapshot permanently")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.strong(format!("Delete this snapshot of {game_name}?"));
                ui.small(
                    egui::RichText::new(format!("Profile: {} · {}", dialog.profile_name, dialog.commit.short_hash))
                        .color(pal.text_3),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} ({})",
                            dialog.commit.timestamp,
                            relative_time(dialog.commit.unix_time)
                        ))
                        .color(pal.text_2),
                    );
                    if let Some(lbl) = &dialog.commit.label {
                        render_badge(ui, pal, lbl, BadgeStyle::Accent);
                    }
                    if let Some(m) = &dialog.commit.machine {
                        render_badge(ui, pal, m, BadgeStyle::Subtle);
                    }
                });
                ui.add_space(6.0);
                if dialog.is_only {
                    ui.colored_label(
                        pal.warn_fg,
                        "This is the only snapshot for this profile. Deleting it leaves no backups until you take a new snapshot.",
                    );
                } else if dialog.is_latest {
                    ui.colored_label(
                        pal.warn_fg,
                        "This is the latest snapshot. Your live save files on disk will stay intact and show as \"New progress\".",
                    );
                }
                ui.label(
                    egui::RichText::new(
                        "This snapshot will be permanently purged from SaveVault history (and from the cloud if enabled) and cannot be undone.",
                    )
                    .color(pal.warn_fg),
                );
                ui.small(
                    egui::RichText::new("Your live save files on disk are never touched.")
                        .color(pal.text_3),
                );
                if in_trial {
                    ui.colored_label(pal.warn_fg, "End the active temporary trial first.");
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if danger_button(ui, pal, !self.busy && !in_trial, "Delete permanently").clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });

        if confirm {
            if let Some(d) = self.delete_snapshot_dialog.take() {
                self.start_delete_snapshot(
                    d.game_id,
                    d.profile_id,
                    d.commit.commit_hash,
                );
            }
        } else if cancel {
            self.delete_snapshot_dialog = None;
        }
    }

    fn render_purge_game_dialog(&mut self, ctx: &egui::Context, pal: &JizihubPalette) {
        let Some(target_id) = self.purge_game_dialog.clone() else {
            return;
        };
        let Some(game) = self
            .config
            .games
            .iter()
            .find(|g| g.id == target_id)
            .cloned()
        else {
            self.purge_game_dialog = None;
            return;
        };
        let subpath = repo_subpath_for_game(&game, self.config.repo_layout());
        let safety_count = list_safety_backups(&self.config, &game).len();
        let trial_count = game.trial_history.len();
        let in_trial = game.trial.is_some();

        enum PurgeChoice {
            KeepTracked,
            RemoveGame,
            Cancel,
        }
        let mut choice: Option<PurgeChoice> = None;

        egui::Window::new("Delete all backups for game")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(540.0);
                ui.strong(format!(
                    "Permanently delete all SaveVault backups for {} ({})?",
                    game.name,
                    game.provider.display_name()
                ));
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(format!(
                        "Repository folder: {} · {} safety backup zip(s) · {} trial log(s)",
                        subpath.display(),
                        safety_count,
                        trial_count
                    ))
                    .monospace()
                    .small()
                    .color(pal.text_3),
                );
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "This permanently erases every snapshot and the full git history across all profiles, all safety backup zips, and all trial logs — locally and in the cloud if enabled. It cannot be undone.",
                    )
                    .color(pal.warn_fg),
                );
                ui.small(
                    egui::RichText::new(
                        "Your live save files in the game's save folder on disk are never modified or deleted.",
                    )
                    .color(pal.text_3),
                );
                if in_trial {
                    ui.colored_label(pal.warn_fg, "End the active temporary trial before deleting backups.");
                }
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    if outline_orange_button(
                        ui,
                        pal,
                        !self.busy && !in_trial,
                        "Delete all backups, keep tracking",
                    )
                    .clicked()
                    {
                        choice = Some(PurgeChoice::KeepTracked);
                    }
                    if danger_button(
                        ui,
                        pal,
                        !self.busy && !in_trial,
                        "Delete all backups & remove game",
                    )
                    .clicked()
                    {
                        choice = Some(PurgeChoice::RemoveGame);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(PurgeChoice::Cancel);
                    }
                });
            });

        match choice {
            Some(PurgeChoice::KeepTracked) => {
                self.start_purge_game(target_id, GameTracking::KeepTracked)
            }
            Some(PurgeChoice::RemoveGame) => {
                self.start_purge_game(target_id, GameTracking::RemoveGame)
            }
            Some(PurgeChoice::Cancel) => self.purge_game_dialog = None,
            None => {}
        }
    }

    fn render_restore_dialog(&mut self, ctx: &egui::Context, pal: &JizihubPalette) {
        let Some(dialog) = self.restore_dialog.as_ref() else {
            return;
        };
        let game_name = self
            .config
            .games
            .iter()
            .find(|g| g.id == dialog.game_id)
            .map(|g| g.name.clone())
            .unwrap_or_default();
        let running = self.running.contains(&dialog.game_id);
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("Restore snapshot")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.strong(format!("Restore {game_name} to this point?"));
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} ({})",
                            dialog.commit.timestamp,
                            relative_time(dialog.commit.unix_time)
                        ))
                        .color(pal.text_2),
                    );
                    if let Some(lbl) = &dialog.commit.label {
                        render_badge(ui, pal, lbl, BadgeStyle::Accent);
                    }
                    if let Some(m) = &dialog.commit.machine {
                        render_badge(ui, pal, &format!("from {m}"), BadgeStyle::Subtle);
                    }
                });
                ui.add_space(6.0);
                match &dialog.preview {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Comparing with your current saves...");
                        });
                    }
                    Some(p) => {
                        let nothing = p.will_add.is_empty() && p.will_replace.is_empty() && p.will_remove.is_empty();
                        if nothing {
                            ui.colored_label(pal.ok_fg, "Your current saves already match this snapshot.");
                        } else {
                            ui.label(format!(
                                "{} file(s) will be replaced, {} brought back, {} removed.",
                                p.will_replace.len(),
                                p.will_add.len(),
                                p.will_remove.len()
                            ));
                            egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                                for (sign, list, color) in [
                                    ("~", &p.will_replace, pal.text_2),
                                    ("+", &p.will_add, pal.ok_fg),
                                    ("-", &p.will_remove, pal.warn_fg),
                                ] {
                                    for f in list.iter().take(40) {
                                        ui.label(egui::RichText::new(format!("{sign} {f}")).monospace().small().color(color));
                                    }
                                }
                            });
                        }
                        if !dialog.mod_diff.is_empty() {
                            ui.add_space(4.0);
                            egui::Frame::new()
                                .fill(pal.accent_soft)
                                .stroke(egui::Stroke::new(1.0, pal.warn_fg))
                                .corner_radius(egui::CornerRadius::same(4))
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    ui.colored_label(pal.warn_fg, "This snapshot was made with a different mod setup");
                                    ui.small(dialog.mod_diff.summary());
                                    egui::ScrollArea::vertical().id_salt("mod_diff").max_height(90.0).show(ui, |ui| {
                                        for m in dialog.mod_diff.missing_now.iter().take(30) {
                                            ui.label(egui::RichText::new(format!("missing now: {m}")).small().monospace());
                                        }
                                        for m in dialog.mod_diff.added_since.iter().take(30) {
                                            ui.label(egui::RichText::new(format!("added since: {m}")).small().monospace().color(pal.text_3));
                                        }
                                    });
                                });
                        }
                    }
                }
                ui.add_space(6.0);
                ui.small(
                    egui::RichText::new("Your current files are zipped into Safety backups first, so this can be undone.")
                        .color(pal.text_3),
                );
                if running {
                    ui.colored_label(pal.warn_fg, "The game is running. Close it before restoring.");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if accent_button(ui, pal, !self.busy && !running && dialog.preview.is_some(), "Restore").clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if confirm {
            if let Some(d) = self.restore_dialog.take() {
                self.start_rollback(d.game_id, d.commit.commit_hash);
            }
        } else if cancel {
            self.restore_dialog = None;
        }
    }
}

impl SaveVaultApp {
    fn service_capture(&mut self, ctx: &egui::Context) {
        let Some(capture) = self.capture.as_mut() else {
            return;
        };
        ctx.request_repaint_after(Duration::from_millis(200));
        if capture.done.load(std::sync::atomic::Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // Wait for startup jobs to settle so the capture shows real content.
        let settled = !self.busy
            && self.pending.is_empty()
            && capture.started.elapsed() > Duration::from_secs(4);
        if !capture.requested
            && (settled || capture.started.elapsed() > Duration::from_secs(40))
        {
            capture.requested = true;
            let path = capture.path.clone();
            let done = capture.done.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                egui::ScreenshotCallback::new(move |image: Arc<egui::ColorImage>| {
                    let mut data =
                        format!("P6\n{} {}\n255\n", image.width(), image.height())
                            .into_bytes();
                    for px in &image.pixels {
                        data.extend_from_slice(&[px.r(), px.g(), px.b()]);
                    }
                    let _ = fs::write(&path, data);
                    done.store(true, std::sync::atomic::Ordering::Relaxed);
                }),
            ));
        }
    }
}

impl eframe::App for SaveVaultApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let pal = theme::palette(self.applied_theme.unwrap_or(ThemeMode::Light));
        egui::Rgba::from(pal.bg_canvas).to_array()
    }

    /// Everything that must keep happening whether or not the window is on screen: finishing
    /// jobs, reacting to games starting and closing, scheduled snapshots.
    ///
    /// eframe calls this before every `ui`, and also on its own while the window is hidden
    /// (minimized, on another workspace, behind a fullscreen game). `ui` is not called then, so
    /// nothing here may depend on painting.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_jobs(ctx);
        self.poll_watcher();
        self.poll_ssh_preview(ctx);
        self.poll_storage_stats(ctx);
        self.poll_snapshot_sizes(ctx);
        self.pump_pending(ctx);
        self.check_periodic_sync();
        self.service_close(ctx);
        self.refresh_desktop_theme();
        // Keep ticking so delayed work and the watcher are serviced while idle.
        ctx.request_repaint_after(Duration::from_secs(2));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Re-resolved every frame, so following the system reacts when its theme changes.
        let shown_theme = theme::resolve_theme(
            self.config.theme_mode,
            ctx.system_theme().or(self.desktop_theme),
        );
        if self.applied_theme != Some(shown_theme) {
            theme::apply_jizihub_theme(&ctx, shown_theme);
            self.applied_theme = Some(shown_theme);
        }
        if self.first_frame {
            self.first_frame = false;
            if self.start_window == StartWindow::Minimized {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }

        let pal = theme::palette(shown_theme);

        egui::CentralPanel::no_frame().show(ui, |ui| {
            paint_ambient_backdrop(ui, &pal);

            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
                    self.render_top_bar(ui, &pal);
                    ui.add_space(8.0);

                    match self.active_tab {
                        AppTab::Games => self.render_games_tab(ui, &pal),
                        AppTab::SaveEditor => self.render_save_editor_tab(ui, &pal),
                        AppTab::Import => self.render_import_tab(ui, &pal),
                        AppTab::Logs => self.render_logs_tab(ui, &pal),
                        AppTab::Settings => self.render_settings_tab(ui, &pal),
                    }
                });
        });

        self.render_remove_game_prompt(&ctx, &pal);
        self.render_restore_dialog(&ctx, &pal);
        self.render_delete_snapshot_dialog(&ctx, &pal);
        self.render_purge_game_dialog(&ctx, &pal);
        self.render_trial_dialog(&ctx, &pal);
        self.render_close_dialog(&ctx, &pal);
        if !ctx.input(|i| i.pointer.any_down()) {
            if let Some(dirty_id) = self.kbm_dirty_game_id.take() {
                self.commit_kbm_game(&dirty_id, false);
            }
            if self.kbm_dirty_default {
                self.kbm_dirty_default = false;
                self.persist_config();
            }
        }
        self.service_capture(&ctx);
    }
}

/// Opens the desktop window.
/// How the desktop window opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartWindow {
    Normal,
    /// Used for autostart at login.
    Minimized,
}

pub fn run(start_window: StartWindow) -> Result<()> {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_app_id("savevault")
            .with_icon(Arc::new(build_app_icon()))
            .with_inner_size([1220.0, 820.0])
            .with_min_inner_size([560.0, 480.0]),
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        native_options,
        Box::new(move |cc| Ok(Box::new(SaveVaultApp::new(cc, start_window)))),
    )
    .map_err(|e| anyhow::anyhow!("Failed to launch GUI: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_external_url;

    #[test]
    fn validate_external_url_allows_https_and_rejects_shell_metacharacters_and_non_http_schemes()
     {
        assert_eq!(
            validate_external_url("https://github.com/settings/keys").unwrap(),
            "https://github.com/settings/keys"
        );
        assert_eq!(
            validate_external_url("http://127.0.0.1:8080/health").unwrap(),
            "http://127.0.0.1:8080/health"
        );
        for unsafe_url in [
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://example.com/?a=1&calc.exe",
            "https://example.com/|whoami",
            "https://example.com/%PATH%",
            "https://example.com/`id`",
            "https://example.com/\nwhoami",
            "https://example.com/with space",
        ] {
            assert!(
                validate_external_url(unsafe_url).is_err(),
                "expected URL to be rejected: {unsafe_url:?}"
            );
        }
    }
}
