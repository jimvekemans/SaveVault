//! The one way SaveVault replaces or deletes the live saves of a game.
//!
//! ```text
//! let mut overwrite = LiveOverwrite::of(&game)
//!     .because(OverwriteReason::Restore)
//!     .while_running(RunningGames::Known(&running))
//!     .prepare(config)?;                       // refusals checked
//! overwrite.replace_with(config, &contents)?;  // safety zip, then the note, then the files
//! overwrite.finish()?;
//! ```
//!
//! Nothing changes unless the game is located here, not running, not in a trial, on a drive
//! that is there, with no earlier restore of it left unsettled, and every file that is about
//! to be replaced or deleted is in a safety zip (when safety backups are on). Every file is
//! written beside its target and renamed over it. A live file is deleted only when the safety
//! zip just taken, or the repository, holds it. A note in the data folder says what is about
//! to change and what each file was; if SaveVault stops halfway, the next job puts the files
//! back (see [`recover_interrupted`]), unless the player changed them since.

mod journal;
mod recovery;
mod stored;
mod write;

pub use journal::{
    ConfigExpectation, JournalError, RollBack, SafetyRecord, journal_folder,
};
pub use recovery::{
    RecoveryNotice, RecoveryOutcome, RecoveryReport, interrupted_work_pending,
    notes_of_game, pending_journals, recover_interrupted, unfinished_note_of,
    zips_kept_by_notes,
};
pub use stored::{
    Leftovers, RootContent, StoredError, StoredFile, StoredSource, gather_loose_files,
    gather_stored_files, is_never_restored,
};
pub use write::WriteError;

use crate::chunker::normalize_rel_path;
use crate::files::resolve_symlink_target;
use crate::live_files::gather_live_files;
use crate::models::{AppConfig, GameEntry, GameId, RepoLayout, SaveRoot};
use crate::safety::{ExtraFile, SafetyCover, create_safety_backup_covering};
use crate::sync_engine::{location_available, root_filter_from, root_repo_dir};
use journal::{
    After, Journal, JournalChange, JournalRoot, Was, file_stem_of, roll_back,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use write::{
    Identity, content_hash, holds_exactly, identity_of, put_in_place,
    remove_emptied_folders, remove_file,
};

/// Why the saves are being replaced. Names the safety backup and the recovery note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteReason {
    Restore,
    CloudUpdate,
    LinkedStores,
    ProfileSwitch,
    Undo,
    RestoreAll,
    Import,
    LudusaviImport,
    TrialStart,
    TrialEnd,
    TrialResult,
    /// An edit made in the save editor.
    SaveEditor,
}

impl OverwriteReason {
    /// Names the safety backup: `before restore`.
    pub fn safety_label(self) -> &'static str {
        match self {
            OverwriteReason::Restore => "before restore",
            OverwriteReason::CloudUpdate => "before cloud update",
            OverwriteReason::LinkedStores => "before cross-store sync",
            OverwriteReason::ProfileSwitch => "before switching profile",
            OverwriteReason::Undo => "before undo",
            OverwriteReason::RestoreAll => "before restoring everything",
            OverwriteReason::Import => "before import",
            OverwriteReason::LudusaviImport => "before Ludusavi import",
            OverwriteReason::TrialStart => "before temporary trial",
            OverwriteReason::TrialEnd => "before reverting trial",
            OverwriteReason::TrialResult => "before putting back a trial result",
            OverwriteReason::SaveEditor => "before editing a save",
        }
    }

    /// What was going on, for a sentence: "The restore of ... was interrupted".
    pub fn activity(self) -> &'static str {
        match self {
            OverwriteReason::Restore => "restore",
            OverwriteReason::CloudUpdate => "update from the cloud",
            OverwriteReason::LinkedStores => "sync between stores",
            OverwriteReason::ProfileSwitch => "profile switch",
            OverwriteReason::Undo => "undo from a safety backup",
            OverwriteReason::RestoreAll => "restore of everything",
            OverwriteReason::Import => "import",
            OverwriteReason::LudusaviImport => "Ludusavi import",
            OverwriteReason::TrialStart => "start of a temporary trial",
            OverwriteReason::TrialEnd => "end of a temporary trial",
            OverwriteReason::TrialResult => "putting back of a trial result",
            OverwriteReason::SaveEditor => "edit in the save editor",
        }
    }
}

/// Which games are running, for the check that no game is writing to its folder meanwhile.
#[derive(Debug, Clone, Copy)]
pub enum RunningGames<'a> {
    Known(&'a BTreeSet<GameId>),
    /// The caller has dealt with a running game itself: it refused to go on, or the player
    /// said to go on anyway (`--force`).
    CheckedByCaller,
}

/// Whether a temporary trial of an older save stands in the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialRule {
    RefuseWhileActive,
    /// For the steps of a trial itself: putting the saves back when it ends.
    AllowWhileActive,
}

/// What an earlier restore of the same game that was cut short, and is not settled, means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptedRule {
    /// Its files may be half old, half new: nothing else is put on top of them.
    Refuse,
    /// The player chose a snapshot to restore: that settles it.
    Supersede,
}

/// Whether the files that are replaced go into a safety zip first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SafetyBackups {
    On,
    Off,
}

/// Why nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OverwriteRefused {
    #[error("{game} has no save folder on this PC yet.")]
    NotLocatedHere { game: String },
    #[error(
        "{game} is running. Close it first: the game would overwrite what is put in place."
    )]
    GameRunning { game: String },
    #[error("{game} is temporarily using an older save. Revert or keep it first.")]
    TrialActive { game: String },
    #[error(
        "The save folder of {game} is not available right now ({path}). Is its drive connected?"
    )]
    LocationUnavailable { game: String, path: PathBuf },
    #[error(
        "The files of {game} could not be backed up first, so nothing was changed: {reason}"
    )]
    BackupFailed { game: String, reason: String },
    #[error("{message}")]
    RestoreInterrupted { game: String, message: String },
}

/// Why the saves could not be put in place.
#[derive(Debug, thiserror::Error)]
pub enum OverwriteError {
    #[error(transparent)]
    Refused(#[from] OverwriteRefused),
    #[error("{0}. Nothing was changed.")]
    Unreadable(#[from] StoredError),
    #[error("{what} Nothing was changed.")]
    NotStarted { what: String },
    /// Something went wrong after the first file changed. The message says what state the
    /// files are in and where the safety backup is.
    #[error("{message}")]
    Failed {
        message: String,
        safety_zip: Option<PathBuf>,
    },
}

/// A live file that was left alone, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptFile {
    pub path: PathBuf,
    pub why: KeptBecause,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptBecause {
    /// Its name is not valid UTF-8, which neither a zip nor the repository can hold.
    NameNotUtf8,
    /// A file name the repository keeps for itself and never restores, such as `.gitkeep`.
    NeverRestoredName,
    /// A path from a backup that does not stay inside the save folder (`..`, a drive).
    OutsideTheFolder,
    /// Neither the safety zip nor the repository has a copy.
    NoBackupHoldsIt,
}

impl KeptBecause {
    pub fn explanation(self) -> &'static str {
        match self {
            KeptBecause::NameNotUtf8 => {
                "its name is not valid UTF-8, so no backup can hold it"
            }
            KeptBecause::NeverRestoredName => {
                "SaveVault never restores or removes files of that name"
            }
            KeptBecause::OutsideTheFolder => {
                "its path does not stay inside the save folder, so it was not restored"
            }
            KeptBecause::NoBackupHoldsIt => "no backup holds it, so it was not deleted",
        }
    }
}

/// What an overwrite did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverwriteReport {
    /// Files that now hold what the copy says: written, or already identical.
    pub files_in_place: usize,
    pub removed: usize,
    pub kept: Vec<KeptFile>,
    /// The zip with the files as they were, when one was made.
    pub safety_zip: Option<PathBuf>,
}

