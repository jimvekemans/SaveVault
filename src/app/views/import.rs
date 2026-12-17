//! Import & Restore workspace for system recovery, Ludusavi backups, shared vaults, and online saves.

use crate::app::{ImportWorkflow, RestoreAllRequest, SaveVaultApp};
use crate::models::{GameId, Provider};
use crate::portability::{
    ExternalImportRequest, OnlineSaveImportRequest, RepoInspection,
    format_repo_entry_summary,
};
use crate::sync_engine::human_bytes;
use crate::ui::{
    ActionButton, Badge, BadgeStyle, ButtonState, CardHeader, FormGrid, JizihubPalette,
    Noun, PillSelection, ScrollWheelBehavior, SegmentedPill, SplitHeader,
    TrailingActionRow, UiDensity, VerticalScroll, ViewportClass, card_title,
    glass_frame_2, panel_frame, plural, readable_column, strip_frame,
};
use eframe::egui;
use std::path::PathBuf;

impl ImportWorkflow {
    fn title(self) -> &'static str {
        match self {
            Self::SystemRecovery => "System Recovery",
            Self::Ludusavi => "Ludusavi Backups",
            Self::SharedRepo => "Shared Repository",
            Self::OnlineSave => "Online Save Import",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::SystemRecovery => "Restore tracked games on a new or reset PC",
            Self::Ludusavi => "Bring in backups exported by Ludusavi",
            Self::SharedRepo => "Browse & pull saves from another vault",
            Self::OnlineSave => "Import a downloaded file, folder, or archive",
        }
    }

    const ALL: [Self; 4] = [
        Self::SystemRecovery,
        Self::Ludusavi,
        Self::SharedRepo,
        Self::OnlineSave,
    ];
}

#[derive(Default)]
struct SharedRepoActions {
    browse_repo: bool,
    inspect_clicked: bool,
    browse_target_dir: bool,
    import_one_req: Option<(PathBuf, ExternalImportRequest)>,
    import_all_repo: Option<(PathBuf, RepoInspection)>,
}

