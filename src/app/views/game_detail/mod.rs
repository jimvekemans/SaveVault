//! Game detail workspace container, action dispatcher, and sub-tab header bar.

mod advanced;
mod controls;
mod folders;
mod overview;
mod profiles;
mod timeline;

use crate::app::draft_text::Typed;
use crate::app::sidebar::SidebarWidth;
use crate::app::trial_ui::TrialBannerView;
use crate::app::{
    BridgeAction, ConflictChoice, DeleteSnapshotDialog, DetailTab, NewProfileDraft,
    SaveVaultApp, ScanMode, SyncKind, SyncRequest, open_folder,
};
use crate::detect::apply_detection;
use crate::detect::template::{PathContext, tokenize_path};
use crate::models::{
    CategoryMembership, CommitInfo, DetectionInfo, DetectionSource, GameEntry, GameId,
    Provider,
};
use crate::sync_engine::GameHealth;
use crate::ui::heading_font;
use crate::ui::{
    ActionButton, Badge, ButtonIcons, ButtonState, FavoriteState, JizihubPalette,
    PillSelection, SegmentedPill, StarButton, VectorIcon, VerticalScroll,
    ViewportClass,
};
use crate::ui::{CONTROL_HEIGHT, IconSize, TextSize};
use crate::ui::{Gap, Spacing};
use eframe::egui;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrialOutcomeChoice {
    Revert,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndTrialGuard {
    RespectRunning,
    Force,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitPersistence {
    CommitAndSync,
    LivePreviewOnly,
}

pub(crate) struct RetroArchMetaUpdate {
    pub meta: Box<crate::models::RetroArchGameMeta>,
    pub persistence: CommitPersistence,
    pub bridge_action: BridgeAction,
    pub status_note: Option<String>,
}

pub(crate) struct SnapshotDeleteContext {
    pub commit: CommitInfo,
    pub is_latest: bool,
    pub is_only: bool,
}

pub(crate) enum GameAction {
    Sync(Option<String>),
    LaunchRetroArch,
    AttachRetroArchRom,
    UpdateRetroArchMeta(RetroArchMetaUpdate),
    SaveDefaultKbmTemplate(Box<crate::models::KbmProfile>),
    OpenControlsTab,
    OpenFoldersTab,
    OpenFolder(PathBuf),
    OpenEditor(PathBuf),
    ApplySuggestion,
    DismissSuggestion,
    ConfirmLocation,
    ChooseFolder,
    ResolveConflict(ConflictChoice),
    Restore(CommitInfo),
    UseTemporarily(CommitInfo),
    EndTrial {
        outcome: TrialOutcomeChoice,
        guard: EndTrialGuard,
    },
    TrialShowChanges(String, u32),
    TrialPutBack(String, u32),
    TrialAsProfile(String, u32),
    TrialDelete(String),
    BranchProfile(CommitInfo),
    DeleteSnapshot(SnapshotDeleteContext),
    SaveLabel {
        commit: String,
        label: String,
    },
    SwitchProfile(String),
    DeleteProfile(String),
    RenameProfile {
        profile_id: String,
        name: String,
    },
    CreateProfile,
    Remove,
    PurgeBackups,
    DeleteSafetyBackup(PathBuf),
    Export,
    Undo(PathBuf),
    Rescan,
    RefreshFiles,
    ToggleFavorite,
    SetCategory(String, CategoryMembership),
    CreateAndAssignCategory(String),
}

pub(crate) fn health_color(health: &GameHealth, pal: &JizihubPalette) -> egui::Color32 {
    match health {
        GameHealth::Protected => pal.ok_fg,
        GameHealth::ChangesPending
        | GameHealth::NeverBackedUp
        | GameHealth::Running
        | GameHealth::Trial => pal.accent_text,
        GameHealth::Conflict
        | GameHealth::NeedsReview
        | GameHealth::Incomplete
        | GameHealth::RestoreInterrupted => pal.warn_fg,
        GameHealth::NoSavesYet
        | GameHealth::NotInstalled
        | GameHealth::Unavailable
        | GameHealth::Paused
        | GameHealth::StorePaused => pal.text_3,
    }
}

/// Width of the slot a [`status_dot`] takes in a row.
pub(crate) const STATUS_DOT_WIDTH: f32 = 10.0;

/// Small filled circle in the health colour (the bundled fonts have no bullet glyph).
pub(crate) fn status_dot(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(STATUS_DOT_WIDTH, IconSize::Button.points()),
        egui::Sense::hover(),
    );
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

pub(crate) fn needs_attention(health: &GameHealth) -> bool {
    matches!(
        health,
        GameHealth::Conflict
            | GameHealth::NeedsReview
            | GameHealth::Incomplete
            | GameHealth::RestoreInterrupted
    )
}

impl SaveVaultApp {
    pub(crate) fn render_game_detail(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let Some(game) = self.selected_game().cloned() else {
            ui.label(egui::RichText::new("Pick a game on the left.").color(pal.text_3));
            return;
        };
        let health = self.health_of(&game);
        let mut actions: Vec<GameAction> = Vec::new();
        self.render_game_detail_header(ui, pal, &game, &health, &mut actions);
        if !self.shows_controls_tab(&game) && self.detail_tab == DetailTab::Controls {
            self.detail_tab = DetailTab::Overview;
        }

        ui.gap(Gap::Item);
        self.render_game_detail_subtabs(ui, pal, &game);
        ui.gap(Gap::Group);
        if let Some(trial) = game.trial.clone() {
            self.render_trial_banner(
                ui,
                pal,
                TrialBannerView {
                    game: &game,
                    trial: &trial,
                    actions: &mut actions,
                },
            );
        }

        let scroll_h = ui.available_height().max(160.0);
        VerticalScroll::new("game_detail_scroll")
            .max_height(Some(scroll_h))
            .show(ui, |ui| match self.detail_tab {
                DetailTab::Overview => {
                    self.detail_overview(ui, pal, &game, &health, &mut actions)
                }
                DetailTab::Controls => {
                    self.detail_controls(ui, pal, &game, &mut actions)
                }
                DetailTab::Timeline => {
                    self.detail_timeline(ui, pal, &game, &mut actions)
                }
                DetailTab::Profiles => {
                    self.detail_profiles(ui, pal, &game, &mut actions)
                }
                DetailTab::Folders => self.detail_folders(ui, pal, &game, &mut actions),
                DetailTab::Advanced => {
                    self.detail_advanced(ui, pal, &game, &mut actions)
                }
            });

        for action in actions {
            self.apply_game_action(&game, action);
        }
    }

    fn render_game_detail_header(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        health: &GameHealth,
        actions: &mut Vec<GameAction>,
    ) {
        let compact = ViewportClass::from_width(ui.available_width()).is_compact();
        let games_count = self.config.games.len();
        let attention_count = self
            .config
            .games
            .iter()
            .filter(|g| needs_attention(&self.health_of(g)))
            .count();
        let mut toggle_favorite = false;
        let mut launch_retroarch = false;
        egui::Sides::new()
            .shrink_left()
            .height(CONTROL_HEIGHT)
            .show(
                ui,
                |ui| {
                    let list_in_sidebar = self.sidebar_width == SidebarWidth::Full;
                    if !self.games_panel.is_open && !list_in_sidebar {
                        let toggle_label = if attention_count > 0 {
                            format!("Games ({games_count}, {attention_count}!)")
                        } else {
                            format!("Games ({games_count})")
                        };
                        if ActionButton::secondary(&toggle_label)
                            .id_salt("detail_show_games_list")
                            .icons(ButtonIcons::Leading(VectorIcon::ChevronRight))
                            .show(ui, pal)
                            .on_hover_text("Show games list")
                            .clicked()
                        {
                            self.games_panel.is_open = true;
                        }
                    }
                    if StarButton::new(FavoriteState::from(game.favorite))
                        .size(IconSize::Nav.points())
                        .show(ui, pal)
                        .clicked()
                    {
                        toggle_favorite = true;
                    }
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&game.name)
                                .font(heading_font(ui.ctx(), TextSize::Title))
                                .color(pal.text_1),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&game.name);
                },
                |ui| {
                    if game.retroarch.is_some() {
                        let launch_text = if compact {
                            "Launch"
                        } else {
                            "Launch in RetroArch"
                        };
                        if ActionButton::primary(launch_text)
                            .state(ButtonState::from(!self.busy))
                            .show(ui, pal)
                            .clicked()
                        {
                            launch_retroarch = true;
                        }
                    }
                },
            );
        // Store, state and profile on their own line, so the title row never has to hold more
        // than the name can give up.
        ui.horizontal_wrapped(|ui| {
            Badge::subtle(game.provider.display_name()).show(ui, pal);
            status_dot(ui, health_color(health, pal));
            ui.label(
                egui::RichText::new(health.label())
                    .small()
                    .color(health_color(health, pal)),
            );
            if !game.profiles.is_empty() {
                Badge::accent(&format!(
                    "Profile: {}",
                    game.profile_name(&game.active_profile)
                ))
                .show(ui, pal);
            }
            if game.retroarch.as_ref().is_some_and(|meta| meta.kbm_enabled)
                && self.config.mouse_keyboard_controls.is_on()
            {
                Badge::accent("KBM on").show(ui, pal);
            }
        });
        if toggle_favorite {
            actions.push(GameAction::ToggleFavorite);
        }
        if launch_retroarch {
            actions.push(GameAction::LaunchRetroArch);
        }
    }

    /// The Controls tab belongs to the optional mouse & keyboard controls; with them off a
    /// RetroArch game sets up its launch from the Overview tab instead.
    pub(super) fn shows_controls_tab(&self, game: &GameEntry) -> bool {
        self.config.mouse_keyboard_controls.is_on()
            && (game.provider == Provider::RetroArch || game.retroarch.is_some())
    }

    fn render_game_detail_subtabs(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
    ) {
        let has_retroarch = self.shows_controls_tab(game);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = ui.density().gap_tight;
            ui.horizontal_wrapped(|ui| {
                let mut tabs = vec![(DetailTab::Overview, "Overview".to_string())];
                if has_retroarch {
                    let kbm_on = game.retroarch.as_ref().is_some_and(|m| m.kbm_enabled);
                    tabs.push((
                        DetailTab::Controls,
                        if kbm_on {
                            "Controls (on)".to_string()
                        } else {
                            "Controls".to_string()
                        },
                    ));
                }
                tabs.extend([
                    (DetailTab::Timeline, "Timeline".to_string()),
                    (
                        DetailTab::Profiles,
                        format!("Profiles ({})", game.profiles.len() + 1),
                    ),
                    (
                        DetailTab::Folders,
                        if self.shares_folder_with(&game.id).is_empty() {
                            "Folders".to_string()
                        } else {
                            "Folders !".to_string()
                        },
                    ),
                    (DetailTab::Advanced, "More".to_string()),
                ]);
                for (tab, label) in tabs {
                    if SegmentedPill::new(
                        &label,
                        PillSelection::from(self.detail_tab == tab),
                    )
                    .show(ui, pal)
                    .clicked()
                    {
                        self.detail_tab = tab;
                    }
                }
            });
        });
    }

    pub(super) fn with_game_mut(
        &mut self,
        id: &GameId,
        edit: impl FnOnce(&mut GameEntry),
    ) {
        if let Some(g) = self.config.games.iter_mut().find(|g| g.id == id) {
            edit(g);
            self.persist_config();
        }
    }

    /// The player left the save folder field of game `typed.key` with `typed.text` in it.
    pub(in crate::app) fn apply_typed_save_folder(&mut self, typed: Typed) {
        let id = GameId::new(typed.key);
        match crate::app::draft_text::parse_folder_text(&typed.text) {
            Ok(dir) => {
                if self
                    .config
                    .games
                    .iter()
                    .any(|g| g.id == id && g.save_dir != dir)
                {
                    self.set_manual_location(&id, dir);
                }
            }
            Err(problem @ crate::app::draft_text::FolderTextProblem::Empty) => {
                self.set_error_status(problem.to_string());
            }
            Err(problem) => self.set_error_status(format!(
                "The save folder was not changed. {problem}"
            )),
        }
    }

    pub(in crate::app) fn apply_typed_game_excludes(&mut self, typed: Typed) {
        let list = crate::app::draft_text::exclude_patterns(&typed.text);
        let id = GameId::new(typed.key);
        if self
            .config
            .games
            .iter()
            .any(|g| g.id == id && g.exclude_globs != list)
        {
            self.with_game_mut(&id, |g| g.exclude_globs = list);
        }
    }

    pub(super) fn set_manual_location(&mut self, id: &GameId, dir: PathBuf) {
        self.with_game_mut(id, |g| {
            g.save_dir_template = tokenize_path(&dir, &PathContext::for_game(g));
            g.save_dir = dir;
            g.sync_selection = crate::models::SyncSelectionMode::EntireFolder;
            g.detection = Some(DetectionInfo {
                source: DetectionSource::Manual,
                confidence: 100,
                reason: "You chose this folder.".to_string(),
                database_title: None,
            });
            g.enabled = true;
        });
        self.suggestions.remove(id);
        self.invalidate_game_caches();
        self.refresh_selected_game_files();
    }

    fn apply_game_action(&mut self, game: &GameEntry, action: GameAction) {
        let id = game.id.clone();
        match action {
            GameAction::Sync(label) => {
                self.sync_label_input.clear();
                self.start_sync(SyncRequest {
                    ids: vec![id],
                    label,
                    title: format!("Back up {}", game.name),
                    kind: SyncKind::OneGame,
                });
            }
            GameAction::LaunchRetroArch => self.launch_retroarch_game_action(&id),
            GameAction::AttachRetroArchRom => self.attach_retroarch_rom_action(game),
            GameAction::UpdateRetroArchMeta(update) => {
                self.apply_retroarch_meta_update(&id, update);
            }
            GameAction::SaveDefaultKbmTemplate(profile) => {
                self.config.default_kbm_profile = *profile;
                self.persist_config();
                self.set_status(
                    "Updated global Default KBM Override settings for new games.",
                );
            }
            GameAction::OpenControlsTab => self.detail_tab = DetailTab::Controls,
            GameAction::OpenFoldersTab => self.detail_tab = DetailTab::Folders,
            GameAction::OpenFolder(path) => open_folder(&path),
            GameAction::OpenEditor(path) => self.open_file_in_editor(&path),
            GameAction::ApplySuggestion => self.apply_location_suggestion(game),
            GameAction::DismissSuggestion => self.dismiss_location_suggestion(&id),
            GameAction::ConfirmLocation => self.confirm_detected_location(game),
            GameAction::ChooseFolder => self.choose_save_folder_action(game),
            GameAction::ResolveConflict(choice) => {
                self.start_resolve_conflict(id, choice)
            }
            GameAction::Restore(commit) => self.start_restore_preview(id, commit),
            GameAction::UseTemporarily(commit) => self.open_trial_dialog(id, commit),
            GameAction::EndTrial { outcome, guard } => {
                let end = match outcome {
                    TrialOutcomeChoice::Revert => crate::trial::TrialEnd::Revert,
                    TrialOutcomeChoice::Keep => crate::trial::TrialEnd::Keep,
                };
                self.begin_end_trial(id, end, guard);
            }
            GameAction::TrialShowChanges(trial_id, n) => {
                self.toggle_trial_view(game, trial_id, n)
            }
            GameAction::TrialPutBack(trial_id, n) => {
                self.begin_put_back(id, trial_id, n)
            }
            GameAction::TrialAsProfile(trial_id, n) => {
                self.begin_trial_as_profile(id, trial_id, n)
            }
            GameAction::TrialDelete(trial_id) => {
                self.delete_finished_trial_now(&id, &trial_id)
            }
            GameAction::BranchProfile(commit) => {
                self.start_branch_profile(game, &commit);
            }
            GameAction::DeleteSnapshot(del) => {
                self.delete_snapshot_dialog = Some(DeleteSnapshotDialog {
                    game_id: id,
                    profile_id: game.active_profile.clone(),
                    profile_name: game.profile_name(&game.active_profile),
                    commit: del.commit,
                    is_latest: del.is_latest,
                    is_only: del.is_only,
                });
            }
            GameAction::SaveLabel { commit, label } => {
                self.save_snapshot_label(&id, &commit, &label);
            }
            GameAction::SwitchProfile(pid) => self.start_switch_profile(id, pid),
            GameAction::DeleteProfile(pid) => self.start_delete_profile(id, pid),
            GameAction::RenameProfile { profile_id, name } => {
                self.rename_profile_now(&id, &profile_id, &name);
            }
            GameAction::CreateProfile => self.start_create_profile(id),
            GameAction::Remove => self.pending_remove_game_id = Some(id),
            GameAction::PurgeBackups => self.purge_game_dialog = Some(id),
            GameAction::DeleteSafetyBackup(zip) => {
                self.delete_safety_backup_now(game, &zip);
            }
            GameAction::Export => {
                let suggested = format!("{}-saves.zip", game.game_slug);
                if let Some(dst) =
                    rfd::FileDialog::new().set_file_name(suggested).save_file()
                {
                    self.start_export_zip(id, dst);
                }
            }
            GameAction::Undo(zip) => self.start_undo_from_safety(id, zip),
            GameAction::Rescan => self.start_scan(ScanMode::Interactive),
            GameAction::RefreshFiles => self.refresh_selected_game_files(),
            GameAction::ToggleFavorite => {
                if self.config.toggle_game_favorite(&id).is_some() {
                    self.persist_config();
                }
            }
            GameAction::SetCategory(category, membership) => {
                if self.config.set_game_category(&id, &category, membership) {
                    self.persist_config();
                }
            }
            GameAction::CreateAndAssignCategory(name) => {
                if let Some(canonical) = self.config.add_category(&name) {
                    self.config.set_game_category(
                        &id,
                        &canonical,
                        CategoryMembership::Assigned,
                    );
                    self.detail_new_category_input.clear();
                    self.persist_config();
                }
            }
        }
    }

    fn attach_retroarch_rom_action(&mut self, game: &GameEntry) {
        let Some(rom) = rfd::FileDialog::new().pick_file() else {
            return;
        };
        let ra_root = game.library_root.clone();
        let (core_path, core_name, sys_name) =
            crate::retroarch::resolve_core_for_rom_with_root(
                ra_root.as_deref(),
                None,
                None,
                &rom,
            )
            .unwrap_or_else(|| {
                (
                    crate::retroarch::find_core_library(
                        ra_root.as_deref(),
                        "pcsx2_libretro",
                    ),
                    "ParaLLEl PS2".to_string(),
                    "RetroArch".to_string(),
                )
            });
        let new_meta = crate::models::RetroArchGameMeta {
            rom_path: rom,
            core_path,
            core_name,
            playlist_name: None,
            system_name: Some(sys_name),
            kbm_enabled: false,
            kbm_profile: self.config.default_kbm_profile.clone(),
            kbm_customized: false,
        };
        let config_roots = self.config.config_roots();
        let db = self.db.clone();
        self.with_game_mut(&game.id, |g| {
            g.retroarch = Some(new_meta);
            if g.save_dir.as_os_str().is_empty() {
                let det = crate::detect::detect_game(g, db.as_deref());
                crate::detect::apply_detection(g, &det, config_roots);
            }
        });
    }

    fn apply_retroarch_meta_update(
        &mut self,
        id: &GameId,
        update: RetroArchMetaUpdate,
    ) {
        if let Some(g) = self.config.games.iter_mut().find(|g| g.id == id) {
            g.retroarch = Some(*update.meta);
        }
        match update.persistence {
            CommitPersistence::CommitAndSync => {
                self.commit_kbm_game(id, update.bridge_action);
            }
            CommitPersistence::LivePreviewOnly => self.preview_live_kbm_game(id),
        }
        if let Some(msg) = update.status_note {
            self.set_status(msg);
        }
    }

    fn apply_location_suggestion(&mut self, game: &GameEntry) {
        let config_roots = self.config.config_roots();
        if let Some(det) = self.suggestions.remove(&game.id) {
            self.with_game_mut(&game.id, |g| apply_detection(g, &det, config_roots));
            self.invalidate_game_caches();
            self.refresh_selected_game_files();
            self.start_sync(SyncRequest {
                ids: vec![game.id.clone()],
                label: None,
                title: format!("Snapshot {} from its new location", game.name),
                kind: SyncKind::OneGame,
            });
        }
    }

    pub(in crate::app) fn dismiss_location_suggestion(&mut self, id: &GameId) {
        self.suggestions.remove(id);
        self.with_game_mut(id, |g| {
            g.detection = Some(DetectionInfo {
                source: DetectionSource::Manual,
                confidence: 100,
                reason: "You chose to keep this folder.".to_string(),
                database_title: None,
            });
        });
    }

    fn confirm_detected_location(&mut self, game: &GameEntry) {
        self.with_game_mut(&game.id, |g| {
            g.detection = Some(DetectionInfo {
                source: DetectionSource::Manual,
                confidence: 100,
                reason: "You confirmed this folder.".to_string(),
                database_title: None,
            });
            g.enabled = true;
        });
        self.start_sync(SyncRequest {
            ids: vec![game.id.clone()],
            label: None,
            title: format!("First snapshot of {}", game.name),
            kind: SyncKind::OneGame,
        });
    }

    fn choose_save_folder_action(&mut self, game: &GameEntry) {
        let mut dialog = rfd::FileDialog::new();
        if let Some(start) = game
            .prefix_dir
            .as_ref()
            .or(game.install_dir.as_ref())
            .filter(|p| p.exists())
        {
            dialog = dialog.set_directory(start);
        }
        if let Some(dir) = dialog.pick_folder() {
            self.set_manual_location(&game.id, dir);
            self.start_sync(SyncRequest {
                ids: vec![game.id.clone()],
                label: None,
                title: format!("First snapshot of {}", game.name),
                kind: SyncKind::OneGame,
            });
        }
    }

    fn start_branch_profile(&mut self, game: &GameEntry, commit: &CommitInfo) {
        self.new_profile = NewProfileDraft {
            name: commit.label.clone().unwrap_or_else(|| {
                format!("From {}", commit.timestamp.split(' ').next().unwrap_or(""))
            }),
            from_commit: Some((
                game.active_profile.clone(),
                commit.commit_hash.clone(),
            )),
            ..Default::default()
        };
        self.detail_tab = DetailTab::Profiles;
    }

    fn save_snapshot_label(&mut self, id: &GameId, commit: &str, label: &str) {
        self.start_save_label(id.clone(), commit.to_string(), label.to_string());
    }

    fn rename_profile_now(&mut self, id: &GameId, pid: &str, name: &str) {
        self.start_rename_profile(id.clone(), pid.to_string(), name.to_string());
    }

    fn delete_safety_backup_now(&mut self, game: &GameEntry, zip: &std::path::Path) {
        match crate::safety::delete_safety_backup(&self.config, game, zip) {
            Ok(()) => {
                self.safety_cache = None;
                self.confirm_delete_safety = None;
                self.request_storage_refresh();
                self.set_status("Safety backup deleted.");
            }
            Err(err) => self
                .set_error_status(format!("Could not delete safety backup: {err:#}")),
        }
    }
}
