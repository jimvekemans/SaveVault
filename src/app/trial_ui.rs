//! Temporary trials in the desktop app: the "Use temporarily" dialog, the banner while a trial
//! is active, the change log of finished trials, reverting when the game or SaveVault closes.

use super::job_rules::{CloseDecision, decide_close};
use super::views::game_detail::{EndTrialGuard, GameAction, TrialOutcomeChoice};
use super::*;
use crate::game_version::VersionMismatch;
use crate::models::{TrialRevert, TrialSession};
use crate::trial::{self, ChangeKind, TrialChange, TrialEnd, TrialOptions};
use crate::ui::{ActionButton, Badge, ButtonState, Noun, glass_frame_2, plural};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckpointStage {
    Active,
    Finished,
}

struct CheckpointRow<'a> {
    game: &'a GameEntry,
    trial_id: &'a str,
    checkpoint: &'a crate::models::TrialCheckpoint,
    stage: CheckpointStage,
}

pub(super) struct TrialBannerView<'a> {
    pub game: &'a GameEntry,
    pub trial: &'a TrialSession,
    pub actions: &'a mut Vec<GameAction>,
}

pub(super) struct TrialHistoryView<'a> {
    pub game: &'a GameEntry,
    pub actions: &'a mut Vec<GameAction>,
}

/// "Use this save temporarily" dialog.
pub(super) struct TrialDialog {
    pub game_id: GameId,
    pub commit: CommitInfo,
    pub preview: Option<RestorePreview>,
    /// Why there is no preview (see `RestoreDialog::preview_problem`).
    pub preview_problem: Option<String>,
    pub mod_diff: ModDiff,
    pub version_mismatch: Option<VersionMismatch>,
    pub revert: TrialRevert,
    pub track: bool,
}

/// The change list of one checkpoint that is open on screen.
pub(super) struct TrialView {
    pub game_id: GameId,
    pub trial_id: String,
    pub n: u32,
    pub changes: Vec<TrialChange>,
}

/// Closing SaveVault while a trial wants to revert first.
#[derive(Default)]
pub(super) struct CloseState {
    pub closing: bool,
    /// The revert is done (or not needed): the next close request goes through.
    pub confirmed: bool,
    pub revert_started: bool,
    /// Games with a "revert when SaveVault closes" trial whose game is still running.
    pub prompt: Option<Vec<GameId>>,
}

fn kind_marker(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "+",
        ChangeKind::Changed => "~",
        ChangeKind::Removed => "-",
    }
}

fn size_text(change: &TrialChange) -> String {
    match (change.size_before, change.size_after) {
        (Some(a), Some(b)) => format!("{} → {}", human_bytes(a), human_bytes(b)),
        (None, Some(b)) => human_bytes(b),
        (Some(a), None) => format!("was {}", human_bytes(a)),
        (None, None) => String::new(),
    }
}

fn counts_text(added: u32, changed: u32, removed: u32) -> String {
    if added + changed + removed == 0 {
        "no changes".to_string()
    } else {
        format!("{added} added · {changed} changed · {removed} removed")
    }
}

impl SaveVaultApp {
    // ---- Starting -----------------------------------------------------------------------

    pub(super) fn open_trial_dialog(&mut self, game_id: GameId, commit: CommitInfo) {
        let hash = commit.commit_hash.clone();
        self.trial_dialog = Some(TrialDialog {
            game_id: game_id.clone(),
            commit,
            preview: None,
            preview_problem: None,
            mod_diff: ModDiff::default(),
            version_mismatch: None,
            revert: TrialRevert::Manual,
            track: false,
        });
        self.spawn_preview_job(game_id, hash);
    }

