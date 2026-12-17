//! Desktop GUI.
//!
//! The UI thread never blocks on disk or network: every operation runs as a background job
//! on a copy of the configuration and reports back over a channel. A watcher thread reports
//! play sessions and save-file changes so snapshots happen on their own.

mod background_load;
mod cloud_draft;
mod draft_text;
mod editor_rules;
mod job_rules;
mod kbm_ui;
mod settings_file;
mod trial_ui;
mod views;
mod watch_supervisor;

use crate::models::{GameId, RemoteMode};
use draft_text::{DraftText, Typed};
use kbm_ui::KbmRebindState;
use settings_file::SettingsFile;
use watch_supervisor::WatcherSupervisor;

use crate::auth::{
    RepoEnsureResult, ensure_remote_repo_exists, read_public_key_for_private_key,
    remote_url_for_auth, upload_ssh_public_key_to_github, verify_github_token,
};
use crate::config::ConfigEdits;
use crate::context::{AppContext, HostDirs};
use crate::detect::db::{Refresh, SaveDb, UpdateOutcome, update_database};
use crate::detect::heuristics::{Candidate, learn_from_session};
use crate::detect::mods::{ModDiff, diff_fingerprints, scan_mod_fingerprint};
use crate::detect::template::{PathContext, tokenize_path};
use crate::detect::version::detect_installed_version_with_meta;
use crate::detect::{
    AUTO_ENABLE_CONFIDENCE, Detection, ScanSummary, merge_scan_results_on,
    scan_installed_games_on,
};
use crate::game_version::{
    VersionMismatch, mark_saves_written_by_installed, provider_roots_for,
    version_mismatch,
};
use crate::git_ops::{
    IndexLockCleanup, Revision, UnfinishedStep, clear_stale_index_lock,
    init_or_open_local_repo, list_commits_for_path, settle_unfinished_step,
    unpushed_commit_count,
};
use crate::logo::{APP_NAME, WINDOW_TITLE, build_app_icon, paint_logo_mark};
use crate::models::{
    AccountSync, AppConfig, AuthMethod, CommitInfo, DetectionInfo, DetectionSource,
    GameEntry, LargeFileWarning, LogEntry, LogLevel, Provider, RootKind, Secret,
    StoreState, SyncRate, SyncSelectionMode, ThemeMode, VersionKey, VersionTracking,
};
use crate::overwrite::RunningGames;
use crate::portability::{
    ExternalImportRequest, OnlineSaveImportRequest, RepoInspection,
    import_game_from_external_repo, import_online_save, inspect_repository,
    prepare_external_repo, reinstate_full_structure,
};
use crate::profiles::{
    ProfileStart, ProfileSummary, create_profile, delete_profile, rename_profile,
    switch_profile,
};
use crate::safety::{
    BackupInfo, SafetyBackup, list_safety_backups, undo_from_safety_backup,
    write_roots_zip,
};
use crate::save_editor::{EditRequest, LoadedSaveFile, inspect_save_file, write_edit};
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
use crate::ui::{
    self as theme, ActionButton, Badge, BadgeStyle, ButtonState, CollapsiblePanelState,
    JizihubPalette, Noun, PillSelection, ScrollWheelBehavior, SegmentedPill,
    SplitHeader, UiDensity, page_title, plural,
};
use crate::watcher::{SessionEvent, WatchEvent, WatcherHandle, spawn_watcher};
use anyhow::Result;
use chrono::{Local, Utc};
use eframe::egui;
use job_rules::{JobEnd, JobRefusal, run_catching};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ImportWorkflow {
    #[default]
    SystemRecovery,
    Ludusavi,
    SharedRepo,
    OnlineSave,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsSection {
    #[default]
    General,
    Cloud,
    Stores,
    Protection,
    RetroArch,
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum GameFilter {
    All,
    Favorites,
    Attention,
    /// Games whose store is switched off.
    StorePaused,
    Store(Provider),
    Category(String),
}

/// A public GitHub repository that saves were not uploaded to, waiting for the player's word.
struct PublicRepoPrompt {
    repo: crate::remote_guard::GitHubRepo,
    /// Where `origin` is set once the player agrees; `None` when it is already set.
    remote_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthKindChoice {
    ExistingSshKey,
    NewSshKey,
    PersonalAccessToken,
}

const INSTALLED_GAME_NOUN: Noun = Noun::new("installed game", "installed games");
const NEW_GAME_NOUN: Noun = Noun::new("new game", "new games");
const STEAM_FOLDER_NOUN: Noun =
    Noun::new("new Steam account folder", "new Steam account folders");
const SAFETY_ZIP_NOUN: Noun = Noun::new("safety zip", "safety zips");
const SAFETY_BACKUP_ZIP_NOUN: Noun =
    Noun::new("safety backup zip", "safety backup zips");
const TRIAL_LOG_NOUN: Noun = Noun::new("trial log", "trial logs");
const OLD_SNAPSHOT_NOUN: Noun = Noun::new("old snapshot", "old snapshots");

/// Visual severity for transient status and feedback messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum StatusTone {
    #[default]
    Normal,
    Error,
}

impl From<bool> for StatusTone {
    fn from(is_error: bool) -> Self {
        if is_error { Self::Error } else { Self::Normal }
    }
}

/// Whether changing UI zoom should persist to the user's config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScalePersistence {
    Save,
    SessionOnly,
}

/// Whether a game library scan should announce unchanged empty summaries or stay quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScanMode {
    Interactive,
    Quiet,
}

/// User resolution choice for a save conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConflictChoice {
    UseCloud,
    UseLocal,
}

/// Whether committing a RetroArch KBM profile should also ensure the bridge is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BridgeAction {
    EnsureRunning,
    ConfigOnly,
}

impl From<bool> for BridgeAction {
    fn from(ensure_running: bool) -> Self {
        if ensure_running {
            Self::EnsureRunning
        } else {
            Self::ConfigOnly
        }
    }
}

/// Parameters for launching a background sync job.
pub(super) struct SyncRequest {
    pub ids: Vec<GameId>,
    pub label: Option<String>,
    pub title: String,
    pub kind: SyncKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinaryViewMode {
    HexDump,
    Strings,
}

pub(super) struct EditorMessage {
    pub text: String,
    pub tone: StatusTone,
}

/// What git says about the repository: the answer to [`SaveVaultApp::refresh_cloud_facts`].
struct CloudFacts {
    unpushed: usize,
    needs_sign_in: bool,
}

/// An edit of a save file, on its way to the disk.
pub(crate) struct EditorSave {
    pub path: PathBuf,
    pub format: crate::save_editor::SaveFileFormat,
    pub content: String,
    /// What the file held when it was opened: see [`LoadedSaveFile::disk_hash`].
    pub opened_as: String,
    pub backup: crate::save_editor::EditBackup,
}

/// What to tell the player after an edit was written.
fn saved_edit_note(path: &Path, done: &crate::save_editor::EditDone) -> String {
    let mut note = format!("Saved changes to {}", path.display());
    if let Some(backup) = &done.backup {
        note.push_str(&format!(" (backup: {})", backup.display()));
    }
    if let Some(zip) = &done.safety_zip {
        note.push_str(&format!(
            ". The earlier saves are in the safety backup {}",
            zip.display()
        ));
    }
    note
}

/// Whether showing a file in the editor says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorAnnounce {
    Loaded,
    /// The caller has its own message.
    Quietly,
}

struct SaveEditorState {
    loaded: Option<LoadedSaveFile>,
    edit_buffer: String,
    dirty: bool,
    create_backup_on_save: bool,
    binary_view: BinaryViewMode,
    string_filter: String,
    last_message: Option<EditorMessage>,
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
    /// What is left to do about the repository after GitHub was asked.
    RepoEnsure(job_rules::RepoConnection),
    TokenUser(String),
    Inspect(Box<(RepoInspection, HashMap<GameId, Vec<CommitInfo>>)>),
    Preview {
        game_id: GameId,
        commit: String,
        preview: Box<RestorePreview>,
        mod_diff: ModDiff,
        version_mismatch: Option<VersionMismatch>,
    },
    /// The comparison for the restore or trial dialog of this snapshot could not be made.
    PreviewFailed {
        game_id: GameId,
        commit: String,
        problem: String,
    },
    Learned {
        game_id: GameId,
        found: Option<Candidate>,
    },
    /// Timeline / file lists for the selected game should be reloaded.
    Refresh,
    /// A snapshot label was saved: its editor can close.
    LabelSaved,
    /// A profile was renamed: its name field can close.
    ProfileRenamed,
    /// An edit of a save file was written; show the file as it is now.
    EditorSaved {
        path: PathBuf,
        note: String,
    },
    /// An edit of a save file was not written; the text stays in the editor.
    EditorRefused {
        message: String,
    },
}

struct JobOutput {
    message: String,
    tone: StatusTone,
    payload: JobPayload,
}

impl JobOutput {
    fn ok(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            tone: StatusTone::Normal,
            payload: JobPayload::None,
        }
    }

    fn with(message: impl Into<String>, payload: JobPayload) -> Self {
        Self {
            message: message.into(),
            tone: StatusTone::Normal,
            payload,
        }
    }

    fn with_tone(
        message: impl Into<String>,
        tone: StatusTone,
        payload: JobPayload,
    ) -> Self {
        Self {
            message: message.into(),
            tone,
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
    /// The job's thread panicked: its copy of the settings is not to be trusted.
    Crashed { title: String, message: String },
}

/// Before a sync uses the cloud: a public GitHub repository the player did not confirm is
/// not uploaded to (the pass runs on this PC only, and the window asks); one that cannot be
/// checked is used with a warning. Returns the remote mode to use and the refused repository.
fn gate_public_repository(
    config: &AppConfig,
    remote: RemoteMode,
    ctx: &JobCtx,
) -> (RemoteMode, Option<String>) {
    use crate::remote_guard::{GitHubApi, gate_upload, public_repository_refusal};
    let gate = gate_upload(config, remote, &GitHubApi::for_config(config));
    if let Some(repo) = &gate.refused {
        ctx.log(LogLevel::Warning, "sync", public_repository_refusal(repo));
    }
    if let Some(warning) = gate.warning {
        ctx.log(LogLevel::Warning, "sync", warning);
    }
    (gate.remote, gate.refused.map(|repo| repo.to_string()))
}

/// Points the local repository at `remote_url`. It writes the repository's git
/// configuration, so it runs in a job. A failure is logged, not fatal: the check of the
/// remote repository it follows has already succeeded.
fn link_local_repository(config: &AppConfig, remote_url: &str, ctx: &JobCtx) {
    if let Err(err) = init_or_open_local_repo(&config.local_repo_path, Some(remote_url))
    {
        ctx.log(
            LogLevel::Warning,
            "cloud",
            format!(
                "The local repository could not be linked to the remote one: {err:#}"
            ),
        );
    }
}

/// Handed to job closures.
struct JobCtx {
    tx: Sender<WorkerEvent>,
    db: Option<Arc<SaveDb>>,
    running: BTreeSet<GameId>,
    host: HostDirs,
}

impl JobCtx {
    fn log(&self, level: LogLevel, source: &str, message: impl Into<String>) {
        let _ = self.tx.send(WorkerEvent::Log {
            level,
            source: source.to_string(),
            message: message.into(),
        });
    }

    /// The cloud mode a job that may upload runs in: `remote` unless the repository is
    /// public and the player did not confirm that (see [`gate_public_repository`]).
    fn upload_mode(&self, config: &AppConfig, remote: RemoteMode) -> RemoteMode {
        gate_public_repository(config, remote, self).0
    }
}

/// Who asked for a sync, which decides what it leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncKind {
    /// Startup, timed and after-play passes: running games and paused stores wait.
    Automatic,
    /// "Back up everything" and other many-game buttons: paused stores wait.
    Bulk,
    /// A button on one game: always runs.
    OneGame,
}

/// Work waiting for the current job to finish (or for a delay to pass).
#[derive(Clone)]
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
    /// Why there is no preview: the comparison failed or could not start.
    preview_problem: Option<String>,
    mod_diff: ModDiff,
    version_mismatch: Option<VersionMismatch>,
}

/// What "Restore All" would do, shown to the user before it does it.
struct RestoreAllRequest {
    source: Option<String>,
    fallback_dir: PathBuf,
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
    workflow: ImportWorkflow,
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

impl ImportTabState {
    fn for_data_dir(data_dir: &Path, first_game: Option<&GameEntry>) -> Self {
        let default_fallback = data_dir.join("restored_saves");
        let mut state = Self {
            workflow: ImportWorkflow::default(),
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
        };
        if let Some(first) = first_game {
            state.online_target_existing_id = Some(first.id.clone());
            state.online_game_name = first.name.clone();
            state.online_provider = first.provider;
            state.online_target_save_dir = first.save_dir.display().to_string();
        }
        state
    }
}

type SnapshotSizesResult = ((GameId, String), HashMap<String, u64>);

/// Errors returned when starting or running the desktop GUI.
#[derive(Debug, thiserror::Error)]
pub enum GuiError {
    #[error("failed to launch desktop window: {0}")]
    Launch(String),
}

/// Options for single-frame screenshot/preview captures (`SAVEVAULT_SCREENSHOT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiCaptureOptions {
    pub output_path: PathBuf,
    pub theme_override: Option<ThemeMode>,
    pub onboarding_preview: bool,
    pub selected_game: Option<GameId>,
    pub initial_view: Option<String>,
}

/// GUI launch settings resolved once at startup in the binary entrypoint.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GuiLaunchOptions {
    pub initial_window_size: Option<[f32; 2]>,
    pub capture: Option<GuiCaptureOptions>,
}