/// What was done to protect the files about to be replaced.
#[derive(Debug)]
enum SafetyCopy {
    Zipped {
        path: PathBuf,
        /// `<root id>/<relative path>` of every file in the zip.
        entries: BTreeSet<String>,
    },
    /// Safety backups are on and the folders hold no files.
    NothingToProtect,
    /// The user switched safety backups off.
    SwitchedOff,
}

impl SafetyCopy {
    fn zip(&self) -> Option<&Path> {
        match self {
            SafetyCopy::Zipped { path, .. } => Some(path),
            _ => None,
        }
    }

    fn to_record(&self) -> SafetyRecord {
        match self {
            SafetyCopy::Zipped { path, .. } => SafetyRecord::Zip(path.clone()),
            SafetyCopy::NothingToProtect => SafetyRecord::NoFilesToProtect,
            SafetyCopy::SwitchedOff => SafetyRecord::SwitchedOff,
        }
    }

    fn holds(&self, root_id: &str, rel_norm: &str) -> bool {
        match self {
            SafetyCopy::Zipped { entries, .. } => {
                entries.contains(&format!("{root_id}/{rel_norm}"))
            }
            _ => false,
        }
    }
}

// ---- Asking ---------------------------------------------------------------------------

/// Entry point: `LiveOverwrite::of(&game)`.
pub struct LiveOverwrite {
    game: GameEntry,
    reason: OverwriteReason,
    repository: PathBuf,
    layout: RepoLayout,
    global_excludes: Vec<String>,
    safety_backups: SafetyBackups,
    interrupted: InterruptedRule,
    notes_folder: PathBuf,
    journal: Journal,
    journal_path: PathBuf,
    /// Taken by [`replace_with`](Self::replace_with), before the first file changes.
    safety: Option<SafetyCopy>,
    /// Files the repository holds, per root id; read when first needed.
    repository_holds: BTreeMap<String, BTreeSet<String>>,
    written_roots: Vec<SaveRoot>,
    report: OverwriteReport,
}

impl LiveOverwrite {
    pub fn of(game: &GameEntry) -> NeedsReason<'_> {
        NeedsReason { game }
    }
}

pub struct NeedsReason<'a> {
    game: &'a GameEntry,
}

impl<'a> NeedsReason<'a> {
    pub fn because(self, reason: OverwriteReason) -> NeedsRunningCheck<'a> {
        NeedsRunningCheck {
            game: self.game,
            reason,
        }
    }
}

pub struct NeedsRunningCheck<'a> {
    game: &'a GameEntry,
    reason: OverwriteReason,
}

impl<'a> NeedsRunningCheck<'a> {
    pub fn while_running(self, running: RunningGames<'a>) -> OverwriteRequest<'a> {
        OverwriteRequest {
            game: self.game,
            reason: self.reason,
            running,
            trial: TrialRule::RefuseWhileActive,
            interrupted: InterruptedRule::Refuse,
        }
    }
}

pub struct OverwriteRequest<'a> {
    game: &'a GameEntry,
    reason: OverwriteReason,
    running: RunningGames<'a>,
    trial: TrialRule,
    interrupted: InterruptedRule,
}

impl OverwriteRequest<'_> {
    pub fn during_trial(mut self, rule: TrialRule) -> Self {
        self.trial = rule;
        self
    }

    pub fn over_interrupted_restore(mut self, rule: InterruptedRule) -> Self {
        self.interrupted = rule;
        self
    }

    /// Checks the game can be overwritten. The safety zip is taken by
    /// [`replace_with`](LiveOverwrite::replace_with), once it is known which files are
    /// about to be replaced.
    pub fn prepare(
        self,
        config: &AppConfig,
    ) -> Result<LiveOverwrite, OverwriteRefused> {
        self.check_allowed(config)?;
        let started = chrono::Utc::now();
        let notes_folder = journal_folder(config);
        let journal_path = notes_folder.join(format!(
            "{}__{}.json",
            file_stem_of(&self.game.id),
            started.format("%Y%m%dT%H%M%S%3fZ")
        ));
        let journal = Journal::begin(
            self.game,
            self.reason.activity(),
            SafetyRecord::SwitchedOff,
        );
        Ok(LiveOverwrite {
            game: self.game.clone(),
            reason: self.reason,
            repository: config.local_repo_path.clone(),
            layout: config.repo_layout(),
            global_excludes: config.global_exclude_globs.clone(),
            safety_backups: if config.safety_backups {
                SafetyBackups::On
            } else {
                SafetyBackups::Off
            },
            interrupted: self.interrupted,
            notes_folder,
            journal,
            journal_path,
            safety: None,
            repository_holds: BTreeMap::new(),
            written_roots: Vec::new(),
            report: OverwriteReport::default(),
        })
    }

    /// [`prepare`](Self::prepare), [`replace_with`](LiveOverwrite::replace_with) and
    /// [`finish`](LiveOverwrite::finish) in one go, for callers with nothing to do in between.
    pub fn put_in_place(
        self,
        config: &AppConfig,
        contents: &[RootContent],
    ) -> Result<OverwriteReport, OverwriteError> {
        let mut overwrite = self.prepare(config)?;
        overwrite.replace_with(config, contents)?;
        overwrite.finish()
    }

    /// [`put_in_place`](Self::put_in_place) for a caller that changes the configuration right
    /// after, and saves it a moment later: the note stays until a job finds that the
    /// configuration says `expectation`, and puts the files back when it does not.
    pub fn put_in_place_until_config_saved(
        self,
        config: &AppConfig,
        contents: &[RootContent],
        expectation: ConfigExpectation,
    ) -> Result<OverwriteReport, OverwriteError> {
        let mut overwrite = self.prepare(config)?;
        overwrite.replace_with(config, contents)?;
        overwrite.finish_until_config_saved(expectation)
    }

    fn check_allowed(&self, config: &AppConfig) -> Result<(), OverwriteRefused> {
        let game = self.game;
        let name = || game.name.clone();
        if game.is_placeholder() {
            return Err(OverwriteRefused::NotLocatedHere { game: name() });
        }
        if let RunningGames::Known(running) = self.running
            && running.contains(&game.id)
        {
            return Err(OverwriteRefused::GameRunning { game: name() });
        }
        if game.trial.is_some() && self.trial == TrialRule::RefuseWhileActive {
            return Err(OverwriteRefused::TrialActive { game: name() });
        }
        if let Some(path) = unavailable_place(game) {
            return Err(OverwriteRefused::LocationUnavailable { game: name(), path });
        }
        self.check_not_interrupted(config)
    }

    /// A restore that was cut short and has not been settled leaves files that may be half old,
    /// half new: only the player's own choice of a snapshot goes on top of them.
    fn check_not_interrupted(
        &self,
        config: &AppConfig,
    ) -> Result<(), OverwriteRefused> {
        if self.interrupted == InterruptedRule::Supersede {
            return Ok(());
        }
        let game = self.game;
        let message = match &game.sync_state.interrupted_restore {
            Some(marked) => marked.message.clone(),
            None if unfinished_note_of(config, &game.id).is_some() => format!(
                "An earlier restore of {} was interrupted and is not settled yet (the game is open, or its drive is away). Nothing more is put on top of its files until then, or until you restore a snapshot of it.",
                game.name
            ),
            None => return Ok(()),
        };
        Err(OverwriteRefused::RestoreInterrupted {
            game: game.name.clone(),
            message,
        })
    }
}

