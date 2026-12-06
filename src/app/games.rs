use super::*;

const COMPACT_GAMES_WIDTH: f32 = 1040.0;
const SIDE_BY_SIDE_MIN_WIDTH: f32 = 680.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum SplitLayout {
    DetailOnly { detail_w: f32 },
    ListOnly { list_w: f32 },
    SideBySide { list_w: f32, detail_w: f32 },
}

/// Keeps a collapsible side panel collapsed by default in compact widths and open by default in
/// wide widths, while preserving manual user toggles until the layout crosses the breakpoint.
pub(super) fn sync_collapsible_panel_default(
    avail_x: f32,
    compact_below: f32,
    last_compact: &mut Option<bool>,
    is_open: &mut bool,
) -> bool {
    let is_compact = avail_x < compact_below;
    if *last_compact != Some(is_compact) {
        *last_compact = Some(is_compact);
        *is_open = !is_compact;
    }
    is_compact
}

/// Computes non-overlapping widths for a collapsible left list and right detail pane within `avail_x`.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_split_layout(
    avail_x: f32,
    gap: f32,
    show_list: bool,
    side_by_side_min: f32,
    list_fraction: f32,
    list_min: f32,
    list_max: f32,
    detail_min: f32,
) -> SplitLayout {
    let total_w = avail_x.max(0.0);
    if !show_list {
        return SplitLayout::DetailOnly { detail_w: total_w };
    }
    if total_w < side_by_side_min {
        return SplitLayout::ListOnly { list_w: total_w };
    }
    let max_for_list = (total_w - gap - detail_min)
        .max(list_min)
        .min((total_w - gap).max(0.0));
    let list_w = (total_w * list_fraction)
        .clamp(list_min, list_max)
        .min(max_for_list.max(0.0));
    let detail_w = (total_w - list_w - gap).max(0.0);
    SplitLayout::SideBySide { list_w, detail_w }
}

pub(super) enum GameAction {
    Sync(Option<String>),
    LaunchRetroArch,
    AttachRetroArchRom,
    UpdateRetroArchMeta {
        meta: Box<crate::models::RetroArchGameMeta>,
        commit: bool,
        ensure_bridge: bool,
        status_note: Option<String>,
    },
    SaveDefaultKbmTemplate(Box<crate::models::KbmProfile>),
    OpenControlsTab,
    OpenFoldersTab,
    OpenFolder(PathBuf),
    OpenEditor(PathBuf),
    ApplySuggestion,
    DismissSuggestion,
    ConfirmLocation,
    ChooseFolder,
    ResolveConflict {
        use_cloud: bool,
    },
    Restore(CommitInfo),
    UseTemporarily(CommitInfo),
    EndTrial {
        keep: bool,
        force: bool,
    },
    TrialShowChanges(String, u32),
    TrialPutBack(String, u32),
    TrialAsProfile(String, u32),
    TrialDelete(String),
    BranchProfile(CommitInfo),
    DeleteSnapshot {
        commit: CommitInfo,
        is_latest: bool,
        is_only: bool,
    },
    SaveLabel(String, String),
    SwitchProfile(String),
    DeleteProfile(String),
    RenameProfile(String, String),
    CreateProfile,
    Remove,
    PurgeBackups,
    DeleteSafetyBackup(PathBuf),
    Export,
    Undo(PathBuf),
    Rescan,
    RefreshFiles,
}

fn health_color(health: &GameHealth, pal: &JizihubPalette) -> egui::Color32 {
    match health {
        GameHealth::Protected => pal.ok_fg,
        GameHealth::ChangesPending
        | GameHealth::NeverBackedUp
        | GameHealth::Running
        | GameHealth::Trial => pal.accent_text,
        GameHealth::Conflict | GameHealth::NeedsReview => pal.warn_fg,
        GameHealth::NoSavesYet
        | GameHealth::NotInstalled
        | GameHealth::Unavailable
        | GameHealth::Paused
        | GameHealth::StorePaused => pal.text_3,
    }
}