impl SaveVaultApp {
    pub(crate) fn render_import_tab(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let density = UiDensity::from_width(ui.available_width());
        if density.viewport == ViewportClass::Wide {
            let panel_h = ui.available_height().max(320.0);
            readable_column(ui, 1040.0, |ui| {
                let rail_w = 212.0;
                let gap = ui.spacing().item_spacing.x;
                let work_w = (ui.available_width() - rail_w - gap).max(200.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(rail_w, panel_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            self.render_import_workflow_rail(ui, pal, density);
                        },
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(work_w, panel_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            VerticalScroll::new("import_workspace_scroll").show(
                                ui,
                                |ui| {
                                    self.render_active_import_workflow(ui, pal);
                                },
                            );
                        },
                    );
                });
            });
        } else {
            self.render_import_workflow_strip(ui, pal);
            ui.add_space(density.section_gap);
            VerticalScroll::new("import_workspace_scroll").show(ui, |ui| {
                readable_column(ui, 820.0, |ui| {
                    self.render_active_import_workflow(ui, pal);
                });
            });
        }
    }

    fn render_import_workflow_rail(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
    ) {
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_title(ui, pal, "Import & Restore");
            ui.small(
                egui::RichText::new("Pick how you want to bring saves in:")
                    .color(pal.text_3),
            );
            ui.add_space(6.0);
            for wf in ImportWorkflow::ALL {
                let selected = self.import_state.workflow == wf;
                let frame = import_rail_item_frame(pal, selected);
                let resp = frame
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(egui::RichText::new(wf.title()).strong().color(
                            if selected {
                                pal.accent_text
                            } else {
                                pal.text_1
                            },
                        ));
                        ui.small(egui::RichText::new(wf.summary()).color(pal.text_3));
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    self.import_state.workflow = wf;
                }
                ui.add_space(3.0);
            }
        });
    }

    fn render_import_workflow_strip(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        strip_frame(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                for wf in ImportWorkflow::ALL {
                    let selection =
                        PillSelection::from(self.import_state.workflow == wf);
                    if SegmentedPill::new(wf.title(), selection)
                        .show(ui, pal)
                        .clicked()
                    {
                        self.import_state.workflow = wf;
                    }
                }
            });
        });
    }

    fn render_active_import_workflow(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        match self.import_state.workflow {
            ImportWorkflow::SystemRecovery => {
                self.render_import_reinstate_card(ui, pal)
            }
            ImportWorkflow::Ludusavi => self.render_import_ludusavi_card(ui, pal),
            ImportWorkflow::SharedRepo => self.render_import_shared_repo_card(ui, pal),
            ImportWorkflow::OnlineSave => self.render_import_online_save_card(ui, pal),
        }
    }

    fn render_import_reinstate_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let mut browse_source = false;
        let mut browse_fallback = false;
        let mut start_restore = false;

        panel_frame(pal, UiDensity::from_width(ui.available_width())).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Restore Your Library on This PC")
                .badge("SYSTEM RECOVERY", BadgeStyle::Accent)
                .subtitle(
                    "Restores your tracked games, save labels, and save folders onto a fresh or reset computer from a SaveVault backup repository.",
                )
                .show(ui, pal);
            ui.add_space(6.0);

            self.render_reinstate_form(ui, pal, &mut browse_source, &mut browse_fallback);
            ui.add_space(8.0);
            if ActionButton::primary("Restore All Games & Save States Now")
                .state(ButtonState::from(!self.busy))
                .show(ui, pal)
                .clicked()
            {
                start_restore = true;
            }
        });

        if browse_source && let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.import_state.reinstate_source = dir.display().to_string();
        }
        if browse_fallback && let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.import_state.reinstate_fallback_dir = dir.display().to_string();
        }
        if start_restore {
            let src = (!self.import_state.reinstate_source.trim().is_empty())
                .then(|| self.import_state.reinstate_source.clone());
            let fallback =
                PathBuf::from(self.import_state.reinstate_fallback_dir.trim());
            self.restore_all_dialog = Some(RestoreAllRequest {
                source: src,
                fallback_dir: fallback,
            });
        }
    }

    fn render_reinstate_form(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        browse_source: &mut bool,
        browse_fallback: &mut bool,
    ) {
        FormGrid::new("import_recovery_grid")
            .label_width(160.0)
            .max_width(800.0)
            .show(ui, pal, |rows| {
                rows.row("Source repository", |ui| {
                    TrailingActionRow::new("recovery_source_row")
                        .stack_below(420.0)
                        .show(
                            ui,
                            |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.import_state.reinstate_source,
                                    )
                                    .hint_text("Git URL or local folder (leave blank for current)")
                                    .desired_width(ui.available_width()),
                                );
                            },
                            |ui| {
                                if ui.button("Browse Local Repo...").clicked() {
                                    *browse_source = true;
                                }
                            },
                        );
                });

                rows.row("Fallback saves folder", |ui| {
                    TrailingActionRow::new("recovery_fallback_row")
                        .stack_below(420.0)
                        .show(
                            ui,
                            |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.import_state.reinstate_fallback_dir,
                                    )
                                    .hint_text("Used when a game is not installed on this PC yet")
                                    .desired_width(ui.available_width()),
                                );
                            },
                            |ui| {
                                if ui.button("Browse...").clicked() {
                                    *browse_fallback = true;
                                }
                            },
                        );
                });
            });
    }

    /// Bring saves over from a Ludusavi backup folder.
    fn render_import_ludusavi_card(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let mut pick = false;
        let mut import: Option<(PathBuf, GameId)> = None;

        panel_frame(pal, UiDensity::from_width(ui.available_width())).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Import from Ludusavi")
                .badge("BACKUP FOLDER", BadgeStyle::Subtle)
                .subtitle(
                    "Choose the folder where Ludusavi stores backups. Each game's newest saves are placed into its matching SaveVault game; current saves are zipped first and nothing is deleted.",
                )
                .show(ui, pal);
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                if ActionButton::primary("Choose Ludusavi Backup Folder...")
                    .state(ButtonState::from(!self.busy))
                    .show(ui, pal)
                    .clicked()
                {
                    pick = true;
                }
                if let Some(folder) = &self.ludusavi_folder {
                    ui.label(
                        egui::RichText::new(folder.display().to_string())
                            .monospace()
                            .small()
                            .color(pal.text_2),
                    );
                }
            });

            if let Some(err) = &self.ludusavi_error {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(err).small().color(pal.warn_fg));
            }

            if !self.ludusavi_games.is_empty() {
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);
                for (game, tracked) in &self.ludusavi_games {
                    self.render_ludusavi_game_row(ui, pal, game, tracked.as_ref(), &mut import);
                    ui.add_space(4.0);
                }
            }
        });

        if pick && let Some(folder) = rfd::FileDialog::new().pick_folder() {
            self.ludusavi_folder = Some(folder);
            self.refresh_ludusavi_folder();
        }
        if let Some((dir, id)) = import {
            self.start_ludusavi_import(dir, id);
        }
    }

    fn render_ludusavi_game_row(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        game: &crate::ludusavi_import::LudusaviGame,
        tracked: Option<&GameId>,
        import: &mut Option<(PathBuf, GameId)>,
    ) {
        let meta = format!(
            "{}, {}{}",
            plural(game.files, Noun::FILE),
            human_bytes(game.bytes),
            game.latest
                .map(|t| format!(", {}", t.format("%Y-%m-%d")))
                .unwrap_or_default()
        );
        glass_frame_2(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    ui.strong(&game.name);
                    ui.small(egui::RichText::new(&meta).color(pal.text_3));
                },
                |ui| match tracked {
                    Some(id) => {
                        let name = self
                            .config
                            .games
                            .iter()
                            .find(|g| g.id == id)
                            .map(|g| {
                                format!("{} ({})", g.name, g.provider.display_name())
                            })
                            .unwrap_or_else(|| id.to_string());
                        if ui
                            .add_enabled(!self.busy, egui::Button::new("Import"))
                            .on_hover_text(format!("Into {name}"))
                            .clicked()
                        {
                            *import = Some((game.dir.clone(), id.clone()));
                        }
                    }
                    None => {
                        ui.label(
                            egui::RichText::new("No matching tracked game")
                                .small()
                                .color(pal.text_3),
                        );
                    }
                },
            );
        });
    }

    fn render_import_shared_repo_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let mut actions = SharedRepoActions::default();

        panel_frame(pal, UiDensity::from_width(ui.available_width())).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Import from a Shared Repository")
                .badge("SHARED VAULT", BadgeStyle::Subtle)
                .subtitle(
                    "Inspect another user's repository (Git URL or local clone), browse its commit history and labeled save states, and bring any snapshot into your library.",
                )
                .show(ui, pal);
            ui.add_space(6.0);

            self.render_shared_repo_source_form(ui, pal, &mut actions);
            ui.add_space(8.0);

            glass_frame_2(pal).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let Some(inspection) = self.import_state.ext_inspection.clone() else {
                    render_shared_repo_empty_guide(ui, pal);
                    return;
                };
                if inspection.games.is_empty() {
                    ui.label("No game save folders detected in this repository.");
                    return;
                }
                self.render_shared_repo_inspection(ui, pal, &inspection, &mut actions);
            });
        });

        self.apply_shared_repo_actions(actions);
    }

    fn render_shared_repo_source_form(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        actions: &mut SharedRepoActions,
    ) {
        let can_inspect =
            !self.busy && !self.import_state.ext_repo_source.trim().is_empty();
        FormGrid::new("import_shared_source_grid")
            .label_width(150.0)
            .max_width(800.0)
            .show(ui, pal, |rows| {
                rows.row("Repository URL or folder", |ui| {
                    TrailingActionRow::new("shared_repo_source_row")
                        .stack_below(460.0)
                        .show(
                            ui,
                            |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.import_state.ext_repo_source,
                                    )
                                    .hint_text("https://github.com/user/saves.git or local folder")
                                    .desired_width(ui.available_width()),
                                );
                            },
                            |ui| {
                                if ActionButton::secondary("Inspect Repository")
                                    .state(ButtonState::from(can_inspect))
                                    .show(ui, pal)
                                    .clicked()
                                {
                                    actions.inspect_clicked = true;
                                }
                                if ui.button("Browse...").clicked() {
                                    actions.browse_repo = true;
                                }
                            },
                        );
                });
            });
    }

    fn render_shared_repo_inspection(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        inspection: &RepoInspection,
        actions: &mut SharedRepoActions,
    ) {
        FormGrid::new("shared_repo_target_grid")
            .label_width(150.0)
            .max_width(780.0)
            .show(ui, pal, |rows| {
                rows.row("Discovered game", |ui| {
                    self.render_shared_game_combo(ui, inspection);
                });
            });

        let Some(sel_id) = self.import_state.ext_selected_game_id.clone() else {
            return;
        };
        let Some(src_game) = inspection.games.iter().find(|g| g.id == sel_id).cloned()
        else {
            return;
        };
        let commits = self
            .import_state
            .ext_game_commits
            .get(&sel_id)
            .cloned()
            .unwrap_or_default();

        self.render_shared_commit_form(ui, pal, &commits, actions);
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if ActionButton::primary("Import Selected Game State")
                .state(ButtonState::from(!self.busy))
                .show(ui, pal)
                .clicked()
            {
                let req = ExternalImportRequest {
                    source_game: src_game.clone(),
                    commit_hash: self.import_state.ext_selected_commit.clone(),
                    target_provider: self.import_state.ext_target_provider,
                    target_save_dir: PathBuf::from(
                        self.import_state.ext_target_save_dir.trim(),
                    ),
                    custom_label: (!self
                        .import_state
                        .ext_custom_label
                        .trim()
                        .is_empty())
                    .then(|| self.import_state.ext_custom_label.trim().to_string()),
                };
                actions.import_one_req = Some((inspection.repo_path.clone(), req));
            }
            if ActionButton::secondary("Import All Games (Latest)")
                .state(ButtonState::from(!self.busy))
                .show(ui, pal)
                .clicked()
            {
                actions.import_all_repo =
                    Some((inspection.repo_path.clone(), inspection.clone()));
            }
        });

        ui.add_space(6.0);
        ui.separator();
        self.render_shared_commit_history(ui, pal, &sel_id, &commits);
    }

    fn render_shared_game_combo(
        &mut self,
        ui: &mut egui::Ui,
        inspection: &RepoInspection,
    ) {
        let selected_summary = self
            .import_state
            .ext_selected_game_id
            .as_ref()
            .and_then(|id| inspection.games.iter().find(|g| g.id == id))
            .map(format_repo_entry_summary)
            .unwrap_or_else(|| "Select a game...".to_string());

        egui::ComboBox::from_id_salt("ext_repo_game_select")
            .width(ui.available_width().clamp(180.0, 460.0))
            .selected_text(selected_summary)
            .show_ui(ui, |ui| {
                for g in &inspection.games {
                    let txt = format_repo_entry_summary(g);
                    if ui
                        .selectable_value(
                            &mut self.import_state.ext_selected_game_id,
                            Some(g.id.clone()),
                            txt,
                        )
                        .changed()
                    {
                        self.import_state.ext_selected_commit = None;
                        self.import_state.ext_target_provider = g.provider;
                        self.import_state.ext_target_save_dir = PathBuf::from(
                            self.import_state.reinstate_fallback_dir.trim(),
                        )
                        .join(g.provider.slug())
                        .join(&g.game_slug)
                        .display()
                        .to_string();
                    }
                }
            });
    }

    fn render_shared_commit_form(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        commits: &[crate::models::CommitInfo],
        actions: &mut SharedRepoActions,
    ) {
        FormGrid::new("shared_repo_commit_grid")
            .label_width(150.0)
            .max_width(780.0)
            .show(ui, pal, |rows| {
                rows.row("Save state / commit", |ui| {
                    render_shared_commit_combo(
                        ui,
                        &mut self.import_state.ext_selected_commit,
                        commits,
                    );
                });
                rows.row("Target store", |ui| {
                    egui::ComboBox::from_id_salt("ext_target_provider")
                        .width(180.0_f32.min(ui.available_width()))
                        .selected_text(
                            self.import_state.ext_target_provider.display_name(),
                        )
                        .show_ui(ui, |ui| {
                            for &p in Provider::all() {
                                ui.selectable_value(
                                    &mut self.import_state.ext_target_provider,
                                    p,
                                    p.display_name(),
                                );
                            }
                        });
                });
                rows.row("Custom label", |ui| {
                    ui.add(
                        egui::TextEdit::singleline(
                            &mut self.import_state.ext_custom_label,
                        )
                        .hint_text("Keep original or override...")
                        .desired_width(ui.available_width().min(360.0)),
                    );
                });
                rows.row("Target save folder", |ui| {
                    TrailingActionRow::new("ext_target_dir_row")
                        .stack_below(380.0)
                        .show(
                            ui,
                            |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.import_state.ext_target_save_dir,
                                    )
                                    .desired_width(ui.available_width()),
                                );
                            },
                            |ui| {
                                if ui.button("Browse...").clicked() {
                                    actions.browse_target_dir = true;
                                }
                            },
                        );
                });
            });
    }

    fn render_shared_commit_history(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        sel_id: &GameId,
        commits: &[crate::models::CommitInfo],
    ) {
        ui.horizontal(|ui| {
            card_title(ui, pal, &format!("Commit History ({})", commits.len()));
            if self.import_state.ext_selected_commit.is_some()
                && ui.small_button("Use Latest (HEAD)").clicked()
            {
                self.import_state.ext_selected_commit = None;
            }
        });
        ui.add_space(4.0);
        if commits.is_empty() {
            ui.small(
                egui::RichText::new("No commits found for this game.")
                    .color(pal.text_3),
            );
            return;
        }
        for c in commits {
            let selected = self.import_state.ext_selected_commit.as_deref()
                == Some(c.commit_hash.as_str());
            if render_shared_commit_card(ui, pal, sel_id, c, selected).clicked() {
                self.import_state.ext_selected_commit = Some(c.commit_hash.clone());
            }
            ui.add_space(3.0);
        }
    }

    fn apply_shared_repo_actions(&mut self, actions: SharedRepoActions) {
        if actions.browse_repo
            && let Some(dir) = rfd::FileDialog::new().pick_folder()
        {
            self.import_state.ext_repo_source = dir.display().to_string();
        }
        if actions.inspect_clicked {
            self.start_inspect_external(self.import_state.ext_repo_source.clone());
        }
        if actions.browse_target_dir
            && let Some(dir) = rfd::FileDialog::new().pick_folder()
        {
            self.import_state.ext_target_save_dir = dir.display().to_string();
        }
        if let Some((repo, req)) = actions.import_one_req {
            self.start_external_import(repo, req);
        }
        if let Some((repo, insp)) = actions.import_all_repo {
            self.start_external_import_all(repo, insp);
        }
    }

    fn render_import_online_save_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let mut pick_file = false;
        let mut pick_folder = false;
        let mut browse_target = false;
        let mut import_req: Option<OnlineSaveImportRequest> = None;

        panel_frame(pal, UiDensity::from_width(ui.available_width())).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Import Downloaded Save File or Archive")
                .badge("ONLINE SAVE", BadgeStyle::Accent)
                .subtitle(
                    "Bring a downloaded save file, folder, or .zip / .tar.gz archive into an existing or new game. Optionally back up current saves first.",
                )
                .show(ui, pal);
            ui.add_space(6.0);

            self.render_online_save_form(
                ui,
                pal,
                &mut pick_file,
                &mut pick_folder,
                &mut browse_target,
            );
            ui.add_space(6.0);
            ui.checkbox(
                &mut self.import_state.online_backup_existing,
                "Create a \"Pre-import backup\" snapshot of current saves first",
            );
            ui.add_space(8.0);

            let can_import = !self.busy
                && !self.import_state.online_source_path.trim().is_empty()
                && !self.import_state.online_game_name.trim().is_empty()
                && !self.import_state.online_target_save_dir.trim().is_empty();
            if ActionButton::primary("Import Online Save & Commit")
                .state(ButtonState::from(can_import))
                .show(ui, pal)
                .clicked()
            {
                import_req = Some(OnlineSaveImportRequest {
                    source_path: PathBuf::from(
                        self.import_state.online_source_path.trim(),
                    ),
                    game_name: self.import_state.online_game_name.trim().to_string(),
                    provider: self.import_state.online_provider,
                    target_save_dir: PathBuf::from(
                        self.import_state.online_target_save_dir.trim(),
                    ),
                    label: (!self.import_state.online_label.trim().is_empty())
                        .then(|| self.import_state.online_label.trim().to_string()),
                    backup_existing_before_import: self
                        .import_state
                        .online_backup_existing,
                });
            }
        });

        if pick_file && let Some(file) = rfd::FileDialog::new().pick_file() {
            self.import_state.online_source_path = file.display().to_string();
        }
        if pick_folder && let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.import_state.online_source_path = dir.display().to_string();
        }
        if browse_target && let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.import_state.online_target_save_dir = dir.display().to_string();
        }
        if let Some(req) = import_req {
            self.start_online_import(req);
        }
    }

    fn render_online_save_form(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        pick_file: &mut bool,
        pick_folder: &mut bool,
        browse_target: &mut bool,
    ) {
        FormGrid::new("import_online_save_grid")
            .label_width(155.0)
            .max_width(800.0)
            .show(ui, pal, |rows| {
                rows.row("Save file or archive", |ui| {
                    TrailingActionRow::new("online_source_row")
                        .stack_below(480.0)
                        .show(
                            ui,
                            |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.import_state.online_source_path,
                                    )
                                    .hint_text(
                                        "Path to save file, folder, .zip, or .tar.gz",
                                    )
                                    .desired_width(ui.available_width()),
                                );
                            },
                            |ui| {
                                if ui.button("Pick Folder...").clicked() {
                                    *pick_folder = true;
                                }
                                if ui.button("Pick File...").clicked() {
                                    *pick_file = true;
                                }
                            },
                        );
                });
                rows.row("Target game", |ui| {
                    self.render_online_target_game_combo(ui);
                });
                rows.row("Game title", |ui| {
                    ui.add(
                        egui::TextEdit::singleline(
                            &mut self.import_state.online_game_name,
                        )
                        .hint_text("Name shown in your library")
                        .desired_width(ui.available_width().min(380.0)),
                    );
                });
                rows.row("Game store", |ui| {
                    egui::ComboBox::from_id_salt("online_import_provider")
                        .width(180.0_f32.min(ui.available_width()))
                        .selected_text(self.import_state.online_provider.display_name())
                        .show_ui(ui, |ui| {
                            for &p in Provider::all() {
                                ui.selectable_value(
                                    &mut self.import_state.online_provider,
                                    p,
                                    p.display_name(),
                                );
                            }
                        });
                });
                rows.row("Target save folder", |ui| {
                    TrailingActionRow::new("online_target_dir_row")
                        .stack_below(420.0)
                        .show(
                            ui,
                            |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.import_state.online_target_save_dir,
                                    )
                                    .hint_text(
                                        "Local folder where saves will be extracted",
                                    )
                                    .desired_width(ui.available_width()),
                                );
                            },
                            |ui| {
                                if ui.button("Browse...").clicked() {
                                    *browse_target = true;
                                }
                            },
                        );
                });
                rows.row("Save state label", |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.import_state.online_label)
                            .hint_text("e.g. Pre-boss, 100% completion")
                            .desired_width(ui.available_width().min(280.0)),
                    );
                });
            });
    }

    fn render_online_target_game_combo(&mut self, ui: &mut egui::Ui) {
        let existing_text = self
            .import_state
            .online_target_existing_id
            .as_ref()
            .and_then(|id| self.config.games.iter().find(|g| g.id == id))
            .map(|g| format!("[{}] {}", g.provider.display_name(), g.name))
            .unwrap_or_else(|| "Create New Game Entry".to_string());

        egui::ComboBox::from_id_salt("online_import_target_game")
            .width(ui.available_width().clamp(180.0, 420.0))
            .selected_text(existing_text)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_value(
                        &mut self.import_state.online_target_existing_id,
                        None,
                        "Create New Game Entry",
                    )
                    .clicked()
                {
                    self.import_state.online_game_name.clear();
                    self.import_state.online_target_save_dir.clear();
                }
                for g in &self.config.games {
                    let label = format!("[{}] {}", g.provider.display_name(), g.name);
                    if ui
                        .selectable_value(
                            &mut self.import_state.online_target_existing_id,
                            Some(g.id.clone()),
                            label,
                        )
                        .clicked()
                    {
                        self.import_state.online_game_name = g.name.clone();
                        self.import_state.online_provider = g.provider;
                        self.import_state.online_target_save_dir =
                            g.save_dir.display().to_string();
                    }
                }
            });
    }
}