/// A folder of the game that is not there and whose surroundings are not either: the drive
/// is unplugged. Writing would make folders on the wrong disk.
fn unavailable_place(game: &GameEntry) -> Option<PathBuf> {
    if !location_available(game) {
        return Some(game.save_dir.clone());
    }
    game.active_roots()
        .into_iter()
        .filter(|root| !root.path.as_os_str().is_empty())
        .find(|root| !is_reachable(game, &root.path))
        .map(|root| root.path)
}

/// The folder is there, or the place it belongs to is: a few folders up, or the game's
/// prefix or install folder that holds it.
fn is_reachable(game: &GameEntry, folder: &Path) -> bool {
    let inside_existing = |home: &Option<PathBuf>| {
        home.as_deref()
            .is_some_and(|home| home.exists() && folder.starts_with(home))
    };
    folder.exists()
        || has_existing_surroundings(folder)
        || inside_existing(&game.prefix_dir)
        || inside_existing(&game.install_dir)
}

fn has_existing_surroundings(path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .take(3)
        .any(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.exists())
}

fn zip_entry_names(zip: &Path) -> Result<BTreeSet<String>, String> {
    let file = fs::File::open(zip).map_err(|err| err.to_string())?;
    let archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|err| err.to_string())?;
    Ok(archive
        .file_names()
        .filter_map(Result::ok)
        .map(|name| name.into_owned())
        .collect())
}

// ---- Planning -------------------------------------------------------------------------

struct PlannedWrite<'c> {
    file: &'c StoredFile,
    rel_norm: String,
    target: PathBuf,
    identity: Identity,
    /// The hash of the file this replaces, `None` when there is none.
    replaces: Option<String>,
}

struct PlannedRemoval {
    rel_norm: String,
    path: PathBuf,
    hash: Option<String>,
}

struct RootPlan<'c> {
    root: &'c SaveRoot,
    existed: bool,
    writes: Vec<PlannedWrite<'c>>,
    removals: Vec<PlannedRemoval>,
}

impl RootPlan<'_> {
    fn changes_nothing(&self) -> bool {
        self.writes.is_empty() && self.removals.is_empty()
    }
}

struct Plan<'c> {
    roots: Vec<RootPlan<'c>>,
}

impl Plan<'_> {
    fn changes_nothing(&self) -> bool {
        self.roots.iter().all(RootPlan::changes_nothing)
    }

    /// Files that exist now and are about to be replaced: they go into the zip whatever the
    /// exclude rules say.
    fn files_to_replace(&self) -> Vec<ExtraFile> {
        self.roots
            .iter()
            .flat_map(|plan| {
                plan.writes
                    .iter()
                    .filter(|write| write.replaces.is_some())
                    .map(|write| ExtraFile {
                        root_id: plan.root.id.clone(),
                        rel: write.file.rel.clone(),
                    })
            })
            .collect()
    }

    /// `(root id, relative path)` of every file that exists now and is about to go away or
    /// change: each must be in the zip.
    fn files_the_zip_must_hold(&self) -> Vec<(String, String)> {
        let mut names = Vec::new();
        for plan in &self.roots {
            let id = &plan.root.id;
            names.extend(
                plan.writes
                    .iter()
                    .filter(|write| write.replaces.is_some())
                    .map(|write| (id.clone(), write.rel_norm.clone())),
            );
            names.extend(
                plan.removals
                    .iter()
                    .map(|removal| (id.clone(), removal.rel_norm.clone())),
            );
        }
        names
    }
}