    fn begin_trial(&mut self, dialog: TrialDialog) {
        if self.running.contains(&dialog.game_id) {
            self.set_error_status("Close the game before trying another save.");
            return;
        }
        let game_id = dialog.game_id;
        let hash = dialog.commit.commit_hash.clone();
        let opts = TrialOptions {
            revert: dialog.revert,
            track_changes: dialog.track,
            source_label: trial::describe_commit(&dialog.commit),
        };
        self.run_job("Starting temporary save", move |cfg, _| {
            let n = trial::start_trial(cfg, &game_id, &Revision::new(&hash), opts)?;
            Ok(JobOutput::with(
                format!(
                    "Using the older save temporarily ({} put in place). Your own saves are backed up.",
                    plural(n, Noun::FILE),
                ),
                JobPayload::Refresh,
            ))
        });
    }

    pub(super) fn render_trial_dialog(
        &mut self,
        ctx: &egui::Context,
        pal: &JizihubPalette,
    ) {
        let Some(dialog) = self.trial_dialog.as_mut() else {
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
        let busy = self.busy;
        let mut start = false;
        let mut cancel = false;
        egui::Window::new("Use this save temporarily")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.strong(format!("Try this save of {game_name}?"));
                render_trial_dialog_meta(ui, pal, dialog, running);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let ready = !busy && !running && dialog.preview.is_some();
                    if ActionButton::primary("Use temporarily")
                        .state(ButtonState::from(ready))
                        .show(ui, pal)
                        .clicked()
                    {
                        start = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if start {
            if let Some(d) = self.trial_dialog.take() {
                self.begin_trial(d);
            }
        } else if cancel {
            self.trial_dialog = None;
        }
    }

    // ---- Ending -------------------------------------------------------------------------

    /// Reverts or keeps the trial of `game_id`. [`EndTrialGuard::Force`] allows while running.
    pub(super) fn begin_end_trial(
        &mut self,
        game_id: GameId,
        end: TrialEnd,
        guard: EndTrialGuard,
    ) {
        if guard == EndTrialGuard::RespectRunning && self.running.contains(&game_id) {
            self.set_error_status("Close the game first.");
            return;
        }
        let remote = self.config.remote_mode();
        let title = match end {
            TrialEnd::Revert => "Reverting temporary save",
            TrialEnd::Keep => "Keeping the trial's saves",
        };
        self.run_job(title, move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let report = trial::end_trial(
                cfg,
                &game_id,
                end,
                trial::RunningGuard::IgnoreRunning,
                remote,
            )?;
            let mut message = match end {
                TrialEnd::Revert => format!(
                    "Reverted: your saves from before the trial are back ({}).",
                    plural(report.files, Noun::FILE),
                ),
                TrialEnd::Keep => {
                    "Kept the saves from the trial; they are now backed up as a new snapshot."
                        .to_string()
                }
            };
            for note in &report.notes {
                message.push(' ');
                message.push_str(note);
            }
            Ok(JobOutput::with(message, JobPayload::Refresh))
        });
    }

    /// A game with a trial closed: record what it changed and, if asked, revert.
    pub(super) fn begin_trial_game_closed(&mut self, game_id: GameId) {
        let remote = self.config.remote_mode();
        self.run_job("Finishing the trial after playing", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let Some(session) = cfg
                .games
                .iter()
                .find(|g| g.id == game_id)
                .and_then(|g| g.trial.clone())
            else {
                return Ok(JobOutput::ok(""));
            };
            if session.revert == TrialRevert::WhenGameCloses || session.deferred {
                let report = trial::end_trial(
                    cfg,
                    &game_id,
                    TrialEnd::Revert,
                    trial::RunningGuard::IgnoreRunning,
                    remote,
                )?;
                Ok(JobOutput::with(
                    format!(
                        "The game closed: your saves from before the trial are back ({}).",
                        plural(report.files, Noun::FILE),
                    ),
                    JobPayload::Refresh,
                ))
            } else if session.track_changes {
                trial::checkpoint_trial(cfg, &game_id, "game closed")?;
                Ok(JobOutput::with(
                    "Recorded what the game changed during the trial.",
                    JobPayload::Refresh,
                ))
            } else {
                Ok(JobOutput::ok(""))
            }
        });
    }