impl GuiLaunchOptions {
    /// Reads GUI window and screenshot env options once at startup.
    pub fn from_env() -> Self {
        let initial_window_size = std::env::var("SAVEVAULT_SIZE")
            .ok()
            .and_then(|raw| parse_window_size_value(&raw));
        let capture = std::env::var_os("SAVEVAULT_SCREENSHOT").map(|path| {
            let theme_override = std::env::var("SAVEVAULT_THEME")
                .ok()
                .and_then(|val| parse_theme_override(&val));
            let onboarding_preview =
                std::env::var("SAVEVAULT_ONBOARDING").as_deref() == Ok("1");
            let selected_game = std::env::var("SAVEVAULT_SELECT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(GameId::new);
            let initial_view = std::env::var("SAVEVAULT_VIEW").ok();
            GuiCaptureOptions {
                output_path: PathBuf::from(path),
                theme_override,
                onboarding_preview,
                selected_game,
                initial_view,
            }
        });
        Self {
            initial_window_size,
            capture,
        }
    }
}

/// Desktop GUI state for SaveVault.
pub struct SaveVaultApp {
    ctx: AppContext,
    config: AppConfig,
    active_tab: AppTab,
    settings_section: SettingsSection,
    capture_theme_override: Option<ThemeMode>,

    // Games view
    search: String,
    filter: GameFilter,
    selected_game_id: Option<GameId>,
    games_panel: CollapsiblePanelState,
    editor_panel: CollapsiblePanelState,
    detail_tab: DetailTab,
    available_files_cache: Vec<String>,
    cached_files_for_game: Option<GameId>,
    sync_label_input: String,
    commits: Vec<CommitInfo>,
    commits_loaded_for: Option<(GameId, String)>,
    /// Whose snapshots `commits` holds; they are not shown for any other game.
    commits_of: Option<(GameId, String)>,
    timeline_load: background_load::BackgroundLoad<
        (GameId, String),
        Result<Vec<CommitInfo>, String>,
    >,
    snapshot_sizes: HashMap<String, u64>,
    snapshot_sizes_needed: Option<(GameId, String)>,
    snapshot_sizes_rx: Option<Receiver<SnapshotSizesResult>>,
    commit_filter: String,
    commit_version_filter: Option<VersionKey>,
    manual_version_draft: String,
    manual_version_draft_for: Option<GameId>,
    editing_label_commit: Option<String>,
    editing_label_text: String,
    restore_dialog: Option<RestoreDialog>,
    /// Set while the player is asked whether saves may go to a public GitHub repository.
    public_repo_prompt: Option<PublicRepoPrompt>,
    delete_snapshot_dialog: Option<DeleteSnapshotDialog>,
    purge_game_dialog: Option<GameId>,
    /// "Restore All" waiting for the user to confirm it.
    restore_all_dialog: Option<RestoreAllRequest>,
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
    /// Text being typed into the save folder field, a game's "never back up" box and the
    /// global one: applied when the player leaves the field (see [`DraftText`]).
    /// Cloud settings being typed, not yet in `config`; see [`cloud_draft::CloudDraft`].
    cloud_draft: Option<cloud_draft::CloudDraft>,
    /// The cloud settings were on screen in the last frame.
    cloud_draft_shown: bool,
    save_folder_draft: DraftText,
    game_excludes_draft: DraftText,
    global_excludes_draft: DraftText,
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
    /// Fresh live states are read on another thread after every job.
    live_states_load: background_load::BackgroundLoad<(), HashMap<GameId, LiveState>>,
    storage_stats: HashMap<GameId, GameStorageStats>,
    storage_stats_loaded: bool,
    storage_rx: Option<Receiver<HashMap<GameId, GameStorageStats>>>,
    storage_refresh_needed: bool,
    running: BTreeSet<GameId>,
    add_game_draft: AddGameDraft,
    add_category_open: bool,
    new_category_input: String,
    detail_new_category_input: String,
    manage_categories_open: bool,
    renaming_category: Option<(String, String)>,
    confirm_delete_category: Option<String>,

    import_state: ImportTabState,
    save_editor: SaveEditorState,
    /// Asks before unsaved edits in the save editor are thrown away.
    editor_prompt: editor_rules::DiscardPrompt,

    warnings: Vec<LargeFileWarning>,
    /// Whole folders tracked by more than one game (recomputed whenever the settings are saved).
    shared_folders: Vec<crate::sync_engine::SharedSaveFolder>,
    status_message: String,
    status_tone: StatusTone,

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
    /// Notices when the watcher has stopped and starts it again, with a growing wait.
    watcher_supervisor: WatcherSupervisor,
    egui_ctx: egui::Context,

    ssh_pub_key_preview: String,
    ssh_preview_rx: Option<Receiver<String>>,
    custom_minutes_buffer: u32,
    last_periodic_check: Instant,
    startup_sync_has_run: bool,
    start_window: StartWindow,
    first_frame: bool,
    /// The desktop's light/dark preference where egui does not report one (Linux), and when it
    /// was last read; only read while the theme follows the system.
    desktop_theme: Option<egui::Theme>,
    desktop_theme_read: Instant,
    /// The portal is asked on another thread: it may take its time to answer.
    desktop_theme_load: background_load::BackgroundLoad<(), Option<egui::Theme>>,
    applied_theme: Option<ThemeMode>,
    ui_scale_draft: f32,
    applied_ui_scale: f32,
    ui_scale_pending: bool,
    ui_scale_dragging: bool,
    ui_scale_dirty: bool,
    unpushed: usize,
    cloud_facts_load: background_load::BackgroundLoad<(PathBuf, bool), CloudFacts>,
    /// Held by the one SaveVault window that runs automatic work; see [`Self::owns_background`].
    background_lock: Option<fs::File>,
    /// The settings as the running job started with them, to tell what the job changed
    /// from what the player (or another window) changed meanwhile.
    job_base: Option<AppConfig>,
    /// The window was asked to close while a job ran: it closes when the job ends.
    close_after_job: bool,
    /// What this window may write to the settings file, and what it last read from it.
    settings_file: SettingsFile,
    /// Why SaveVault will not use the repository folder: it is a git project somebody
    /// else made. Shown beside the folder; no job runs while it is set.
    repo_folder_problem: Option<String>,
    /// Cross-window job lock, held from job start until its result is merged and saved.
    job_lock: Option<crate::instance::JobLock>,
    /// Why the last job offered to [`Self::run_job`] was not started, if it was not.
    last_refusal: Option<JobRefusal>,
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

/// Clickable hyperlink styled with the accent color that validates and opens the browser.
pub(super) struct ExternalLink<'a> {
    pub label: &'a str,
    pub url: &'a str,
}

impl ExternalLink<'_> {
    pub(super) fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let resp = ui
            .add(
                egui::Button::new(
                    egui::RichText::new(self.label)
                        .color(pal.accent_text)
                        .underline(),
                )
                .frame(false),
            )
            .on_hover_text(self.url)
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() {
            open_external_url(self.url);
        }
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
    crate::ui::relative_time_human(unix)
}