/// True when `rel` goes down from the folder it is joined to, never up or elsewhere.
fn stays_inside(rel: &Path) -> bool {
    !rel.as_os_str().is_empty()
        && rel
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// `rel` as a forward-slash string, when every part of it is a plain, valid UTF-8 name.
fn utf8_relative(rel: &Path) -> Option<String> {
    let valid = stays_inside(rel)
        && rel
            .components()
            .all(|part| part.as_os_str().to_str().is_some());
    valid.then(|| normalize_rel_path(rel))
}

/// True when an overwrite can remove a live file of this name at all: its name is valid
/// UTF-8 (a zip and the repository hold nothing else) and not one the repository keeps for
/// itself and never restores.
pub fn is_restorable_name(rel: &Path) -> bool {
    let file_name = rel.file_name().and_then(|name| name.to_str());
    utf8_relative(rel).is_some()
        && file_name.is_some_and(|name| !is_never_restored(name))
}

impl LiveOverwrite {
    fn plan<'c>(
        &mut self,
        contents: &'c [RootContent],
    ) -> Result<Plan<'c>, WriteError> {
        let mut roots = Vec::new();
        for content in contents {
            if content.root.path.as_os_str().is_empty() {
                continue; // not located on this PC
            }
            roots.push(self.plan_root(content)?);
        }
        Ok(Plan { roots })
    }

    fn plan_root<'c>(
        &mut self,
        content: &'c RootContent,
    ) -> Result<RootPlan<'c>, WriteError> {
        let root = &content.root;
        let mut plan = RootPlan {
            root,
            existed: root.path.is_dir(),
            writes: Vec::new(),
            removals: Vec::new(),
        };
        let mut restored_names = BTreeSet::new();
        for file in &content.files {
            let Some(rel_norm) = utf8_relative(&file.rel) else {
                let why = if stays_inside(&file.rel) {
                    KeptBecause::NameNotUtf8
                } else {
                    KeptBecause::OutsideTheFolder
                };
                self.keep(root, &file.rel, why);
                continue;
            };
            let target = resolve_symlink_target(&root.path.join(&file.rel));
            let identity = identity_of(&file.source)?;
            restored_names.insert(rel_norm.to_lowercase());
            self.report.files_in_place += 1;
            if !holds_exactly(&target, &identity) {
                let replaces = content_hash(&target)?;
                plan.writes.push(PlannedWrite {
                    file,
                    rel_norm,
                    target,
                    identity,
                    replaces,
                });
            }
        }
        if !matches!(content.leftovers, Leftovers::Keep) {
            plan.removals = self.plan_removals(content, &restored_names)?;
        }
        Ok(plan)
    }

    /// Live files the copy lacks. Each goes only if a backup holds it; the rest stay and are
    /// named. Places that could not be read are not touched at all.
    fn plan_removals(
        &mut self,
        content: &RootContent,
        restored_names: &BTreeSet<String>,
    ) -> Result<Vec<PlannedRemoval>, WriteError> {
        let root = &content.root;
        let filter =
            root_filter_from(root, &self.game.exclude_globs, &self.global_excludes);
        let live = gather_live_files(root, &filter);
        for place in &live.unreadable {
            tracing::warn!(
                game = %self.game.name,
                path = %place.path.display(),
                reason = %place.reason,
                "Left an unreadable place as it was while replacing the saves"
            );
        }
        let mut removals = Vec::new();
        for rel in live.files {
            let Some(rel_norm) = utf8_relative(&rel) else {
                self.keep(root, &rel, KeptBecause::NameNotUtf8);
                continue;
            };
            let named_by_copy = restored_names.contains(&rel_norm.to_lowercase());
            let outside_copy_scope = match &content.leftovers {
                Leftovers::RemoveIfAccepted(scope) => !scope.accepts(&rel_norm),
                _ => false,
            };
            if named_by_copy || outside_copy_scope {
                continue;
            }
            let file_name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if is_never_restored(file_name) {
                self.keep(root, &rel, KeptBecause::NeverRestoredName);
            } else if !self.is_backed_up(root, &rel_norm) {
                self.keep(root, &rel, KeptBecause::NoBackupHoldsIt);
            } else {
                let path = root.path.join(&rel);
                let hash = content_hash(&path)?;
                removals.push(PlannedRemoval {
                    path,
                    rel_norm,
                    hash,
                });
            }
        }
        Ok(removals)
    }

    fn keep(&mut self, root: &SaveRoot, rel: &Path, why: KeptBecause) {
        let path = root.path.join(rel);
        tracing::warn!(
            game = %self.game.name,
            path = %path.display(),
            "Left a file alone: {}",
            why.explanation()
        );
        self.report.kept.push(KeptFile { path, why });
    }

    /// The safety zip about to be taken, or the repository, has this file. The zip holds every
    /// file the rules accept that has a name it can hold, and a file that is a candidate for
    /// removal is one of those.
    fn is_backed_up(&mut self, root: &SaveRoot, rel_norm: &str) -> bool {
        if self.safety_backups == SafetyBackups::On {
            return true;
        }
        if !self.repository_holds.contains_key(&root.id) {
            let held = self.read_repository_holdings(root);
            self.repository_holds.insert(root.id.clone(), held);
        }
        self.repository_holds[&root.id].contains(rel_norm)
    }

    fn read_repository_holdings(&self, root: &SaveRoot) -> BTreeSet<String> {
        let folder = self.repository.join(root_repo_dir(
            &self.game,
            self.layout,
            &self.game.active_profile,
            root,
        ));
        let filter =
            root_filter_from(root, &self.game.exclude_globs, &self.global_excludes);
        match gather_stored_files(&folder, &filter) {
            Ok(files) => files
                .iter()
                .filter_map(|file| utf8_relative(&file.rel))
                .collect(),
            Err(err) => {
                tracing::warn!(game = %self.game.name, "{err}");
                BTreeSet::new()
            }
        }
    }
}

// ---- Doing ----------------------------------------------------------------------------

impl LiveOverwrite {
    /// The zip that holds the files as they were, once it is taken.
    pub fn safety_zip(&self) -> Option<&Path> {
        self.safety.as_ref().and_then(SafetyCopy::zip)
    }

    /// Puts each root's files in place. First the zip: it holds the files of the folders and
    /// every file about to be replaced, even one the exclude rules leave out. Then the note,
    /// then the files that differ, then the removal of the live files the copy lacks (where
    /// `leftovers` says so). A failure puts everything back. An overwrite takes all its files
    /// in this one call.
    pub fn replace_with(
        &mut self,
        config: &AppConfig,
        contents: &[RootContent],
    ) -> Result<(), OverwriteError> {
        if self.safety.is_some() {
            return Err(OverwriteError::NotStarted {
                what: "An overwrite takes all its files in one call.".to_string(),
            });
        }
        let plan = self
            .plan(contents)
            .map_err(|err| OverwriteError::NotStarted {
                what: format!("A file could not be read ({err})."),
            })?;
        self.take_safety_copy(config, &plan, contents)?;
        self.note_in_journal(&plan)?;
        match apply(&plan) {
            Ok(removed) => {
                self.report.removed += removed;
                self.written_roots
                    .extend(contents.iter().map(|content| content.root.clone()));
                Ok(())
            }
            Err(cause) => Err(self.give_up(&format!("{cause}"))),
        }
    }

    /// Zips the folders and the files about to be replaced, and checks the zip really holds
    /// each of them before anything changes.
    fn take_safety_copy(
        &mut self,
        config: &AppConfig,
        plan: &Plan<'_>,
        contents: &[RootContent],
    ) -> Result<(), OverwriteRefused> {
        let backup_failed = |why: String| OverwriteRefused::BackupFailed {
            game: self.game.name.clone(),
            reason: why,
        };
        let cover = SafetyCover {
            roots: roots_to_zip(&self.game, contents),
            extras: plan.files_to_replace(),
        };
        let label = self.reason.safety_label();
        let made = create_safety_backup_covering(config, &self.game, label, &cover);
        let copy = match made {
            Ok(Some(path)) => {
                let entries = zip_entry_names(&path).map_err(|err| {
                    backup_failed(format!("{}: {err}", path.display()))
                })?;
                SafetyCopy::Zipped { path, entries }
            }
            Ok(None) if config.safety_backups => SafetyCopy::NothingToProtect,
            Ok(None) => SafetyCopy::SwitchedOff,
            Err(err) => return Err(backup_failed(format!("{err:#}"))),
        };
        if self.safety_backups == SafetyBackups::On {
            let missing = plan
                .files_the_zip_must_hold()
                .into_iter()
                .find(|(root_id, rel)| !copy.holds(root_id, rel));
            if let Some((root_id, rel)) = missing {
                return Err(backup_failed(format!(
                    "the safety backup does not hold {root_id}/{rel}"
                )));
            }
        }
        self.safety = Some(copy);
        Ok(())
    }