/// Small filled circle in the health colour (the bundled fonts have no bullet glyph).
fn status_dot(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(10.0, 14.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// Turns an internal commit subject into something a player recognises.
fn humanize_subject(message: &str) -> String {
    let base = message.split(" [Label:").next().unwrap_or(message).trim();
    if let Some(rest) = base.strip_prefix("Sync ") {
        if let Some((count, _)) = rest.split_once(" game save folder(s)") {
            return format!("Snapshot (together with {count} games)");
        }
        return "Snapshot".to_string();
    }
    if let Some(rest) = base.strip_prefix("Rollback ") {
        return format!(
            "Restored an earlier snapshot ({})",
            rest.rsplit(' ').next().unwrap_or("")
        );
    }
    if base.starts_with("Combine saves") {
        return "Combined with saves from another PC".to_string();
    }
    if base.starts_with("Switch ") || base.starts_with("Create profile") {
        return base.to_string();
    }
    base.to_string()
}

fn needs_attention(health: &GameHealth) -> bool {
    matches!(health, GameHealth::Conflict | GameHealth::NeedsReview)
}

impl SaveVaultApp {
    pub(super) fn render_games_tab(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        if !self.config.onboarding_done {
            self.render_onboarding(ui, pal);
            ui.add_space(8.0);
        }
        self.render_warnings_banner(ui, pal);
        self.render_scan_banner(ui, pal);
        self.render_untracked_panel(ui, pal);
        if self.add_game_draft.open {
            self.render_add_game_panel(ui, pal);
            ui.add_space(6.0);
        }

        let avail = ui.available_size();
        let gap = ui.spacing().item_spacing.x;
        let panel_h = avail.y.max(300.0);
        sync_collapsible_panel_default(
            avail.x,
            COMPACT_GAMES_WIDTH,
            &mut self.games_layout_compact,
            &mut self.games_list_open,
        );
        let show_list = self.games_list_open || self.selected_game().is_none();
        match compute_split_layout(
            avail.x,
            gap,
            show_list,
            SIDE_BY_SIDE_MIN_WIDTH,
            0.32,
            240.0,
            440.0,
            360.0,
        ) {
            SplitLayout::DetailOnly { detail_w } => {
                ui.allocate_ui_with_layout(
                    egui::vec2(detail_w, panel_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        glass_frame_1(pal).show(ui, |ui| {
                            ui.set_min_height((panel_h - 34.0).max(0.0));
                            ui.set_width((detail_w - 34.0).max(0.0));
                            self.render_game_detail(ui, pal);
                        });
                    },
                );
            }
            SplitLayout::ListOnly { list_w } => {
                ui.allocate_ui_with_layout(
                    egui::vec2(list_w, panel_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        glass_frame_1(pal).show(ui, |ui| {
                            ui.set_min_height((panel_h - 34.0).max(0.0));
                            ui.set_width((list_w - 34.0).max(0.0));
                            self.render_game_list(ui, pal, true);
                        });
                    },
                );
            }
            SplitLayout::SideBySide { list_w, detail_w } => {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(list_w, panel_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            glass_frame_1(pal).show(ui, |ui| {
                                ui.set_min_height((panel_h - 34.0).max(0.0));
                                ui.set_width((list_w - 34.0).max(0.0));
                                self.render_game_list(ui, pal, false);
                            });
                        },
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(detail_w, panel_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            glass_frame_1(pal).show(ui, |ui| {
                                ui.set_min_height((panel_h - 34.0).max(0.0));
                                ui.set_width((detail_w - 34.0).max(0.0));
                                self.render_game_detail(ui, pal);
                            });
                        },
                    );
                });
            }
        }
    }

    fn render_onboarding(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        glass_frame_3(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                render_badge(ui, pal, "WELCOME", BadgeStyle::Accent);
                ui.heading("Let's protect your saves");
            });
            ui.label(
                egui::RichText::new(
                    "SaveVault finds your installed games and where they keep their saves, then keeps a history of every \
                     change on this PC. Nothing leaves this computer unless you connect a cloud later in Settings.",
                )
                .color(pal.text_2),
            );
            ui.add_space(6.0);
            self.render_onboarding_store_choice(ui, pal);
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let db_ready = self.db.is_some();
                if accent_button(ui, pal, !self.busy, "Find my games and protect them").clicked() {
                    self.config.onboarding_done = true;
                    self.persist_config();
                    self.start_scan(false);
                }
                if ui.button("I'll add games myself").clicked() {
                    self.config.onboarding_done = true;
                    self.persist_config();
                    self.add_game_draft.open = true;
                }
                ui.small(
                    egui::RichText::new(if db_ready {
                        format!(
                            "Save location database ready ({} games).",
                            self.db.as_ref().map(|d| d.len()).unwrap_or(0)
                        )
                    } else if self.busy {
                        "Preparing the save location database...".to_string()
                    } else {
                        "Save location database not available; SaveVault will use its own scan.".to_string()
                    })
                    .color(pal.text_3),
                );
            });
        });
    }

    /// "Look in:" with a switch for every store that has a folder on this PC.
    fn render_onboarding_store_choice(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let mut changed = false;
        let tracked: BTreeSet<Provider> =
            self.config.games.iter().map(|g| g.provider).collect();
        let is_present = |library: &ProviderLibraryConfig| {
            tracked.contains(&library.provider)
                || library.library_paths.iter().any(|path| path.exists())
        };
        if !self.config.provider_libraries.iter().any(is_present) {
            ui.label(
                egui::RichText::new("No game store folders found on this PC yet. You can add games yourself.")
                    .color(pal.text_2),
            );
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Look in:").color(pal.text_2));
            for library in self
                .config
                .provider_libraries
                .iter_mut()
                .filter(|l| is_present(l))
            {
                changed |= ui
                    .checkbox(&mut library.enabled, library.provider.display_name())
                    .changed();
            }
        });
        ui.small(
            egui::RichText::new("Stores not listed have no folder or game on this PC yet. Change this any time in Settings > Game stores.")
                .color(pal.text_3),
        );
        if changed {
            self.persist_config();
        }
    }

    fn render_scan_banner(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let Some(text) = self.scan_banner.clone() else {
            return;
        };
        let mut dismiss = false;
        let mut apply_all = false;
        glass_frame_2(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                render_badge(ui, pal, "SCAN", BadgeStyle::Accent);
                ui.label(text);
                if !self.suggestions.is_empty()
                    && outline_orange_button(ui, pal, !self.busy, "Use all precise locations")
                        .on_hover_text("Switch these games to the exact save folder from the save database. Their history is kept.")
                        .clicked()
                {
                    apply_all = true;
                }
                if !self.suggestions.is_empty() && ui.button("Review one by one").clicked() {
                    self.filter = GameFilter::All;
                    if let Some(id) = self.suggestions.keys().next().cloned() {
                        self.select_game(id);
                        self.detail_tab = DetailTab::Overview;
                    }
                }
                if ui.button("Dismiss").clicked() {
                    dismiss = true;
                }
            });
        });
        ui.add_space(6.0);
        if apply_all {
            let config_roots = self.config.config_roots();
            let ids: Vec<GameId> = self.suggestions.keys().cloned().collect();
            for id in &ids {
                if let (Some(det), Some(game)) = (
                    self.suggestions.remove(id),
                    self.config.games.iter_mut().find(|g| g.id == id),
                ) {
                    apply_detection(game, &det, config_roots);
                }
            }
            self.persist_config();
            self.invalidate_game_caches();
            self.refresh_selected_game_files();
            self.scan_banner = None;
            self.set_status(
                format!("Updated the save location of {} game(s).", ids.len()),
                false,
            );
            self.start_sync(
                ids,
                None,
                "Snapshot with new locations".to_string(),
                SyncKind::Bulk,
            );
        } else if dismiss {
            self.scan_banner = None;
        }
    }

    /// Installed games a scan found while automatic tracking is off.
    fn render_untracked_panel(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        if self.untracked.is_empty() {
            return;
        }
        let mut track: Vec<GameId> = Vec::new();
        let mut ignore: Vec<GameId> = Vec::new();
        let mut track_all = false;
        let mut hide = false;
        glass_frame_2(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                render_badge(ui, pal, "NOT PROTECTED YET", BadgeStyle::Accent);
                ui.label(format!(
                    "{} installed game(s) are not in your list:",
                    self.untracked.len()
                ));
                if accent_button(ui, pal, !self.busy, "Protect all").clicked() {
                    track_all = true;
                }
                if ui.button("Later").clicked() {
                    hide = true;
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("untracked_scroll")
                .max_height(84.0)
                .show(ui, |ui| {
                    for g in &self.untracked {
                        ui.horizontal_wrapped(|ui| {
                            if ui.small_button("Protect").clicked() {
                                track.push(g.id.clone());
                            }
                            if ui
                                .small_button("Never")
                                .on_hover_text("Do not offer this game again")
                                .clicked()
                            {
                                ignore.push(g.id.clone());
                            }
                            ui.label(egui::RichText::new(&g.name).strong());
                            ui.label(
                                egui::RichText::new(match &g.detection {
                                    Some(d) if !g.is_placeholder() => format!(
                                        "{} · {}",
                                        g.provider.display_name(),
                                        d.source.display_name()
                                    ),
                                    _ => format!(
                                        "{} · saves not located yet",
                                        g.provider.display_name()
                                    ),
                                })
                                .small()
                                .color(pal.text_3),
                            );
                        });
                    }
                });
        });
        ui.add_space(6.0);

        if track_all {
            track = self.untracked.iter().map(|g| g.id.clone()).collect();
        }
        if hide {
            self.untracked.clear();
        }
        if track.is_empty() && ignore.is_empty() {
            return;
        }
        let mut sync_ids = Vec::new();
        let pending = std::mem::take(&mut self.untracked);
        for g in pending {
            if track.contains(&g.id) {
                if g.enabled && !g.is_placeholder() {
                    sync_ids.push(g.id.clone());
                }
                if !self.config.games.iter().any(|e| e.id == g.id) {
                    self.config.games.push(g);
                }
            } else if ignore.contains(&g.id) {
                if !self.config.ignored_game_ids.contains(&g.id) {
                    self.config.ignored_game_ids.push(g.id);
                }
            } else {
                self.untracked.push(g);
            }
        }
        self.persist_config();
        if !sync_ids.is_empty() {
            self.start_sync(
                sync_ids,
                None,
                "First snapshot of newly protected games".to_string(),
                SyncKind::Bulk,
            );
        }
    }

    fn render_add_game_panel(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        glass_frame_2(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("Add a game by hand");
            ui.small(
                egui::RichText::new("For emulators, standalone installs, or anything the scan did not find.")
                    .color(pal.text_3),
            );
            ui.horizontal_wrapped(|ui| {
                ui.label("Name:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.add_game_draft.name)
                        .desired_width((ui.available_width() - 220.0).max(160.0).min(ui.available_width())),
                );
                ui.label("Store:");
                egui::ComboBox::from_id_salt("add_game_provider")
                    .selected_text(self.add_game_draft.provider.display_name())
                    .show_ui(ui, |ui| {
                        for &p in Provider::all() {
                            ui.selectable_value(&mut self.add_game_draft.provider, p, p.display_name());
                        }
                    });
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Save folder:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.add_game_draft.save_dir)
                        .desired_width((ui.available_width() - 100.0).max(160.0).min(ui.available_width())),
                );
                if ui.button("Browse...").clicked()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    self.add_game_draft.save_dir = dir.display().to_string();
                }
            });
            ui.horizontal(|ui| {
                if accent_button(ui, pal, true, "Add game").clicked() {
                    let name = self.add_game_draft.name.trim().to_string();
                    let dir = self.add_game_draft.save_dir.trim().to_string();
                    if name.is_empty() || dir.is_empty() {
                        self.set_status("Enter a name and pick the save folder.", true);
                    } else {
                        let slug = slugify_game_name(&name);
                        let id = GameId::for_slug(self.add_game_draft.provider, &slug);
                        if self.config.games.iter().any(|g| g.id == id) {
                            self.set_status(format!("'{name}' is already in your list."), true);
                        } else {
                            let save_dir = PathBuf::from(dir);
                            let mut entry = GameEntry {
                                id: id.clone(),
                                name,
                                game_slug: slug,
                                provider: self.add_game_draft.provider,
                                save_dir: save_dir.clone(),
                                enabled: true,
                                detection: Some(DetectionInfo {
                                    source: DetectionSource::Manual,
                                    confidence: 100,
                                    reason: "You chose this folder.".to_string(),
                                    database_title: None,
                                }),
                                ..Default::default()
                            };
                            entry.save_dir_template = tokenize_path(&save_dir, &PathContext::for_game(&entry));
                            self.config.games.push(entry);
                            self.add_game_draft = AddGameDraft::default();
                            self.persist_config();
                            self.select_game(id);
                            self.set_status("Game added.", false);
                        }
                    }
                }
                if ui.button("Cancel").clicked() {
                    self.add_game_draft.open = false;
                }
            });
        });
    }

    fn render_game_list(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        collapse_on_select: bool,
    ) {
        let games_count = self.config.games.len();
        let is_busy = self.busy;
        let can_collapse = self.selected_game().is_some();
        let mut collapse_clicked = false;
        let mut scan_clicked = false;
        let mut add_clicked = false;
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                ui.strong(format!("Games ({games_count})"));
            },
            |ui| {
                if ui
                    .add_enabled(can_collapse, egui::Button::new("«"))
                    .on_hover_text("Collapse games list")
                    .clicked()
                {
                    collapse_clicked = true;
                }
                if ui.button("+").on_hover_text("Add a game by hand").clicked() {
                    add_clicked = true;
                }
                if outline_orange_button(ui, pal, !is_busy, "Find games")
                    .on_hover_text("Look for installed games and their save folders")
                    .clicked()
                {
                    scan_clicked = true;
                }
            },
        );
        if collapse_clicked {
            self.games_list_open = false;
        }
        if scan_clicked {
            self.start_scan(false);
        }
        if add_clicked {
            self.add_game_draft.open = !self.add_game_draft.open;
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .hint_text("Search games...")
                .desired_width(ui.available_width()),
        );

        let stores: BTreeSet<Provider> =
            self.config.games.iter().map(|g| g.provider).collect();
        let attention_count = self
            .config
            .games
            .iter()
            .filter(|g| needs_attention(&self.health_of(g)))
            .count();
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(
                &mut self.filter,
                GameFilter::All,
                format!("All ({})", self.config.games.len()),
            );
            if attention_count > 0 {
                ui.selectable_value(
                    &mut self.filter,
                    GameFilter::Attention,
                    egui::RichText::new(format!("Needs you ({attention_count})"))
                        .color(pal.warn_fg),
                );
            } else if self.filter == GameFilter::Attention {
                self.filter = GameFilter::All;
            }
            let paused_count = self
                .config
                .games
                .iter()
                .filter(|g| self.config.store_state(g.provider) == StoreState::Off)
                .count();
            if paused_count > 0 {
                ui.selectable_value(
                    &mut self.filter,
                    GameFilter::StorePaused,
                    format!("Paused ({paused_count})"),
                )
                .on_hover_text(
                    "Games whose store is turned off in Settings > Game stores",
                );
            } else if self.filter == GameFilter::StorePaused {
                self.filter = GameFilter::All;
            }
            if stores.len() > 1 {
                for p in stores {
                    ui.selectable_value(
                        &mut self.filter,
                        GameFilter::Store(p),
                        p.display_name(),
                    );
                }
            }
        });
        ui.separator();

        let needle = self.search.trim().to_lowercase();
        let large_threshold_bytes = self
            .config
            .lfs_warning_threshold_mb
            .saturating_mul(1024 * 1024);
        struct Row {
            id: GameId,
            name: String,
            store: &'static str,
            health: GameHealth,
            profile: Option<String>,
            label: Option<String>,
            suggestion: bool,
            tracked: bool,
            live_bytes: Option<u64>,
            live_files: usize,
            storage: Option<GameStorageStats>,
        }
        let mut rows: Vec<Row> = self
            .config
            .games
            .iter()
            .filter(|g| needle.is_empty() || g.name.to_lowercase().contains(&needle))
            .map(|g| {
                let tracked = self.is_tracking_enabled(g);
                let live = tracked.then(|| self.live_states.get(&g.id)).flatten();
                let storage = tracked
                    .then(|| self.storage_stats.get(&g.id).cloned())
                    .flatten();
                Row {
                    id: g.id.clone(),
                    name: g.name.clone(),
                    store: g.provider.display_name(),
                    health: self.health_of(g),
                    profile: (!g.profiles.is_empty())
                        .then(|| g.profile_name(&g.active_profile)),
                    label: g.active_save_label.clone(),
                    suggestion: self.suggestions.contains_key(&g.id),
                    tracked,
                    live_bytes: live.map(|l| l.bytes),
                    live_files: live.map_or(0, |l| l.files),
                    storage,
                }
            })
            .filter(|r| match self.filter {
                GameFilter::All => true,
                GameFilter::Attention => needs_attention(&r.health),
                GameFilter::StorePaused => r.health == GameHealth::StorePaused,
                GameFilter::Store(p) => r.store == p.display_name(),
            })
            .collect();
        rows.sort_by(|a, b| {
            needs_attention(&b.health)
                .cmp(&needs_attention(&a.health))
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        let mut clicked: Option<GameId> = None;
        egui::ScrollArea::vertical()
            .id_salt("games_list_scroll")
            .auto_shrink([false, false])
            .max_height(ui.available_height().max(120.0))
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.label(
                        egui::RichText::new(if self.config.games.is_empty() {
                            "No games yet. Click \"Find games\" and SaveVault will look for them."
                        } else {
                            "No games match."
                        })
                        .color(pal.text_3),
                    );
                }
                ui.spacing_mut().item_spacing.y = 3.0;
                for row in &rows {
                    let selected = self.selected_game_id.as_ref() == Some(&row.id);
                    let color = health_color(&row.health, pal);
                    let frame = egui::Frame::new()
                        .fill(if selected { pal.accent_soft } else { egui::Color32::TRANSPARENT })
                        .stroke(egui::Stroke::new(
                            1.0,
                            if selected { pal.accent_border } else { egui::Color32::TRANSPARENT },
                        ))
                        .corner_radius(egui::CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(8, 5));
                    let resp = frame
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.spacing_mut().interact_size.y = 14.0;
                            if let Some(bytes) = row.live_bytes {
                                let heavy = bytes >= large_threshold_bytes;
                                egui::Sides::new().shrink_left().show(
                                    ui,
                                    |ui| {
                                        status_dot(ui, color);
                                        ui.add(
                                            egui::Label::new(egui::RichText::new(&row.name).strong().color(pal.text_1))
                                                .truncate()
                                                .selectable(false),
                                        );
                                    },
                                    |ui| {
                                        render_size_pill(ui, pal, bytes, heavy)
                                            .on_hover_text(format!(
                                                "Current live saves: {} ({} file(s))",
                                                human_bytes(bytes),
                                                row.live_files
                                            ));
                                    },
                                );
                            } else {
                                ui.horizontal(|ui| {
                                    status_dot(ui, color);
                                    ui.add(
                                        egui::Label::new(egui::RichText::new(&row.name).strong().color(pal.text_1))
                                            .truncate()
                                            .selectable(false),
                                    );
                                });
                            }
                            let small_font = egui::TextStyle::Small.resolve(ui.style());
                            let mut job = egui::text::LayoutJob::default();
                            let append_seg = |job: &mut egui::text::LayoutJob, text: &str, seg_color: egui::Color32| {
                                job.append(
                                    text,
                                    0.0,
                                    egui::TextFormat::simple(small_font.clone(), seg_color),
                                );
                            };
                            append_seg(&mut job, &format!("{} · {}", row.health.label(), row.store), color);
                            if let Some(p) = &row.profile {
                                append_seg(&mut job, &format!(" · {p}"), pal.text_2);
                            }
                            if let Some(l) = &row.label {
                                append_seg(&mut job, &format!(" · {l}"), pal.accent_text);
                            }
                            if row.suggestion {
                                append_seg(&mut job, " · tip", pal.warn_fg);
                            }
                            ui.horizontal(|ui| {
                                ui.add_space(18.0);
                                ui.add(egui::Label::new(job).truncate().selectable(false));
                            });
                        })
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text({
                            let mut tip = row.health.explain().to_string();
                            if row.tracked {
                                if let Some(bytes) = row.live_bytes {
                                    tip.push_str(&format!(
                                        "\nLive saves: {} ({} file(s))",
                                        human_bytes(bytes),
                                        row.live_files
                                    ));
                                }
                                if let Some(st) = &row.storage {
                                    let history_line = if st.snapshot_raw_bytes > st.snapshot_bytes {
                                        format!(
                                            "\nVault history: {} on disk ({} snapshot(s), {} uncompressed)",
                                            human_bytes(st.snapshot_bytes),
                                            st.snapshot_count,
                                            human_bytes(st.snapshot_raw_bytes),
                                        )
                                    } else {
                                        format!(
                                            "\nVault history: {} on disk ({} snapshot(s))",
                                            human_bytes(st.snapshot_bytes),
                                            st.snapshot_count,
                                        )
                                    };
                                    tip.push_str(&history_line);
                                    if st.safety_count > 0 {
                                        tip.push_str(&format!(
                                            "\nSafety zips: {} ({} zip(s))",
                                            human_bytes(st.safety_bytes),
                                            st.safety_count
                                        ));
                                    }
                                }
                            }
                            tip
                        });
                    if resp.clicked() {
                        clicked = Some(row.id.clone());
                    }
                }
            });
        if let Some(id) = clicked {
            self.select_game(id);
            if collapse_on_select {
                self.games_list_open = false;
            }
        }
    }

    pub(super) fn render_game_detail(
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
        let games_count = self.config.games.len();
        let attention_count = self
            .config
            .games
            .iter()
            .filter(|g| needs_attention(&self.health_of(g)))
            .count();

        ui.horizontal(|ui| {
            if !self.games_list_open {
                let toggle_label = if attention_count > 0 {
                    format!("▸ Games ({games_count}, {attention_count}!)")
                } else {
                    format!("▸ Games ({games_count})")
                };
                if outline_orange_button(ui, pal, true, &toggle_label)
                    .on_hover_text("Show games list")
                    .clicked()
                {
                    self.games_list_open = true;
                }
            }
            horizontal_scroll_strip(
                ui,
                "game_detail_header",
                ui.available_width(),
                true,
                |ui| {
                    ui.heading(&game.name);
                    render_badge(
                        ui,
                        pal,
                        game.provider.display_name(),
                        BadgeStyle::Subtle,
                    );
                    status_dot(ui, health_color(&health, pal));
                    ui.label(
                        egui::RichText::new(health.label())
                            .color(health_color(&health, pal)),
                    );
                    if !game.profiles.is_empty() {
                        render_badge(
                            ui,
                            pal,
                            &format!(
                                "Profile: {}",
                                game.profile_name(&game.active_profile)
                            ),
                            BadgeStyle::Accent,
                        );
                    }
                    if let Some(meta) = &game.retroarch {
                        if meta.kbm_enabled {
                            render_badge(ui, pal, "KBM OVERRIDE", BadgeStyle::Accent);
                        }
                        if accent_button(ui, pal, !self.busy, "Launch in RetroArch")
                            .clicked()
                        {
                            actions.push(GameAction::LaunchRetroArch);
                        }
                    }
                },
            );
        });
        let has_retroarch =
            game.provider == Provider::RetroArch || game.retroarch.is_some();
        if !has_retroarch && self.detail_tab == DetailTab::Controls {
            self.detail_tab = DetailTab::Overview;
        }
        horizontal_scroll_strip(
            ui,
            "game_detail_tabs",
            ui.available_width(),
            true,
            |ui| {
                let mut tabs = vec![(DetailTab::Overview, "Overview".to_string())];
                if has_retroarch {
                    let kbm_on = game.retroarch.as_ref().is_some_and(|m| m.kbm_enabled);
                    tabs.push((
                        DetailTab::Controls,
                        if kbm_on {
                            "Controls & KBM (On)".to_string()
                        } else {
                            "Controls & KBM".to_string()
                        },
                    ));
                }
                tabs.extend([
                    (DetailTab::Timeline, "Timeline".to_string()),
                    (
                        DetailTab::Profiles,
                        format!("Profiles ({})", game.profiles.len() + 1),
                    ),
                    (DetailTab::Folders, "Folders & Mods".to_string()),
                    (DetailTab::Advanced, "More".to_string()),
                ]);
                for (tab, label) in tabs {
                    ui.selectable_value(&mut self.detail_tab, tab, label);
                }
            },
        );
        ui.separator();
        if let Some(trial) = game.trial.clone() {
            self.render_trial_banner(ui, pal, &game, &trial, &mut actions);
        }

        egui::ScrollArea::vertical()
            .id_salt("game_detail_scroll")
            .auto_shrink([false, false])
            .max_height(ui.available_height().max(160.0))
            .show(ui, |ui| {
                let inner_w = ui.available_width();
                ui.set_max_width(inner_w);
                match self.detail_tab {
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
                    DetailTab::Folders => {
                        self.detail_folders(ui, pal, &game, &mut actions)
                    }
                    DetailTab::Advanced => {
                        self.detail_advanced(ui, pal, &game, &mut actions)
                    }
                }
            });

        for action in actions {
            self.apply_game_action(&game, action);
        }
    }

    fn with_game_mut(&mut self, id: &GameId, edit: impl FnOnce(&mut GameEntry)) {
        if let Some(g) = self.config.games.iter_mut().find(|g| g.id == id) {
            edit(g);
            self.persist_config();
        }
    }

    fn set_manual_location(&mut self, id: &GameId, dir: PathBuf) {
        self.with_game_mut(id, |g| {
            g.save_dir_template = tokenize_path(&dir, &PathContext::for_game(g));
            g.save_dir = dir;
            g.sync_selection = SyncSelectionMode::EntireFolder;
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
                self.start_sync(
                    vec![id],
                    label,
                    format!("Back up {}", game.name),
                    SyncKind::OneGame,
                );
            }
            GameAction::LaunchRetroArch => self.launch_retroarch_game_action(&id),
            GameAction::AttachRetroArchRom => {
                if let Some(rom) = rfd::FileDialog::new().pick_file() {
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
                    self.with_game_mut(&id, |g| {
                        g.retroarch = Some(new_meta);
                        if g.save_dir.as_os_str().is_empty() {
                            let det = crate::detect::detect_game(g, db.as_deref());
                            crate::detect::apply_detection(g, &det, config_roots);
                        }
                    });
                }
            }
            GameAction::UpdateRetroArchMeta {
                meta,
                commit,
                ensure_bridge,
                status_note,
            } => {
                if let Some(g) = self.config.games.iter_mut().find(|g| g.id == id) {
                    g.retroarch = Some(*meta);
                }
                if commit {
                    self.commit_kbm_game(&id, ensure_bridge);
                } else {
                    self.preview_live_kbm_game(&id);
                }
                if let Some(msg) = status_note {
                    self.set_status(msg, false);
                }
            }
            GameAction::SaveDefaultKbmTemplate(profile) => {
                self.config.default_kbm_profile = *profile;
                self.persist_config();
                self.set_status(
                    "Updated global Default KBM Override settings for new games.",
                    false,
                );
            }
            GameAction::OpenControlsTab => self.detail_tab = DetailTab::Controls,
            GameAction::OpenFoldersTab => self.detail_tab = DetailTab::Folders,
            GameAction::OpenFolder(path) => open_folder(&path),
            GameAction::OpenEditor(path) => self.open_file_in_editor(&path),
            GameAction::ApplySuggestion => {
                let config_roots = self.config.config_roots();
                if let Some(det) = self.suggestions.remove(&id) {
                    self.with_game_mut(&id, |g| apply_detection(g, &det, config_roots));
                    self.invalidate_game_caches();
                    self.refresh_selected_game_files();
                    self.start_sync(
                        vec![id],
                        None,
                        format!("Snapshot {} from its new location", game.name),
                        SyncKind::OneGame,
                    );
                }
            }
            GameAction::DismissSuggestion => {
                self.suggestions.remove(&id);
                // Remember the choice so the tip does not come back on every scan.
                self.with_game_mut(&id, |g| {
                    g.detection = Some(DetectionInfo {
                        source: DetectionSource::Manual,
                        confidence: 100,
                        reason: "You chose to keep this folder.".to_string(),
                        database_title: None,
                    });
                });
            }
            GameAction::ConfirmLocation => {
                self.with_game_mut(&id, |g| {
                    g.detection = Some(DetectionInfo {
                        source: DetectionSource::Manual,
                        confidence: 100,
                        reason: "You confirmed this folder.".to_string(),
                        database_title: None,
                    });
                    g.enabled = true;
                });
                self.start_sync(
                    vec![id],
                    None,
                    format!("First snapshot of {}", game.name),
                    SyncKind::OneGame,
                );
            }
            GameAction::ChooseFolder => {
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
                    self.set_manual_location(&id, dir);
                    self.start_sync(
                        vec![id],
                        None,
                        format!("First snapshot of {}", game.name),
                        SyncKind::OneGame,
                    );
                }
            }
            GameAction::ResolveConflict { use_cloud } => {
                self.start_resolve_conflict(id, use_cloud)
            }
            GameAction::Restore(commit) => self.start_restore_preview(id, commit),
            GameAction::UseTemporarily(commit) => self.open_trial_dialog(id, commit),
            GameAction::EndTrial { keep, force } => self.begin_end_trial(
                id,
                if keep {
                    crate::trial::TrialEnd::Keep
                } else {
                    crate::trial::TrialEnd::Revert
                },
                force,
            ),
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
                self.new_profile = NewProfileDraft {
                    name: commit.label.clone().unwrap_or_else(|| {
                        format!(
                            "From {}",
                            commit.timestamp.split(' ').next().unwrap_or("")
                        )
                    }),
                    from_commit: Some((
                        game.active_profile.clone(),
                        commit.commit_hash.clone(),
                    )),
                    ..Default::default()
                };
                self.detail_tab = DetailTab::Profiles;
            }
            GameAction::DeleteSnapshot {
                commit,
                is_latest,
                is_only,
            } => {
                self.delete_snapshot_dialog = Some(DeleteSnapshotDialog {
                    game_id: id,
                    profile_id: game.active_profile.clone(),
                    profile_name: game.profile_name(&game.active_profile),
                    commit,
                    is_latest,
                    is_only,
                });
            }
            GameAction::SaveLabel(commit, label) => {
                match set_save_state_label(
                    &mut self.config,
                    &id,
                    &Revision::new(&commit),
                    &label,
                ) {
                    Ok(()) => {
                        self.persist_config();
                        self.editing_label_commit = None;
                        self.commits_loaded_for = None;
                        self.set_status(
                            if label.trim().is_empty() {
                                "Label cleared."
                            } else {
                                "Label saved."
                            },
                            false,
                        );
                    }
                    Err(err) => self
                        .set_status(format!("Could not save the label: {err}"), true),
                }
            }
            GameAction::SwitchProfile(pid) => self.start_switch_profile(id, pid),
            GameAction::DeleteProfile(pid) => self.start_delete_profile(id, pid),
            GameAction::RenameProfile(pid, name) => {
                match rename_profile(&mut self.config, &id, &pid, &name) {
                    Ok(()) => {
                        self.persist_config();
                        self.renaming_profile = None;
                        self.profile_cache = None;
                    }
                    Err(err) => self.set_status(err.to_string(), true),
                }
            }
            GameAction::CreateProfile => self.start_create_profile(id),
            GameAction::Remove => self.pending_remove_game_id = Some(id),
            GameAction::PurgeBackups => self.purge_game_dialog = Some(id),
            GameAction::DeleteSafetyBackup(zip) => {
                match crate::safety::delete_safety_backup(&self.config, game, &zip) {
                    Ok(()) => {
                        self.safety_cache = None;
                        self.confirm_delete_safety = None;
                        self.request_storage_refresh();
                        self.set_status("Safety backup deleted.", false);
                    }
                    Err(err) => self.set_status(
                        format!("Could not delete safety backup: {err:#}"),
                        true,
                    ),
                }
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
            GameAction::Rescan => self.start_scan(false),
            GameAction::RefreshFiles => self.refresh_selected_game_files(),
        }
    }

    fn detail_overview(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        health: &GameHealth,
        actions: &mut Vec<GameAction>,
    ) {
        ui.label(egui::RichText::new(health.explain()).color(pal.text_2));
        ui.add_space(6.0);

        // Conflict: the one situation that needs a decision.
        if let Some(conflict) = &game.sync_state.conflict {
            egui::Frame::new()
                .fill(pal.accent_soft)
                .stroke(egui::Stroke::new(1.0, pal.warn_fg))
                .corner_radius(egui::CornerRadius::same(5))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.colored_label(pal.warn_fg, "Two different sets of saves");
                    ui.label(format!(
                        "This PC has new progress, and so does {}{}. Nothing has been overwritten.",
                        conflict
                            .cloud_machine
                            .as_deref()
                            .map(|m| format!("\"{m}\""))
                            .unwrap_or_else(|| "the cloud".to_string()),
                        conflict
                            .cloud_time
                            .as_deref()
                            .map(|t| format!(" (saved {t})"))
                            .unwrap_or_default()
                    ));
                    ui.small("Whichever you pick, the other one is kept: in Safety backups or in the timeline.");
                    ui.horizontal_wrapped(|ui| {
                        if accent_button(ui, pal, !self.busy, "Keep this PC's saves").clicked() {
                            actions.push(GameAction::ResolveConflict { use_cloud: false });
                        }
                        if outline_orange_button(ui, pal, !self.busy, "Use the other saves").clicked() {
                            actions.push(GameAction::ResolveConflict { use_cloud: true });
                        }
                    });
                });
            ui.add_space(8.0);
        }

        // A more precise location is known.
        if let Some(det) = self.suggestions.get(&game.id)
            && let Some(better) = det.saves.first()
        {
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    render_badge(ui, pal, "TIP", BadgeStyle::Accent);
                    ui.strong("A more precise save location is known");
                });
                ui.small(egui::RichText::new(&det.info.reason).color(pal.text_3));
                ui.label(
                    egui::RichText::new(format!("Now:    {}", game.save_dir.display()))
                        .monospace()
                        .small(),
                );
                let include = if better.include.is_empty() {
                    String::new()
                } else {
                    format!("   only: {}", better.include.join(", "))
                };
                ui.label(
                    egui::RichText::new(format!(
                        "Better: {}{include}",
                        better.path.display()
                    ))
                    .monospace()
                    .small()
                    .color(pal.ok_fg),
                );
                ui.small(format!(
                    "{} file(s), {} there. Existing snapshots stay in the timeline.",
                    better.stats.files,
                    human_bytes(better.stats.bytes)
                ));
                ui.horizontal_wrapped(|ui| {
                    if accent_button(ui, pal, !self.busy, "Use the precise location")
                        .clicked()
                    {
                        actions.push(GameAction::ApplySuggestion);
                    }
                    if ui.button("Keep mine").clicked() {
                        actions.push(GameAction::DismissSuggestion);
                    }
                });
            });
            ui.add_space(8.0);
        }

        // No (trusted) location yet.
        if game.is_placeholder() {
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.strong(if matches!(health, GameHealth::NotInstalled) {
                    "Saved on another PC"
                } else {
                    "SaveVault does not know where this game saves yet"
                });
                ui.label(
                    game.detection
                        .as_ref()
                        .map(|d| d.reason.clone())
                        .unwrap_or_else(|| "Play it once: SaveVault watches which files change and learns the location.".to_string()),
                );
                ui.horizontal_wrapped(|ui| {
                    if outline_orange_button(ui, pal, !self.busy, "Choose the folder myself...").clicked() {
                        actions.push(GameAction::ChooseFolder);
                    }
                    if ui.button("Look again").clicked() {
                        actions.push(GameAction::Rescan);
                    }
                });
            });
            return;
        }
        if matches!(health, GameHealth::NeedsReview) {
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(pal.warn_fg, "Is this the right folder?");
                ui.label(egui::RichText::new(game.save_dir.display().to_string()).monospace().small());
                if let Some(d) = &game.detection {
                    ui.small(egui::RichText::new(&d.reason).color(pal.text_3));
                }
                ui.small("Not sure? Just play: SaveVault learns the location from the files that change.");
                ui.horizontal_wrapped(|ui| {
                    if accent_button(ui, pal, !self.busy, "Yes, protect it").clicked() {
                        actions.push(GameAction::ConfirmLocation);
                    }
                    if ui.button("Open folder").clicked() {
                        actions.push(GameAction::OpenFolder(game.save_dir.clone()));
                    }
                    if ui.button("Choose another folder...").clicked() {
                        actions.push(GameAction::ChooseFolder);
                    }
                });
            });
            ui.add_space(8.0);
        }

        // Primary action.
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.sync_label_input)
                    .hint_text("Name this moment (optional), e.g. Before final boss")
                    .desired_width(
                        (ui.available_width() - 240.0)
                            .max(160.0)
                            .min(ui.available_width()),
                    ),
            );
            if accent_button(ui, pal, !self.busy && game.trial.is_none(), "Back up now")
                .on_disabled_hover_text("Backups wait until the temporary trial ends.")
                .clicked()
            {
                let lbl = self.sync_label_input.trim().to_string();
                actions.push(GameAction::Sync((!lbl.is_empty()).then_some(lbl)));
            }
            if ui.button("Open save folder").clicked() {
                actions.push(GameAction::OpenFolder(game.save_dir.clone()));
            }
        });
        if self.running.contains(&game.id) {
            ui.small(
                egui::RichText::new("The game is running: a snapshot is taken automatically when you close it.")
                    .color(pal.accent_text),
            );
        }
        ui.add_space(8.0);

        if let Some(meta) = &game.retroarch {
            if self.save_states_cache.as_ref().map(|(id, _)| id) != Some(&game.id) {
                let states = crate::retroarch::list_retroarch_save_states(game);
                self.save_states_cache = Some((game.id.clone(), states));
            }
            let state_files = self
                .save_states_cache
                .as_ref()
                .map(|(_, s)| s.clone())
                .unwrap_or_default();

            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    render_badge(ui, pal, "RETROARCH LAUNCHER", BadgeStyle::Accent);
                    ui.strong(format!("Core: {}", meta.core_name));
                    if let Some(sys) = &meta.system_name {
                        ui.label(egui::RichText::new(sys).small().color(pal.text_3));
                    }
                    if meta.kbm_enabled {
                        render_badge(
                            ui,
                            pal,
                            &format!("KBM ON ({:.0}x)", meta.kbm_profile.mouse_sensitivity), BadgeStyle::Accent);
                    } else {
                        render_badge(ui, pal, "GAMEPAD MODE", BadgeStyle::Subtle);
                    }
                });
                ui.label(
                    egui::RichText::new(format!("ROM: {}", meta.rom_path.display()))
                        .monospace()
                        .small()
                        .color(pal.text_2),
                );
                ui.horizontal_wrapped(|ui| {
                    if accent_button(ui, pal, !self.busy, "Launch Game").clicked() {
                        actions.push(GameAction::LaunchRetroArch);
                    }
                    if outline_orange_button(ui, pal, true, "Keybindings & Sensitivity (Live)")
                        .clicked()
                    {
                        actions.push(GameAction::OpenControlsTab);
                    }
                    if let Some(states_root) =
                        game.extra_roots.iter().find(|r| r.id == "savestates")
                        && ui.button("Open Save States Folder").clicked()
                    {
                        actions.push(GameAction::OpenFolder(states_root.path.clone()));
                    }
                });
                ui.small(
                    egui::RichText::new(format!(
                        "Tracked Save States: {} file(s){}",
                        state_files.len(),
                        if state_files.is_empty() {
                            ""
                        } else {
                            " (backed up & restored together with memory card / SRM saves)"
                        }
                    ))
                    .color(pal.text_3),
                );
                for st in state_files.iter().take(10) {
                    if let Some(name) = st.file_name().and_then(|n| n.to_str()) {
                        ui.label(
                            egui::RichText::new(format!("  • {name}"))
                                .monospace()
                                .small()
                                .color(pal.ok_fg),
                        );
                    }
                }
            });
            ui.add_space(8.0);
        }

        let live_state_here = self.live_states.get(&game.id);
        let storage_here = self.storage_stats.get(&game.id);
        let show_storage_card = self.is_tracking_enabled(game)
            || storage_here.is_some_and(|s| s.vault_bytes() > 0);
        if show_storage_card {
            render_storage_card(
                ui,
                pal,
                live_state_here,
                storage_here,
                self.storage_stats_loaded,
            );
            ui.add_space(8.0);
        }

        // Facts.
        let max_fact_col = (ui.available_width() - 130.0).max(140.0);
        egui::Grid::new("overview_facts")
            .num_columns(2)
            .spacing([14.0, 5.0])
            .max_col_width(max_fact_col)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("Last snapshot").color(pal.text_3));
                ui.label(match game.last_synced_at {
                    Some(t) => format!(
                        "{} ({})",
                        t.with_timezone(&Local).format("%Y-%m-%d %H:%M"),
                        relative_time(t.timestamp())
                    ),
                    None => "never".to_string(),
                });
                ui.end_row();
                if let Some(st) = &game.last_sync_status {
                    ui.label(egui::RichText::new("Last result").color(pal.text_3));
                    ui.label(st);
                    ui.end_row();
                }
                if !show_storage_card && let Some(live) = live_state_here {
                    ui.label(egui::RichText::new("Right now").color(pal.text_3));
                    ui.label(format!(
                        "{} file(s), {}",
                        live.files,
                        human_bytes(live.bytes)
                    ));
                    ui.end_row();
                }
                ui.label(egui::RichText::new("Save folder").color(pal.text_3));
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(game.save_dir.display().to_string())
                            .monospace()
                            .small(),
                    )
                    .truncate(),
                );
                ui.end_row();
                if let Some(d) = &game.detection {
                    ui.label(egui::RichText::new("Found by").color(pal.text_3));
                    ui.label(format!("{} · {}", d.source.display_name(), d.reason));
                    ui.end_row();
                }
                let steam_accounts = game.steam_account_roots();
                if steam_accounts.len() >= 2 {
                    let synced = steam_accounts.iter().filter(|a| a.enabled).count();
                    let labels: Vec<String> = steam_accounts
                        .iter()
                        .map(|a| {
                            let name = self.steam_account_display(&a.account);
                            if a.enabled {
                                name
                            } else {
                                format!("{name} (skipped)")
                            }
                        })
                        .collect();
                    ui.label(egui::RichText::new("Steam accounts").color(pal.text_3));
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!(
                            "{} ({synced}/{} synced)",
                            labels.join(", "),
                            steam_accounts.len()
                        ));
                        if ui.small_button("Choose accounts").clicked() {
                            actions.push(GameAction::OpenFoldersTab);
                        }
                    });
                    ui.end_row();
                }
                let extra = game.extra_roots.iter().filter(|r| r.enabled).count();
                if extra > 0 || !game.mod_sources.is_empty() {
                    ui.label(egui::RichText::new("Also tracked").color(pal.text_3));
                    ui.label(format!(
                        "{extra} more folder(s), {} mod list source(s)",
                        game.mod_sources.iter().filter(|m| m.enabled).count()
                    ));
                    ui.end_row();
                }
            });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.strong(format!("Files ({})", self.available_files_cache.len()));
            if ui.small_button("Refresh").clicked() {
                actions.push(GameAction::RefreshFiles);
            }
        });
        if self.cached_files_for_game.as_ref() != Some(&game.id) {
            actions.push(GameAction::RefreshFiles);
        }
        for f in self.available_files_cache.iter().take(200) {
            ui.horizontal(|ui| {
                if ui.small_button("View").clicked() {
                    actions.push(GameAction::OpenEditor(game.save_dir.join(f)));
                }
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(f).monospace().small().color(pal.text_2),
                    )
                    .truncate(),
                )
                .on_hover_text(f);
            });
        }
        if self.available_files_cache.len() > 200 {
            ui.small(format!(
                "...and {} more.",
                self.available_files_cache.len() - 200
            ));
        }
    }

    fn detail_controls(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let id = game.id.clone();
        let Some(mut meta) = game.retroarch.clone() else {
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.strong("Configure RetroArch Launch & Controls");
                ui.label(
                    egui::RichText::new(
                        "Attach a ROM file so SaveVault can launch this game directly in RetroArch and manage per-game Mouse & Keyboard bindings.",
                    )
                    .color(pal.text_2),
                );
                if accent_button(ui, pal, true, "Pick ROM File...").clicked() {
                    actions.push(GameAction::AttachRetroArchRom);
                }
            });
            return;
        };

        let mut modified = false;
        let mut discrete_commit = false;
        let mut toggled_kbm_on = false;
        let mut status_note: Option<String> = None;

        glass_frame_2(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                render_badge(ui, pal, &meta.core_name, BadgeStyle::Subtle);
                if self.running.contains(&id) {
                    render_badge(ui, pal, "LIVE HOT-RELOAD ACTIVE", BadgeStyle::Accent);
                }
                if accent_button(ui, pal, !self.busy, "Launch in RetroArch").clicked() {
                    actions.push(GameAction::LaunchRetroArch);
                }
            });
            ui.add_space(4.0);

            if ui
                .checkbox(
                    &mut meta.kbm_enabled,
                    "Enable Mouse & Keyboard (KBM) Override for this game",
                )
                .changed()
            {
                if meta.kbm_enabled && !meta.kbm_customized {
                    meta.kbm_profile = self.config.default_kbm_profile.clone();
                    meta.kbm_customized = true;
                }
                toggled_kbm_on = meta.kbm_enabled;
                modified = true;
                discrete_commit = true;
                status_note = Some(if meta.kbm_enabled {
                    format!("Enabled KBM override for {} (applied live).", game.name)
                } else {
                    format!("Disabled KBM override for {}.", game.name)
                });
            }

            ui.small(
                egui::RichText::new(if self.running.contains(&id) {
                    "This game is currently running: keybinding and mouse sensitivity edits apply live within ~200 ms without restarting."
                } else {
                    "Saved per game. You can edit sensitivity and bindings both before and during gameplay; new games inherit your Default KBM Template from Settings."
                })
                .color(if self.running.contains(&id) {
                    pal.ok_fg
                } else {
                    pal.text_3
                }),
            );

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Reset to Default KBM Template")
                    .on_hover_text("Overwrite this game's KBM bindings & sensitivity from Settings -> Default KBM Template")
                    .clicked()
                {
                    meta.kbm_profile = self.config.default_kbm_profile.clone();
                    meta.kbm_customized = true;
                    modified = true;
                    discrete_commit = true;
                    status_note = Some(format!(
                        "Reset {} KBM profile to your default template.",
                        game.name
                    ));
                }
                if outline_orange_button(ui, pal, true, "Save Current as Default for New Games")
                    .on_hover_text("Use this game's current sensitivity and bindings as the default template when enabling KBM on future games")
                    .clicked()
                {
                    actions.push(GameAction::SaveDefaultKbmTemplate(Box::new(
                        meta.kbm_profile.clone(),
                    )));
                }
            });
        });

        if meta.kbm_enabled {
            self.render_bridge_setup_status(ui, pal, meta.kbm_profile.capture_keyboard);
        }

        ui.add_space(6.0);
        let editor_outcome = render_kbm_profile_editor(
            ui,
            pal,
            id.as_str(),
            Some(&game.name),
            KbmRebindScope::Game(id.clone()),
            &mut meta.kbm_profile,
            &mut self.kbm_rebind,
        );
        if editor_outcome.changed {
            meta.kbm_customized = true;
            modified = true;
        }

        if modified || editor_outcome.commit {
            actions.push(GameAction::UpdateRetroArchMeta {
                meta: Box::new(meta),
                commit: discrete_commit || editor_outcome.commit,
                ensure_bridge: toggled_kbm_on,
                status_note,
            });
        }
    }

    /// Tells the user whether mouse look can work on this machine and how to fix it if not.
    fn render_bridge_setup_status(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        wants_keyboard: bool,
    ) {
        use crate::retroarch::BridgeSetup;
        let setup = self
            .bridge_setup
            .get_or_insert_with(crate::retroarch::check_bridge_setup)
            .clone();
        let mut recheck = false;
        ui.add_space(6.0);
        match setup {
            BridgeSetup::Ready { keyboards_readable } => {
                ui.horizontal_wrapped(|ui| {
                    ui.small(
                        egui::RichText::new("Mouse look is ready. SaveVault reads mouse motion only while this game runs.")
                            .color(pal.ok_fg),
                    );
                });
                if wants_keyboard && !keyboards_readable {
                    ui.horizontal_wrapped(|ui| {
                        ui.small(
                            egui::RichText::new(
                                "Key combos are on, but SaveVault may not read the keyboard. Uncomment the optional keyboard line in /etc/udev/rules.d/69-savevault-uinput.rules, or switch key combos off.",
                            )
                            .color(pal.warn_fg),
                        );
                        recheck |= ui.small_button("Check again").clicked();
                    });
                }
            }
            BridgeSetup::NeedsSetup(reason) => {
                glass_frame_2(pal).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        render_badge(ui, pal, "ONE-TIME SETUP NEEDED", BadgeStyle::Accent);
                        ui.label(egui::RichText::new(reason).color(pal.warn_fg));
                    });
                    ui.small(
                        egui::RichText::new(
                            "Mouse look needs permission to create a virtual pad and read mouse motion (never the keyboard). Run this once in a terminal, then check again:",
                        )
                        .color(pal.text_2),
                    );
                    let command = crate::retroarch::udev_install_commands();
                    ui.add(
                        egui::Label::new(egui::RichText::new(&command).monospace().small().color(pal.text_1))
                            .wrap(),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Copy command").clicked() {
                            ui.ctx().copy_text(command.clone());
                        }
                        recheck |= ui.button("Check again").clicked();
                    });
                });
            }
            BridgeSetup::Unavailable(reason) => {
                ui.horizontal_wrapped(|ui| {
                    ui.small(
                        egui::RichText::new(format!(
                            "Mouse look is unavailable: {reason} Keys and mouse buttons still work through RetroArch."
                        ))
                        .color(pal.warn_fg),
                    );
                    recheck |= ui.small_button("Check again").clicked();
                });
            }
        }
        if recheck {
            self.bridge_setup = None;
        }
    }

    fn detail_timeline(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let key = (game.id.clone(), game.active_profile.clone());
        if self.commits_loaded_for.as_ref() != Some(&key) {
            self.refresh_timeline();
        }
        let profile_desc = format!(
            "Every snapshot of \"{}\". Restoring is always undoable.",
            game.profile_name(&game.active_profile)
        );
        if ui.available_width() >= 540.0 {
            let filter_buf = &mut self.commit_filter;
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    horizontal_scroll_strip(
                        ui,
                        "timeline_subheader",
                        ui.available_width(),
                        false,
                        |ui| {
                            ui.label(
                                egui::RichText::new(&profile_desc).color(pal.text_2),
                            );
                        },
                    );
                },
                |ui| {
                    ui.add(
                        egui::TextEdit::singleline(filter_buf)
                            .hint_text("Search labels...")
                            .desired_width(180.0),
                    );
                },
            );
        } else {
            ui.label(egui::RichText::new(profile_desc).color(pal.text_2));
            ui.add(
                egui::TextEdit::singleline(&mut self.commit_filter)
                    .hint_text("Search labels...")
                    .desired_width(ui.available_width()),
            );
        }
        if self.storage_stats_loaded
            && let Some(st) = self.storage_stats.get(&game.id)
            && st.snapshot_count > 0
        {
            let summary = if st.snapshot_raw_bytes > st.snapshot_bytes {
                format!(
                    "{} snapshot(s) · {} on disk ({} unique uncompressed)",
                    st.snapshot_count,
                    human_bytes(st.snapshot_bytes),
                    human_bytes(st.snapshot_raw_bytes),
                )
            } else {
                format!(
                    "{} snapshot(s) · {} on disk",
                    st.snapshot_count,
                    human_bytes(st.snapshot_bytes),
                )
            };
            ui.small(egui::RichText::new(summary).color(pal.text_3))
                .on_hover_text(
                    "Each snapshot pill shows the full save size at that point in time. Git deduplicates identical files and compresses history on disk.",
                );
        }
        ui.add_space(4.0);

        if self.commits.is_empty() {
            ui.label(
                egui::RichText::new(
                    "No snapshots yet. Click \"Back up now\" on the Overview tab.",
                )
                .color(pal.text_3),
            );
            return;
        }

        let needle = self.commit_filter.trim().to_lowercase();
        let commits: Vec<CommitInfo> = self
            .commits
            .iter()
            .filter(|c| {
                needle.is_empty()
                    || c.message.to_lowercase().contains(&needle)
                    || c.label
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
                    || c.machine
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
            })
            .cloned()
            .collect();

        let large_threshold_bytes = self
            .config
            .lfs_warning_threshold_mb
            .saturating_mul(1024 * 1024);
        for (i, c) in commits.iter().enumerate() {
            let snap_size = self
                .snapshot_sizes
                .get(&c.commit_hash)
                .copied()
                .or(c.size_bytes);
            let prev_size = self
                .commits
                .iter()
                .position(|orig| orig.commit_hash == c.commit_hash)
                .and_then(|pos| self.commits.get(pos + 1))
                .and_then(|prev| {
                    self.snapshot_sizes
                        .get(&prev.commit_hash)
                        .copied()
                        .or(prev.size_bytes)
                });
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let is_actual_latest = self
                    .commits
                    .first()
                    .is_some_and(|first| first.commit_hash == c.commit_hash);
                let meta = SnapshotRowMeta {
                    is_first: i == 0,
                    is_latest: i == 0 && needle.is_empty(),
                    is_actual_latest,
                    is_only: self.commits.len() == 1,
                    is_busy: self.busy,
                    in_trial: game.trial.is_some(),
                    can_try: !self.busy
                        && game.trial.is_none()
                        && !self.running.contains(&game.id),
                    snap_size,
                    prev_size,
                    large_threshold_bytes,
                };
                let (clicked_action, toggle_label_edit) =
                    render_snapshot_header_row(ui, pal, &game.id, c, &meta);
                if let Some(action) = clicked_action {
                    actions.push(action);
                }
                if toggle_label_edit {
                    if self.editing_label_commit.as_deref()
                        == Some(c.commit_hash.as_str())
                    {
                        self.editing_label_commit = None;
                    } else {
                        self.editing_label_commit = Some(c.commit_hash.clone());
                        self.editing_label_text = c.label.clone().unwrap_or_default();
                    }
                }
                ui.small(
                    egui::RichText::new(format!(
                        "{} · {} file(s) changed · {}",
                        humanize_subject(&c.message),
                        c.changed_files.len(),
                        c.short_hash
                    ))
                    .color(pal.text_3),
                );
                if self.editing_label_commit.as_deref() == Some(c.commit_hash.as_str())
                {
                    let mut do_save = false;
                    let mut do_clear = false;
                    let label_buf = &mut self.editing_label_text;
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            ui.add(
                                egui::TextEdit::singleline(label_buf)
                                    .desired_width(ui.available_width()),
                            );
                        },
                        |ui| {
                            if ui.button("Clear").clicked() {
                                do_clear = true;
                            }
                            if accent_button(ui, pal, true, "Save").clicked() {
                                do_save = true;
                            }
                        },
                    );
                    if do_save {
                        actions.push(GameAction::SaveLabel(
                            c.commit_hash.clone(),
                            self.editing_label_text.clone(),
                        ));
                    } else if do_clear {
                        actions.push(GameAction::SaveLabel(
                            c.commit_hash.clone(),
                            String::new(),
                        ));
                    }
                }
            });
            ui.add_space(4.0);
        }
    }

    fn detail_profiles(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        ui.label(
            egui::RichText::new(
                "Profiles are separate sets of saves for the same game: another character, a modded run, \
                 someone else on this PC. Switching swaps the files in the game's save folder; each profile \
                 keeps its own timeline.",
            )
            .color(pal.text_2),
        );
        ui.add_space(6.0);
        if game.is_placeholder() {
            ui.label("Profiles become available once the game's save folder is known.");
            return;
        }

        if self.profile_cache.as_ref().map(|(id, _)| id) != Some(&game.id) {
            self.profile_cache =
                Some((game.id.clone(), profile_summaries(&self.config, &game.id)));
        }
        let summaries = self
            .profile_cache
            .as_ref()
            .map(|(_, s)| s.clone())
            .unwrap_or_default();
        let running = self.running.contains(&game.id);

        for p in &summaries {
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let is_busy = self.busy;
                let mut start_rename = false;
                split_header_row(
                    ui,
                    ("profile_header", game.id.as_str(), p.id.as_str()),
                    28.0,
                    460.0,
                    false,
                    |ui| {
                        ui.strong(&p.name);
                        if p.active {
                            render_badge(ui, pal, "IN USE", BadgeStyle::Accent);
                        }
                        if !p.note.is_empty() {
                            ui.label(egui::RichText::new(&p.note).small().color(pal.text_3));
                        }
                    },
                    |ui| {
                        if !p.active {
                            if accent_button(ui, pal, !is_busy && !running, "Switch to this")
                                .on_hover_text("Saves your current profile first, then puts this profile's files in place")
                                .clicked()
                            {
                                actions.push(GameAction::SwitchProfile(p.id.clone()));
                            }
                            if !p.id.is_empty() && ui.button("Delete").clicked() {
                                actions.push(GameAction::DeleteProfile(p.id.clone()));
                            }
                        }
                        if ui.button("Rename").clicked() {
                            start_rename = true;
                        }
                    },
                );
                if start_rename {
                    self.renaming_profile = Some((p.id.clone(), p.name.clone()));
                }
                ui.small(
                    egui::RichText::new(match &p.last_snapshot {
                        Some(c) => format!("Last snapshot {} ({})", relative_time(c.unix_time), c.timestamp),
                        None => "No snapshots yet: starts fresh.".to_string(),
                    })
                    .color(pal.text_3),
                );
                if let Some((rid, text)) = self.renaming_profile.as_mut()
                    && *rid == p.id
                {
                    let mut done = false;
                    let mut save_name = false;
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            ui.add(egui::TextEdit::singleline(text).desired_width(ui.available_width()));
                        },
                        |ui| {
                            if ui.button("Cancel").clicked() {
                                done = true;
                            }
                            if ui.button("Save name").clicked() {
                                save_name = true;
                            }
                        },
                    );
                    if save_name {
                        actions.push(GameAction::RenameProfile(rid.clone(), text.clone()));
                    }
                    if done {
                        self.renaming_profile = None;
                    }
                }
            });
            ui.add_space(4.0);
        }
        if running {
            ui.small(
                egui::RichText::new("Close the game to switch profiles.")
                    .color(pal.warn_fg),
            );
        }

        ui.add_space(8.0);
        glass_frame_2(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("New profile");
            ui.horizontal(|ui| {
                ui.label("Name:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_profile.name)
                        .hint_text("e.g. Mage, Hardcore run, Sam")
                        .desired_width(ui.available_width()),
                );
            });
            ui.horizontal(|ui| {
                ui.label("Note:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.new_profile.note)
                        .hint_text("optional")
                        .desired_width(ui.available_width()),
                );
            });
            if let Some((_, commit)) = &self.new_profile.from_commit {
                let short = commit[..commit.len().min(7)].to_string();
                let mut clear = false;
                ui.horizontal(|ui| {
                    render_badge(
                        ui,
                        pal,
                        &format!("Starts from snapshot {short}"),
                        BadgeStyle::Accent,
                    );
                    if ui.small_button("x").clicked() {
                        clear = true;
                    }
                });
                if clear {
                    self.new_profile.from_commit = None;
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.radio_value(
                        &mut self.new_profile.copy_current,
                        false,
                        "Fresh start (no saves)",
                    );
                    ui.radio_value(
                        &mut self.new_profile.copy_current,
                        true,
                        "Copy of my current saves",
                    );
                });
            }
            ui.checkbox(
                &mut self.new_profile.switch_after,
                "Switch to it right away",
            );
            if accent_button(
                ui,
                pal,
                !self.busy && !self.new_profile.name.trim().is_empty(),
                "Create profile",
            )
            .clicked()
            {
                actions.push(GameAction::CreateProfile);
            }
        });
    }

    fn detail_folders(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let id = game.id.clone();

        let steam_accounts = game.steam_account_roots();
        if steam_accounts.len() >= 2 {
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.strong("Steam accounts (partial sync)");
                ui.small(
                    egui::RichText::new(
                        "Multiple Steam accounts have saves for this game. Uncheck accounts you want to skip during backup and restore.",
                    )
                    .color(pal.text_3),
                );
                let mut account_toggles: Vec<(SteamAccountId, AccountSync)> = Vec::new();
                for acct in &steam_accounts {
                    let mut checked = acct.enabled;
                    let display = self.steam_account_display(&acct.account);
                    ui.horizontal_wrapped(|ui| {
                        if ui.checkbox(&mut checked, display).changed() {
                            let sync = if checked { AccountSync::On } else { AccountSync::Off };
                            account_toggles.push((acct.account.clone(), sync));
                        }
                        if ui.small_button("Open").clicked() {
                            actions.push(GameAction::OpenFolder(acct.path.clone()));
                        }
                    });
                    ui.small(
                        egui::RichText::new(acct.path.display().to_string())
                            .monospace()
                            .color(pal.text_3),
                    );
                }
                if steam_accounts.iter().all(|a| !a.enabled) {
                    ui.small(
                        egui::RichText::new("No Steam accounts selected: nothing will be backed up for this game.")
                            .color(pal.warn_fg),
                    );
                }
                if !account_toggles.is_empty() {
                    self.with_game_mut(&id, |g| {
                        for (account, sync) in account_toggles {
                            g.set_steam_account_sync(&account, sync);
                        }
                    });
                }
            });
            ui.add_space(8.0);
        }

        // Primary folder.
        ui.strong("Save folder");
        let mut path_text = game.save_dir.display().to_string();
        if ui.available_width() >= 320.0 {
            let mut lost_focus_commit = false;
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut path_text)
                            .desired_width(ui.available_width()),
                    );
                    if resp.lost_focus() {
                        lost_focus_commit = true;
                    }
                },
                |ui| {
                    if ui.button("Open").clicked() {
                        actions.push(GameAction::OpenFolder(game.save_dir.clone()));
                    }
                    if ui.button("Browse...").clicked() {
                        actions.push(GameAction::ChooseFolder);
                    }
                },
            );
            if lost_focus_commit
                && path_text.trim() != game.save_dir.display().to_string()
                && !path_text.trim().is_empty()
            {
                self.set_manual_location(&id, PathBuf::from(path_text.trim()));
            }
        } else {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut path_text)
                    .desired_width(ui.available_width()),
            );
            if resp.lost_focus()
                && path_text.trim() != game.save_dir.display().to_string()
                && !path_text.trim().is_empty()
            {
                self.set_manual_location(&id, PathBuf::from(path_text.trim()));
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Browse...").clicked() {
                    actions.push(GameAction::ChooseFolder);
                }
                if ui.button("Open").clicked() {
                    actions.push(GameAction::OpenFolder(game.save_dir.clone()));
                }
            });
        }
        if let Some(t) = &game.save_dir_template {
            ui.small(
                egui::RichText::new(format!("Portable location: {t}"))
                    .monospace()
                    .color(pal.text_3),
            )
            .on_hover_text(
                "This is how another PC (or a reinstall) finds the same folder.",
            );
        }

        let is_entire = matches!(game.sync_selection, SyncSelectionMode::EntireFolder);
        ui.horizontal_wrapped(|ui| {
            if ui.radio(is_entire, "Everything in the folder").clicked() && !is_entire {
                self.with_game_mut(&id, |g| {
                    g.sync_selection = SyncSelectionMode::EntireFolder
                });
            }
            if ui
                .radio(!is_entire, "Only selected files / patterns")
                .clicked()
                && is_entire
            {
                let all = self.available_files_cache.clone();
                self.with_game_mut(&id, |g| {
                    g.sync_selection = SyncSelectionMode::SelectedFiles(all)
                });
            }
        });
        if let SyncSelectionMode::SelectedFiles(selected) = &game.sync_selection {
            let patterns: Vec<&String> = selected
                .iter()
                .filter(|s| crate::pattern::has_glob_chars(s))
                .collect();
            if !patterns.is_empty() {
                ui.small(format!(
                    "Patterns: {}",
                    patterns
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            let mut set: BTreeSet<String> = selected.iter().cloned().collect();
            let mut changed = false;
            let mut new_excludes: Vec<String> = Vec::new();
            let matcher = crate::pattern::PatternSet::new(selected);
            egui::ScrollArea::vertical()
                .id_salt("selected_files_checklist")
                .max_height(140.0)
                .show(ui, |ui| {
                    for f in &self.available_files_cache {
                        let mut checked = matcher.matches(f);
                        if ui
                            .checkbox(
                                &mut checked,
                                egui::RichText::new(f).monospace().small(),
                            )
                            .changed()
                        {
                            if checked {
                                set.insert(f.clone());
                            } else if !set.remove(f) {
                                // Covered by a pattern: exclude it explicitly instead.
                                new_excludes.push(f.clone());
                            }
                            changed = true;
                        }
                    }
                });
            if changed {
                let list: Vec<String> = set.into_iter().collect();
                self.with_game_mut(&id, |g| {
                    g.sync_selection = SyncSelectionMode::SelectedFiles(list);
                    for f in new_excludes {
                        if !g.exclude_globs.contains(&f) {
                            g.exclude_globs.push(f);
                        }
                    }
                });
                self.exclude_buffer = None;
            }
        }

        // Extra folders.
        ui.add_space(10.0);
        ui.strong("More folders for this game");
        ui.small(
            egui::RichText::new(
                "Settings, a second save location, or mod configuration. \"Same for every profile\" folders are not swapped when you switch profile.",
            )
            .color(pal.text_3),
        );
        let mut remove_root: Option<usize> = None;
        let mut root_edits: Vec<(usize, bool, bool)> = Vec::new();
        for (i, root) in game.extra_roots.iter().enumerate() {
            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let mut enabled = root.enabled;
                    let mut shared = root.shared_across_profiles;
                    let c1 = ui.checkbox(&mut enabled, "").changed();
                    render_badge(
                        ui,
                        pal,
                        root.kind.display_name(),
                        if root.enabled {
                            BadgeStyle::Accent
                        } else {
                            BadgeStyle::Subtle
                        },
                    );
                    let display_label = root
                        .steam_account_id
                        .as_ref()
                        .map(|account| self.steam_account_display(account))
                        .unwrap_or_else(|| root.label.clone());
                    ui.label(display_label);
                    let c2 =
                        ui.checkbox(&mut shared, "Same for every profile").changed();
                    if c1 || c2 {
                        root_edits.push((i, enabled, shared));
                    }
                    if ui.small_button("Open").clicked() {
                        actions.push(GameAction::OpenFolder(root.path.clone()));
                    }
                    if ui.small_button("Remove").clicked() {
                        remove_root = Some(i);
                    }
                });
                let include = if root.include.is_empty() {
                    String::new()
                } else {
                    format!("   only: {}", root.include.join(", "))
                };
                ui.label(
                    egui::RichText::new(format!("{}{include}", root.path.display()))
                        .monospace()
                        .small()
                        .color(pal.text_3),
                );
            });
        }
        if !root_edits.is_empty() || remove_root.is_some() {
            self.with_game_mut(&id, |g| {
                for (i, enabled, shared) in root_edits {
                    if let Some(r) = g.extra_roots.get_mut(i) {
                        r.enabled = enabled;
                        r.shared_across_profiles = shared;
                    }
                }
                if let Some(i) = remove_root {
                    g.extra_roots.remove(i);
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("add_root_kind")
                .selected_text(self.add_root_kind.display_name())
                .show_ui(ui, |ui| {
                    for k in [RootKind::Saves, RootKind::Config, RootKind::Mods] {
                        ui.selectable_value(
                            &mut self.add_root_kind,
                            k,
                            k.display_name(),
                        );
                    }
                });
            if ui.button("Add folder...").clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                let kind = self.add_root_kind;
                self.with_game_mut(&id, |g| {
                    let base = match kind {
                        RootKind::Saves => "saves",
                        RootKind::Config => "config",
                        RootKind::Mods => "mods",
                    };
                    let mut rid = base.to_string();
                    let mut n = 2;
                    while rid == crate::models::PRIMARY_ROOT_ID
                        || g.extra_roots.iter().any(|r| r.id == rid)
                    {
                        rid = format!("{base}_{n}");
                        n += 1;
                    }
                    let template = tokenize_path(&dir, &PathContext::for_game(g));
                    g.extra_roots.push(SaveRoot {
                        id: rid,
                        label: dir
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| kind.display_name().to_string()),
                        kind,
                        path: dir,
                        enabled: true,
                        shared_across_profiles: kind != RootKind::Saves,
                        template,
                        ..Default::default()
                    });
                });
            }
        });

        // Excludes.
        ui.add_space(10.0);
        ui.strong("Never back up");
        ui.small(
            egui::RichText::new(
                "One pattern per line, e.g. autosave*  or  Screenshots  or  **/*.log",
            )
            .color(pal.text_3),
        );
        if self.exclude_buffer.as_ref().map(|(g, _)| g) != Some(&id) {
            self.exclude_buffer = Some((id.clone(), game.exclude_globs.join("\n")));
        }
        if let Some((_, text)) = self.exclude_buffer.as_mut() {
            let resp = ui.add(
                egui::TextEdit::multiline(text)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            if resp.lost_focus() {
                let list: Vec<String> = text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
                if list != game.exclude_globs {
                    self.with_game_mut(&id, |g| g.exclude_globs = list);
                }
            }
        }

        // Mods.
        ui.add_space(10.0);
        ui.strong("Mod list");
        ui.small(
            egui::RichText::new(
                "SaveVault records which mods are installed with every snapshot and warns you before restoring a save made with a different setup. Only names are recorded, mod files are not copied.",
            )
            .color(pal.text_3),
        );
        let mut remove_mod: Option<usize> = None;
        let mut mod_toggles: Vec<(usize, bool)> = Vec::new();
        for (i, m) in game.mod_sources.iter().enumerate() {
            ui.horizontal_wrapped(|ui| {
                let mut enabled = m.enabled;
                if ui.checkbox(&mut enabled, &m.label).changed() {
                    mod_toggles.push((i, enabled));
                }
                ui.label(
                    egui::RichText::new(m.path.display().to_string())
                        .monospace()
                        .small()
                        .color(pal.text_3),
                );
                if ui.small_button("Remove").clicked() {
                    remove_mod = Some(i);
                }
            });
        }
        if game.mod_sources.is_empty() {
            ui.small("No mod folders found for this game.");
        } else if let Some(fp) = scan_mod_fingerprint_cached(self, game) {
            ui.small(format!("{fp} mod entr(ies) installed right now."));
        }
        if !mod_toggles.is_empty() || remove_mod.is_some() {
            self.with_game_mut(&id, |g| {
                for (i, e) in mod_toggles {
                    if let Some(m) = g.mod_sources.get_mut(i) {
                        m.enabled = e;
                    }
                }
                if let Some(i) = remove_mod {
                    g.mod_sources.remove(i);
                }
            });
            self.mods_cache = None;
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Add mods folder...").clicked()
                && let Some(dir) = rfd::FileDialog::new().pick_folder()
            {
                self.with_game_mut(&id, |g| {
                    g.mod_sources.push(ModSource {
                        label: dir
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "Mods".to_string()),
                        path: dir,
                        kind: ModSourceKind::Folder,
                        enabled: true,
                    });
                });
                self.mods_cache = None;
            }
            if ui
                .button("Add load order file...")
                .on_hover_text(
                    "plugins.txt, loadorder.txt, a Mod Organizer modlist.txt, ...",
                )
                .clicked()
                && let Some(file) = rfd::FileDialog::new().pick_file()
            {
                self.with_game_mut(&id, |g| {
                    g.mod_sources.push(ModSource {
                        label: "Load order".to_string(),
                        path: file,
                        kind: ModSourceKind::ListFile,
                        enabled: true,
                    });
                });
                self.mods_cache = None;
            }
        });
    }

    fn detail_advanced(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &GameEntry,
        actions: &mut Vec<GameAction>,
    ) {
        let id = game.id.clone();
        let global_rate = self.config.global_sync_rate;

        let mut enabled = game.enabled;
        if ui.checkbox(&mut enabled, "Protect this game").changed() {
            self.with_game_mut(&id, |g| g.enabled = enabled);
        }

        ui.horizontal_wrapped(|ui| {
            ui.label("Check for changes:");
            let mut rate = game.sync_rate_override;
            let current = match rate {
                None => {
                    format!("Like everything else ({})", global_rate.display_label())
                }
                Some(r) => r.display_label(),
            };
            let mut changed = false;
            egui::ComboBox::from_id_salt("game_sync_rate")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    changed |= ui
                        .selectable_value(
                            &mut rate,
                            None,
                            format!(
                                "Like everything else ({})",
                                global_rate.display_label()
                            ),
                        )
                        .changed();
                    for (val, text) in [
                        (SyncRate::OnStartup, "When SaveVault starts"),
                        (SyncRate::Manual, "Only when I click"),
                        (SyncRate::EveryMinutes(5), "Every 5 min"),
                        (SyncRate::EveryMinutes(15), "Every 15 min"),
                        (SyncRate::EveryMinutes(60), "Every hour"),
                    ] {
                        changed |=
                            ui.selectable_value(&mut rate, Some(val), text).changed();
                    }
                });
            if changed {
                self.with_game_mut(&id, |g| g.sync_rate_override = rate);
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.label("When I close the game:");
            let mut choice = game.backup_on_exit;
            let global = self.config.backup_on_game_exit;
            let text = |c: Option<bool>| match c {
                None => format!(
                    "Like everything else ({})",
                    if global { "snapshot" } else { "nothing" }
                ),
                Some(true) => "Always take a snapshot".to_string(),
                Some(false) => "Do nothing".to_string(),
            };
            let mut changed = false;
            egui::ComboBox::from_id_salt("game_exit_backup")
                .selected_text(text(choice))
                .show_ui(ui, |ui| {
                    for c in [None, Some(true), Some(false)] {
                        changed |=
                            ui.selectable_value(&mut choice, c, text(c)).changed();
                    }
                });
            if changed {
                self.with_game_mut(&id, |g| g.backup_on_exit = choice);
            }
        });

        let multi = find_multi_provider_groups(&self.config.games);
        if let Some(stores) = multi.get(&game.game_slug) {
            let names: Vec<&str> = stores.iter().map(|p| p.display_name()).collect();
            let mut linked = game.sync_across_providers;
            if ui
                .checkbox(&mut linked, format!("Share saves between my copies on {}", names.join(" and ")))
                .on_hover_text("The newest saves are copied to the other store's save folder on every snapshot")
                .changed()
            {
                let slug = game.game_slug.clone();
                for g in &mut self.config.games {
                    if g.game_slug == slug {
                        g.sync_across_providers = linked;
                    }
                }
                self.persist_config();
            }
        }

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Export saves as .zip...").on_hover_text("To share with a friend or keep elsewhere").clicked() {
                actions.push(GameAction::Export);
            }
            if ui.button("Detect location again").clicked() {
                self.with_game_mut(&id, |g| {
                    if g.detection.as_ref().is_some_and(|d| d.source == DetectionSource::Manual) {
                        g.detection = None;
                    }
                });
                actions.push(GameAction::Rescan);
            }
            if ui.button("Stop tracking this game...").clicked() {
                actions.push(GameAction::Remove);
            }
            if danger_button(ui, pal, !self.busy && game.trial.is_none(), "Delete all backups...")
                .on_hover_text("Permanently erase all snapshots, safety zips, and trial logs for this game (never deletes live saves)")
                .on_disabled_hover_text("End the temporary trial first.")
                .clicked()
            {
                actions.push(GameAction::PurgeBackups);
            }
        });

        ui.add_space(10.0);
        ui.strong("Safety backups");
        ui.small(
            egui::RichText::new(
                "Before SaveVault replaces files in the save folder (restore, profile switch, newer cloud saves) it keeps a zip of what was there.",
            )
            .color(pal.text_3),
        );
        if self.safety_cache.as_ref().map(|(g, _)| g) != Some(&id) {
            self.safety_cache =
                Some((id.clone(), list_safety_backups(&self.config, game)));
        }
        let backups = self
            .safety_cache
            .as_ref()
            .map(|(_, b)| b.clone())
            .unwrap_or_default();
        if backups.is_empty() {
            ui.small("None yet.");
        }
        for b in backups.iter().take(20) {
            ui.horizontal_wrapped(|ui| {
                ui.label(b.created.format("%Y-%m-%d %H:%M").to_string());
                ui.label(egui::RichText::new(format!("{} · {}", b.reason, human_bytes(b.bytes))).small().color(pal.text_3));
                if ui
                    .small_button("Put back")
                    .on_hover_text("Copies these files back into the save folder (a new safety backup of the current files is made first)")
                    .clicked()
                {
                    actions.push(GameAction::Undo(b.path.clone()));
                }
                if ui.small_button("Show file").clicked() {
                    actions.push(GameAction::OpenFolder(b.path.clone()));
                }
                if self.confirm_delete_safety.as_ref() == Some(&b.path) {
                    if ui
                        .small_button(egui::RichText::new("Delete?").color(pal.error_fg).strong())
                        .clicked()
                    {
                        actions.push(GameAction::DeleteSafetyBackup(b.path.clone()));
                    }
                    if ui.small_button("Cancel").clicked() {
                        self.confirm_delete_safety = None;
                    }
                } else if ui
                    .small_button(egui::RichText::new("Delete").color(pal.error_fg))
                    .on_hover_text("Permanently delete this safety backup zip")
                    .clicked()
                {
                    self.confirm_delete_safety = Some(b.path.clone());
                }
            });
        }
        ui.small(
            egui::RichText::new(format!(
                "Folder: {}",
                safety_root(&self.config).display()
            ))
            .monospace()
            .color(pal.text_3),
        );
        self.render_trial_history(ui, pal, game, actions);
    }
}