fn import_rail_item_frame(pal: &JizihubPalette, selected: bool) -> egui::Frame {
    egui::Frame::new()
        .fill(if selected {
            pal.accent_soft
        } else {
            egui::Color32::TRANSPARENT
        })
        .stroke(egui::Stroke::new(
            1.0,
            if selected {
                pal.accent_border
            } else {
                egui::Color32::TRANSPARENT
            },
        ))
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(8, 6))
}

fn render_shared_repo_empty_guide(ui: &mut egui::Ui, pal: &JizihubPalette) {
    card_title(ui, pal, "Ready to inspect");
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(
            "Enter a repository URL or pick a local clone above and click \"Inspect Repository\".",
        )
        .color(pal.text_2),
    );
    ui.add_space(4.0);
    for tip in [
        "1. Discovered games and stores from that repository appear here.",
        "2. Browse the full commit timeline, save-state labels, and file counts for each game.",
        "3. Import one chosen snapshot or bring in every game at its latest state.",
    ] {
        ui.small(egui::RichText::new(tip).color(pal.text_3));
    }
}

fn render_shared_commit_combo(
    ui: &mut egui::Ui,
    selected_commit: &mut Option<String>,
    commits: &[crate::models::CommitInfo],
) {
    let current_commit_label = match selected_commit {
        None => "Latest (HEAD)".to_string(),
        Some(hash) => commits
            .iter()
            .find(|c| &c.commit_hash == hash)
            .map(|c| {
                let lbl = c
                    .label
                    .as_deref()
                    .map(|l| format!(" [{l}]"))
                    .unwrap_or_default();
                format!("{} — {}{}", c.short_hash, c.message, lbl)
            })
            .unwrap_or_else(|| hash.clone()),
    };
    egui::ComboBox::from_id_salt("ext_repo_commit_select")
        .width(ui.available_width().clamp(180.0, 460.0))
        .selected_text(current_commit_label)
        .show_ui(ui, |ui| {
            ui.selectable_value(selected_commit, None, "Latest (HEAD)");
            for c in commits {
                let lbl = c
                    .label
                    .as_deref()
                    .map(|l| format!(" [{l}]"))
                    .unwrap_or_default();
                let text = format!("{} — {}{}", c.short_hash, c.message, lbl);
                ui.selectable_value(selected_commit, Some(c.commit_hash.clone()), text);
            }
        });
}