    /// The note exists on disk before the first file changes.
    fn note_in_journal(&mut self, plan: &Plan<'_>) -> Result<(), OverwriteError> {
        let copy = self.safety.as_ref().expect("the safety zip is taken first");
        self.journal.before = copy.to_record();
        if plan.changes_nothing() {
            return Ok(());
        }
        for root_plan in plan.roots.iter().filter(|plan| !plan.changes_nothing()) {
            let id = &root_plan.root.id;
            self.journal.note_root(JournalRoot {
                id: id.clone(),
                path: root_plan.root.path.clone(),
                existed_before: root_plan.existed,
            });
            for write in &root_plan.writes {
                self.journal.note_change(JournalChange {
                    root_id: id.clone(),
                    path: write.rel_norm.clone(),
                    after: After::Content {
                        sha256: write.identity.sha256.clone(),
                    },
                    was: was_of(copy, id, &write.rel_norm, write.replaces.as_deref()),
                });
            }
            for removal in &root_plan.removals {
                self.journal.note_change(JournalChange {
                    root_id: id.clone(),
                    path: removal.rel_norm.clone(),
                    after: After::Deleted,
                    was: was_of(copy, id, &removal.rel_norm, removal.hash.as_deref()),
                });
            }
        }
        self.journal.save(&self.journal_path).map_err(|err| {
            OverwriteError::NotStarted {
                what: format!("{err}."),
            }
        })
    }

    /// Goes back to the files as the safety zip has them. Once that worked the note is dropped;
    /// otherwise it stays for the next job to look at.
    fn undo(&mut self) -> RollBack {
        let outcome = roll_back(&self.journal);
        if matches!(outcome, RollBack::Restored { .. }) {
            journal::forget_leftovers_of(&self.journal);
            Journal::discard(&self.journal_path);
        }
        outcome
    }

    fn give_up(&mut self, cause: &str) -> OverwriteError {
        let outcome = self.undo();
        self.explain(&outcome, cause)
    }

    /// Says in what state the files are, and where the backup is.
    fn explain(&self, outcome: &RollBack, cause: &str) -> OverwriteError {
        let game = &self.game.name;
        let zip = self.safety_zip().map(Path::to_path_buf);
        let from_before = match &zip {
            Some(zip) => format!("The files from before are in {}.", zip.display()),
            None => "There was nothing to keep: the folders held no files.".to_string(),
        };
        let failed = format!("The saves of {game} could not be put in place ({cause})");
        let message = match outcome {
            RollBack::Restored { .. } => match &zip {
                Some(zip) => format!(
                    "{failed}. Everything was put back as it was; the files from before are also in {}.",
                    zip.display()
                ),
                None => format!("{failed}. Everything was put back as it was."),
            },
            RollBack::PartlyPutBack { restored, no_copy } => format!(
                "{failed}. {restored} file(s) were put back. {} could not be, because no copy of what they were exists: {}. {from_before}",
                no_copy.len(),
                no_copy.join(", ")
            ),
            RollBack::NoSafetyCopy => format!(
                "{failed}. Safety backups are switched off, so nothing could be put back: some files may be replaced already."
            ),
            RollBack::PlayerChangedFiles { files } => format!(
                "{failed}, and {} file(s) were changed meanwhile, so nothing was put back. {from_before}",
                files.len()
            ),
            RollBack::WaitingForFolders { folders } => format!(
                "{failed}, and the folder {} is not there any more (is the drive plugged in?), so nothing was put back yet: the next job does it once the folder is back. {from_before}",
                folders[0].display()
            ),
            RollBack::Failed { reason } => format!(
                "{failed}, and putting them back failed too ({reason}). {from_before}"
            ),
        };
        OverwriteError::Failed {
            message,
            safety_zip: zip,
        }
    }

    /// Everything is in place: tells the registry, drops the note and reports.
    pub fn finish(self) -> Result<OverwriteReport, OverwriteError> {
        self.finish_with(None)
    }

    /// [`finish`](Self::finish) for a caller whose configuration changes right after (the
    /// active profile, say) and is saved a moment later. The note stays, marked finished,
    /// until a job finds the configuration saying `expectation`; when it does not, the files go
    /// back to what they were, so they never disagree with the configuration.
    pub fn finish_until_config_saved(
        self,
        expectation: ConfigExpectation,
    ) -> Result<OverwriteReport, OverwriteError> {
        self.finish_with(Some(expectation))
    }

    fn finish_with(
        mut self,
        awaiting: Option<ConfigExpectation>,
    ) -> Result<OverwriteReport, OverwriteError> {
        if let Err(err) = self.apply_registry() {
            return Err(self.give_up(&format!("{err:#}")));
        }
        match awaiting {
            Some(expectation) if !self.journal.changes.is_empty() => {
                self.journal.awaiting = Some(expectation);
                if let Err(err) = self.journal.save(&self.journal_path) {
                    return Err(self.give_up(&format!("{err}")));
                }
            }
            _ => Journal::discard(&self.journal_path),
        }
        self.settle_older_notes();
        self.report.safety_zip = self.safety_zip().map(Path::to_path_buf);
        Ok(self.report)
    }

    /// The player chose this restore over an interrupted one: that one is settled.
    fn settle_older_notes(&self) {
        if self.interrupted != InterruptedRule::Supersede {
            return;
        }
        for (path, _) in recovery::notes_in(&self.notes_folder, &self.game.id) {
            if path != self.journal_path {
                Journal::discard(&path);
            }
        }
    }

    /// Undoes what this overwrite changed, from the safety zip. For a caller whose own later
    /// step failed. Nothing to undo is a success.
    pub fn roll_back(mut self) -> Result<(), OverwriteError> {
        if self.journal.changes.is_empty() {
            return Ok(());
        }
        match self.undo() {
            RollBack::Restored { .. } => Ok(()),
            other => Err(self.explain(&other, "a later step failed")),
        }
    }

    /// A registry staging folder that was restored goes back into the registry.
    fn apply_registry(&self) -> anyhow::Result<()> {
        let staging = crate::registry::staging_dir(&self.game);
        let staged = self.written_roots.iter().any(|root| root.path == staging);
        if staged && crate::registry::is_active(&self.game) {
            crate::registry::apply_to_registry(&self.game).map_err(|err| {
                err.context(format!(
                    "{}: registry saves could not be restored",
                    self.game.name
                ))
            })?;
        }
        Ok(())
    }

    pub fn reason(&self) -> OverwriteReason {
        self.reason
    }
}

/// The folders the zip covers: the game's own, and any other the contents are put into.
fn roots_to_zip(game: &GameEntry, contents: &[RootContent]) -> Vec<SaveRoot> {
    let mut roots = game.active_roots();
    for content in contents {
        if !roots.iter().any(|root| root.id == content.root.id) {
            roots.push(content.root.clone());
        }
    }
    roots
}

/// What a file was before, as the note records it.
fn was_of(copy: &SafetyCopy, root_id: &str, rel_norm: &str, hash: Option<&str>) -> Was {
    match hash {
        None => Was::Absent,
        Some(sha256) => Was::Present {
            sha256: sha256.to_string(),
            in_zip: copy.holds(root_id, rel_norm),
        },
    }
}