    /// At startup: finish trials that should already be over.
    pub(super) fn begin_settle_trials(&mut self) {
        let scope = if self.owns_background() {
            trial::SettleScope::IncludeAppClose
        } else {
            trial::SettleScope::GameCloseOnly
        };
        self.run_job("Finishing temporary trials", move |cfg, jc| {
            let mut reverted = 0usize;
            let mut errors = Vec::new();
            for (id, result) in trial::settle_on_startup(cfg, &jc.running, scope) {
                match result {
                    Ok(_) => {
                        reverted += 1;
                        jc.log(
                            LogLevel::Info,
                            "trial",
                            format!("Reverted the temporary save of {id}."),
                        );
                    }
                    Err(err) => errors.push(format!("{id}: {err:#}")),
                }
            }
            let (message, tone) = if !errors.is_empty() {
                (
                    format!(
                        "A temporary save could not be reverted: {}",
                        errors.join("; ")
                    ),
                    StatusTone::Error,
                )
            } else if reverted > 0 {
                (
                    format!(
                        "Reverted {} left from the last session.",
                        plural(reverted, Noun::TEMPORARY_SAVE),
                    ),
                    StatusTone::Normal,
                )
            } else {
                (String::new(), StatusTone::Normal)
            };
            Ok(JobOutput {
                message,
                tone,
                payload: JobPayload::Refresh,
            })
        });
    }

    pub(super) fn mark_trial_game_ran(&mut self, game_id: &GameId) {
        let mut changed = false;
        if let Some(t) = self
            .config
            .games
            .iter_mut()
            .find(|g| g.id == *game_id)
            .and_then(|g| g.trial.as_mut())
            && !t.game_ran
        {
            t.game_ran = true;
            changed = true;
        }
        if changed {
            self.persist_config();
        }
    }

    pub(super) fn begin_put_back(&mut self, game_id: GameId, trial_id: String, n: u32) {
        if self.running.contains(&game_id) {
            self.set_error_status("Close the game first.");
            return;
        }
        self.run_job("Putting the trial's result back", move |cfg, _| {
            let files = trial::apply_checkpoint(cfg, &game_id, &trial_id, n)?;
            Ok(JobOutput::with(
                format!(
                    "Put back {} from the trial. Your previous files are kept under Safety backups.",
                    plural(files, Noun::FILE),
                ),
                JobPayload::Refresh,
            ))
        });
    }

