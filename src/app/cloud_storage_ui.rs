//! Backups in the player's own cloud storage: the card in Settings > Cloud, and the work
//! behind it.
//!
//! Signing in waits for the player and an upload for the connection, so neither is a job:
//! a job holds the lock that snapshots need. Only packing the history runs as one. The rest
//! runs on a thread of its own that touches no setting; the window records what came of it.

use super::google_key_ui::{GoogleKeyDraft, KeyNeed};
use super::job_rules::{JobEnd, run_catching};
use super::{JobOutput, JobPayload, RestoreAllRequest, SaveVaultApp, StatusTone};
use crate::browser::open_external_url;
use crate::cloud_storage::{
    BackupSchedule, Preparation, SendReport, SendRequest, SignInSession,
    StorageAccount, StorageError, StorageProviderKind, StorageProviders, StoredBackup,
    TransferProgress, TransferWatch, WhenUnchanged, download_backup, prepare_backup,
};
use crate::sync_engine::human_bytes;
use crate::ui::CardFrame;
use crate::ui::{
    ActionButton, BadgeStyle, ButtonState, CardHeader, FormGrid, JizihubPalette, Noun,
    UiDensity, VerticalScroll, combo_box, panel_frame, plural, relative_time_human,
};
use crate::ui::{FieldWidth, ScrollCap};
use crate::ui::{Gap, Spacing};
use crate::ui::{LabelColumn, ReadableWidth};
use chrono::{Local, Utc};
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

const BACKUP_NOUN: Noun = Noun::new("backup", "backups");
/// After an automatic backup failed, so a PC without a connection does not try all day.
const RETRY_AFTER: Duration = Duration::from_secs(30 * 60);

/// What a finished task hands back.
enum Finished {
    SignedIn(StorageAccount),
    Sent(Box<SendReport>),
    Listed(Vec<StoredBackup>),
    Fetched(PathBuf),
}

enum TaskEvent {
    Progress(TransferProgress),
    Ended(Result<Finished, String>),
}

struct RunningTask {
    title: String,
    progress: Option<TransferProgress>,
    stop: Arc<AtomicBool>,
    events: Receiver<TaskEvent>,
}

#[derive(Default)]
pub(super) struct CloudStorageState {
    task: Option<RunningTask>,
    /// The backups in the storage, once the player asked for them.
    backups: Option<Vec<StoredBackup>>,
    /// No automatic backup before this moment.
    not_before: Option<Instant>,
    /// The Google key being pasted in.
    pub(super) google_key: GoogleKeyDraft,
}

/// What a task may use: how to report progress, and whether it was called off.
struct TaskLink {
    events: Sender<TaskEvent>,
    stop: Arc<AtomicBool>,
    wake: egui::Context,
}

impl TaskLink {
    fn report(&self, progress: TransferProgress) {
        let _ = self.events.send(TaskEvent::Progress(progress));
        self.wake.request_repaint();
    }

    fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl CloudStorageState {
    /// Runs `work` on its own thread. One task at a time: `false` when one is running.
    fn start(
        &mut self,
        title: impl Into<String>,
        wake: egui::Context,
        work: impl FnOnce(&TaskLink) -> Result<Finished, StorageError> + Send + 'static,
    ) -> bool {
        if self.task.is_some() {
            return false;
        }
        let (tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let link = TaskLink {
            events: tx,
            stop: Arc::clone(&stop),
            wake,
        };
        std::thread::spawn(move || {
            let outcome = match run_catching(|| work(&link)) {
                JobEnd::Finished(outcome) => outcome.map_err(|err| err.to_string()),
                JobEnd::Panicked { message } => {
                    Err(format!("it stopped unexpectedly ({message})"))
                }
            };
            let _ = link.events.send(TaskEvent::Ended(outcome));
            link.wake.request_repaint();
        });
        self.task = Some(RunningTask {
            title: title.into(),
            progress: None,
            stop,
            events,
        });
        true
    }

    /// The outcome of the task, with its title, once it has ended.
    fn poll(&mut self) -> Option<(String, Result<Finished, String>)> {
        let task = self.task.as_mut()?;
        loop {
            let outcome = match task.events.try_recv() {
                Ok(TaskEvent::Progress(progress)) => {
                    task.progress = Some(progress);
                    continue;
                }
                Ok(TaskEvent::Ended(outcome)) => outcome,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err("its thread ended".into()),
            };
            let title = self.task.take()?.title;
            return Some((title, outcome));
        }
    }

    fn may_run_automatically(&self, now: Instant) -> bool {
        self.task.is_none() && self.not_before.is_none_or(|moment| moment <= now)
    }
}

/// What the player pressed in the card.
enum CardAction {
    Connect(StorageProviderKind),
    Disconnect,
    BackUp,
    ShowBackups,
    Restore(StoredBackup),
    OpenPage(&'static str),
    Cancel,
}

impl SaveVaultApp {
    // ---- Work --------------------------------------------------------------------------

    fn start_storage_task(
        &mut self,
        title: impl Into<String>,
        work: impl FnOnce(&StorageProviders, &TaskLink) -> Result<Finished, StorageError>
        + Send
        + 'static,
    ) {
        let providers = self.ctx.storage_providers().clone();
        let title = title.into();
        let started = self.cloud_storage.start(
            title.clone(),
            self.egui_ctx.clone(),
            move |link| work(&providers, link),
        );
        if started {
            self.set_protection_status(format!("{title}..."), StatusTone::Normal);
        } else {
            self.set_protection_status(
                format!(
                    "{title} was not started: wait until the current transfer is done."
                ),
                StatusTone::Error,
            );
        }
    }

    fn start_storage_sign_in(&mut self, kind: StorageProviderKind) {
        let own_client = self.config.cloud_storage.google_client.clone();
        self.start_storage_task(
            format!("Connecting to {kind}"),
            move |providers, link| {
                let account = providers.get(kind)?.sign_in(&SignInSession {
                    open_page: &open_external_url,
                    stop_requested: &|| link.stop_requested(),
                    own_client: own_client.as_ref(),
                })?;
                Ok(Finished::SignedIn(account))
            },
        );
    }

    pub(super) fn start_storage_backup_if_due(&mut self) {
        let is_due = self.config.cloud_storage.is_due(Utc::now());
        if is_due && self.cloud_storage.may_run_automatically(Instant::now()) {
            self.pack_storage_backup();
        }
    }

    /// Packs the history in a job; [`Self::send_storage_backup`] takes over from there.
    fn pack_storage_backup(&mut self) {
        let staging_dir = self.ctx.paths().storage_staging_dir();
        let started = self.run_job("Packing a cloud storage backup", move |cfg, _| {
            let preparation = prepare_backup(cfg, &staging_dir, WhenUnchanged::Skip)?;
            if !matches!(preparation, Preparation::Ready(_)) {
                cfg.cloud_storage.last_checked_at = Some(Utc::now());
            }
            Ok(JobOutput::with(
                "",
                JobPayload::StorageBackupPrepared(Box::new(preparation)),
            ))
        });
        if started {
            // Moved up by success; until then a failure is not repeated at once.
            self.cloud_storage.not_before = Some(Instant::now() + RETRY_AFTER);
        }
    }

    pub(super) fn send_storage_backup(&mut self, preparation: Preparation) {
        let backup = match preparation {
            Preparation::Ready(backup) => backup,
            Preparation::NothingToBackUp => {
                self.set_protection_status(
                    "There are no snapshots to back up yet.",
                    StatusTone::Normal,
                );
                return;
            }
            Preparation::AlreadyBackedUp(last) => {
                self.set_protection_status(
                    format!(
                        "Nothing changed since the last backup ({}).",
                        relative_time_human(last.created_at.timestamp())
                    ),
                    StatusTone::Normal,
                );
                return;
            }
        };
        let account = self.config.cloud_storage.account.clone();
        let keep = self.config.cloud_storage.keep;
        self.start_storage_task(
            "Uploading a backup to your cloud storage",
            move |providers, link| {
                let store = providers.open(account.as_ref())?;
                let report = SendRequest {
                    store: store.as_ref(),
                    backup: &backup,
                    keep,
                    watch: &TransferWatch {
                        on_progress: &|progress| link.report(progress),
                        stop_requested: &|| link.stop_requested(),
                    },
                }
                .run()?;
                Ok(Finished::Sent(Box::new(report)))
            },
        );
    }

    fn start_listing_storage(&mut self) {
        let account = self.config.cloud_storage.account.clone();
        self.start_storage_task(
            "Looking for backups in your cloud storage",
            move |providers, _| {
                let backups = providers.open(account.as_ref())?.list()?;
                Ok(Finished::Listed(backups))
            },
        );
    }

    /// Fetches a backup; [`Self::offer_restore`] asks before anything is replaced.
    fn start_fetching_backup(&mut self, backup: StoredBackup) {
        let account = self.config.cloud_storage.account.clone();
        let folder = self.ctx.paths().storage_download_dir();
        self.start_storage_task("Downloading a backup", move |providers, link| {
            // What an earlier restore fetched is not needed any more.
            let _ = std::fs::remove_dir_all(&folder);
            let file = folder.join("restore.bundle");
            download_backup(
                providers.open(account.as_ref())?.as_ref(),
                &backup,
                &file,
                &TransferWatch {
                    on_progress: &|progress| link.report(progress),
                    stop_requested: &|| link.stop_requested(),
                },
            )?;
            Ok(Finished::Fetched(file))
        });
    }

    pub(super) fn poll_cloud_storage(&mut self, ctx: &egui::Context) {
        let Some((title, outcome)) = self.cloud_storage.poll() else {
            if self.cloud_storage.task.is_some() {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
            return;
        };
        match outcome {
            Ok(Finished::SignedIn(account)) => self.record_storage_account(account),
            Ok(Finished::Sent(report)) => self.record_storage_backup(&report),
            Ok(Finished::Listed(backups)) => {
                self.set_status(format!(
                    "Found {} in your cloud storage.",
                    plural(backups.len(), BACKUP_NOUN)
                ));
                self.cloud_storage.backups = Some(backups);
            }
            Ok(Finished::Fetched(file)) => {
                self.set_protection_status(
                    "The backup is here. Confirm to restore from it.",
                    StatusTone::Normal,
                );
                self.offer_restore(file);
            }
            Err(problem) => {
                self.set_protection_status(
                    format!("{title} failed: {problem}"),
                    StatusTone::Error,
                );
            }
        }
    }

    fn record_storage_account(&mut self, account: StorageAccount) {
        let connected =
            format!("Connected to {} as {}.", account.provider, account.label);
        self.config.cloud_storage.connect(account);
        self.cloud_storage.backups = None;
        self.cloud_storage.not_before = None;
        self.persist_config();
        self.set_status(connected);
    }

    fn record_storage_backup(&mut self, report: &SendReport) {
        report.record_in(&mut self.config.cloud_storage);
        self.cloud_storage.backups = None;
        self.cloud_storage.not_before = None;
        self.persist_config();
        let size = human_bytes(report.stored.details.size_bytes);
        match &report.cleanup_problem {
            None => self.set_protection_status(
                format!("Backed up to your cloud storage ({size})."),
                StatusTone::Normal,
            ),
            Some(problem) => self.set_protection_status(
                format!(
                    "Backed up to your cloud storage ({size}), but older backups could not be cleaned up: {problem}"
                ),
                StatusTone::Error,
            ),
        }
    }

    fn offer_restore(&mut self, file: PathBuf) {
        let fallback_dir =
            PathBuf::from(self.import_state.reinstate_fallback_dir.trim());
        self.restore_all_dialog = Some(RestoreAllRequest {
            source: Some(file.display().to_string()),
            fallback_dir,
        });
    }

    fn disconnect_storage(&mut self) {
        let Some(account) = self.config.cloud_storage.disconnect() else {
            return;
        };
        self.cloud_storage.backups = None;
        self.persist_config();
        self.set_status(format!(
            "Forgot {} on this PC. The backups in it are still there.",
            account.provider
        ));
    }

    // ---- Card --------------------------------------------------------------------------

    pub(super) fn render_cloud_storage_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        settings_changed: &mut bool,
    ) {
        let mut action = None;
        panel_frame(pal, density).show_card(ui, |ui| {
            let is_connected = self.config.cloud_storage.account.is_some();
            let mut header = CardHeader::new("Backups in your cloud storage").subtitle(
                "A complete copy of your snapshot history as one file in your own account. Works with or without the GitHub sync above.",
            );
            if self.config.cloud_storage.missing_sign_in().is_some() {
                header = header.badge("Sign-in needed", BadgeStyle::Accent);
            } else if is_connected {
                header = header.badge("Connected", BadgeStyle::Accent);
            }
            header.show(ui, pal);

            if is_connected {
                self.render_connected_storage(ui, pal, settings_changed, &mut action);
            } else {
                self.render_storage_choice(ui, pal, &mut action);
            }
            ui.gap(Gap::Item);
            self.render_google_key(ui, pal);
            self.render_storage_task(ui, pal, &mut action);
            if is_connected {
                self.render_stored_backups(ui, pal, &mut action);
            }
        });
        if let Some(action) = action {
            self.apply_storage_action(action);
        }
    }

    fn storage_button_state(&self) -> ButtonState {
        ButtonState::from(self.cloud_storage.task.is_none())
    }

    fn render_storage_choice(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        action: &mut Option<CardAction>,
    ) {
        ui.small(
            egui::RichText::new(
                "You sign in on the provider's own page in your browser. SaveVault can only see the files it makes there, nothing else in your storage.",
            )
            .color(pal.text_3),
        );
        ui.gap(Gap::Item);
        let key_ready = self.google_key_need() == KeyNeed::Ready;
        ui.horizontal_wrapped(|ui| {
            for kind in StorageProviderKind::ALL {
                let state = ButtonState::from(
                    key_ready && self.storage_button_state().is_enabled(),
                );
                let connect = ActionButton::primary(&format!("Connect {kind}"))
                    .state(state)
                    .show(ui, pal);
                let connect = if key_ready {
                    connect
                } else {
                    connect.on_disabled_hover_text("Add your Google key below first.")
                };
                if connect.clicked() {
                    *action = Some(CardAction::Connect(kind));
                }
            }
        });
    }

    fn render_connected_storage(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        settings_changed: &mut bool,
        action: &mut Option<CardAction>,
    ) {
        let Some(account) = self.config.cloud_storage.account.clone() else {
            return;
        };
        let button_state = self.storage_button_state();
        let is_signed_in = !account.credential.is_blank();
        let last_backup = self.config.cloud_storage.last_backup.as_ref().map_or_else(
            || "None from this PC yet".to_string(),
            |last| {
                format!(
                    "{} ({})",
                    relative_time_human(last.created_at.timestamp()),
                    human_bytes(last.size_bytes)
                )
            },
        );
        let settings = &mut self.config.cloud_storage;
        FormGrid::new("settings_cloud_storage_grid")
            .label_width(LabelColumn::Standard)
            .max_width(ReadableWidth::Standard)
            .show(ui, pal, |rows| {
                rows.value_row("Account", |ui| {
                        ui.label(format!("{}: {}", account.provider, account.label));
                        if ui
                            .add_enabled(
                                button_state.is_enabled(),
                                egui::Button::new("Disconnect"),
                            )
                            .on_hover_text(
                                "Forgets the sign-in on this PC. The backups stay in your storage.",
                            )
                            .clicked()
                        {
                            *action = Some(CardAction::Disconnect);
                        }
                        if ui
                            .link("Manage access")
                            .on_hover_text("See or withdraw SaveVault's access, on the provider's site")
                            .clicked()
                        {
                            *action = Some(CardAction::OpenPage(
                                account.provider.manage_access_url(),
                            ));
                        }
                });
                rows.value_row("Last backup", |ui| {
                    ui.label(&last_backup);
                });
                rows.row("Back up", |ui| {
                    ui.horizontal_wrapped(|ui| {
                        combo_box("cloud_storage_schedule")
                            .selected_text(settings.schedule.display_name())
                            .show_ui(ui, |ui| {
                                for schedule in BackupSchedule::ALL {
                                    *settings_changed |= ui
                                        .selectable_value(
                                            &mut settings.schedule,
                                            schedule,
                                            schedule.display_name(),
                                        )
                                        .changed();
                                }
                            });
                    });
                });
                rows.row("Backups to keep", |ui| {
                    *settings_changed |= ui
                        .add(
                            egui::DragValue::new(&mut settings.keep)
                                .range(1..=100)
                                .suffix(" from this PC"),
                        )
                        .on_hover_text(
                            "Older ones go to the trash of your storage. Backups from your other PCs are never touched.",
                        )
                        .changed();
                });
            });
        ui.gap(Gap::Item);
        ui.horizontal_wrapped(|ui| {
            if !is_signed_in {
                let connect = ActionButton::primary("Sign in again")
                    .state(button_state)
                    .show(ui, pal);
                if connect.clicked() {
                    *action = Some(CardAction::Connect(account.provider));
                }
                return;
            }
            let can_pack = button_state.is_enabled() && !self.busy;
            if ActionButton::primary("Back up now")
                .state(ButtonState::from(can_pack))
                .show(ui, pal)
                .clicked()
            {
                *action = Some(CardAction::BackUp);
            }
            if ui
                .add_enabled(
                    button_state.is_enabled(),
                    egui::Button::new("Show backups"),
                )
                .clicked()
            {
                *action = Some(CardAction::ShowBackups);
            }
        });
    }

    fn render_storage_task(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        action: &mut Option<CardAction>,
    ) {
        let Some(task) = &self.cloud_storage.task else {
            return;
        };
        ui.gap(Gap::Item);
        ui.horizontal_wrapped(|ui| {
            match task.progress {
                Some(progress) => {
                    ui.add(
                        egui::ProgressBar::new(progress.fraction())
                            .desired_width(FieldWidth::Short.points())
                            .text(format!(
                                "{} of {}",
                                human_bytes(progress.done_bytes),
                                human_bytes(progress.total_bytes)
                            )),
                    );
                }
                None => {
                    ui.spinner();
                }
            }
            ui.label(egui::RichText::new(&task.title).color(pal.text_2));
            if ui.button("Cancel").clicked() {
                *action = Some(CardAction::Cancel);
            }
        });
    }

    fn render_stored_backups(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        action: &mut Option<CardAction>,
    ) {
        let Some(backups) = &self.cloud_storage.backups else {
            return;
        };
        ui.gap(Gap::Item);
        ui.separator();
        if backups.is_empty() {
            ui.label("There are no backups in this account yet.");
            return;
        }
        ui.small(
            egui::RichText::new(
                "Restoring adds a backup's history to the one on this PC and puts the newest saves of both in place. You are asked first.",
            )
            .color(pal.text_3),
        );
        ui.gap(Gap::Tight);
        let can_restore = self.storage_button_state().is_enabled() && !self.busy;
        VerticalScroll::new("cloud_storage_backups")
            .fit_content()
            .cap(ScrollCap::Medium)
            .show(ui, |ui| {
                for backup in backups {
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            let text = egui::Label::new(describe_backup(backup));
                            ui.add(text.truncate()).on_hover_text(&backup.details.name);
                        },
                        |ui| {
                            let restore = ActionButton::ghost("Restore...")
                                .compact()
                                .state(ButtonState::from(can_restore))
                                .show(ui, pal);
                            if restore.clicked() {
                                *action = Some(CardAction::Restore(backup.clone()));
                            }
                        },
                    );
                }
            });
    }

    fn apply_storage_action(&mut self, action: CardAction) {
        match action {
            CardAction::Connect(kind) => self.start_storage_sign_in(kind),
            CardAction::Disconnect => self.disconnect_storage(),
            CardAction::BackUp => self.pack_storage_backup(),
            CardAction::ShowBackups => self.start_listing_storage(),
            CardAction::Restore(backup) => self.start_fetching_backup(backup),
            CardAction::OpenPage(address) => open_external_url(address),
            CardAction::Cancel => {
                if let Some(task) = &self.cloud_storage.task {
                    task.stop.store(true, Ordering::Relaxed);
                }
            }
        }
    }
}

fn describe_backup(backup: &StoredBackup) -> String {
    format!(
        "{} · {} · {}",
        backup
            .created_at
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M"),
        backup.details.machine,
        human_bytes(backup.details.size_bytes)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_end(
        state: &mut CloudStorageState,
    ) -> (String, Result<Finished, String>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(ended) = state.poll() {
                return ended;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the task never ended");
    }

    #[test]
    fn one_task_runs_at_a_time_and_the_next_may_start_when_it_ended() {
        let mut state = CloudStorageState::default();
        let wake = egui::Context::default();
        let (release, wait) = mpsc::channel::<()>();

        assert!(state.start("First", wake.clone(), move |_| {
            let _ = wait.recv();
            Ok(Finished::Listed(Vec::new()))
        }));
        assert!(!state.start("Second", wake.clone(), |_| unreachable!()));
        assert!(!state.may_run_automatically(Instant::now()));
        release.send(()).unwrap();

        let (title, outcome) = wait_for_end(&mut state);
        assert_eq!(title, "First");
        assert!(matches!(outcome, Ok(Finished::Listed(_))));
        assert!(state.may_run_automatically(Instant::now()));
    }

    #[test]
    fn a_task_hears_that_it_was_cancelled_and_reports_progress() {
        let mut state = CloudStorageState::default();
        state.start("Upload", egui::Context::default(), |link| {
            link.report(TransferProgress {
                done_bytes: 1,
                total_bytes: 4,
            });
            while !link.stop_requested() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(StorageError::Stopped)
        });
        while state.task.as_ref().unwrap().progress.is_none() {
            assert!(state.poll().is_none());
        }

        let task = state.task.as_ref().unwrap();
        assert_eq!(task.progress.unwrap().fraction(), 0.25);
        task.stop.store(true, Ordering::Relaxed);

        assert!(wait_for_end(&mut state).1.is_err());
    }

    #[test]
    fn a_task_that_panics_ends_with_a_message() {
        let mut state = CloudStorageState::default();
        state.start("Upload", egui::Context::default(), |_| panic!("boom"));

        let Err(message) = wait_for_end(&mut state).1 else {
            panic!("a panic is not a success");
        };

        assert!(message.contains("boom"), "{message}");
    }

    #[test]
    fn after_a_failure_the_schedule_waits() {
        let now = Instant::now();
        let state = CloudStorageState {
            not_before: Some(now + RETRY_AFTER),
            ..Default::default()
        };

        assert!(!state.may_run_automatically(now));
        assert!(state.may_run_automatically(now + RETRY_AFTER));
    }
}