impl SaveVaultApp {
    /// Initializes the GUI app, loads persisted settings via `AppContext`, and starts background services.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        ctx: AppContext,
        start_window: StartWindow,
        launch: GuiLaunchOptions,
    ) -> Self {
        let config_path = ctx.paths().config_path.clone();
        // LiveConfigStore archives broken settings files instead of overwriting them, and
        // leaves one from a newer SaveVault exactly as it is; ReadOnlyConfigStore inspects
        // without mutating disk.
        let (config, load_problem, settings_file) = SettingsFile::from_window_config(
            ctx.config_store().load_for_window(&config_path),
        );
        let repo_folder_problem =
            crate::repo_folder::check_folder(&config.local_repo_path)
                .err()
                .map(|refusal| refusal.to_string());
        let config_mtime = fs::metadata(&config_path).and_then(|m| m.modified()).ok();
        let is_err = load_problem.is_some();
        let load_msg = load_problem.unwrap_or_else(|| "Ready.".to_string());

        let capture_theme_override =
            launch.capture.as_ref().and_then(|c| c.theme_override);
        let desktop_theme =
            if config.theme_mode.is_none() && capture_theme_override.is_none() {
                theme::read_desktop_theme()
            } else {
                None
            };
        let start_theme = capture_theme_override.unwrap_or_else(|| {
            theme::resolve_theme(
                config.theme_mode,
                cc.egui_ctx.system_theme().or(desktop_theme),
            )
        });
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

        let import_state =
            ImportTabState::for_data_dir(&ctx.paths().data_dir, config.games.first());
        let log_file_path = ctx.paths().data_dir.join("savevault.log");

        let (watch_tx, watch_rx) = mpsc::channel();
        let wake_ctx = cc.egui_ctx.clone();
        let watcher = spawn_watcher(
            &config,
            watch_tx,
            Box::new(move || wake_ctx.request_repaint()),
        );
        let mut watcher_supervisor = WatcherSupervisor::started(Instant::now());
        let mut watcher_problem = None;
        let (watcher, watch_rx) = match watcher {
            Ok(handle) => (Some(handle), Some(watch_rx)),
            Err(err) => {
                watcher_problem = Some(
                    watcher_supervisor.restart_failed(&err.to_string(), Instant::now()),
                );
                (None, None)
            }
        };

        let discovered_steam_accounts =
            gather_steam_accounts(&config.provider_libraries);
        let steam_account_drafts = config.steam_account_labels.clone();
        let applied_theme = Some(start_theme);
        let start_scale = crate::models::clamp_ui_scale(config.ui_scale);
        let ui_scale_pending = (cc.egui_ctx.zoom_factor() - start_scale).abs() > 0.005;
        cc.egui_ctx.set_zoom_factor(start_scale);
        let capture_request = launch.capture.as_ref().map(|c| CaptureRequest {
            path: c.output_path.clone(),
            started: Instant::now(),
            requested: false,
            done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        let mut app = Self {
            ctx,
            config,
            active_tab: AppTab::Games,
            settings_section: SettingsSection::default(),
            capture_theme_override,
            search: String::new(),
            filter: GameFilter::All,
            selected_game_id,
            games_panel: CollapsiblePanelState::default(),
            editor_panel: CollapsiblePanelState::default(),
            detail_tab: DetailTab::Overview,
            available_files_cache: Vec::new(),
            cached_files_for_game: None,
            sync_label_input: String::new(),
            commits: Vec::new(),
            commits_loaded_for: None,
            commits_of: None,
            timeline_load: background_load::BackgroundLoad::new(),
            snapshot_sizes: HashMap::new(),
            snapshot_sizes_needed: None,
            snapshot_sizes_rx: None,
            commit_filter: String::new(),
            commit_version_filter: None,
            manual_version_draft: String::new(),
            manual_version_draft_for: None,
            editing_label_commit: None,
            editing_label_text: String::new(),
            restore_dialog: None,
            public_repo_prompt: None,
            delete_snapshot_dialog: None,
            purge_game_dialog: None,
            restore_all_dialog: None,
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
            cloud_draft: None,
            cloud_draft_shown: false,
            save_folder_draft: DraftText::default(),
            game_excludes_draft: DraftText::default(),
            global_excludes_draft: DraftText::default(),
            suggestions: HashMap::new(),
            alternatives: HashMap::new(),
            scan_banner: None,
            untracked: Vec::new(),
            cloud_needs_sign_in: false,
            settings_highlight: None,
            scroll_to_settings_highlight: false,
            live_states: HashMap::new(),
            live_states_load: background_load::BackgroundLoad::new(),
            storage_stats: HashMap::new(),
            storage_stats_loaded: false,
            storage_rx: None,
            storage_refresh_needed: true,
            running: initial_running,
            add_game_draft: AddGameDraft::default(),
            add_category_open: false,
            new_category_input: String::new(),
            detail_new_category_input: String::new(),
            manage_categories_open: false,
            renaming_category: None,
            confirm_delete_category: None,
            import_state,
            save_editor: SaveEditorState::default(),
            editor_prompt: editor_rules::DiscardPrompt::default(),
            warnings: Vec::new(),
            shared_folders: Vec::new(),
            status_message: load_msg.clone(),
            status_tone: StatusTone::from(is_err),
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
            watcher,
            watch_rx,
            watcher_supervisor,
            egui_ctx: cc.egui_ctx.clone(),
            ssh_pub_key_preview: String::new(),
            ssh_preview_rx: None,
            custom_minutes_buffer,
            last_periodic_check: Instant::now(),
            startup_sync_has_run: false,
            start_window,
            first_frame: true,
            desktop_theme,
            desktop_theme_read: Instant::now(),
            desktop_theme_load: background_load::BackgroundLoad::new(),
            applied_theme,
            ui_scale_draft: start_scale,
            applied_ui_scale: start_scale,
            ui_scale_pending,
            ui_scale_dragging: false,
            ui_scale_dirty: false,
            unpushed: 0,
            cloud_facts_load: background_load::BackgroundLoad::new(),
            background_lock: crate::instance::try_lock(
                crate::instance::BACKGROUND_OWNER,
            ),
            job_base: None,
            close_after_job: false,
            settings_file,
            repo_folder_problem,
            job_lock: None,
            last_refusal: None,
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
            capture: capture_request,
        };
        if let Some(capture_opts) = launch.capture.as_ref() {
            app.apply_capture_options(capture_opts);
        }
        app.begin_startup_services(is_err, &load_msg);
        if let Some(problem) = watcher_problem {
            app.push_log(LogLevel::Error, "watch", problem.clone());
            app.set_error_status(problem);
        }
        app
    }

    fn begin_startup_services(&mut self, is_err: bool, load_msg: &str) {
        self.push_log(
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
        self.push_log(
            if git.version().is_some() {
                LogLevel::Info
            } else {
                LogLevel::Error
            },
            "startup",
            format!("Snapshots use {}.", git.describe()),
        );
        self.shared_folders = crate::sync_engine::shared_save_folders(&self.config);
        self.refresh_ssh_preview();
        self.refresh_selected_game_files();
        self.refresh_cloud_facts();

        // Load (and if allowed refresh) the save location database, then look for games.
        self.start_db_load();
        if self.config.games.iter().any(|g| g.trial.is_some()) {
            self.pending.push(Pending::SettleTrials);
        }
        if self.config.onboarding_done {
            self.pending.push(Pending::Scan);
            let due = self.startup_ids();
            if !due.is_empty() {
                self.pending.push(Pending::Sync {
                    not_before: Instant::now(),
                    ids: due,
                    title: "Startup check".to_string(),
                });
            }
            self.startup_sync_has_run = true;
        }
    }

    fn apply_capture_options(&mut self, opts: &GuiCaptureOptions) {
        if opts.onboarding_preview {
            self.config.onboarding_done = false;
            self.config.games.clear();
            self.selected_game_id = None;
        }
        if let Some(sel) = &opts.selected_game
            && self.config.games.iter().any(|g| g.id == sel)
        {
            self.selected_game_id = Some(sel.clone());
        }
        if let Some(view) = &opts.initial_view {
            self.apply_capture_view(view);
        }
    }

    fn apply_capture_view(&mut self, view: &str) {
        let mut parts = view.split(':');
        let tab_part = parts.next().unwrap_or("");
        let sub_part = parts.next().unwrap_or("");
        self.active_tab = match tab_part {
            "import" => AppTab::Import,
            "editor" => AppTab::SaveEditor,
            "logs" => AppTab::Logs,
            "settings" => AppTab::Settings,
            _ => AppTab::Games,
        };
        match self.active_tab {
            AppTab::Games => {
                self.detail_tab = match sub_part {
                    "controls" | "kbm" => DetailTab::Controls,
                    "timeline" => DetailTab::Timeline,
                    "profiles" => DetailTab::Profiles,
                    "folders" => DetailTab::Folders,
                    "more" => DetailTab::Advanced,
                    _ => DetailTab::Overview,
                };
            }
            AppTab::Import => {
                self.import_state.workflow = match sub_part {
                    "ludusavi" => ImportWorkflow::Ludusavi,
                    "shared" => ImportWorkflow::SharedRepo,
                    "online" => ImportWorkflow::OnlineSave,
                    _ => ImportWorkflow::SystemRecovery,
                };
            }
            AppTab::Settings => {
                self.settings_section = match sub_part {
                    "cloud" => SettingsSection::Cloud,
                    "stores" => SettingsSection::Stores,
                    "protection" => SettingsSection::Protection,
                    "retroarch" => SettingsSection::RetroArch,
                    _ => SettingsSection::General,
                };
            }
            AppTab::SaveEditor | AppTab::Logs => {}
        }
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

    /// Applies text that was typed into a field that has since left the screen.
    fn apply_abandoned_drafts(&mut self) {
        let cloud_on_screen = std::mem::take(&mut self.cloud_draft_shown);
        if !cloud_on_screen && let Some(draft) = self.cloud_draft.take() {
            self.commit_abandoned_cloud_draft(draft);
        }
        for typed in self.save_folder_draft.begin_frame() {
            self.apply_typed_save_folder(typed);
        }
        for typed in self.game_excludes_draft.begin_frame() {
            self.apply_typed_game_excludes(typed);
        }
        for typed in self.global_excludes_draft.begin_frame() {
            self.apply_typed_global_excludes(typed);
        }
    }

    pub(in crate::app) fn apply_typed_global_excludes(&mut self, typed: Typed) {
        let list = draft_text::exclude_patterns(&typed.text);
        if list != self.config.global_exclude_globs {
            self.config.global_exclude_globs = list;
            self.persist_config();
        }
    }

    /// The cloud settings were left (another tab, another section): what was typed and is
    /// complete goes into the settings, the rest is dropped with a word about it.
    fn commit_abandoned_cloud_draft(&mut self, mut draft: cloud_draft::CloudDraft) {
        let committed = draft.commit(&mut self.config);
        if committed.changed {
            self.persist_config();
        }
        if committed.repository_changed {
            self.refresh_repo_folder_problem();
            self.request_storage_refresh();
        }
        if committed.sign_in_changed {
            self.refresh_ssh_preview();
        }
        for problem in committed.problems {
            self.set_error_status(format!("Not saved: {problem}"));
        }
    }

    fn persist_config(&mut self) {
        let _ = self.save_config();
    }

    /// Looks at the repository folder again: see [`Self::repo_folder_problem`].
    pub(super) fn refresh_repo_folder_problem(&mut self) {
        self.repo_folder_problem =
            crate::repo_folder::check_folder(&self.config.local_repo_path)
                .err()
                .map(|refusal| refusal.to_string());
    }

    /// Saves the settings and refreshes what depends on them. A failure is shown in the status
    /// bar and returned, for a caller that must not go on as if they were saved.
    ///
    /// Only what this window changed since the settings were last read goes onto the file
    /// as it is now (see [`SettingsFile::save`]), so a command line job that saved in the
    /// meantime is not undone by this write.
    fn save_config(&mut self) -> anyhow::Result<()> {
        let cfg_path = self.ctx.paths().config_path.clone();
        let saved =
            self.settings_file
                .save(self.ctx.config_store(), &cfg_path, &self.config);
        match &saved {
            Err(err) => self.set_error_status(err.to_string()),
            Ok(fresh) => {
                self.config = fresh.clone();
                if !self.ctx.is_read_only() {
                    self.config_mtime =
                        fs::metadata(&cfg_path).and_then(|m| m.modified()).ok();
                    let _ = crate::retroarch::sync_kbm_registry_for_config(
                        &cfg_path,
                        &self.config,
                    );
                }
            }
        }
        if let Some(w) = &self.watcher {
            w.update_config(&self.config);
        }
        self.shared_folders = crate::sync_engine::shared_save_folders(&self.config);
        self.refresh_cloud_facts();
        saved.map(|_| ()).map_err(anyhow::Error::new)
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
            self.refresh_repo_folder_problem();
            if let Some(w) = &self.watcher {
                w.update_config(&self.config);
            }
        }
    }

    fn preview_live_kbm_game(&mut self, game_id: &GameId) {
        self.kbm_dirty_game_id = Some(game_id.clone());
        if self.kbm_last_live_sync.elapsed() >= Duration::from_millis(150) {
            self.kbm_last_live_sync = Instant::now();
            if !self.ctx.is_read_only() && self.settings_file.locked_reason().is_none()
            {
                let _ = crate::retroarch::sync_kbm_registry_for_config(
                    &self.ctx.paths().config_path,
                    &self.config,
                );
            }
        }
    }

    pub(super) fn commit_kbm_game(
        &mut self,
        game_id: &GameId,
        bridge_action: BridgeAction,
    ) {
        if self.kbm_dirty_game_id.as_ref() == Some(game_id) {
            self.kbm_dirty_game_id = None;
        }
        if let Some(game) = self.config.games.iter().find(|g| g.id == game_id).cloned()
            && let Err(err) = crate::retroarch::apply_kbm_profile_to_retroarch(&game)
        {
            self.set_error_status(format!(
                "Saved in app, but RetroArch .cfg failed: {err}"
            ));
        }
        self.persist_config();
        // Only a running game needs the bridge now; otherwise it is started with the game.
        if bridge_action == BridgeAction::EnsureRunning
            && self.running.contains(game_id)
        {
            let reg_path =
                crate::retroarch::kbm_profiles_path_for(&self.ctx.paths().config_path);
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
            &self.ctx.paths().config_path,
            &self.config,
            &game,
            crate::retroarch::BridgeLifetime::EndsWithThisProcess,
        ) {
            Ok(pid) => {
                self.set_status(format!(
                    "Launched {} in RetroArch (PID {pid}).",
                    game.name
                ));
            }
            Err(err) => {
                self.set_error_status(format!(
                    "Failed to launch {}: {err:#}",
                    game.name
                ));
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

    pub(super) fn set_status(&mut self, msg: impl Into<String>) {
        self.set_status_with_tone(msg, StatusTone::Normal);
    }

    pub(super) fn set_error_status(&mut self, msg: impl Into<String>) {
        self.set_status_with_tone(msg, StatusTone::Error);
    }

    pub(super) fn set_status_with_tone(
        &mut self,
        msg: impl Into<String>,
        tone: StatusTone,
    ) {
        let clean = crate::config::scrub_credentials_in_text(&msg.into());
        self.push_log(
            match tone {
                StatusTone::Error => LogLevel::Error,
                StatusTone::Normal => LogLevel::Info,
            },
            "status",
            clean.clone(),
        );
        self.status_message = clean;
        self.status_tone = tone;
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

    /// The file with edits that have not been saved, if the editor holds one.
    fn unsaved_editor_file(&self) -> Option<PathBuf> {
        self.save_editor
            .loaded
            .as_ref()
            .filter(|_| self.save_editor.dirty)
            .map(|loaded| loaded.path.clone())
    }

    /// Shows `path` in the editor, unless that would throw away unsaved edits: then the
    /// player is asked first (see [`Self::render_unsaved_editor_dialog`]).
    fn open_file_in_editor(&mut self, path: &Path) {
        let unsaved = self.unsaved_editor_file();
        if let Some(path) = self
            .editor_prompt
            .open_file(path.to_path_buf(), unsaved.as_deref())
        {
            self.load_into_editor(&path, EditorAnnounce::Loaded);
        }
    }

    fn load_into_editor(&mut self, path: &Path, announce: EditorAnnounce) {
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
                self.save_editor.loaded = Some(loaded);
                self.active_tab = AppTab::SaveEditor;
                // After a save the message that says what was saved (and where the backup
                // is) stays: it is not replaced by "Loaded ...".
                if announce == EditorAnnounce::Loaded {
                    self.save_editor.last_message = Some(EditorMessage {
                        text: msg.clone(),
                        tone: StatusTone::Normal,
                    });
                    self.set_status(msg);
                }
            }
            Err(err) => {
                let err_msg = format!("Failed to open save file in editor: {err}");
                self.save_editor.last_message = Some(EditorMessage {
                    text: err_msg.clone(),
                    tone: StatusTone::Error,
                });
                self.set_error_status(err_msg);
            }
        }
    }

    /// Asks what to do with unsaved edits in the save editor, when something wants to
    /// replace them.
    fn render_unsaved_editor_dialog(
        &mut self,
        ctx: &egui::Context,
        pal: &JizihubPalette,
    ) {
        let Some(waiting) = self.editor_prompt.waiting().cloned() else {
            return;
        };
        let Some(file) = self.unsaved_editor_file() else {
            // The edits were saved while the question was open: nothing is left to lose.
            self.continue_after_discard(ctx);
            return;
        };
        let question = editor_rules::discard_question(&file, &waiting);
        let mut discard = false;
        let mut keep = false;
        egui::Window::new("Unsaved changes")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(480.0);
                ui.strong("Discard your changes?");
                ui.add_space(6.0);
                ui.label(question);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ActionButton::primary("Keep editing")
                        .show(ui, pal)
                        .clicked()
                    {
                        keep = true;
                    }
                    if ui.button("Discard my changes").clicked() {
                        discard = true;
                    }
                });
            });
        if keep {
            self.editor_prompt.keep_editing();
        } else if discard {
            self.save_editor.dirty = false;
            self.continue_after_discard(ctx);
        }
    }

    /// Does what waited for the answer about the unsaved edits.
    fn continue_after_discard(&mut self, ctx: &egui::Context) {
        match self.editor_prompt.discard() {
            Some(editor_rules::AfterDiscard::Open(path)) => {
                self.load_into_editor(&path, EditorAnnounce::Loaded);
            }
            Some(editor_rules::AfterDiscard::CloseWindow) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            None => {}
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
        self.invalidate_timeline();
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
            self.commit_version_filter = None;
            self.manual_version_draft_for = None;
            self.editing_label_commit = None;
            self.renaming_profile = None;
            self.confirm_delete_safety = None;
            self.sync_label_input.clear();
            self.detail_new_category_input.clear();
            self.refresh_selected_game_files();
        }
    }

    /// Asks for the snapshot list of the selected game, on another thread: the list can be
    /// 200 commits read through git. It arrives in [`Self::poll_timeline`].
    fn refresh_timeline(&mut self) {
        let Some(game) = self.selected_game().cloned() else {
            self.commits.clear();
            self.commits_loaded_for = None;
            self.commits_of = None;
            self.snapshot_sizes.clear();
            self.snapshot_sizes_needed = None;
            self.snapshot_sizes_rx = None;
            return;
        };
        let key = (game.id.clone(), game.active_profile.clone());
        if self.commits_of.as_ref() != Some(&key) {
            // Another game's snapshots are not shown while this one's load.
            self.commit_version_filter = None;
            self.commits.clear();
            self.commits_of = None;
        }
        let config = self.config.clone();
        let wake_ctx = self.egui_ctx.clone();
        self.timeline_load.request(
            key,
            move || {
                list_snapshots(&config, &game.id, &game.active_profile, 200)
                    .map_err(|err| format!("{err}"))
            },
            move || wake_ctx.request_repaint(),
        );
    }

    fn poll_timeline(&mut self) {
        let Some((key, loaded)) = self.timeline_load.poll() else {
            return;
        };
        match loaded {
            Ok(list) => self.commits = list,
            Err(err) => {
                self.commits.clear();
                self.set_error_status(format!(
                    "Could not read the snapshot history: {err}"
                ));
            }
        }
        self.commits_of = Some(key.clone());
        self.commits_loaded_for = Some(key.clone());
        self.snapshot_sizes.clear();
        self.snapshot_sizes_rx = None;
        self.snapshot_sizes_needed = (!self.commits.is_empty()).then_some(key);
    }

    /// True while the snapshot list of the selected game is on its way.
    pub(super) fn timeline_is_loading(&self) -> bool {
        self.selected_game().is_some_and(|game| {
            let key = (game.id.clone(), game.active_profile.clone());
            self.commits_loaded_for.as_ref() != Some(&key)
        })
    }

    /// The snapshots changed (or may have): what is shown is read again, and a read that is
    /// already under way is not taken for the new state.
    pub(super) fn invalidate_timeline(&mut self) {
        self.commits_loaded_for = None;
        self.timeline_load.invalidate();
    }

    // ---- Background jobs --------------------------------------------------------------

    /// Runs `work` on a background thread with a copy of the configuration.
    /// Returns false when the job was not started; the status bar and the log say why
    /// (see [`Self::last_refusal`] for the reason itself).
    fn run_job<F>(&mut self, title: impl Into<String>, work: F) -> bool
    where
        F: FnOnce(&mut AppConfig, &JobCtx) -> Result<JobOutput> + Send + 'static,
    {
        let title = title.into();
        self.last_refusal = None;
        // One job at a time across every SaveVault window: they share the repository.
        let lock_spec =
            crate::instance::JobLockSpec::for_repository(&self.config.local_repo_path);
        let opened = job_rules::open_job(job_rules::JobGate {
            running: self.busy.then_some(self.busy_title.as_str()),
            settings_locked: self.settings_file.locked_reason(),
            lock: &lock_spec,
            repository: &self.config.local_repo_path,
        });
        let job_lock = match opened {
            Ok(lock) => {
                self.repo_folder_problem = None;
                lock
            }
            Err(refusal) => {
                if let JobRefusal::RepositoryFolder { problem } = &refusal {
                    self.repo_folder_problem = Some(problem.clone());
                }
                self.set_error_status(refusal.message(&title));
                self.last_refusal = Some(refusal);
                return false;
            }
        };
        self.clear_stale_repository_lock(&job_lock);
        self.settle_unfinished_history_step(&job_lock);
        // Pick up anything that window saved before working from our copy.
        self.reload_config_if_changed_on_disk();
        self.settle_interrupted_work(&job_lock);
        self.job_base = Some(self.config.clone());
        let mut cfg = self.config.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = JobCtx {
            tx: tx.clone(),
            db: self.db.clone(),
            running: self.running.clone(),
            host: self.ctx.host_dirs().clone(),
        };
        self.busy = true;
        self.busy_title = title.clone();
        self.rx = Some(rx);
        self.status_message = format!("{title}...");
        self.status_tone = StatusTone::Normal;
        self.push_log(LogLevel::Info, "job", format!("{title}..."));

        std::thread::spawn(move || {
            let event = match run_catching(|| work(&mut cfg, &ctx)) {
                JobEnd::Finished(result) => WorkerEvent::Done {
                    title,
                    config: Some(Box::new(cfg)),
                    result,
                },
                JobEnd::Panicked { message } => WorkerEvent::Crashed { title, message },
            };
            let _ = tx.send(event);
        });
        self.job_lock = Some(job_lock);
        true
    }

    /// A crash can leave a restore half done, or a trial started but never recorded. Only the
    /// window that holds the job lock settles that, before any new work starts.
    fn settle_interrupted_work(&mut self, job_lock: &crate::instance::JobLock) {
        let running = RunningGames::Known(&self.running);
        let report =
            crate::overwrite::recover_interrupted(&mut self.config, job_lock, running);
        for notice in &report.notices {
            let level = match notice.outcome {
                crate::overwrite::RecoveryOutcome::NeedsAttention => LogLevel::Error,
                _ => LogLevel::Warning,
            };
            self.push_log(level, "job", notice.message.clone());
        }
        if let Some(notice) = report.notices.last() {
            self.set_status_with_tone(
                notice.message.clone(),
                StatusTone::from(
                    notice.outcome == crate::overwrite::RecoveryOutcome::NeedsAttention,
                ),
            );
        }
        if report.config_changed && self.save_config().is_err() {
            return; // the notes stay, and the next job settles them again
        }
        // Only now: a note that went before the mark it left in the settings would lose it.
        report.discard_settled_notes();
    }

    /// A run that was stopped while it moved the history leaves the repository folder behind
    /// the last snapshot. Only the window that holds the job lock puts it back, before any new
    /// work starts.
    fn settle_unfinished_history_step(&mut self, job_lock: &crate::instance::JobLock) {
        match settle_unfinished_step(&self.config.local_repo_path, job_lock) {
            Ok(UnfinishedStep::PutBack) => self.push_log(
                LogLevel::Warning,
                "job",
                "An earlier run stopped while it was updating the saved history. The repository folder was put back to the last snapshot; nothing of yours was lost.".to_string(),
            ),
            Ok(UnfinishedStep::Nothing) => {}
            Err(err) => self.push_log(
                LogLevel::Warning,
                "job",
                format!(
                    "The repository folder could not be put back to the last snapshot: {err:#}"
                ),
            ),
        }
    }

    /// A crashed git can leave `.git/index.lock` behind, which makes every later backup fail.
    /// Only the window that holds the job lock may clear one, and only an old one.
    fn clear_stale_repository_lock(&mut self, job_lock: &crate::instance::JobLock) {
        match clear_stale_index_lock(&self.config.local_repo_path, job_lock) {
            Ok(IndexLockCleanup::Removed { age }) => self.push_log(
                LogLevel::Warning,
                "job",
                format!(
                    "Removed a leftover git lock file ({} minutes old) that was blocking backups.",
                    age.as_secs() / 60
                ),
            ),
            Ok(IndexLockCleanup::NoLock | IndexLockCleanup::LeftAlone) => {}
            Err(err) => self.push_log(
                LogLevel::Warning,
                "job",
                format!("A leftover git lock file could not be removed: {err:#}"),
            ),
        }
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
        let cfg_path = &self.ctx.paths().config_path;
        let disk_mtime = fs::metadata(cfg_path).and_then(|m| m.modified()).ok();
        if disk_mtime.is_none() || disk_mtime == self.config_mtime {
            return false;
        }
        let Ok(fresh) = self.ctx.config_store().load(cfg_path) else {
            return false;
        };
        self.config = fresh;
        self.settings_file.reloaded(&self.config);
        self.config_mtime = disk_mtime;
        true
    }

    /// Puts what the job changed onto the settings as they are now, which may hold edits
    /// the player made while it ran (see [`ConfigEdits`] for who wins when both changed a
    /// field).
    fn merge_job_config(&mut self, job: AppConfig) {
        // Settings saved by another window while the job ran are the starting point.
        self.reload_config_if_changed_on_disk();
        if let Some(base) = self.job_base.take() {
            ConfigEdits::between(&base, &job).apply_to(&mut self.config);
        }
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
                    self.status_tone = StatusTone::from(level == LogLevel::Error);
                }
                Ok(WorkerEvent::Done {
                    title,
                    config,
                    result,
                }) => {
                    self.busy = false;
                    keep = false;
                    match config {
                        Some(cfg) => self.merge_job_config(*cfg),
                        None => self.job_base = None,
                    }
                    // Merged and saved: other windows may work on the repository again.
                    self.job_lock = None;
                    match result {
                        Ok(out) => {
                            self.handle_payload(out.payload);
                            if !out.message.is_empty() {
                                self.set_status_with_tone(out.message, out.tone);
                            }
                        }
                        Err(err) => {
                            // A failed database load must not hold back scanning.
                            self.db_checked = true;
                            self.set_error_status(format!("{title} failed: {err:#}"))
                        }
                    }
                    // The job changed the repository: an answer already on its way is old.
                    self.cloud_facts_load.invalidate();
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
                Ok(WorkerEvent::Crashed { title, message }) => {
                    self.job_ended_without_result(&title, &message);
                    ctx.request_repaint();
                    keep = false;
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let title = self.busy_title.clone();
                    self.job_ended_without_result(&title, "its thread ended");
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.rx = Some(rx);
        }
    }

    /// A job panicked or vanished: its copy of the settings is dropped, the player's own
    /// edits stay in `self.config`, the lock is released and the error is shown and logged.
    fn job_ended_without_result(&mut self, title: &str, message: &str) {
        self.busy = false;
        self.job_base = None;
        self.job_lock = None;
        self.db_checked = true;
        let report = job_rules::crash_report(title, message);
        self.push_log(LogLevel::Error, "job", report.clone());
        self.set_error_status(report);
        self.cloud_facts_load.invalidate();
        self.refresh_cloud_facts();
        self.refresh_live_states();
    }

    /// Asks git about the repository (commits not uploaded, a remote without a sign-in) on
    /// another thread; [`Self::poll_cloud_facts`] picks the answer up. Asking again about the
    /// same repository while one answer is on its way waits for it, unless a job has just
    /// changed the repository.
    fn refresh_cloud_facts(&mut self) {
        let repo = self.config.local_repo_path.clone();
        let remote_configured = self.config.remote_configured();
        let wake_ctx = self.egui_ctx.clone();
        self.cloud_facts_load.request(
            (repo.clone(), remote_configured),
            move || CloudFacts {
                unpushed: unpushed_commit_count(&repo),
                needs_sign_in: !remote_configured
                    && repo.join(".git").exists()
                    && crate::git_ops::has_origin_remote(&repo),
            },
            move || wake_ctx.request_repaint(),
        );
    }

    fn poll_cloud_facts(&mut self) {
        if let Some((_, facts)) = self.cloud_facts_load.poll() {
            self.unpushed = facts.unpushed;
            self.cloud_needs_sign_in = facts.needs_sign_in;
        }
    }

    /// Reads the live state of every game again, on another thread (it looks at every save
    /// file); [`Self::poll_live_states`] picks the result up.
    fn refresh_live_states(&mut self) {
        let config = self.config.clone();
        let wake_ctx = self.egui_ctx.clone();
        // What was being read before this call may predate the change that asked for it.
        self.live_states_load.invalidate();
        self.live_states_load.request(
            (),
            move || {
                config
                    .games
                    .iter()
                    .filter(|g| !g.is_placeholder())
                    .map(|g| (g.id.clone(), live_state(&config, g)))
                    .collect()
            },
            move || wake_ctx.request_repaint(),
        );
    }

    fn poll_live_states(&mut self) {
        if let Some(((), states)) = self.live_states_load.poll() {
            self.live_states = states;
        }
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
            JobPayload::LabelSaved => {
                self.editing_label_commit = None;
                self.invalidate_timeline();
            }
            JobPayload::ProfileRenamed => {
                self.renaming_profile = None;
                self.profile_cache = None;
            }
            JobPayload::EditorSaved { path, note } => {
                self.load_into_editor(&path, EditorAnnounce::Quietly);
                self.set_editor_message(note, StatusTone::Normal);
                self.refresh_selected_game_files();
            }
            JobPayload::EditorRefused { message } => {
                self.set_editor_message(message, StatusTone::Error);
            }
            JobPayload::Sync(outcome) => self.handle_sync_payload(outcome),
            JobPayload::Scan(summary) => self.handle_scan_payload(summary),
            JobPayload::Db(db) => {
                self.db_checked = true;
                if db.is_some() {
                    self.db = db;
                }
            }
            JobPayload::RepoEnsure(plan) => self.handle_repo_ensure_payload(plan),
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
                self.handle_inspect_payload(inspection, commits_map);
            }
            JobPayload::Preview {
                game_id,
                commit,
                preview,
                mod_diff,
                version_mismatch,
            } => {
                if let Some(dialog) = self.trial_dialog.as_mut()
                    && dialog.game_id == game_id
                    && dialog.commit.commit_hash == commit
                {
                    dialog.preview = Some((*preview).clone());
                    dialog.mod_diff = mod_diff.clone();
                    dialog.version_mismatch = version_mismatch.clone();
                }
                if let Some(dialog) = self.restore_dialog.as_mut()
                    && dialog.game_id == game_id
                    && dialog.commit.commit_hash == commit
                {
                    dialog.preview = Some(*preview);
                    dialog.mod_diff = mod_diff;
                    dialog.version_mismatch = version_mismatch;
                }
            }
            JobPayload::PreviewFailed {
                game_id,
                commit,
                problem,
            } => {
                self.push_log(LogLevel::Error, "job", problem.clone());
                self.show_preview_problem(&game_id, &commit, problem);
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

    fn handle_sync_payload(&mut self, outcome: SyncOutcome) {
        if let Some(repo) = &outcome.public_repository {
            self.public_repo_prompt = Some(PublicRepoPrompt {
                repo: crate::remote_guard::GitHubRepo::from_slug(repo),
                remote_url: None,
            });
        }
        for note in &outcome.notes {
            self.push_log(LogLevel::Info, "sync", note.clone());
        }
        for w in outcome.warnings {
            if !self
                .warnings
                .iter()
                .any(|e| e.file_path == w.file_path && e.game_name == w.game_name)
            {
                self.warnings.push(w);
            }
        }
        if !outcome.adopted_from_cloud.is_empty() {
            let count = outcome.adopted_from_cloud.len();
            self.scan_banner = Some(format!(
                "{} from your other PC appeared. Install {} and their saves follow.",
                plural(count, Noun::GAME),
                if count == 1 { "it here" } else { "them here" }
            ));
            self.pending.push(Pending::Scan);
        }
    }

    fn handle_scan_payload(&mut self, summary: ScanSummary) {
        self.discovered_steam_accounts =
            gather_steam_accounts(&self.config.provider_libraries);
        for (id, det) in &summary.suggestions {
            self.suggestions.insert(id.clone(), det.clone());
        }
        self.untracked = summary.untracked.clone();
        let mut parts = Vec::new();
        if !summary.added.is_empty() {
            parts.push(format!(
                "{} found",
                plural(summary.added.len(), NEW_GAME_NOUN)
            ));
        }
        if !summary.located.is_empty() {
            parts.push(format!(
                "{} located",
                plural(summary.located.len(), Noun::GAME)
            ));
        }
        if !self.suggestions.is_empty() {
            let n = self.suggestions.len();
            parts.push(format!(
                "{} {} a more precise save location",
                plural(n, Noun::GAME),
                if n == 1 { "has" } else { "have" }
            ));
        }
        if !summary.needs_review.is_empty() {
            parts.push(format!("{} need a look", summary.needs_review.len()));
        }
        if !self.untracked.is_empty() {
            let n = self.untracked.len();
            parts.push(format!(
                "{} {} not protected yet",
                plural(n, INSTALLED_GAME_NOUN),
                if n == 1 { "is" } else { "are" }
            ));
        }
        if !summary.account_folders_added.is_empty() {
            parts.push(format!(
                "{} added (see Activity)",
                plural(summary.account_folders_added.len(), STEAM_FOLDER_NOUN)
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

    /// The job linked the repository where it could; what is left is asking about a public one.
    fn handle_repo_ensure_payload(&mut self, plan: job_rules::RepoConnection) {
        if let job_rules::RepoConnection::AskAboutPublic { remote_url, repo } = plan {
            // Not connected until the player has said that a public repository is fine.
            self.public_repo_prompt = Some(PublicRepoPrompt {
                repo: crate::remote_guard::GitHubRepo::from_slug(&repo),
                remote_url: Some(remote_url),
            });
        }
    }

    fn handle_inspect_payload(
        &mut self,
        inspection: RepoInspection,
        commits_map: HashMap<GameId, Vec<CommitInfo>>,
    ) {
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

    fn poll_watcher(&mut self) {
        let mut ended: Option<String> = None;
        if let Some(rx) = self.watch_rx.take() {
            loop {
                match rx.try_recv() {
                    Ok(WatchEvent::Stopped { reason }) => {
                        ended = Some(reason);
                        break;
                    }
                    Ok(event) => self.handle_watch_event(event),
                    Err(mpsc::TryRecvError::Empty) => {
                        self.watch_rx = Some(rx);
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        ended = Some("its thread ended without saying why".to_string());
                        break;
                    }
                }
            }
        }
        let now = Instant::now();
        if let Some(reason) = ended {
            self.watcher = None;
            self.watch_rx = None;
            if let Some(text) = self.watcher_supervisor.stopped(&reason, now) {
                self.push_log(LogLevel::Error, "watch", text.clone());
                self.set_error_status(text);
            }
        }
        if self.watcher_supervisor.restart_due(now) {
            self.restart_watcher(now);
        }
    }

    fn handle_watch_event(&mut self, event: WatchEvent) {
        match event {
            WatchEvent::LiveStates(states) => self.live_states = states,
            WatchEvent::Session(SessionEvent::Started { game_id }) => {
                self.handle_session_started(game_id);
            }
            WatchEvent::Session(SessionEvent::Ended {
                game_id,
                started_at,
            }) => {
                self.handle_session_ended(game_id, started_at);
            }
            WatchEvent::VersionChanged { game_id } => {
                self.handle_version_changed(game_id);
            }
            WatchEvent::Stopped { .. } => {}
        }
    }

    /// Starts a new watcher. Games that closed while there was none are settled first: the new
    /// watcher only reports what it sees from now on.
    fn restart_watcher(&mut self, now: Instant) {
        let (tx, rx) = mpsc::channel();
        let wake_ctx = self.egui_ctx.clone();
        let spawned = spawn_watcher(
            &self.config,
            tx,
            Box::new(move || wake_ctx.request_repaint()),
        );
        match spawned {
            Ok(handle) => {
                self.watcher = Some(handle);
                self.watch_rx = Some(rx);
                let text = self.watcher_supervisor.restarted(now);
                self.push_log(LogLevel::Info, "watch", text.clone());
                self.set_status(text);
                self.settle_games_closed_while_unwatched();
            }
            Err(err) => {
                let text = self
                    .watcher_supervisor
                    .restart_failed(&err.to_string(), now);
                self.push_log(LogLevel::Error, "watch", text.clone());
                self.set_error_status(text);
            }
        }
    }

    fn settle_games_closed_while_unwatched(&mut self) {
        let probes = crate::watcher::probes_for(&self.config.games);
        let still_running = crate::watcher::running_games(
            &probes,
            &crate::watcher::ProcessLister::new().cmdlines(),
        );
        let gone: Vec<GameId> = self
            .running
            .iter()
            .filter(|id| !still_running.contains(*id))
            .cloned()
            .collect();
        for game_id in gone {
            self.handle_session_ended(game_id, SystemTime::now());
        }
    }

    fn handle_session_started(&mut self, game_id: GameId) {
        if let Some(name) = self
            .config
            .games
            .iter()
            .find(|g| g.id == game_id)
            .map(|g| g.name.clone())
        {
            self.push_log(LogLevel::Info, "watch", format!("{name} started."));
        }
        // A RetroArch game with mouse look was started outside SaveVault: bring up
        // the bridge for this session (it exits again with RetroArch).
        let wants_bridge = self.config.games.iter().any(|g| {
            g.id == game_id && g.retroarch.as_ref().is_some_and(|m| m.kbm_enabled)
        });
        if wants_bridge {
            let cfg_path = &self.ctx.paths().config_path;
            let reg_path = crate::retroarch::kbm_profiles_path_for(cfg_path);
            let _ =
                crate::retroarch::sync_kbm_registry_for_config(cfg_path, &self.config);
            crate::retroarch::ensure_mkb_bridge_running(
                &reg_path,
                crate::retroarch::BridgeLifetime::EndsWithThisProcess,
            );
        }
        self.maybe_snapshot_before_updated_launch(&game_id);
        self.mark_trial_game_ran(&game_id);
        self.running.insert(game_id);
    }

    fn maybe_snapshot_before_updated_launch(&mut self, game_id: &GameId) {
        if !self.owns_background() || self.busy {
            return;
        }
        let Some(game) = self.config.games.iter().find(|g| g.id == *game_id).cloned()
        else {
            return;
        };
        if !game.enabled
            || game.trial.is_some()
            || game.is_placeholder()
            || game.version_tracking == VersionTracking::Off
        {
            return;
        }
        let roots = provider_roots_for(&self.config, game.provider);
        let Some(detected) = detect_installed_version_with_meta(&game, &roots) else {
            return;
        };
        let updated = game
            .version_state
            .installed
            .as_ref()
            .is_some_and(|prev| prev.key != detected.version.key);
        if !updated {
            return;
        }
        let live = live_state(&self.config, &game);
        if live.files == 0
            || game
                .sync_state
                .live_fingerprint
                .as_deref()
                .is_some_and(|recorded| live.is_unchanged_since(recorded))
        {
            return;
        }
        let title = format!("Before {} update to {}", game.name, detected.version.name);
        let remote = self.config.remote_mode();
        let gid = game.id;
        self.run_job(title.clone(), move |cfg, ctx| {
            let progress = |level: LogLevel, msg: &str| ctx.log(level, "sync", msg);
            let (remote, refused_public) = gate_public_repository(cfg, remote, ctx);
            let mut outcome = sync_games(
                cfg,
                std::slice::from_ref(&gid),
                SyncOptions {
                    remote,
                    progress: Some(&progress),
                    running: BTreeSet::new(),
                    store_pause: StorePause::Ignore,
                    subject_override: Some(title.clone()),
                    ..Default::default()
                },
            )?;
            outcome.public_repository = outcome.public_repository.or(refused_public);
            let message = format_sync_summary_message(&title, &outcome);
            let tone = StatusTone::from(
                outcome.push_error.is_some() || !outcome.conflicts.is_empty(),
            );
            Ok(JobOutput::with_tone(
                message,
                tone,
                JobPayload::Sync(outcome),
            ))
        });
    }

    fn handle_session_ended(&mut self, game_id: GameId, started_at: SystemTime) {
        self.running.remove(&game_id);
        let Some(game) = self.config.games.iter_mut().find(|g| g.id == game_id) else {
            return;
        };
        game.sync_state.last_played_at = Some(Utc::now());
        let version_updated =
            if game.trial.is_none() && game.version_tracking != VersionTracking::Off {
                mark_saves_written_by_installed(game);
                true
            } else {
                false
            };
        let game = game.clone();
        if version_updated {
            self.persist_config();
        }
        self.push_log(LogLevel::Info, "watch", format!("{} closed.", game.name));
        if game.trial.is_some() {
            // A game in a trial is never snapshotted; its changes are recorded and,
            // if asked, the saves from before the trial come back.
            if self.owns_background() {
                self.pending.push(Pending::Trial {
                    not_before: Instant::now() + POST_SESSION_DELAY,
                    game_id,
                });
            }
            return;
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

    fn handle_version_changed(&mut self, game_id: GameId) {
        if !self.owns_background() || self.running.contains(&game_id) {
            return;
        }
        let Some(game) = self.config.games.iter().find(|g| g.id == game_id) else {
            return;
        };
        if !game.enabled
            || game.trial.is_some()
            || game.is_placeholder()
            || game.version_tracking == VersionTracking::Off
        {
            return;
        }
        if self.pending.iter().any(|p| {
            matches!(p, Pending::Sync { ids, .. } if ids == std::slice::from_ref(&game_id))
        }) {
            return;
        }
        self.pending.push(Pending::Sync {
            not_before: Instant::now() + Duration::from_secs(2),
            ids: vec![game_id],
            title: format!("Backing up {} after update", game.name),
        });
    }

    fn pump_pending(&mut self, ctx: &egui::Context) {
        if self.pending.is_empty() {
            return;
        }
        if self.busy {
            return;
        }
        if crate::instance::JobLockSpec::for_repository(&self.config.local_repo_path)
            .is_held()
        {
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
        let Some(index) = ready else {
            ctx.request_repaint_after(Duration::from_millis(500));
            return;
        };
        let item = self.pending.remove(index);
        self.last_refusal = None;
        self.start_pending(item.clone());
        // Another window may have taken the lock since it was looked at: that is no reason
        // to lose an after-play snapshot.
        let refusal = self.last_refusal.take();
        if job_rules::requeue_if_refused(
            &mut self.pending,
            index,
            item,
            refusal.as_ref(),
        ) == job_rules::Queued::Kept
        {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn start_pending(&mut self, item: Pending) {
        match item {
            Pending::Sync { ids, title, .. } => self.start_sync(SyncRequest {
                ids,
                label: None,
                title,
                kind: SyncKind::Automatic,
            }),
            Pending::Learn { game_id, since, .. } => self.start_learn(game_id, since),
            Pending::Scan => self.start_scan(ScanMode::Quiet),
            Pending::Trial { game_id, .. } => self.begin_trial_game_closed(game_id),
            Pending::SettleTrials => self.begin_settle_trials(),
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
            self.start_sync(SyncRequest {
                ids: due,
                label: None,
                title: "Scheduled check".to_string(),
                kind: SyncKind::Automatic,
            });
        }
    }

    /// Snapshots `req.ids`. `Automatic` passes leave running games for later.
    fn start_sync(&mut self, req: SyncRequest) {
        let SyncRequest {
            ids,
            label,
            title,
            kind,
        } = req;
        if ids.is_empty() {
            return;
        }
        let remote = self.config.remote_mode();
        self.run_job(title.clone(), move |cfg, ctx| {
            let progress = |level: LogLevel, msg: &str| ctx.log(level, "sync", msg);
            let (remote, refused_public) = gate_public_repository(cfg, remote, ctx);
            let mut outcome = sync_games(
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
            outcome.public_repository = outcome.public_repository.or(refused_public);
            let message = format_sync_summary_message(&title, &outcome);
            let tone = StatusTone::from(
                outcome.push_error.is_some() || !outcome.conflicts.is_empty(),
            );
            Ok(JobOutput::with_tone(
                message,
                tone,
                JobPayload::Sync(outcome),
            ))
        });
    }

    fn start_scan(&mut self, mode: ScanMode) {
        self.run_job("Looking for games", move |cfg, ctx| {
            let scanned = scan_installed_games_on(
                &ctx.host,
                &cfg.provider_libraries,
                ctx.db.as_deref(),
                cfg.config_roots(),
            );
            let summary = merge_scan_results_on(&ctx.host, cfg, scanned);
            let message = if mode == ScanMode::Quiet
                && summary.added.is_empty()
                && summary.located.is_empty()
            {
                String::new()
            } else {
                format!(
                    "Found {}: {} new, {} tracked in total.",
                    plural(summary.installed, INSTALLED_GAME_NOUN),
                    summary.added.len(),
                    cfg.games.len()
                )
            };
            Ok(JobOutput::with(message, JobPayload::Scan(summary)))
        });
    }

    fn scan_libraries_into_config(&mut self) {
        self.start_scan(ScanMode::Interactive);
    }

    fn start_db_load(&mut self) {
        let allow_download = self.config.auto_update_detection_db;
        let dir = self.ctx.paths().db_dir.clone();
        let fallback_dir = dir.clone();
        let started = self.run_job("Loading save location database", move |_, ctx| {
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
            let db = SaveDb::load_cached(&dir).map(Arc::new);
            let note = if refresh_failed && db.is_none() {
                "The save location database downloads when SaveVault can reach the internet; until then it uses its own scan."
            } else {
                ""
            };
            Ok(JobOutput::with(note.to_string(), JobPayload::Db(db)))
        });
        if !started && !self.busy {
            // Another window is busy: use the database already on disk instead of waiting.
            self.db = SaveDb::load_cached(&fallback_dir).map(Arc::new);
            self.db_checked = true;
        }
    }

    fn start_db_update(&mut self) {
        let dir = self.ctx.paths().db_dir.clone();
        self.run_job("Updating save location database", move |_, _| {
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
        self.run_job("Learning where the game saves", move |cfg, ctx| {
            let Some(game) = cfg.games.iter_mut().find(|g| g.id == game_id) else {
                return Ok(JobOutput::ok(""));
            };
            let pctx = PathContext::for_game_on(&ctx.host, game);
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
            preview_problem: None,
            mod_diff: ModDiff::default(),
            version_mismatch: None,
        });
        self.spawn_preview_job(game_id, hash);
    }

    /// Compares snapshot `hash` with the live files; the result fills whichever dialog asked.
    fn spawn_preview_job(&mut self, game_id: GameId, hash: String) {
        let (failed_game, failed_hash) = (game_id.clone(), hash.clone());
        let started = self.run_job("Comparing snapshot", move |cfg, _| {
            let preview = match preview_restore(cfg, &game_id, &Revision::new(&hash)) {
                Ok(preview) => preview,
                Err(err) => {
                    return Ok(JobOutput::with_tone(
                        "",
                        StatusTone::Error,
                        JobPayload::PreviewFailed {
                            game_id,
                            commit: hash,
                            problem: format!(
                                "The saves could not be compared: {err:#}"
                            ),
                        },
                    ));
                }
            };
            let game = cfg.games.iter().find(|g| g.id == game_id);
            let current = game.and_then(|g| scan_mod_fingerprint(&g.mod_sources));
            let mod_diff = if preview.snapshot_mods.is_some() || current.is_some() {
                diff_fingerprints(preview.snapshot_mods.as_ref(), current.as_ref())
            } else {
                ModDiff::default()
            };
            let installed = game.and_then(|g| {
                if g.version_tracking == VersionTracking::Off {
                    return None;
                }
                let roots = provider_roots_for(cfg, g.provider);
                detect_installed_version_with_meta(g, &roots)
                    .map(|d| d.version)
                    .or_else(|| g.version_state.installed.clone())
            });
            let version_mismatch =
                version_mismatch(preview.snapshot_version.as_ref(), installed.as_ref());
            Ok(JobOutput::with(
                "",
                JobPayload::Preview {
                    game_id,
                    commit: hash,
                    preview: Box::new(preview),
                    mod_diff,
                    version_mismatch,
                },
            ))
        });
        if !started && let Some(refusal) = self.last_refusal.clone() {
            self.show_preview_problem(
                &failed_game,
                &failed_hash,
                refusal.message("The comparison"),
            );
        }
    }

    /// Fills the restore or trial dialog that waits for the comparison of `commit` with what
    /// went wrong, instead of leaving it spinning.
    fn show_preview_problem(
        &mut self,
        game_id: &GameId,
        commit: &str,
        problem: String,
    ) {
        if let Some(dialog) = self.restore_dialog.as_mut()
            && dialog.game_id == *game_id
            && dialog.commit.commit_hash == commit
        {
            dialog.preview_problem = Some(problem.clone());
        }
        if let Some(dialog) = self.trial_dialog.as_mut()
            && dialog.game_id == *game_id
            && dialog.commit.commit_hash == commit
        {
            dialog.preview_problem = Some(problem);
        }
    }

    fn start_rollback(&mut self, game_id: GameId, commit_hash: String) {
        let short = commit_hash[..commit_hash.len().min(7)].to_string();
        let remote = self.config.remote_mode();
        self.run_job(format!("Restoring snapshot {short}"), move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let count = rollback_game_to_commit(
                cfg,
                &game_id,
                &Revision::new(&commit_hash),
                remote,
                RunningGames::Known(&ctx.running),
            )?;
            Ok(JobOutput::with(
                format!(
                    "Restored {}. Your previous files are kept under Safety backups.",
                    plural(count, Noun::FILE),
                ),
                JobPayload::Refresh,
            ))
        });
    }

    fn start_resolve_conflict(&mut self, game_id: GameId, choice: ConflictChoice) {
        let remote = self.config.remote_mode();
        self.run_job("Resolving save conflict", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            match choice {
                ConflictChoice::UseCloud => {
                    let running = RunningGames::Known(&ctx.running);
                    let n = resolve_conflict_use_cloud(cfg, &game_id, remote, running)?;
                    Ok(JobOutput::with(
                        format!(
                            "Now using the cloud saves ({}). This PC's version is kept under Safety backups.",
                            plural(n, Noun::FILE),
                        ),
                        JobPayload::Refresh,
                    ))
                }
                ConflictChoice::UseLocal => {
                    resolve_conflict_keep_local(cfg, &game_id, remote)?;
                    Ok(JobOutput::with(
                        "Kept this PC's saves. The other version stays in the timeline.",
                        JobPayload::Refresh,
                    ))
                }
            }
        });
    }

    fn start_switch_profile(&mut self, game_id: GameId, profile_id: String) {
        if self.running.contains(&game_id) {
            self.set_error_status("Close the game before switching profiles.");
            return;
        }
        let remote = self.config.remote_mode();
        self.run_job("Switching profile", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let running = RunningGames::Known(&ctx.running);
            let n = switch_profile(cfg, &game_id, &profile_id, remote, running)?;
            let name = cfg
                .games
                .iter()
                .find(|g| g.id == game_id)
                .map(|g| g.profile_name(&profile_id))
                .unwrap_or_default();
            Ok(JobOutput::with(
                format!(
                    "Now playing as \"{name}\" ({} put in place).",
                    plural(n, Noun::FILE),
                ),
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
            self.set_error_status("Close the game before switching profiles.");
            self.new_profile = draft;
            return;
        }
        let remote = self.config.remote_mode();
        self.run_job("Creating profile", move |cfg, ctx| {
            let id = create_profile(cfg, &game_id, &draft.name, &draft.note, start)?;
            if draft.switch_after {
                let remote = ctx.upload_mode(cfg, remote);
                let running = RunningGames::Known(&ctx.running);
                switch_profile(cfg, &game_id, &id, remote, running)?;
            }
            Ok(JobOutput::with(
                format!("Profile \"{}\" created.", draft.name.trim()),
                JobPayload::Refresh,
            ))
        });
    }

    /// Writes an edit of a save file. A file of a tracked game goes through the same routine
    /// as a restore (not while the game runs, safety zip first); either way it is refused when
    /// the file is no longer what was opened.
    fn start_editor_save(&mut self, edit: EditorSave) {
        self.run_job("Saving the edited file", move |cfg, ctx| {
            let request = EditRequest {
                path: &edit.path,
                format: edit.format,
                content: &edit.content,
                opened_as: &edit.opened_as,
                backup: edit.backup,
            };
            let running = RunningGames::Known(&ctx.running);
            Ok(match write_edit(cfg, &request, running) {
                Ok(done) => JobOutput::with(
                    "",
                    JobPayload::EditorSaved {
                        note: saved_edit_note(&edit.path, &done),
                        path: edit.path.clone(),
                    },
                ),
                Err(refused) => JobOutput::with(
                    "",
                    JobPayload::EditorRefused {
                        message: format!("The file was not saved. {refused}"),
                    },
                ),
            })
        });
    }

    fn start_delete_profile(&mut self, game_id: GameId, profile_id: String) {
        self.run_job("Deleting profile", move |cfg, _| {
            delete_profile(cfg, &game_id, &profile_id)?;
            Ok(JobOutput::with("Profile deleted.", JobPayload::Refresh))
        });
    }

    /// Labels change the repository's catalog and commit it, so they wait for the job lock
    /// like every other write to the repository.
    fn start_save_label(&mut self, game_id: GameId, commit: String, label: String) {
        self.run_job("Saving the label", move |cfg, _| {
            set_save_state_label(cfg, &game_id, &Revision::new(&commit), &label)?;
            let message = if label.trim().is_empty() {
                "Label cleared."
            } else {
                "Label saved."
            };
            Ok(JobOutput::with(message, JobPayload::LabelSaved))
        });
    }

    fn start_rename_profile(
        &mut self,
        game_id: GameId,
        profile_id: String,
        name: String,
    ) {
        self.run_job("Renaming the profile", move |cfg, _| {
            rename_profile(cfg, &game_id, &profile_id, &name)?;
            Ok(JobOutput::with(
                "Profile renamed.",
                JobPayload::ProfileRenamed,
            ))
        });
    }

    fn start_undo_from_safety(&mut self, game_id: GameId, zip: PathBuf) {
        if self.running.contains(&game_id) {
            self.set_error_status("Close the game first.");
            return;
        }
        self.run_job("Putting safety backup back", move |cfg, ctx| {
            let game = cfg
                .games
                .iter()
                .find(|g| g.id == game_id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Game not found"))?;
            let running = RunningGames::Known(&ctx.running);
            let n = undo_from_safety_backup(cfg, &game, &zip, running)?;
            Ok(JobOutput::with(
                format!("Put back {} from the safety backup.", plural(n, Noun::FILE)),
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
                "Exported {} to {}.",
                plural(n, Noun::FILE),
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
        self.run_job("Removing game", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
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
            Ok(JobOutput::with_tone(
                message,
                StatusTone::from(outcome.push_error.is_some()),
                JobPayload::Refresh,
            ))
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
        self.run_job(format!("Deleting snapshot {short}"), move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let outcome = delete_snapshot(
                cfg,
                &game_id,
                &profile_id,
                &Revision::new(&commit_hash),
                remote,
            )?;
            let cloud = match (outcome.uploaded, &outcome.upload_error) {
                (Some(true), _) => " Cloud copy updated.".to_string(),
                (Some(false), Some(err)) => {
                    format!(" Cloud upload failed ({err}); it will retry on next sync.")
                }
                _ => String::new(),
            };
            let message = format!(
                "Deleted snapshot {short} ({} remain; repo {} -> {}). Your save files on disk were not touched.{cloud}",
                outcome.remaining_snapshots,
                human_bytes(outcome.repository_bytes_before),
                human_bytes(outcome.repository_bytes_after),
            );
            Ok(JobOutput::with_tone(
                message,
                StatusTone::from(outcome.upload_error.is_some()),
                JobPayload::Refresh,
            ))
        });
    }

    fn start_purge_game(&mut self, game_id: GameId, tracking: GameTracking) {
        self.pending_remove_game_id = None;
        self.purge_game_dialog = None;
        let remote = self.config.remote_mode();
        self.run_job("Deleting all game backups", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let outcome = purge_game_backups(cfg, &game_id, tracking, remote)?;
            let cloud = match (outcome.uploaded, &outcome.upload_error) {
                (Some(true), _) => " Cloud copy updated.".to_string(),
                (Some(false), Some(err)) => {
                    format!(" Cloud upload failed ({err}); it will retry on next sync.")
                }
                _ => String::new(),
            };
            let removed_note = if outcome.removed_from_config {
                " Game removed from tracking."
            } else {
                ""
            };
            let message = format!(
                "Deleted all backups for '{}' ({}, {}; repo {} -> {}).{removed_note} Your save files on disk were not touched.{cloud}",
                outcome.game_name,
                plural(outcome.safety_backups_deleted, SAFETY_ZIP_NOUN),
                plural(outcome.trials_deleted, TRIAL_LOG_NOUN),
                human_bytes(outcome.repository_bytes_before),
                human_bytes(outcome.repository_bytes_after),
            );
            Ok(JobOutput::with_tone(
                message,
                StatusTone::from(outcome.upload_error.is_some()),
                JobPayload::Refresh,
            ))
        });
    }

    /// Folds snapshots older than `keep_days` (labelled ones are kept) after a full safety copy.
    fn start_compact_history(&mut self, keep_days: u32) {
        let remote = self.config.remote_mode();
        self.run_job("Compacting snapshot history", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let message = match crate::sync_engine::compact_snapshot_history(cfg, keep_days, remote)? {
                None => format!("Nothing to compact: no unlabelled snapshots are older than {keep_days} days."),
                Some(s) => {
                    let cloud = match (s.uploaded, &s.upload_error) {
                        (Some(true), _) => " The cloud copy was replaced; other PCs follow on their next sync.".to_string(),
                        (Some(false), Some(err)) => format!(" Uploading failed ({err}); it will be retried on the next sync."),
                        _ => String::new(),
                    };
                    format!(
                        "Folded {}; {} remain. Repository: {} -> {}. A full copy of the old history is in {} (delete it to free the space).{cloud}",
                        plural(s.removed_snapshots, OLD_SNAPSHOT_NOUN),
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
            self.set_error_status(
                "That game is running. Close it first, or it will overwrite the imported saves.",
            );
            return;
        }
        let remote = self.config.remote_mode();
        self.run_job("Importing from Ludusavi", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let running = RunningGames::Known(&ctx.running);
            let outcome =
                crate::ludusavi_import::import_into_game(cfg, &backup_dir, &game_id, running)?;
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
                format!(
                    " {} fit none of this game's folders and stayed out.",
                    plural(outcome.unmatched.len(), Noun::FILE),
                )
            };
            Ok(JobOutput::with(
                format!(
                    "Imported {} from Ludusavi. The previous files are in the safety backups.{left_out}",
                    plural(outcome.restored, Noun::FILE),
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
                        "{} saved on another PC were added to your list.",
                        plural(added.len(), Noun::GAME),
                    )
                },
                JobPayload::Refresh,
            ))
        });
    }

    fn start_reinstate(&mut self, source: Option<String>, fallback_dir: PathBuf) {
        self.run_job(
            "Restoring everything from the repository",
            move |cfg, ctx| {
                let src_opt =
                    source.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let running = RunningGames::Known(&ctx.running);
                let out =
                    reinstate_full_structure(cfg, src_opt, &fallback_dir, running)?;
                let mut message = format!(
                    "Restored {}, {}, and imported {}.",
                    plural(out.games_reinstated, Noun::GAME),
                    plural(out.files_restored, Noun::FILE),
                    plural(out.labels_restored, Noun::SAVE_LABEL),
                );
                if !out.skipped.is_empty() {
                    let names: Vec<String> = out
                        .skipped
                        .iter()
                        .map(|(id, reason)| format!("{id} ({reason})"))
                        .collect();
                    message.push_str(&format!(" Left alone: {}.", names.join(", ")));
                }
                Ok(JobOutput::with(message, JobPayload::Refresh))
            },
        );
    }

    fn start_inspect_external(&mut self, source: String) {
        let cache_dir = self.ctx.paths().data_dir.join("external_repo_cache");
        self.run_job("Inspecting shared repository", move |cfg, _| {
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
                format!(
                    "Inspected shared repository: found {}.",
                    plural(count, Noun::GAME),
                ),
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
        self.run_job(title.clone(), move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let running = RunningGames::Known(&ctx.running);
            let out = import_game_from_external_repo(
                cfg,
                &ext_repo_path,
                &req,
                remote,
                running,
            )?;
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
            move |cfg, ctx| {
                let remote = ctx.upload_mode(cfg, remote);
                let mut imported = 0usize;
                let mut left_alone: Vec<String> = Vec::new();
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
                    let name = req.source_game.name.clone();
                    let running = RunningGames::Known(&ctx.running);
                    match import_game_from_external_repo(
                        cfg,
                        &ext_repo_path,
                        &req,
                        remote,
                        running,
                    ) {
                        Ok(_) => imported += 1,
                        Err(err) => left_alone.push(format!("{name}: {err:#}")),
                    }
                }
                let mut message = format!(
                    "Imported {} from the shared repository.",
                    plural(imported, Noun::GAME),
                );
                if !left_alone.is_empty() {
                    message
                        .push_str(&format!(" Left alone: {}", left_alone.join("; ")));
                }
                Ok(JobOutput::with(message, JobPayload::Refresh))
            },
        );
    }

    fn start_online_import(&mut self, req: OnlineSaveImportRequest) {
        let title = format!("Import save for {}", req.game_name);
        let remote = self.config.remote_mode();
        self.run_job(title.clone(), move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let running = RunningGames::Known(&ctx.running);
            let out = import_online_save(cfg, &req, remote, running)?;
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
            move |cfg, ctx| {
                let remote_url_opt = remote_url_for_auth(&owner, &repo_name, &cfg.auth);
                let res = ensure_remote_repo_exists(
                    &owner,
                    &repo_name,
                    cfg.auth.pat_token(),
                    &cfg.auth,
                )?;
                let (message, tone) = match &res {
                    RepoEnsureResult::AlreadyExists { remote_url } => (
                        format!("Connected. Repository found: {remote_url}"),
                        StatusTone::Normal,
                    ),
                    RepoEnsureResult::CreatedPrivate { remote_url } => (
                        format!("Created private GitHub repository: {remote_url}"),
                        StatusTone::Normal,
                    ),
                    RepoEnsureResult::ExistsButPublic { repo, .. } => (
                        crate::remote_guard::public_repository_warning(
                            &crate::remote_guard::GitHubRepo::from_slug(repo),
                        ),
                        StatusTone::Error,
                    ),
                    RepoEnsureResult::NeedsPatOrManual { message, .. } => {
                        (message.clone(), StatusTone::Error)
                    }
                };
                let plan = job_rules::plan_repo_connection(
                    cfg,
                    &res,
                    remote_url_opt.as_deref(),
                );
                if let job_rules::RepoConnection::Connect { remote_url } = &plan {
                    link_local_repository(cfg, remote_url, ctx);
                }
                Ok(JobOutput::with_tone(
                    message,
                    tone,
                    JobPayload::RepoEnsure(plan),
                ))
            },
        );
    }

    // ---- Chrome ------------------------------------------------------------------------

    /// Re-reads the desktop's light/dark preference every 10 s while the theme follows the
    /// system, so switching the desktop's theme carries over without a restart.
    fn refresh_desktop_theme(&mut self) {
        if let Some(((), theme)) = self.desktop_theme_load.poll() {
            self.desktop_theme = theme;
        }
        if self.config.theme_mode.is_some()
            || self.desktop_theme_read.elapsed() < Duration::from_secs(10)
        {
            return;
        }
        self.desktop_theme_read = Instant::now();
        let wake_ctx = self.egui_ctx.clone();
        self.desktop_theme_load
            .request((), theme::read_desktop_theme, move || {
                wake_ctx.request_repaint()
            });
    }

    pub(super) fn apply_ui_scale(
        &mut self,
        ctx: &egui::Context,
        scale: f32,
        persistence: ScalePersistence,
    ) {
        let clamped = crate::models::clamp_ui_scale(scale);
        self.config.ui_scale = clamped;
        self.ui_scale_draft = clamped;
        self.applied_ui_scale = clamped;
        self.ui_scale_dirty = false;
        self.ui_scale_pending = (ctx.zoom_factor() - clamped).abs() > 0.005;
        ctx.set_zoom_factor(clamped);
        if persistence == ScalePersistence::Save {
            self.persist_config();
        }
    }

    fn sync_ui_scale(&mut self, ctx: &egui::Context) {
        if self.ui_scale_pending {
            if (ctx.zoom_factor() - self.applied_ui_scale).abs() < 0.005 {
                self.ui_scale_pending = false;
            }
            return;
        }
        if self.ui_scale_dragging || self.ui_scale_dirty {
            return;
        }
        if (self.config.ui_scale - self.applied_ui_scale).abs() > 0.005 {
            self.apply_ui_scale(
                ctx,
                self.config.ui_scale,
                ScalePersistence::SessionOnly,
            );
            return;
        }
        let current_zoom = ctx.zoom_factor();
        if (current_zoom - self.applied_ui_scale).abs() > 0.005 {
            let clamped = crate::models::clamp_ui_scale(current_zoom);
            self.config.ui_scale = clamped;
            self.ui_scale_draft = clamped;
            self.applied_ui_scale = clamped;
            if (clamped - current_zoom).abs() > 0.005 {
                ctx.set_zoom_factor(clamped);
                self.ui_scale_pending = true;
            }
            self.persist_config();
        }
    }

    fn render_top_bar_tabs(
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        active_tab: &mut AppTab,
        attention: usize,
        vp: crate::ui::ViewportClass,
    ) -> (Vec<egui::Rect>, bool) {
        let mut tab_rects = Vec::with_capacity(5);
        let mut left_settings = false;
        ui.scope(|ui| {
            if vp == crate::ui::ViewportClass::Compact {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.spacing_mut().button_padding = egui::vec2(7.0, 5.0);
            } else {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.spacing_mut().button_padding = egui::vec2(10.0, 6.0);
            }
            ui.horizontal(|ui| {
                for tab in [
                    AppTab::Games,
                    AppTab::Import,
                    AppTab::SaveEditor,
                    AppTab::Logs,
                    AppTab::Settings,
                ] {
                    let selection = PillSelection::from(*active_tab == tab);
                    let label = top_bar_tab_label(tab, attention, vp);
                    let resp = SegmentedPill::new(&label, selection).show(ui, pal);
                    tab_rects.push(resp.rect);
                    if resp.clicked() {
                        *active_tab = tab;
                        if tab != AppTab::Settings {
                            left_settings = true;
                        }
                    }
                }
            });
        });
        (tab_rects, left_settings)
    }

    /// Global backup button + optional running job indicator (laid out right-to-left).
    fn render_top_bar_actions(
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        spec: TopBarActionSpec<'_>,
    ) -> (bool, egui::Rect) {
        let btn_label = match spec.vp {
            crate::ui::ViewportClass::Compact => "Backup",
            crate::ui::ViewportClass::Medium => "Back up all",
            crate::ui::ViewportClass::Wide => "Back up everything",
        };
        let btn_resp = if spec.active_tab == AppTab::Games {
            ActionButton::primary(btn_label)
        } else {
            ActionButton::secondary(btn_label)
        }
        .state(spec.backup_state)
        .show(ui, pal)
        .on_hover_text("Snapshot every tracked game now (only what changed is stored)");
        let clicked = btn_resp.clicked();
        let mut combined_rect = btn_resp.rect;
        if let Some(busy_title) = spec.busy_title {
            if spec.vp != crate::ui::ViewportClass::Compact {
                let text = egui::RichText::new(busy_title)
                    .small()
                    .color(pal.accent_text);
                let max_w = ui.available_width().clamp(0.0, 160.0);
                if max_w >= 48.0 {
                    let lbl = ui
                        .add_sized([max_w, 18.0], egui::Label::new(text).truncate())
                        .on_hover_text(busy_title);
                    combined_rect = combined_rect.union(lbl.rect);
                }
            }
            combined_rect = combined_rect.union(ui.spinner().rect);
        }
        (clicked, combined_rect)
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let vp = crate::ui::ViewportClass::from_width(ui.available_width());
        let frame = egui::Frame::new()
            .fill(pal.glass_3)
            .stroke(egui::Stroke::new(1.0, pal.border_strong))
            .corner_radius(egui::CornerRadius::same(5))
            .inner_margin(if vp.is_compact() {
                egui::Margin::symmetric(8, 4)
            } else {
                egui::Margin::symmetric(10, 6)
            });

        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let protectable: Vec<GameId> = self
                .config
                .games
                .iter()
                .filter(|g| g.enabled && !g.is_placeholder())
                .filter(|g| self.config.store_state(g.provider) == StoreState::On)
                .map(|g| g.id.clone())
                .collect();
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
            let waiting_title = job_rules::waiting_to_close_label(&self.busy_title);
            let busy_title = match (self.busy, self.close_after_job) {
                (false, _) => None,
                (true, false) => Some(self.busy_title.as_str()),
                (true, true) => Some(waiting_title.as_str()),
            };
            let active_tab_before = self.active_tab;
            let mut active_tab = self.active_tab;
            let mut backup_clicked = false;
            let mut left_settings = false;
            let backup_state = ButtonState::from(!self.busy && !protectable.is_empty());

            egui::Sides::new().shrink_left().height(30.0).show(
                ui,
                |ui| {
                    paint_logo_mark(ui, pal);
                    if !vp.is_compact() {
                        page_title(ui, pal, APP_NAME);
                        ui.separator();
                    }
                    let (_, left) = Self::render_top_bar_tabs(
                        ui,
                        pal,
                        &mut active_tab,
                        attention,
                        vp,
                    );
                    left_settings = left;
                },
                |ui| {
                    let (clicked, _) = Self::render_top_bar_actions(
                        ui,
                        pal,
                        TopBarActionSpec {
                            vp,
                            active_tab: active_tab_before,
                            busy_title,
                            backup_state,
                        },
                    );
                    backup_clicked = clicked;
                },
            );

            self.active_tab = active_tab;
            if left_settings {
                self.settings_highlight = None;
                self.scroll_to_settings_highlight = false;
            }
            if backup_clicked {
                self.start_sync(SyncRequest {
                    ids: protectable,
                    label: None,
                    title: "Back up everything".to_string(),
                    kind: SyncKind::Bulk,
                });
            }
        });
    }

    fn cloud_status_badge(&self) -> (String, BadgeStyle) {
        if self.cloud_needs_sign_in {
            ("CLOUD: SIGN-IN NEEDED".to_string(), BadgeStyle::Subtle)
        } else if !self.config.remote_configured() {
            ("ON THIS PC ONLY".to_string(), BadgeStyle::Subtle)
        } else if !self.config.sync_enabled {
            ("CLOUD: PAUSED".to_string(), BadgeStyle::Subtle)
        } else if self.unpushed > 0 {
            (
                format!("CLOUD: {} TO UPLOAD", self.unpushed),
                BadgeStyle::Accent,
            )
        } else {
            ("CLOUD: IN SYNC".to_string(), BadgeStyle::Accent)
        }
    }

    fn render_bottom_status_bar(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let vp = crate::ui::ViewportClass::from_width(ui.available_width());
        let (cloud_text, cloud_style) = self.cloud_status_badge();
        let protected = self
            .config
            .games
            .iter()
            .filter(|g| matches!(self.health_of(g), GameHealth::Protected))
            .count();
        let enabled_count = self.config.games.iter().filter(|g| g.enabled).count();
        let playing_count = self.running.len();
        let cloud_needs_sign_in = self.cloud_needs_sign_in;
        let watcher_notice = self.watcher_supervisor.notice(Instant::now());
        let status_color = match self.status_tone {
            StatusTone::Error => pal.error_fg,
            StatusTone::Normal => pal.ok_fg,
        };
        let mut open_cloud_settings = false;

        let bar_frame = egui::Frame::new()
            .fill(pal.glass_3)
            .stroke(egui::Stroke::new(1.0, pal.border_strong))
            .corner_radius(egui::CornerRadius::same(5))
            .inner_margin(egui::Margin::symmetric(8, 3));

        bar_frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Sides::new().shrink_right().height(22.0).show(
                ui,
                |ui| {
                    Badge::new(&cloud_text, cloud_style).show(ui, pal);
                    if cloud_needs_sign_in
                        && ui
                            .small_button(if vp.is_compact() {
                                "Fix"
                            } else {
                                "Fix in Settings"
                            })
                            .on_hover_text("Your snapshots have a cloud repository, but SaveVault has no working sign-in for it. Snapshots are kept on this PC until that is fixed.")
                            .clicked()
                    {
                        open_cloud_settings = true;
                    }
                    Badge::subtle(&format!("{protected}/{enabled_count} PROTECTED"))
                        .show(ui, pal);
                    if playing_count > 0 {
                        Badge::accent(&format!("{playing_count} PLAYING")).show(ui, pal);
                    }
                    if let Some(notice) = &watcher_notice {
                        ui.scope(|ui| {
                            Badge::accent("AUTO-BACKUP PAUSED").show(ui, pal);
                        })
                        .response
                        .on_hover_text(notice);
                    }
                },
                |ui| {
                    ui.with_layout(
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&self.status_message)
                                        .small()
                                        .color(status_color),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&self.status_message);
                        },
                    );
                },
            );
        });

        if open_cloud_settings {
            self.active_tab = AppTab::Settings;
            self.settings_section = SettingsSection::Cloud;
            self.settings_highlight = Some(SettingsHighlight::CloudSignIn);
            self.scroll_to_settings_highlight = true;
        }
    }

    fn render_warnings_banner(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        self.render_shared_folders_warning(ui, pal);
        self.render_large_file_warnings(ui, pal);
    }

    fn render_shared_folders_warning(&self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        if self.shared_folders.is_empty() {
            return;
        }
        warning_banner_frame(pal).show(ui, |ui| {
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
                    egui::RichText::new(format!(
                        "- {}: {}",
                        shared.folder.display(),
                        shared.games.join(", ")
                    ))
                    .small(),
                );
            }
        });
        ui.add_space(6.0);
    }

    fn render_large_file_warnings(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        if self.warnings.is_empty() {
            return;
        }
        warning_banner_frame(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut dismiss_warnings = false;
            let mut open_settings = false;
            let warn_count = self.warnings.len();
            SplitHeader::new("warnings_banner_header")
                .row_height(28.0)
                .stack_below(420.0)
                .wheel(ScrollWheelBehavior::Horizontal)
                .show(
                    ui,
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
                self.settings_section = SettingsSection::General;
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
                    if ActionButton::secondary("Stop tracking, keep backups")
                        .state(ButtonState::from(!self.busy))
                        .show(ui, pal)
                        .clicked()
                    {
                        choice = Some(RemoveChoice::KeepBackups);
                    }
                    if ActionButton::danger("Stop tracking & delete all backups")
                        .state(ButtonState::from(!self.busy && !in_trial))
                        .show(ui, pal)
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
                        Badge::accent(lbl).show(ui, pal);
                    }
                    if let Some(m) = &dialog.commit.machine {
                        Badge::subtle(m).show(ui, pal);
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
                    if ActionButton::danger("Delete permanently")
                        .state(ButtonState::from(!self.busy && !in_trial))
                        .show(ui, pal)
                        .clicked()
                    {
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
                        "Repository folder: {} · {} · {}",
                        subpath.display(),
                        plural(safety_count, SAFETY_BACKUP_ZIP_NOUN),
                        plural(trial_count, TRIAL_LOG_NOUN),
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
                    if ActionButton::secondary("Delete all backups, keep tracking")
                        .state(ButtonState::from(!self.busy && !in_trial))
                        .show(ui, pal)
                        .clicked()
                    {
                        choice = Some(PurgeChoice::KeepTracked);
                    }
                    if ActionButton::danger("Delete all backups & remove game")
                        .state(ButtonState::from(!self.busy && !in_trial))
                        .show(ui, pal)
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

    /// Asks before "Restore All": it replaces the saves of every game on this PC that the
    /// repository has, so newer progress here would be put back to what the repository holds.
    fn render_restore_all_dialog(&mut self, ctx: &egui::Context, pal: &JizihubPalette) {
        let Some(request) = self.restore_all_dialog.as_ref() else {
            return;
        };
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("Restore everything")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.strong("Restore every game from the repository?");
                ui.add_space(6.0);
                ui.label(
                    "Saves on this PC are replaced by the repository's copy, including newer ones. Games with no save folder here are restored into:",
                );
                ui.label(
                    egui::RichText::new(request.fallback_dir.display().to_string())
                        .monospace()
                        .color(pal.text_2),
                );
                ui.add_space(4.0);
                ui.small(
                    egui::RichText::new(
                        "The files that are replaced are zipped into Safety backups first, so this can be undone. A game that is running is skipped and listed afterwards.",
                    )
                    .color(pal.text_3),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ActionButton::primary("Restore everything")
                        .state(ButtonState::from(!self.busy))
                        .show(ui, pal)
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if confirm {
            if let Some(request) = self.restore_all_dialog.take() {
                self.start_reinstate(request.source, request.fallback_dir);
            }
        } else if cancel {
            self.restore_all_dialog = None;
        }
    }

    /// Asks whether saves may go to a public GitHub repository. Nothing is uploaded until
    /// the player agrees; the answer is remembered for that repository.
    fn render_public_repo_dialog(&mut self, ctx: &egui::Context, pal: &JizihubPalette) {
        let Some(prompt) = self.public_repo_prompt.as_ref() else {
            return;
        };
        let warning = crate::remote_guard::public_repository_warning(&prompt.repo);
        let (mut agree, mut decline) = (false, false);
        egui::Window::new("Public GitHub repository")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.colored_label(pal.warn_fg, warning);
                ui.add_space(6.0);
                ui.label(
                    "The safest choice is to make the repository private on GitHub. Use it as it is only if you want everyone to see your saves.",
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ActionButton::primary("Keep it private (do not upload)")
                        .show(ui, pal)
                        .clicked()
                    {
                        decline = true;
                    }
                    if ui.button("Upload to the public repository anyway").clicked() {
                        agree = true;
                    }
                });
            });
        if agree {
            self.confirm_public_repo();
        } else if decline {
            self.public_repo_prompt = None;
        }
    }

    fn confirm_public_repo(&mut self) {
        let Some(prompt) = self.public_repo_prompt.take() else {
            return;
        };
        self.config.public_remote_confirmed = Some(prompt.repo.to_string());
        self.persist_config();
        if let Some(url) = prompt.remote_url.clone() {
            // Linking the repository writes its git configuration: a job, under the lock.
            self.run_job("Connecting the repository", move |cfg, ctx| {
                link_local_repository(cfg, &url, ctx);
                Ok(JobOutput::ok("Connected."))
            });
        }
        self.push_log(
            LogLevel::Warning,
            "cloud",
            format!(
                "Saves may now be uploaded to the public repository {}.",
                prompt.repo
            ),
        );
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
                        Badge::accent(lbl).show(ui, pal);
                    }
                    if let Some(ver) = &dialog.commit.game_version {
                        Badge::subtle(&ver.name).show(ui, pal);
                    }
                    if let Some(m) = &dialog.commit.machine {
                        Badge::subtle(&format!("from {m}")).show(ui, pal);
                    }
                });
                ui.add_space(6.0);
                render_restore_preview_body(ui, pal, dialog);
                ui.add_space(6.0);
                ui.small(
                    egui::RichText::new(
                        "Your current files are zipped into Safety backups first, so this can be undone.",
                    )
                    .color(pal.text_3),
                );
                if running {
                    ui.colored_label(
                        pal.warn_fg,
                        "The game is running. Close it before restoring.",
                    );
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ActionButton::primary("Restore")
                        .state(ButtonState::from(
                            !self.busy && !running && dialog.preview.is_some(),
                        ))
                        .show(ui, pal)
                        .clicked()
                    {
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
        self.apply_abandoned_drafts();
        self.poll_jobs(ctx);
        self.poll_watcher();
        self.poll_ssh_preview(ctx);
        self.poll_storage_stats(ctx);
        self.poll_timeline();
        self.poll_live_states();
        self.poll_cloud_facts();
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
        let shown_theme = self.capture_theme_override.unwrap_or_else(|| {
            theme::resolve_theme(
                self.config.theme_mode,
                ctx.system_theme().or(self.desktop_theme),
            )
        });
        if self.applied_theme != Some(shown_theme) {
            theme::apply_jizihub_theme(&ctx, shown_theme);
            self.applied_theme = Some(shown_theme);
        }
        self.sync_ui_scale(&ctx);
        if self.first_frame {
            self.first_frame = false;
            if self.start_window == StartWindow::Minimized {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }

        let pal = theme::palette(shown_theme);
        let density = UiDensity::from_width(ui.available_width());
        crate::ui::paint_ambient_backdrop_in(ui.painter(), ui.max_rect(), &pal);

        egui::Panel::top("savevault_top_bar")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                left: density.shell_margin,
                right: density.shell_margin,
                top: density.shell_margin,
                bottom: 3,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                self.render_top_bar(ui, &pal);
            });

        egui::Panel::bottom("savevault_bottom_status_bar")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin {
                left: density.shell_margin,
                right: density.shell_margin,
                top: 3,
                bottom: density.shell_margin,
            }))
            .show_separator_line(false)
            .show(ui, |ui| {
                self.render_bottom_status_bar(ui, &pal);
            });

        egui::CentralPanel::no_frame().show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(density.shell_margin, 3))
                .show(ui, |ui| {
                    ui.set_min_size(ui.available_size());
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
        self.render_public_repo_dialog(&ctx, &pal);
        self.render_restore_all_dialog(&ctx, &pal);
        self.render_delete_snapshot_dialog(&ctx, &pal);
        self.render_purge_game_dialog(&ctx, &pal);
        self.render_trial_dialog(&ctx, &pal);
        self.render_close_dialog(&ctx, &pal);
        self.render_categories_modal(&ctx, &pal);
        self.render_unsaved_editor_dialog(&ctx, &pal);
        if !ctx.input(|i| i.pointer.any_down()) {
            self.ui_scale_dragging = false;
            if let Some(dirty_id) = self.kbm_dirty_game_id.take() {
                self.commit_kbm_game(&dirty_id, BridgeAction::ConfigOnly);
            }
            if self.kbm_dirty_default {
                self.kbm_dirty_default = false;
                self.persist_config();
            }
            if self.ui_scale_dirty {
                let target = self.ui_scale_draft;
                self.apply_ui_scale(&ctx, target, ScalePersistence::Save);
            }
        }
        self.service_capture(&ctx);
    }
}

struct TopBarActionSpec<'a> {
    vp: crate::ui::ViewportClass,
    active_tab: AppTab,
    busy_title: Option<&'a str>,
    backup_state: ButtonState,
}

fn format_sync_summary_message(title: &str, outcome: &SyncOutcome) -> String {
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
    format!("{title}: {}.{cloud}", parts.join(", "))
}

fn warning_banner_frame(pal: &JizihubPalette) -> egui::Frame {
    egui::Frame::new()
        .fill(pal.accent_soft)
        .stroke(egui::Stroke::new(1.0, pal.warn_fg))
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::same(12))
}

fn render_restore_preview_body(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    dialog: &RestoreDialog,
) {
    let Some(p) = &dialog.preview else {
        if let Some(problem) = &dialog.preview_problem {
            ui.colored_label(pal.error_fg, problem);
            return;
        }
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Comparing with your current saves...");
        });
        return;
    };
    let nothing =
        p.will_add.is_empty() && p.will_replace.is_empty() && p.will_remove.is_empty();
    if nothing {
        ui.colored_label(pal.ok_fg, "Your current saves already match this snapshot.");
    } else {
        ui.label(format!(
            "{} will be replaced, {} brought back, {} removed.",
            plural(p.will_replace.len(), Noun::FILE),
            p.will_add.len(),
            p.will_remove.len()
        ));
        egui::ScrollArea::vertical()
            .max_height(140.0)
            .show(ui, |ui| {
                for (sign, list, color) in [
                    ("~", &p.will_replace, pal.text_2),
                    ("+", &p.will_add, pal.ok_fg),
                    ("-", &p.will_remove, pal.warn_fg),
                ] {
                    for f in list.iter().take(40) {
                        ui.label(
                            egui::RichText::new(format!("{sign} {f}"))
                                .monospace()
                                .small()
                                .color(color),
                        );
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
                ui.colored_label(
                    pal.warn_fg,
                    "This snapshot was made with a different mod setup",
                );
                ui.small(dialog.mod_diff.summary());
                egui::ScrollArea::vertical()
                    .id_salt("mod_diff")
                    .max_height(90.0)
                    .show(ui, |ui| {
                        for m in dialog.mod_diff.missing_now.iter().take(30) {
                            ui.label(
                                egui::RichText::new(format!("missing now: {m}"))
                                    .small()
                                    .monospace(),
                            );
                        }
                        for m in dialog.mod_diff.added_since.iter().take(30) {
                            ui.label(
                                egui::RichText::new(format!("added since: {m}"))
                                    .small()
                                    .monospace()
                                    .color(pal.text_3),
                            );
                        }
                    });
            });
    }
    if let Some(mismatch) = &dialog.version_mismatch {
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(pal.accent_soft)
            .stroke(egui::Stroke::new(1.0, pal.warn_fg))
            .corner_radius(egui::CornerRadius::same(4))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.colored_label(
                    pal.warn_fg,
                    "This snapshot was made on a different game version",
                );
                ui.small(mismatch.summary());
            });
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

fn top_bar_tab_label(
    tab: AppTab,
    attention: usize,
    vp: crate::ui::ViewportClass,
) -> String {
    match tab {
        AppTab::Games => {
            if attention > 0 {
                format!("Games ({attention})")
            } else {
                "Games".to_string()
            }
        }
        AppTab::Import => match vp {
            crate::ui::ViewportClass::Compact => "Import".to_string(),
            crate::ui::ViewportClass::Medium | crate::ui::ViewportClass::Wide => {
                "Import & Restore".to_string()
            }
        },
        AppTab::SaveEditor => match vp {
            crate::ui::ViewportClass::Compact => "Editor".to_string(),
            crate::ui::ViewportClass::Medium | crate::ui::ViewportClass::Wide => {
                "Save Editor".to_string()
            }
        },
        AppTab::Logs => match vp {
            crate::ui::ViewportClass::Compact => "Logs".to_string(),
            crate::ui::ViewportClass::Medium | crate::ui::ViewportClass::Wide => {
                "Activity".to_string()
            }
        },
        AppTab::Settings => "Settings".to_string(),
    }
}

fn parse_theme_override(raw: &str) -> Option<ThemeMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeMode::Dark),
        "light" => Some(ThemeMode::Light),
        _ => None,
    }
}

fn parse_window_size_value(raw: &str) -> Option<[f32; 2]> {
    let (w_str, h_str) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    let w: f32 = w_str.trim().parse().ok()?;
    let h: f32 = h_str.trim().parse().ok()?;
    Some([w.max(560.0), h.max(480.0)])
}

pub fn run(
    ctx: AppContext,
    start_window: StartWindow,
    launch: GuiLaunchOptions,
) -> std::result::Result<(), GuiError> {
    let initial_size = launch.initial_window_size.unwrap_or([1220.0, 820.0]);
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_app_id("savevault")
            .with_icon(Arc::new(build_app_icon()))
            .with_inner_size(initial_size)
            .with_min_inner_size([560.0, 480.0]),
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(SaveVaultApp::new(cc, ctx, start_window, launch)))
        }),
    )
    .map_err(|e| GuiError::Launch(e.to_string()))?;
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

    #[test]
    fn top_bar_never_clips_tab_labels_at_minimum_window_width_560() {
        use super::{AppTab, SaveVaultApp, TopBarActionSpec};
        use crate::models::ThemeMode;
        use crate::ui::ButtonState;
        use eframe::egui;

        let pal = crate::ui::palette(ThemeMode::Dark);
        for width in [560.0_f32, 600.0, 720.0, 1220.0] {
            let ctx = egui::Context::default();
            let mut tab_rects = Vec::new();
            let mut action_rect = egui::Rect::NOTHING;
            let mut outer_rect = egui::Rect::NOTHING;
            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 120.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::Panel::top("test_top")
                        .frame(
                            egui::Frame::NONE
                                .inner_margin(egui::Margin::symmetric(10, 8)),
                        )
                        .show_separator_line(false)
                        .show(ui, |ui| {
                            let vp = crate::ui::ViewportClass::from_width(
                                ui.available_width(),
                            );
                            let resp = egui::Frame::new()
                                .fill(pal.glass_3)
                                .inner_margin(if vp.is_compact() {
                                    egui::Margin::symmetric(8, 6)
                                } else {
                                    egui::Margin::symmetric(12, 8)
                                })
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    let mut active = AppTab::Games;
                                    let active_before = active;
                                    egui::Sides::new().shrink_left().height(30.0).show(
                                        ui,
                                        |ui| {
                                            crate::logo::paint_logo_mark(ui, &pal);
                                            if !vp.is_compact() {
                                                ui.label("SaveVault");
                                                ui.separator();
                                            }
                                            tab_rects =
                                                SaveVaultApp::render_top_bar_tabs(
                                                    ui,
                                                    &pal,
                                                    &mut active,
                                                    2,
                                                    vp,
                                                )
                                                .0;
                                        },
                                        |ui| {
                                            let (_, rect) =
                                                SaveVaultApp::render_top_bar_actions(
                                                    ui,
                                                    &pal,
                                                    TopBarActionSpec {
                                                        vp,
                                                        active_tab: active_before,
                                                        busy_title: None,
                                                        backup_state:
                                                            ButtonState::Enabled,
                                                    },
                                                );
                                            action_rect = rect;
                                        },
                                    );
                                });
                            outer_rect = resp.response.rect;
                        });
                });
                out.textures_delta.clear();
            }
            assert_eq!(tab_rects.len(), 5);
            assert!(
                outer_rect.width() <= width + 1.0,
                "width={width}: top bar overflowed ({})",
                outer_rect.width()
            );
            for (idx, r) in tab_rects.iter().enumerate() {
                assert!(
                    r.right() <= outer_rect.right() + 1.0,
                    "width={width}: tab {idx} clipped past right edge ({r:?} vs {outer_rect:?})"
                );
            }
            if let Some(last) = tab_rects.last() {
                assert!(
                    last.right() <= action_rect.left() + 2.0,
                    "width={width}: last tab {last:?} overlapped right action {action_rect:?}"
                );
            }
        }
    }
}