    pub(super) fn begin_trial_as_profile(
        &mut self,
        game_id: GameId,
        trial_id: String,
        n: u32,
    ) {
        if self.running.contains(&game_id) {
            self.set_error_status("Close the game first.");
            return;
        }
        let remote = self.config.remote_mode();
        let name = format!("Trial result {}", Local::now().format("%Y-%m-%d %H:%M"));
        self.run_job("Saving the trial's result as a profile", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            let files = trial::checkpoint_to_new_profile(
                cfg, &game_id, &trial_id, n, &name, remote,
            )?;
            Ok(JobOutput::with(
                format!(
                    "Saved the result ({}) as profile \"{name}\" and switched to it.",
                    plural(files, Noun::FILE),
                ),
                JobPayload::Refresh,
            ))
        });
    }

    pub(super) fn delete_finished_trial_now(
        &mut self,
        game_id: &GameId,
        trial_id: &str,
    ) {
        match trial::delete_finished_trial(&mut self.config, game_id, trial_id) {
            Ok(()) => {
                self.persist_config();
                if self
                    .trial_view
                    .as_ref()
                    .is_some_and(|v| v.trial_id == trial_id)
                {
                    self.trial_view = None;
                }
            }
            Err(err) => {
                self.set_error_status(format!("Could not delete the trial: {err:#}"))
            }
        }
    }

    pub(super) fn toggle_trial_view(
        &mut self,
        game: &GameEntry,
        trial_id: String,
        n: u32,
    ) {
        if self
            .trial_view
            .as_ref()
            .is_some_and(|v| v.trial_id == trial_id && v.n == n)
        {
            self.trial_view = None;
            return;
        }
        self.trial_view = Some(TrialView {
            game_id: game.id.clone(),
            changes: trial::trial_changes(&self.config, game, &trial_id, n),
            trial_id,
            n,
        });
    }

    // ---- Closing SaveVault --------------------------------------------------------------

    fn app_mode_trials(&self) -> Vec<GameId> {
        self.config
            .games
            .iter()
            .filter(|g| {
                g.trial.as_ref().is_some_and(|t| {
                    t.revert == TrialRevert::WhenAppCloses && !t.deferred
                })
            })
            .map(|g| g.id.clone())
            .collect()
    }

    fn revert_for_close(&mut self, ids: Vec<GameId>) {
        let remote = self.config.remote_mode();
        self.close.revert_started = true;
        if !self.run_job("Reverting temporary save", move |cfg, ctx| {
            let remote = ctx.upload_mode(cfg, remote);
            for id in &ids {
                trial::end_trial(
                    cfg,
                    id,
                    TrialEnd::Revert,
                    trial::RunningGuard::IgnoreRunning,
                    remote,
                )?;
            }
            Ok(JobOutput::with(
                "Reverted the temporary save.",
                JobPayload::Refresh,
            ))
        }) {
            self.close = CloseState::default();
        }
    }

    /// Holds back closing the window until "revert when SaveVault closes" trials are reverted.
    pub(super) fn service_close(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested())
            && !self.close.confirmed
            && !self.close.closing
        {
            let running_job = self.busy.then_some(self.busy_title.as_str());
            if let CloseDecision::WaitFor { job } = decide_close(running_job) {
                // Closing now would kill the job between two steps of what it is doing.
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.close_after_job = true;
                self.set_status_with_tone(
                    format!("Waiting for \"{job}\" to finish before closing."),
                    StatusTone::Normal,
                );
                return;
            }
            // Closing throws away what was typed in the save editor and not saved.
            let unsaved = self.unsaved_editor_file();
            if !self.editor_prompt.close_window(unsaved.as_deref()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                return;
            }
            if self.app_mode_trials().is_empty() {
                return;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close = CloseState {
                closing: true,
                ..Default::default()
            };
        }
        if self.close_after_job && !self.busy {
            self.close_after_job = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if !self.close.closing || self.busy || self.close.prompt.is_some() {
            return;
        }
        let remaining = self.app_mode_trials();
        if remaining.is_empty() {
            self.close.closing = false;
            self.close.confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let running: Vec<GameId> = remaining
            .iter()
            .filter(|id| self.running.contains(*id))
            .cloned()
            .collect();
        if !running.is_empty() {
            self.close.prompt = Some(running);
            return;
        }
        if self.close.revert_started {
            self.close = CloseState::default();
            self.set_error_status(
                "A temporary save could not be reverted, so SaveVault stayed open. See the Activity tab.",
            );
            return;
        }
        self.revert_for_close(remaining);
        ctx.request_repaint();
    }

    pub(super) fn render_close_dialog(
        &mut self,
        ctx: &egui::Context,
        pal: &JizihubPalette,
    ) {
        if !self.close.closing {
            return;
        }
        let Some(ids) = self.close.prompt.clone() else {
            render_closing_spinner_window(ctx);
            return;
        };
        let names: Vec<String> = ids
            .iter()
            .filter_map(|id| {
                self.config
                    .games
                    .iter()
                    .find(|g| g.id == *id)
                    .map(|g| g.name.clone())
            })
            .collect();
        match render_close_running_prompt(ctx, pal, &names) {
            Some(ClosePromptChoice::RevertAnyway) => {
                self.close.prompt = None;
                self.revert_for_close(ids);
            }
            Some(ClosePromptChoice::KeepTrialActive) => {
                for id in &ids {
                    if let Some(t) = self
                        .config
                        .games
                        .iter_mut()
                        .find(|g| g.id == *id)
                        .and_then(|g| g.trial.as_mut())
                    {
                        t.deferred = true;
                    }
                }
                self.persist_config();
                self.close.prompt = None;
            }
            Some(ClosePromptChoice::CancelClosing) => {
                self.close = CloseState::default();
            }
            None => {}
        }
    }

    // ---- Banner and history -------------------------------------------------------------

    /// Shown above the game's tabs while the game is in a trial.
    pub(super) fn render_trial_banner(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        view: TrialBannerView<'_>,
    ) {
        let TrialBannerView {
            game,
            trial,
            actions,
        } = view;
        let running = self.running.contains(&game.id);
        let changed = self
            .live_states
            .get(&game.id)
            .map(|l| trial::changed_since_start(trial, l));
        let busy = self.busy;
        egui::Frame::new()
            .fill(pal.accent_soft)
            .stroke(egui::Stroke::new(1.0, pal.accent_border))
            .corner_radius(egui::CornerRadius::same(4))
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    Badge::accent("TRIAL").show(ui, pal);
                    ui.strong("Using an older save temporarily");
                });
                ui.label(egui::RichText::new(&trial.source_label).color(pal.text_2));
                ui.small(
                    egui::RichText::new(format_trial_status_line(trial, changed))
                        .color(pal.text_3),
                );
                ui.small(
                    egui::RichText::new(
                        "This game is not being backed up until the trial ends.",
                    )
                    .color(pal.text_3),
                );
                ui.add_space(4.0);
                render_trial_banner_actions(ui, pal, busy, running, actions);
                if trial.track_changes {
                    ui.add_space(4.0);
                    if trial.checkpoints.is_empty() {
                        ui.small(
                            egui::RichText::new(
                                "Changes are recorded each time the game closes and when the trial ends.",
                            )
                            .color(pal.text_3),
                        );
                    }
                    for cp in &trial.checkpoints {
                        self.render_checkpoint_row(
                            ui,
                            pal,
                            CheckpointRow {
                                game,
                                trial_id: &trial.id,
                                checkpoint: cp,
                                stage: CheckpointStage::Active,
                            },
                            actions,
                        );
                    }
                }
            });
        ui.add_space(6.0);
    }

    fn render_checkpoint_row(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        row: CheckpointRow<'_>,
        actions: &mut Vec<GameAction>,
    ) {
        let CheckpointRow {
            game,
            trial_id,
            checkpoint: cp,
            stage,
        } = row;
        let finished = stage == CheckpointStage::Finished;
        let has_files = trial::checkpoint_has_files(&self.config, game, trial_id, cp.n);
        let can_apply = finished
            && has_files
            && !self.busy
            && !self.running.contains(&game.id)
            && game.trial.is_none();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} · {}",
                    cp.at.with_timezone(&Local).format("%H:%M"),
                    cp.reason
                ))
                .small()
                .color(pal.text_2),
            );
            ui.small(
                egui::RichText::new(counts_text(cp.added, cp.changed, cp.removed))
                    .color(pal.text_3),
            );
            if cp.added + cp.changed + cp.removed > 0
                && ui.small_button("Show changes").clicked()
            {
                actions.push(GameAction::TrialShowChanges(
                    trial_id.to_string(),
                    cp.n,
                ));
            }
            if finished && has_files {
                if ui
                    .add_enabled(can_apply, egui::Button::new("Put result back").small())
                    .on_hover_text("Copy these files into the save folder (your current files are zipped first)")
                    .clicked()
                {
                    actions.push(GameAction::TrialPutBack(trial_id.to_string(), cp.n));
                }
                if ui
                    .add_enabled(
                        can_apply,
                        egui::Button::new("Save as new profile").small(),
                    )
                    .on_hover_text(
                        "Keep these files as their own profile and switch to it",
                    )
                    .clicked()
                {
                    actions.push(GameAction::TrialAsProfile(
                        trial_id.to_string(),
                        cp.n,
                    ));
                }
            }
        });
        if let Some(view) = self
            .trial_view
            .as_ref()
            .filter(|v| v.trial_id == trial_id && v.n == cp.n && v.game_id == game.id)
        {
            render_trial_checkpoint_diff(ui, pal, trial_id, cp.n, view);
        }
    }

    /// Finished trials with a change log (under "More").
    pub(super) fn render_trial_history(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        view: TrialHistoryView<'_>,
    ) {
        let TrialHistoryView { game, actions } = view;
        ui.add_space(10.0);
        ui.strong("Temporary trials");
        ui.small(
            egui::RichText::new(
                "Use a snapshot temporarily from the Timeline. When \"Track the game's changes\" is on, what the game changed is kept here (this PC only).",
            )
            .color(pal.text_3),
        );
        if game.trial_history.is_empty() {
            ui.small("No recorded trials yet.");
            return;
        }
        for t in &game.trial_history {
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.strong(
                        t.started_at
                            .with_timezone(&Local)
                            .format("%Y-%m-%d %H:%M")
                            .to_string(),
                    );
                    Badge::subtle(&t.outcome).show(ui, pal);
                    if ui
                        .small_button("Delete")
                        .on_hover_text("Delete this record and its copies")
                        .clicked()
                    {
                        actions.push(GameAction::TrialDelete(t.id.clone()));
                    }
                });
                ui.small(
                    egui::RichText::new(format!("Used: {}", t.source_label))
                        .color(pal.text_3),
                );
                for cp in &t.checkpoints {
                    self.render_checkpoint_row(
                        ui,
                        pal,
                        CheckpointRow {
                            game,
                            trial_id: &t.id,
                            checkpoint: cp,
                            stage: CheckpointStage::Finished,
                        },
                        actions,
                    );
                }
            });
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClosePromptChoice {
    RevertAnyway,
    KeepTrialActive,
    CancelClosing,
}