/// Compact monospace pill displaying a save size in bytes; tints amber when `heavy`.
fn render_size_pill(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    bytes: u64,
    heavy: bool,
) -> egui::Response {
    let size_color = if heavy { pal.warn_fg } else { pal.text_2 };
    let pill_stroke = if heavy { pal.warn_fg } else { pal.border_glass };
    egui::Frame::new()
        .fill(pal.surface_solid_1)
        .stroke(egui::Stroke::new(1.0, pill_stroke))
        .corner_radius(egui::CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(human_bytes(bytes))
                        .monospace()
                        .small()
                        .color(size_color),
                )
                .selectable(false),
            );
        })
        .response
}

struct SnapshotRowMeta {
    is_first: bool,
    is_latest: bool,
    is_actual_latest: bool,
    is_only: bool,
    is_busy: bool,
    in_trial: bool,
    can_try: bool,
    snap_size: Option<u64>,
    prev_size: Option<u64>,
    large_threshold_bytes: u64,
}

fn render_snapshot_header_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    game_id: &GameId,
    c: &CommitInfo,
    meta: &SnapshotRowMeta,
) -> (Option<GameAction>, bool) {
    let mut action = None;
    let mut toggle_label_edit = false;
    split_header_row(
        ui,
        ("snapshot_header", game_id.as_str(), c.commit_hash.as_str()),
        28.0,
        260.0,
        false,
        |ui| {
            ui.label(
                egui::RichText::new(relative_time(c.unix_time))
                    .strong()
                    .color(if meta.is_first {
                        pal.accent_text
                    } else {
                        pal.text_1
                    }),
            )
            .on_hover_text(&c.timestamp);
            if let Some(bytes) = meta.snap_size {
                let heavy = bytes >= meta.large_threshold_bytes;
                render_size_pill(ui, pal, bytes, heavy)
                    .on_hover_text(snapshot_size_tooltip(bytes, meta.prev_size));
            }
            if meta.is_latest {
                render_badge(ui, pal, "LATEST", BadgeStyle::Subtle);
            }
            if let Some(lbl) = &c.label {
                render_badge(ui, pal, lbl, BadgeStyle::Accent);
            }
            if let Some(m) = &c.machine {
                render_badge(ui, pal, m, BadgeStyle::Subtle);
            }
        },
        |ui| {
            ui.push_id(
                ("snapshot_actions", game_id.as_str(), c.commit_hash.as_str()),
                |ui| {
                    egui::containers::menu::MenuButton::from_button(
                        egui::Button::new("Actions ▾"),
                    )
                    .ui(ui, |ui| {
                        ui.set_min_width(180.0);
                        if ui
                            .add_enabled(
                                !meta.is_busy && !meta.in_trial,
                                egui::Button::new(
                                    egui::RichText::new("Restore...")
                                        .color(pal.accent_text),
                                ),
                            )
                            .on_disabled_hover_text("End the temporary trial first.")
                            .clicked()
                        {
                            action = Some(GameAction::Restore(c.clone()));
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                meta.can_try,
                                egui::Button::new("Use temporarily..."),
                            )
                            .on_hover_text(
                                "Try this save for a while, then go back to your current saves (when the game closes, when SaveVault closes, or when you choose)",
                            )
                            .clicked()
                        {
                            action = Some(GameAction::UseTemporarily(c.clone()));
                            ui.close();
                        }
                        if ui
                            .button("New profile from this")
                            .on_hover_text(
                                "Branch off: keep playing from here as a separate character / run",
                            )
                            .clicked()
                        {
                            action = Some(GameAction::BranchProfile(c.clone()));
                            ui.close();
                        }
                        let label_text = if c.label.is_some() {
                            "Edit label"
                        } else {
                            "Add label"
                        };
                        if ui.button(label_text).clicked() {
                            toggle_label_edit = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .add_enabled(
                                !meta.is_busy && !meta.in_trial,
                                egui::Button::new(
                                    egui::RichText::new("Delete...")
                                        .color(pal.error_fg),
                                ),
                            )
                            .on_hover_text(
                                "Permanently remove this snapshot from SaveVault history (never deletes live saves)",
                            )
                            .on_disabled_hover_text("End the temporary trial first.")
                            .clicked()
                        {
                            action = Some(GameAction::DeleteSnapshot {
                                commit: c.clone(),
                                is_latest: meta.is_actual_latest,
                                is_only: meta.is_only,
                            });
                            ui.close();
                        }
                    });
                },
            );
        },
    );
    (action, toggle_label_edit)
}

fn snapshot_size_tooltip(bytes: u64, prev_bytes: Option<u64>) -> String {
    let mut tip = format!(
        "Uncompressed save size at this snapshot: {}",
        human_bytes(bytes)
    );
    if let Some(prev) = prev_bytes {
        if bytes > prev {
            tip.push_str(&format!(
                " (+{} vs previous snapshot)",
                human_bytes(bytes - prev)
            ));
        } else if bytes < prev {
            tip.push_str(&format!(
                " (-{} vs previous snapshot)",
                human_bytes(prev - bytes)
            ));
        } else if bytes > 0 {
            tip.push_str(" (same total size as previous snapshot)");
        }
    }
    tip.push_str("\nStored compressed and deduplicated in Git history.");
    tip
}

/// Counts installed mod entries for the selected game, cached until the game changes.
fn scan_mod_fingerprint_cached(
    app: &mut SaveVaultApp,
    game: &GameEntry,
) -> Option<usize> {
    if app.mods_cache.as_ref().map(|(id, _)| id) != Some(&game.id) {
        let count = scan_mod_fingerprint(&game.mod_sources).map(|f| f.entries.len());
        app.mods_cache = Some((game.id.clone(), count));
    }
    app.mods_cache.as_ref().and_then(|(_, c)| *c)
}

/// Distributes bar widths proportionally across `[live, snapshots, safety]`, ensuring any
/// non-zero category stays visible (`>= min_seg`) without exceeding `total_w`.
fn compute_storage_segments(values: &[u64; 3], total_w: f32, min_seg: f32) -> [f32; 3] {
    let total: u64 = values.iter().copied().sum();
    if total == 0 || total_w <= 0.0 {
        return [0.0; 3];
    }
    let non_zero = values.iter().filter(|&&v| v > 0).count();
    let min_w = min_seg.min(total_w / non_zero as f32);
    let remaining = (total_w - min_w * non_zero as f32).max(0.0);
    let mut out = [0.0; 3];
    for (i, &val) in values.iter().enumerate() {
        if val > 0 {
            out[i] = min_w + remaining * (val as f64 / total as f64) as f32;
        }
    }
    out
}

fn format_snapshot_storage_detail(
    snap_count: usize,
    snap_bytes: u64,
    snap_raw_bytes: u64,
    stats_loaded: bool,
) -> String {
    if stats_loaded && snap_raw_bytes > snap_bytes {
        format!("{snap_count} saved · {} raw", human_bytes(snap_raw_bytes))
    } else {
        format!("{snap_count} saved")
    }
}

fn render_storage_stat(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    swatch: egui::Color32,
    label: &str,
    size_text: String,
    detail: String,
    tooltip: Option<&str>,
) {
    let resp = ui
        .vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 2.0, swatch);
                ui.label(egui::RichText::new(label).small().color(pal.text_3));
            });
            ui.label(
                egui::RichText::new(size_text)
                    .monospace()
                    .strong()
                    .color(pal.text_1),
            );
            ui.small(egui::RichText::new(detail).color(pal.text_3));
        })
        .response;
    if let Some(tip) = tooltip {
        resp.on_hover_text(tip);
    }
}