fn render_shared_commit_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    sel_id: &GameId,
    c: &crate::models::CommitInfo,
    selected: bool,
) -> egui::Response {
    let frame = egui::Frame::new()
        .fill(if selected {
            pal.accent_soft
        } else {
            pal.glass_1
        })
        .stroke(egui::Stroke::new(
            1.0,
            if selected {
                pal.accent_border
            } else {
                pal.border_glass
            },
        ))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(8, 5));
    frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let file_count = c.changed_files.len();
            SplitHeader::new((
                "ext_commit_header",
                sel_id.as_str(),
                c.commit_hash.as_str(),
            ))
            .row_height(22.0)
            .stack_below(300.0)
            .wheel(ScrollWheelBehavior::VerticalParent)
            .show(
                ui,
                |ui| {
                    ui.label(
                        egui::RichText::new(&c.short_hash)
                            .monospace()
                            .strong()
                            .color(if selected {
                                pal.accent_text
                            } else {
                                pal.text_1
                            }),
                    );
                    ui.label(
                        egui::RichText::new(&c.timestamp).small().color(pal.text_3),
                    );
                    if let Some(lbl) = &c.label {
                        Badge::accent(lbl).show(ui, pal);
                    }
                },
                |ui| {
                    ui.small(
                        egui::RichText::new(plural(file_count, Noun::FILE))
                            .color(pal.text_3),
                    );
                },
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(&c.message).small().color(pal.text_2),
                )
                .truncate()
                .selectable(false),
            );
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}