fn render_closing_spinner_window(ctx: &egui::Context) {
    egui::Window::new("Closing SaveVault")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Putting your saves back before closing...");
            });
        });
}

fn render_close_running_prompt(
    ctx: &egui::Context,
    pal: &JizihubPalette,
    names: &[String],
) -> Option<ClosePromptChoice> {
    let mut choice = None;
    egui::Window::new("A game is still running")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            ui.set_max_width(520.0);
            ui.strong(names.join(", "));
            ui.label(
                egui::RichText::new(
                    "is using an older save temporarily, set to revert when SaveVault closes, but the game is still running.",
                )
                .color(pal.text_2),
            );
            ui.add_space(6.0);
            ui.small(
                egui::RichText::new(
                    "Reverting now replaces the files under the running game (the game may overwrite them again, or lose its place). \"Keep trial active\" reverts the next time SaveVault starts and the game is closed.",
                )
                .color(pal.text_3),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Revert anyway").clicked() {
                    choice = Some(ClosePromptChoice::RevertAnyway);
                }
                if ui.button("Keep trial active").clicked() {
                    choice = Some(ClosePromptChoice::KeepTrialActive);
                }
                if ActionButton::primary("Cancel closing")
                    .show(ui, pal)
                    .clicked()
                {
                    choice = Some(ClosePromptChoice::CancelClosing);
                }
            });
        });
    choice
}