fn render_storage_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    live: Option<&LiveState>,
    storage: Option<&GameStorageStats>,
    stats_loaded: bool,
) {
    let live_bytes = live.map_or(0, |l| l.bytes);
    let live_files = live.map_or(0, |l| l.files);
    let snap_bytes = storage.map_or(0, |s| s.snapshot_bytes);
    let snap_raw_bytes = storage.map_or(0, |s| s.snapshot_raw_bytes);
    let snap_count = storage.map_or(0, |s| s.snapshot_count);
    let safety_bytes = storage.map_or(0, |s| s.safety_bytes);
    let safety_count = storage.map_or(0, |s| s.safety_count);
    let vault_bytes = snap_bytes.saturating_add(safety_bytes);

    glass_frame_2(pal).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                ui.strong("Storage");
            },
            |ui| {
                let header_right = if stats_loaded {
                    format!("Vault on disk: {}", human_bytes(vault_bytes))
                } else {
                    "Calculating vault size...".to_string()
                };
                let label_resp = ui.label(
                    egui::RichText::new(header_right)
                        .monospace()
                        .small()
                        .color(pal.text_2),
                );
                if stats_loaded {
                    label_resp.on_hover_text(format!(
                        "Compressed Git history ({} on disk vs {} unique uncompressed across {} snapshot(s)) + safety zips ({}). Live saves on disk: {}.",
                        human_bytes(snap_bytes),
                        human_bytes(snap_raw_bytes),
                        snap_count,
                        human_bytes(safety_bytes),
                        human_bytes(live_bytes),
                    ));
                }
            },
        );
        ui.add_space(4.0);

        let bar_w = ui.available_width().max(40.0);
        let (bar_rect, _) =
            ui.allocate_exact_size(egui::vec2(bar_w, 7.0), egui::Sense::hover());
        ui.painter().rect_filled(bar_rect, 3.5, pal.border_glass);
        let segs = compute_storage_segments(
            &[live_bytes, snap_bytes, safety_bytes],
            bar_w,
            4.0,
        );
        let colors = [pal.accent, pal.ok_fg, pal.warn_fg];
        let mut x = bar_rect.left();
        for (&w, &color) in segs.iter().zip(colors.iter()) {
            if w > 0.0 {
                let seg_rect = egui::Rect::from_min_max(
                    egui::pos2(x, bar_rect.top()),
                    egui::pos2((x + w).min(bar_rect.right()), bar_rect.bottom()),
                );
                ui.painter().rect_filled(seg_rect, 2.0, color);
                x += w;
            }
        }
        ui.add_space(5.0);

        let snap_size = if stats_loaded {
            human_bytes(snap_bytes)
        } else {
            "...".to_string()
        };
        let snap_detail = format_snapshot_storage_detail(
            snap_count,
            snap_bytes,
            snap_raw_bytes,
            stats_loaded,
        );
        let snap_tip = stats_loaded.then(|| {
            format!(
                "Actual disk usage inside Git packs/objects ({}) after deduplication and compression.\nUnique uncompressed blobs across all {snap_count} snapshot(s): {}.",
                human_bytes(snap_bytes),
                human_bytes(snap_raw_bytes),
            )
        });
        let safety_size = if stats_loaded {
            human_bytes(safety_bytes)
        } else {
            "...".to_string()
        };
        if ui.available_width() >= 340.0 {
            ui.columns(3, |cols| {
                render_storage_stat(
                    &mut cols[0],
                    pal,
                    pal.accent,
                    "Live saves",
                    human_bytes(live_bytes),
                    format!("{live_files} file(s)"),
                    Some("Current uncompressed files in the game's live save folder."),
                );
                render_storage_stat(
                    &mut cols[1],
                    pal,
                    pal.ok_fg,
                    "Snapshots",
                    snap_size.clone(),
                    snap_detail.clone(),
                    snap_tip.as_deref(),
                );
                render_storage_stat(
                    &mut cols[2],
                    pal,
                    pal.warn_fg,
                    "Safety zips",
                    safety_size.clone(),
                    format!("{safety_count} zip(s)"),
                    None,
                );
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                render_storage_stat(
                    ui,
                    pal,
                    pal.accent,
                    "Live saves",
                    human_bytes(live_bytes),
                    format!("{live_files} file(s)"),
                    Some("Current uncompressed files in the game's live save folder."),
                );
                render_storage_stat(
                    ui,
                    pal,
                    pal.ok_fg,
                    "Snapshots",
                    snap_size,
                    snap_detail,
                    snap_tip.as_deref(),
                );
                render_storage_stat(
                    ui,
                    pal,
                    pal.warn_fg,
                    "Safety zips",
                    safety_size,
                    format!("{safety_count} zip(s)"),
                    None,
                );
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsible_panel_defaults_by_breakpoint_and_preserves_manual_toggles() {
        let mut last_compact = None;
        let mut is_open = true;

        // Compact width collapses by default on first observation.
        assert!(sync_collapsible_panel_default(
            900.0,
            COMPACT_GAMES_WIDTH,
            &mut last_compact,
            &mut is_open
        ));
        assert!(!is_open);

        // User expands manually while remaining compact -> preserved across frames.
        is_open = true;
        assert!(sync_collapsible_panel_default(
            820.0,
            COMPACT_GAMES_WIDTH,
            &mut last_compact,
            &mut is_open
        ));
        assert!(is_open);

        // Crossing into wide mode opens by default.
        assert!(!sync_collapsible_panel_default(
            1180.0,
            COMPACT_GAMES_WIDTH,
            &mut last_compact,
            &mut is_open
        ));
        assert!(is_open);

        // User collapses manually while remaining wide -> preserved across frames.
        is_open = false;
        assert!(!sync_collapsible_panel_default(
            1200.0,
            COMPACT_GAMES_WIDTH,
            &mut last_compact,
            &mut is_open
        ));
        assert!(!is_open);

        // Crossing back into compact mode collapses by default again.
        assert!(sync_collapsible_panel_default(
            980.0,
            COMPACT_GAMES_WIDTH,
            &mut last_compact,
            &mut is_open
        ));
        assert!(!is_open);
    }

    #[test]
    fn split_layout_fits_within_available_width_and_collapses_below_side_by_side_min() {
        let gap = 10.0;
        assert_eq!(
            compute_split_layout(
                860.0,
                gap,
                false,
                SIDE_BY_SIDE_MIN_WIDTH,
                0.32,
                240.0,
                440.0,
                360.0
            ),
            SplitLayout::DetailOnly { detail_w: 860.0 }
        );
        assert_eq!(
            compute_split_layout(
                620.0,
                gap,
                true,
                SIDE_BY_SIDE_MIN_WIDTH,
                0.32,
                240.0,
                440.0,
                360.0
            ),
            SplitLayout::ListOnly { list_w: 620.0 }
        );

        for avail_x in [680.0_f32, 760.0, 900.0, 1200.0, 1600.0] {
            match compute_split_layout(
                avail_x,
                gap,
                true,
                SIDE_BY_SIDE_MIN_WIDTH,
                0.32,
                240.0,
                440.0,
                360.0,
            ) {
                SplitLayout::SideBySide { list_w, detail_w } => {
                    assert!(
                        list_w + gap + detail_w <= avail_x + 0.01,
                        "avail_x={avail_x}: list_w={list_w} + gap={gap} + detail_w={detail_w} exceeded avail_x"
                    );
                    assert!(
                        detail_w >= 360.0,
                        "avail_x={avail_x}: detail_w={detail_w} below 360"
                    );
                }
                other => {
                    panic!("expected SideBySide at avail_x={avail_x}, got {other:?}")
                }
            }
        }
    }

    #[test]
    fn storage_segments_keep_small_nonzero_slices_visible_and_sum_to_bar_width() {
        assert_eq!(
            compute_storage_segments(&[0, 0, 0], 300.0, 4.0),
            [0.0, 0.0, 0.0]
        );
        let segs = compute_storage_segments(&[1_000_000_000, 1024, 512], 300.0, 4.0);
        assert!(segs[0] > segs[1]);
        assert!(segs[1] >= 4.0);
        assert!(segs[2] >= 4.0);
        let total: f32 = segs.iter().sum();
        assert!((total - 300.0).abs() < 0.01, "total={total}");

        let two = compute_storage_segments(&[4096, 0, 2048], 200.0, 4.0);
        assert_eq!(two[1], 0.0);
        assert!(two[0] > two[2] && two[2] >= 4.0);
        assert!(((two[0] + two[2]) - 200.0).abs() < 0.01);
    }

    #[test]
    fn format_snapshot_storage_detail_shows_raw_size_when_compressed() {
        assert_eq!(
            format_snapshot_storage_detail(
                24,
                25 * 1024 * 1024,
                524 * 1024 * 1024,
                true
            ),
            "24 saved · 524.0 MB raw"
        );
        assert_eq!(
            format_snapshot_storage_detail(3, 1024, 1024, true),
            "3 saved"
        );
        assert_eq!(
            format_snapshot_storage_detail(
                24,
                25 * 1024 * 1024,
                524 * 1024 * 1024,
                false
            ),
            "24 saved"
        );
    }

    #[test]
    fn timeline_snapshot_row_with_actions_dropdown_fits_narrow_widths() {
        let pal = theme::palette(ThemeMode::Dark);
        let commit = CommitInfo {
            commit_hash: "0123456789abcdef".into(),
            short_hash: "0123456".into(),
            message: "Sync steam/elden_ring".into(),
            timestamp: "2026-12-04 09:52:48 +0100".into(),
            unix_time: chrono::Utc::now().timestamp() - 7200,
            machine: Some("rog".into()),
            label: Some("After Malenia".into()),
            changed_files: vec!["ER0000.sl2".into()],
            size_bytes: Some(138 * 1024 * 1024),
        };
        let meta = SnapshotRowMeta {
            is_first: true,
            is_latest: true,
            is_actual_latest: true,
            is_only: false,
            is_busy: false,
            in_trial: false,
            can_try: true,
            snap_size: commit.size_bytes,
            prev_size: Some(110 * 1024 * 1024),
            large_threshold_bytes: 95 * 1024 * 1024,
        };
        let game_id = GameId::new("steam:elden_ring");

        for panel_width in [340.0_f32, 520.0, 760.0] {
            let ctx = egui::Context::default();
            let mut panel_rect = egui::Rect::NOTHING;
            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(panel_width + 64.0, 260.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.set_width(panel_width);
                        ui.set_max_width(panel_width);
                        let resp = ui.vertical(|ui| {
                            ui.set_width(panel_width);
                            let (act, toggle) = render_snapshot_header_row(
                                ui, &pal, &game_id, &commit, &meta,
                            );
                            assert!(act.is_none());
                            assert!(!toggle);
                        });
                        panel_rect = resp.response.rect;
                    });
                });
                out.textures_delta.clear();
            }
            assert!(
                panel_rect.width() <= panel_width + 1.0,
                "panel_width={panel_width}: got width {}",
                panel_rect.width()
            );
        }
    }
}