/// Writes every planned file, then removes every planned one. Returns how many were removed.
fn apply(plan: &Plan<'_>) -> Result<usize, WriteError> {
    for root_plan in &plan.roots {
        for write in &root_plan.writes {
            put_in_place(&write.target, &write.file.source)?;
        }
    }
    let mut removed = 0;
    for root_plan in &plan.roots {
        let mut gone = Vec::new();
        for removal in &root_plan.removals {
            remove_file(&removal.path)?;
            gone.push(removal.path.clone());
            removed += 1;
        }
        remove_emptied_folders(&root_plan.root.path, &gone);
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::JobLock;
    use crate::models::{Provider, TrialRevert, TrialSession};
    use tempfile::TempDir;

    fn config_in(tmp: &Path) -> AppConfig {
        let mut config = crate::config::default_config();
        config.local_repo_path = tmp.join("data/repo");
        config.machine_name = "test pc".to_string();
        config
    }

    fn game_at(saves: &Path) -> GameEntry {
        GameEntry {
            id: GameId::new("steam:g"),
            name: "G".to_string(),
            game_slug: "g".to_string(),
            provider: Provider::Steam,
            save_dir: saves.to_path_buf(),
            enabled: true,
            ..Default::default()
        }
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// The root of `game` holding exactly `files` once restored.
    fn content_of(
        game: &GameEntry,
        files: &[(&str, &str)],
        leftovers: Leftovers,
    ) -> RootContent {
        RootContent {
            root: game.primary_root(),
            files: files
                .iter()
                .map(|(rel, text)| StoredFile {
                    rel: PathBuf::from(rel),
                    source: StoredSource::Bytes(text.as_bytes().to_vec()),
                })
                .collect(),
            leftovers,
        }
    }

    fn nobody_running() -> BTreeSet<GameId> {
        BTreeSet::new()
    }

    fn prepare(
        config: &AppConfig,
        game: &GameEntry,
    ) -> Result<LiveOverwrite, OverwriteRefused> {
        LiveOverwrite::of(game)
            .because(OverwriteReason::Restore)
            .while_running(RunningGames::Known(&nobody_running()))
            .prepare(config)
    }

    fn lock_in(tmp: &Path) -> JobLock {
        JobLock::try_acquire_at(&tmp.join("job.lock")).unwrap()
    }

    /// A job start with nothing running; the caller's save of the settings is taken as done.
    fn recover(config: &mut AppConfig, tmp: &Path) -> RecoveryReport {
        let report =
            recover_interrupted(config, &lock_in(tmp), RunningGames::CheckedByCaller);
        report.discard_settled_notes();
        report
    }

    fn journals(config: &AppConfig) -> usize {
        pending_journals(config).len()
    }

    // ---- Refusals ---------------------------------------------------------------------

    #[test]
    fn a_game_not_located_here_is_refused() {
        let tmp = TempDir::new().unwrap();
        let game = game_at(Path::new(""));

        let refused = prepare(&config_in(tmp.path()), &game).err().unwrap();

        assert_eq!(
            refused,
            OverwriteRefused::NotLocatedHere { game: "G".into() }
        );
    }

    #[test]
    fn a_running_game_is_refused_unless_the_caller_has_dealt_with_it() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("slot.sav"), "1");
        let running: BTreeSet<GameId> = [game.id.clone()].into();
        let request = || LiveOverwrite::of(&game).because(OverwriteReason::Restore);

        let refused = request()
            .while_running(RunningGames::Known(&running))
            .prepare(&config)
            .err();
        let allowed = request()
            .while_running(RunningGames::CheckedByCaller)
            .prepare(&config);

        assert_eq!(
            refused,
            Some(OverwriteRefused::GameRunning { game: "G".into() })
        );
        assert!(allowed.is_ok());
    }

    #[test]
    fn a_trial_blocks_an_overwrite_unless_it_is_the_trial_ending() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let mut game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("slot.sav"), "1");
        game.trial = Some(TrialSession {
            id: "t".into(),
            started_at: chrono::Utc::now(),
            source_commit: String::new(),
            source_label: String::new(),
            revert: TrialRevert::Manual,
            track_changes: false,
            game_ran: false,
            deferred: false,
            baseline_fingerprint: String::new(),
            origin_files: 0,
            origin_roots: None,
            checkpoints: Vec::new(),
        });
        let nobody = nobody_running();
        let request = || {
            LiveOverwrite::of(&game)
                .because(OverwriteReason::TrialEnd)
                .while_running(RunningGames::Known(&nobody))
        };

        let refused = request().prepare(&config).err();
        let allowed = request()
            .during_trial(TrialRule::AllowWhileActive)
            .prepare(&config);

        assert_eq!(
            refused,
            Some(OverwriteRefused::TrialActive { game: "G".into() })
        );
        assert!(allowed.is_ok());
    }

    #[test]
    fn a_game_on_an_unplugged_drive_is_refused_and_no_folder_is_made() {
        let tmp = TempDir::new().unwrap();
        let mut game = game_at(&tmp.path().join("mnt/usb/deep/saves"));
        game.install_dir = Some(tmp.path().join("mnt/usb/game"));

        let refused = prepare(&config_in(tmp.path()), &game).err().unwrap();

        assert!(matches!(
            refused,
            OverwriteRefused::LocationUnavailable { .. }
        ));
        assert!(!tmp.path().join("mnt").exists());
    }

    #[test]
    fn a_deep_save_folder_in_a_prefix_that_exists_is_not_an_unplugged_drive() {
        let tmp = TempDir::new().unwrap();
        let prefix = tmp.path().join("pfx");
        fs::create_dir_all(&prefix).unwrap();
        let mut game = game_at(&prefix.join("a/b/c/d/e/saves"));
        game.prefix_dir = Some(prefix);

        let prepared = prepare(&config_in(tmp.path()), &game);

        assert!(prepared.is_ok(), "{:?}", prepared.err());
    }

    #[test]
    fn a_failing_safety_backup_refuses_and_touches_nothing() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("slot.sav"), "mine");
        write(
            &tmp.path().join("data/safety_backups"),
            "a file, not a folder",
        );

        let result = prepare(&config, &game).unwrap().replace_with(
            &config,
            &[content_of(
                &game,
                &[("slot.sav", "theirs")],
                Leftovers::Keep,
            )],
        );

        assert!(matches!(
            result,
            Err(OverwriteError::Refused(
                OverwriteRefused::BackupFailed { .. }
            ))
        ));
        assert_eq!(read(&game.save_dir.join("slot.sav")), "mine");
        assert_eq!(journals(&config), 0);
    }

    // ---- Writing and deleting ---------------------------------------------------------

    #[test]
    fn the_safety_zip_is_taken_first_and_holds_what_was_replaced() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("slot.sav"), "mine");
        write(&game.save_dir.join("extra.sav"), "extra");
        let mut overwrite = prepare(&config, &game).unwrap();

        overwrite
            .replace_with(
                &config,
                &[content_of(
                    &game,
                    &[("slot.sav", "theirs")],
                    Leftovers::Remove,
                )],
            )
            .unwrap();
        let zip = overwrite.safety_zip().unwrap().to_path_buf();
        let report = overwrite.finish().unwrap();

        assert_eq!(read(&game.save_dir.join("slot.sav")), "theirs");
        assert!(!game.save_dir.join("extra.sav").exists());
        assert_eq!(report.files_in_place, 1);
        assert_eq!(report.removed, 1);
        assert_eq!(report.safety_zip, Some(zip.clone()));
        let names = zip_entry_names(&zip).unwrap();
        assert!(names.contains("saves/slot.sav") && names.contains("saves/extra.sav"));
        assert_eq!(journals(&config), 0, "the note is gone once it is finished");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_no_backup_can_hold_is_kept_and_named() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("slot.sav"), "mine");
        write(&game.save_dir.join("kept/.gitkeep"), "k");
        let odd = game
            .save_dir
            .join(std::ffi::OsStr::from_bytes(b"caf\xe9.sav"));
        fs::write(&odd, "odd").unwrap();
        let mut overwrite = prepare(&config, &game).unwrap();

        overwrite
            .replace_with(
                &config,
                &[content_of(
                    &game,
                    &[("slot.sav", "theirs")],
                    Leftovers::Remove,
                )],
            )
            .unwrap();
        let report = overwrite.finish().unwrap();

        assert!(odd.exists() && game.save_dir.join("kept/.gitkeep").exists());
        let why: Vec<_> = report.kept.iter().map(|kept| kept.why).collect();
        assert!(why.contains(&KeptBecause::NameNotUtf8), "{why:?}");
        assert!(why.contains(&KeptBecause::NeverRestoredName), "{why:?}");
        assert_eq!(report.removed, 0);
    }

    #[test]
    fn with_safety_backups_off_only_a_file_the_repository_holds_is_deleted() {
        let tmp = TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        config.safety_backups = false;
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("slot.sav"), "mine");
        write(&game.save_dir.join("in_repository.sav"), "saved");
        write(&game.save_dir.join("never_saved.sav"), "unsaved progress");
        let repository_folder = config.local_repo_path.join(root_repo_dir(
            &game,
            config.repo_layout(),
            "",
            &game.primary_root(),
        ));
        write(&repository_folder.join("in_repository.sav"), "saved");
        let mut overwrite = prepare(&config, &game).unwrap();

        overwrite
            .replace_with(
                &config,
                &[content_of(
                    &game,
                    &[("slot.sav", "theirs")],
                    Leftovers::Remove,
                )],
            )
            .unwrap();
        assert!(overwrite.safety_zip().is_none());
        let report = overwrite.finish().unwrap();

        assert!(!game.save_dir.join("in_repository.sav").exists());
        assert_eq!(
            read(&game.save_dir.join("never_saved.sav")),
            "unsaved progress"
        );
        assert_eq!(report.kept.len(), 1);
        assert_eq!(report.kept[0].why, KeptBecause::NoBackupHoldsIt);
    }

    #[test]
    fn a_file_that_already_holds_the_right_content_is_left_alone() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        let same = game.save_dir.join("same.sav");
        write(&same, "same");
        let long_ago =
            std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
        fs::File::options()
            .write(true)
            .open(&same)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        write(&game.save_dir.join("other.sav"), "old");
        let mut overwrite = prepare(&config, &game).unwrap();

        overwrite
            .replace_with(
                &config,
                &[content_of(
                    &game,
                    &[("same.sav", "same"), ("other.sav", "new")],
                    Leftovers::Keep,
                )],
            )
            .unwrap();
        let report = overwrite.finish().unwrap();

        let modified = fs::metadata(&same).unwrap().modified().unwrap();
        assert_eq!(modified, long_ago, "an identical file keeps its time");
        assert_eq!(read(&game.save_dir.join("other.sav")), "new");
        assert_eq!(report.files_in_place, 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        let slot = game.save_dir.join("slot.sav");
        write(&slot, "old");
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o640)).unwrap();
        let mut overwrite = prepare(&config, &game).unwrap();

        overwrite
            .replace_with(
                &config,
                &[content_of(&game, &[("slot.sav", "new")], Leftovers::Keep)],
            )
            .unwrap();
        overwrite.finish().unwrap();

        assert_eq!(read(&slot), "new");
        assert_eq!(
            fs::metadata(&slot).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn what_a_copy_does_not_speak_for_is_not_deleted() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("slot.sav"), "old");
        write(&game.save_dir.join("stale.sav"), "stale");
        write(&game.save_dir.join("video.ini"), "mine");
        let shared = crate::pattern::PathFilter::new(&[] as &[&str], &["video.ini"]);
        let mut overwrite = prepare(&config, &game).unwrap();

        overwrite
            .replace_with(
                &config,
                &[content_of(
                    &game,
                    &[("slot.sav", "new")],
                    Leftovers::RemoveIfAccepted(shared),
                )],
            )
            .unwrap();
        overwrite.finish().unwrap();

        assert!(!game.save_dir.join("stale.sav").exists());
        assert_eq!(read(&game.save_dir.join("video.ini")), "mine");
    }

    // ---- When something goes wrong ----------------------------------------------------

    #[test]
    fn an_error_partway_puts_everything_back_and_names_the_safety_zip() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("a.sav"), "mine a");
        write(&game.save_dir.join("z.sav"), "mine z");
        // `m` is a file here, so a file below an `m` folder can never be written.
        write(&game.save_dir.join("m"), "mine m");
        let mut overwrite = prepare(&config, &game).unwrap();
        let contents = content_of(
            &game,
            &[("a.sav", "theirs a"), ("m/n.sav", "theirs n")],
            Leftovers::Remove,
        );

        let error = overwrite.replace_with(&config, &[contents]).unwrap_err();
        let zip = overwrite.safety_zip().unwrap().to_path_buf();

        assert_eq!(read(&game.save_dir.join("a.sav")), "mine a");
        assert_eq!(read(&game.save_dir.join("z.sav")), "mine z");
        assert_eq!(read(&game.save_dir.join("m")), "mine m");
        let message = error.to_string();
        assert!(message.contains(&zip.display().to_string()), "{message}");
        assert!(message.contains("put back as it was"), "{message}");
        assert_eq!(journals(&config), 0);
    }

    #[test]
    fn a_source_that_cannot_be_read_changes_nothing_at_all() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("a.sav"), "mine a");
        let mut overwrite = prepare(&config, &game).unwrap();
        let mut contents =
            content_of(&game, &[("a.sav", "theirs a")], Leftovers::Remove);
        contents.files.push(StoredFile {
            rel: PathBuf::from("b.sav"),
            source: StoredSource::Copy(tmp.path().join("missing source")),
        });

        let error = overwrite.replace_with(&config, &[contents]).unwrap_err();

        assert_eq!(read(&game.save_dir.join("a.sav")), "mine a");
        assert!(error.to_string().contains("Nothing was changed"), "{error}");
        assert_eq!(journals(&config), 0);
    }

    #[test]
    fn a_split_file_with_a_damaged_part_is_rolled_back_like_any_error() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("a.sav"), "mine a");
        let mut overwrite = prepare(&config, &game).unwrap();
        let mut contents =
            content_of(&game, &[("a.sav", "theirs a")], Leftovers::Remove);
        contents.files.push(StoredFile {
            rel: PathBuf::from("b.sav"),
            source: StoredSource::Parts {
                manifest: crate::chunker::ChunkManifest {
                    original_file_name: "b.sav".into(),
                    total_size: 1,
                    full_sha256: "00".repeat(32),
                    chunk_size: 1,
                    chunks: Vec::new(),
                },
                parts_dir: tmp.path().to_path_buf(),
            },
        });

        let error = overwrite.replace_with(&config, &[contents]).unwrap_err();

        assert_eq!(read(&game.save_dir.join("a.sav")), "mine a");
        assert!(!game.save_dir.join("b.sav").exists());
        assert!(error.to_string().contains("put back as it was"), "{error}");
    }

    /// Writes the note and the first file, then stops, as a crash would.
    fn crash_after_the_first_file(
        overwrite: &mut LiveOverwrite,
        config: &AppConfig,
        contents: &[RootContent],
    ) {
        let plan = overwrite.plan(contents).unwrap();
        overwrite.take_safety_copy(config, &plan, contents).unwrap();
        overwrite.note_in_journal(&plan).unwrap();
        let first = &plan.roots[0].writes[0];
        put_in_place(&first.target, &first.file.source).unwrap();
    }

    #[test]
    fn a_crash_between_two_files_is_put_right_at_the_next_job() {
        let tmp = TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        config.games.push(game.clone());
        write(&game.save_dir.join("a.sav"), "mine a");
        write(&game.save_dir.join("b.sav"), "mine b");
        let mut overwrite = prepare(&config, &game).unwrap();
        let contents = [content_of(
            &game,
            &[
                ("a.sav", "theirs a"),
                ("b.sav", "theirs b"),
                ("c.sav", "theirs c"),
            ],
            Leftovers::Remove,
        )];
        crash_after_the_first_file(&mut overwrite, &config, &contents);
        drop(overwrite);
        assert_eq!(read(&game.save_dir.join("a.sav")), "theirs a", "half done");
        assert_eq!(journals(&config), 1);

        let report = recover(&mut config, tmp.path());

        assert_eq!(read(&game.save_dir.join("a.sav")), "mine a");
        assert_eq!(read(&game.save_dir.join("b.sav")), "mine b");
        assert!(!game.save_dir.join("c.sav").exists());
        assert_eq!(report.notices.len(), 1);
        assert_eq!(report.notices[0].outcome, RecoveryOutcome::PutBack);
        assert_eq!(journals(&config), 0);
        assert!(!report.config_changed);
    }

    #[test]
    fn a_crash_is_not_rolled_back_over_what_the_player_did_since() {
        let tmp = TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        config.games.push(game.clone());
        write(&game.save_dir.join("a.sav"), "mine a");
        write(&game.save_dir.join("b.sav"), "mine b");
        let mut overwrite = prepare(&config, &game).unwrap();
        let contents = [content_of(
            &game,
            &[("a.sav", "theirs a"), ("b.sav", "theirs b")],
            Leftovers::Keep,
        )];
        crash_after_the_first_file(&mut overwrite, &config, &contents);
        let zip = overwrite.safety_zip().unwrap().to_path_buf();
        drop(overwrite);
        write(&game.save_dir.join("a.sav"), "played on");

        let report = recover(&mut config, tmp.path());

        assert_eq!(read(&game.save_dir.join("a.sav")), "played on");
        assert_eq!(read(&game.save_dir.join("b.sav")), "mine b");
        assert_eq!(report.notices[0].outcome, RecoveryOutcome::LeftAsIs);
        assert!(
            report.notices[0]
                .message
                .contains(&zip.display().to_string())
        );
        assert!(zip.is_file(), "the zip is kept");
        assert_eq!(journals(&config), 0);
    }

    #[test]
    fn a_crash_without_a_safety_zip_marks_the_game_as_needing_attention() {
        let tmp = TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        config.safety_backups = false;
        let game = game_at(&tmp.path().join("saves"));
        config.games.push(game.clone());
        write(&game.save_dir.join("a.sav"), "mine a");
        write(&game.save_dir.join("b.sav"), "mine b");
        let mut overwrite = prepare(&config, &game).unwrap();
        let contents = [content_of(
            &game,
            &[("a.sav", "theirs a"), ("b.sav", "theirs b")],
            Leftovers::Keep,
        )];
        crash_after_the_first_file(&mut overwrite, &config, &contents);
        drop(overwrite);

        let report = recover(&mut config, tmp.path());

        assert!(report.config_changed);
        assert_eq!(report.notices[0].outcome, RecoveryOutcome::NeedsAttention);
        let marker = config.games[0]
            .sync_state
            .interrupted_restore
            .as_ref()
            .unwrap();
        assert!(
            marker.message.contains("no safety backup"),
            "{}",
            marker.message
        );
        assert_eq!(
            read(&game.save_dir.join("a.sav")),
            "theirs a",
            "left as they are"
        );
    }

    #[test]
    fn a_crash_that_created_every_file_it_wrote_removes_them_again() {
        let tmp = TempDir::new().unwrap();
        let mut config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        config.games.push(game.clone());
        fs::create_dir_all(&game.save_dir).unwrap();
        let mut overwrite = prepare(&config, &game).unwrap();
        let contents = [content_of(
            &game,
            &[("a.sav", "theirs a"), ("sub/b.sav", "theirs b")],
            Leftovers::Remove,
        )];
        crash_after_the_first_file(&mut overwrite, &config, &contents);
        assert!(overwrite.safety_zip().is_none(), "there was nothing to zip");
        drop(overwrite);

        let report = recover(&mut config, tmp.path());

        assert_eq!(report.notices[0].outcome, RecoveryOutcome::PutBack);
        assert!(!game.save_dir.join("a.sav").exists());
        assert!(!report.config_changed);
    }

    #[test]
    fn an_overwrite_takes_all_its_files_in_one_call() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("a.sav"), "mine");
        let mut overwrite = prepare(&config, &game).unwrap();
        let contents = [content_of(&game, &[("a.sav", "theirs")], Leftovers::Keep)];
        overwrite.replace_with(&config, &contents).unwrap();

        let again = overwrite.replace_with(&config, &contents);

        assert!(matches!(again, Err(OverwriteError::NotStarted { .. })));
    }

    #[test]
    fn the_zip_is_taken_only_once_the_files_to_replace_are_known() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("a.sav"), "mine");

        let overwrite = prepare(&config, &game).unwrap();

        assert!(overwrite.safety_zip().is_none());
        assert!(
            crate::safety::list_safety_backups(&config, &game).is_empty(),
            "preparing alone makes no backup"
        );
    }

    #[test]
    fn the_note_is_on_disk_before_the_first_file_changes() {
        let tmp = TempDir::new().unwrap();
        let config = config_in(tmp.path());
        let game = game_at(&tmp.path().join("saves"));
        write(&game.save_dir.join("a.sav"), "mine a");
        let mut overwrite = prepare(&config, &game).unwrap();
        let contents = [content_of(&game, &[("a.sav", "theirs a")], Leftovers::Keep)];

        let plan = overwrite.plan(&contents).unwrap();
        overwrite
            .take_safety_copy(&config, &plan, &contents)
            .unwrap();
        overwrite.note_in_journal(&plan).unwrap();

        assert_eq!(journals(&config), 1);
        assert_eq!(read(&game.save_dir.join("a.sav")), "mine a");
    }
}