fn render_trial_dialog_meta(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    dialog: &mut TrialDialog,
    running: bool,
) {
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
    });
    ui.add_space(4.0);
    match &dialog.preview {
        None if dialog.preview_problem.is_some() => {
            let problem = dialog.preview_problem.as_deref().unwrap_or_default();
            ui.colored_label(pal.error_fg, problem);
        }
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Comparing with your current saves...");
            });
        }
        Some(p) => {
            ui.small(
                egui::RichText::new(format!(
                    "{} will be replaced, {} brought in, {} taken out while you try it.",
                    plural(p.will_replace.len(), Noun::FILE),
                    p.will_add.len(),
                    p.will_remove.len()
                ))
                .color(pal.text_2),
            );
            if !dialog.mod_diff.is_empty() {
                ui.colored_label(
                    pal.warn_fg,
                    "This snapshot was made with a different mod setup.",
                );
                ui.small(dialog.mod_diff.summary());
            }
            if let Some(mismatch) = &dialog.version_mismatch {
                ui.colored_label(
                    pal.warn_fg,
                    "This snapshot was made on a different game version.",
                );
                ui.small(mismatch.summary());
            }
        }
    }
    ui.add_space(6.0);
    ui.strong("Go back to your current saves");
    for (mode, text) in [
        (TrialRevert::WhenGameCloses, "When the game closes"),
        (TrialRevert::WhenAppCloses, "When SaveVault closes"),
        (TrialRevert::Manual, "Only when I press Revert"),
    ] {
        ui.radio_value(&mut dialog.revert, mode, text);
    }
    ui.add_space(4.0);
    ui.checkbox(&mut dialog.track, "Track the game's changes").on_hover_text(
        "Records which files the game added, changed or removed, and keeps a copy of the result on this PC only (never uploaded). You can look at it, put it back, or save it as a profile afterwards.",
    );
    ui.add_space(4.0);
    ui.small(
        egui::RichText::new(
            "Your current saves are backed up first. While you try this save, SaveVault does not back this game up.",
        )
        .color(pal.text_3),
    );
    if running {
        ui.colored_label(pal.warn_fg, "Close the game first.");
    }
}

fn format_trial_status_line(trial: &TrialSession, changed: Option<bool>) -> String {
    let mut line = format!(
        "Started {} · goes back {}",
        trial.started_at.with_timezone(&Local).format("%H:%M"),
        trial.revert.display_name()
    );
    if trial.revert == TrialRevert::WhenGameCloses && !trial.game_ran {
        line.push_str(" · waiting for the game to start");
    }
    if trial.deferred {
        line.push_str(" · will revert at the next launch");
    }
    match changed {
        Some(true) => line.push_str(" · the game has changed the saves"),
        Some(false) => line.push_str(" · nothing changed yet"),
        None => {}
    }
    line
}

fn render_trial_banner_actions(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    busy: bool,
    running: bool,
    actions: &mut Vec<GameAction>,
) {
    ui.horizontal_wrapped(|ui| {
        if ActionButton::primary("Revert now")
            .state(ButtonState::from(!busy && !running))
            .show(ui, pal)
            .on_hover_text("Put your saves from before the trial back")
            .clicked()
        {
            actions.push(GameAction::EndTrial {
                outcome: TrialOutcomeChoice::Revert,
                guard: EndTrialGuard::RespectRunning,
            });
        }
        if ui
            .add_enabled(!busy && !running, egui::Button::new("Keep this state"))
            .on_hover_text("Make the files you have now your saves (they are backed up as a new snapshot)")
            .clicked()
        {
            actions.push(GameAction::EndTrial {
                outcome: TrialOutcomeChoice::Keep,
                guard: EndTrialGuard::RespectRunning,
            });
        }
        if running
            && ui
                .add_enabled(!busy, egui::Button::new("Revert anyway"))
                .on_hover_text("Replace the files while the game is running")
                .clicked()
        {
            actions.push(GameAction::EndTrial {
                outcome: TrialOutcomeChoice::Revert,
                guard: EndTrialGuard::Force,
            });
        }
        if running {
            ui.small("The game is running.");
        }
    });
}

fn render_trial_checkpoint_diff(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    trial_id: &str,
    checkpoint_n: u32,
    view: &TrialView,
) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("trial_changes", trial_id, checkpoint_n))
                .max_height(160.0)
                .show(ui, |ui| {
                    for c in view.changes.iter().take(200) {
                        let color = match c.kind {
                            ChangeKind::Added => pal.ok_fg,
                            ChangeKind::Changed => pal.text_2,
                            ChangeKind::Removed => pal.warn_fg,
                        };
                        ui.label(
                            egui::RichText::new(format!(
                                "{} {}   {}",
                                kind_marker(c.kind),
                                c.path,
                                size_text(c)
                            ))
                            .monospace()
                            .small()
                            .color(color),
                        );
                    }
                    if view.changes.len() > 200 {
                        ui.small(format!("... and {} more", view.changes.len() - 200));
                    }
                });
        });
}
