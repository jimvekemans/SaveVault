//! Games tab workspace shell: scan banners, untracked discoveries, add-game drawer, and split view.

use crate::app::views::games_list::GameListSelectBehavior;
use crate::app::{
    AddGameDraft, DetailTab, GameFilter, SaveVaultApp, SyncKind, SyncRequest,
};
use crate::detect::apply_detection;
use crate::detect::template::{PathContext, tokenize_path};
use crate::models::{DetectionInfo, DetectionSource, GameEntry, GameId, Provider};
use crate::providers::id_and_slug_for_title;
use crate::ui::{
    ActionButton, Badge, ButtonState, CollapsiblePanelSpec, FormGrid, JizihubPalette,
    ListVisibility, Noun, SplitLayout, SplitPaneSpec, TrailingActionRow, UiDensity,
    VectorIcon, VerticalScroll, ViewportClass, combo_box, glass_frame_2, panel_frame,
    plural, text_field,
};
use eframe::egui;
use std::path::PathBuf;

pub(crate) const COMPACT_GAMES_WIDTH: f32 = 760.0;
const GAMES_COLLAPSE_SPEC: CollapsiblePanelSpec = CollapsiblePanelSpec {
    compact_below: COMPACT_GAMES_WIDTH,
};
const SIDE_BY_SIDE_SPEC: SplitPaneSpec = SplitPaneSpec::WORKSPACE;

struct PaneGeometry {
    density: UiDensity,
    inset: f32,
    width: f32,
    height: f32,
}

impl SaveVaultApp {
    pub(crate) fn render_games_tab(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        self.render_warnings_banner(ui, pal);

        // Focused first-run experience: hide the empty split pane when no games exist yet.
        if !self.config.onboarding_done
            && self.config.games.is_empty()
            && !self.add_game_draft.open
        {
            self.render_onboarding(ui, pal);
            return;
        }
        if !self.config.onboarding_done {
            self.render_onboarding(ui, pal);
            ui.add_space(8.0);
        }

        self.render_scan_banner(ui, pal);
        self.render_untracked_panel(ui, pal);
        if self.add_game_draft.open {
            self.render_add_game_panel(ui, pal);
            ui.add_space(6.0);
        }

        let avail = ui.available_size();
        let density = UiDensity::from_width(avail.x);
        let inset = density.panel_inset();
        let gap = ui.spacing().item_spacing.x;
        let panel_h = avail.y.max(260.0);
        GAMES_COLLAPSE_SPEC.sync(avail.x, &mut self.games_panel);
        let show_list = ListVisibility::from(
            self.games_panel.is_open || self.selected_game().is_none(),
        );

        match SIDE_BY_SIDE_SPEC.compute(avail.x, gap, show_list) {
            SplitLayout::DetailOnly { detail_w } => {
                self.render_games_detail_pane(
                    ui,
                    pal,
                    PaneGeometry {
                        density,
                        inset,
                        width: detail_w,
                        height: panel_h,
                    },
                );
            }
            SplitLayout::ListOnly { list_w } => {
                self.render_games_list_pane(
                    ui,
                    pal,
                    PaneGeometry {
                        density,
                        inset,
                        width: list_w,
                        height: panel_h,
                    },
                    GameListSelectBehavior::CollapseDrawer,
                );
            }
            SplitLayout::SideBySide { list_w, detail_w } => {
                ui.horizontal_top(|ui| {
                    self.render_games_list_pane(
                        ui,
                        pal,
                        PaneGeometry {
                            density,
                            inset,
                            width: list_w,
                            height: panel_h,
                        },
                        GameListSelectBehavior::KeepOpen,
                    );
                    self.render_games_detail_pane(
                        ui,
                        pal,
                        PaneGeometry {
                            density,
                            inset,
                            width: detail_w,
                            height: panel_h,
                        },
                    );
                });
            }
        }
    }

    fn render_games_list_pane(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        pane: PaneGeometry,
        select_behavior: GameListSelectBehavior,
    ) {
        ui.allocate_ui_with_layout(
            egui::vec2(pane.width, pane.height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                panel_frame(pal, pane.density).show(ui, |ui| {
                    ui.set_min_height((pane.height - pane.inset).max(0.0));
                    ui.set_width((pane.width - pane.inset).max(0.0));
                    self.render_game_list(ui, pal, select_behavior);
                });
            },
        );
    }

    fn render_games_detail_pane(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        pane: PaneGeometry,
    ) {
        ui.allocate_ui_with_layout(
            egui::vec2(pane.width, pane.height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                panel_frame(pal, pane.density).show(ui, |ui| {
                    ui.set_min_height((pane.height - pane.inset).max(0.0));
                    ui.set_width((pane.width - pane.inset).max(0.0));
                    self.render_game_detail(ui, pal);
                });
            },
        );
    }

    fn render_scan_banner(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let Some(text) = self.scan_banner.clone() else {
            return;
        };
        let mut actions = ScanBannerActions::default();
        let has_suggestions = !self.suggestions.is_empty();
        let vp = ViewportClass::from_width(ui.available_width());

        scan_banner_frame(pal, vp.is_compact(), has_suggestions).show(ui, |ui| {
            ui.set_width(ui.available_width());
            render_scan_banner_contents(
                ui,
                pal,
                &text,
                vp.is_compact(),
                has_suggestions,
                ButtonState::from(!self.busy),
                &mut actions,
            );
        });
        ui.add_space(if vp.is_compact() { 4.0 } else { 6.0 });

        if actions.review_one {
            self.filter = GameFilter::All;
            if let Some(id) = self.suggestions.keys().next().cloned() {
                self.select_game(id);
                self.detail_tab = DetailTab::Overview;
            }
        }
        if actions.apply_all {
            self.apply_all_scan_suggestions();
        } else if actions.dismiss {
            self.scan_banner = None;
        }
    }

    fn apply_all_scan_suggestions(&mut self) {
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
        self.set_status(format!(
            "Updated the save location of {}.",
            plural(ids.len(), Noun::GAME)
        ));
        self.start_sync(SyncRequest {
            ids,
            label: None,
            title: "Snapshot with new locations".to_string(),
            kind: SyncKind::Bulk,
        });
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
            let untracked_noun = Noun::new("installed game is", "installed games are");
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    Badge::accent("Not protected yet").show(ui, pal);
                    ui.label(format!(
                        "{} not in your list:",
                        plural(self.untracked.len(), untracked_noun)
                    ));
                },
                |ui| {
                    if ui.button("Later").clicked() {
                        hide = true;
                    }
                    if ActionButton::primary("Protect all")
                        .state(ButtonState::from(!self.busy))
                        .show(ui, pal)
                        .clicked()
                    {
                        track_all = true;
                    }
                },
            );
            VerticalScroll::new("untracked_scroll")
                .fit_content()
                .max_height(Some(90.0))
                .show(ui, |ui| {
                    for g in &self.untracked {
                        render_untracked_game_row(ui, pal, g, &mut track, &mut ignore);
                    }
                });
        });
        ui.add_space(6.0);

        self.apply_untracked_choices(track_all, hide, track, ignore);
    }

    fn apply_untracked_choices(
        &mut self,
        track_all: bool,
        hide: bool,
        mut track: Vec<GameId>,
        ignore: Vec<GameId>,
    ) {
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
            self.start_sync(SyncRequest {
                ids: sync_ids,
                label: None,
                title: "First snapshot of newly protected games".to_string(),
                kind: SyncKind::Bulk,
            });
        }
    }

    fn render_add_game_panel(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        glass_frame_2(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("Add a game by hand");
            ui.small(
                egui::RichText::new(
                    "For emulators, standalone installs, or anything the scan did not find.",
                )
                .color(pal.text_3),
            );
            ui.add_space(4.0);
            FormGrid::new("add_game_grid")
                .label_width(96.0)
                .max_width(720.0)
                .show(ui, pal, |rows| {
                    rows.row("Name", |ui| {
                        ui.add(
                            text_field(&mut self.add_game_draft.name)
                                .desired_width(ui.available_width()),
                        );
                    });
                    rows.row("Store", |ui| {
                        combo_box("add_game_provider")
                            .selected_text(self.add_game_draft.provider.display_name())
                            .show_ui(ui, |ui| {
                                for &p in Provider::all() {
                                    ui.selectable_value(
                                        &mut self.add_game_draft.provider,
                                        p,
                                        p.display_name(),
                                    );
                                }
                            });
                    });
                    rows.row("Save folder", |ui| {
                        let mut browse_clicked = false;
                        TrailingActionRow::new("add_game_folder_row")
                            .stack_below(320.0)
                            .show(
                                ui,
                                |ui| {
                                    ui.add(
                                        text_field(
                                            &mut self.add_game_draft.save_dir,
                                        )
                                        .desired_width(ui.available_width()),
                                    );
                                },
                                |ui| {
                                    if ui.button("Browse...").clicked() {
                                        browse_clicked = true;
                                    }
                                },
                            );
                        if browse_clicked
                            && let Some(dir) = rfd::FileDialog::new().pick_folder()
                        {
                            self.add_game_draft.save_dir = dir.display().to_string();
                        }
                    });
                });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ActionButton::primary("Add game").show(ui, pal).clicked() {
                    self.commit_manual_add_game();
                }
                if ui.button("Cancel").clicked() {
                    self.add_game_draft.open = false;
                }
            });
        });
    }

    fn commit_manual_add_game(&mut self) {
        let name = self.add_game_draft.name.trim().to_string();
        let dir = self.add_game_draft.save_dir.trim().to_string();
        if name.is_empty() || dir.is_empty() {
            self.set_error_status("Enter a name and pick the save folder.");
            return;
        }
        let (id, slug) = id_and_slug_for_title(
            &self.config.games,
            self.add_game_draft.provider,
            &name,
        );
        if self.config.games.iter().any(|g| g.id == id) {
            self.set_error_status(format!("'{name}' is already in your list."));
            return;
        }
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
        entry.save_dir_template =
            tokenize_path(&save_dir, &PathContext::for_game(&entry));
        self.config.games.push(entry);
        self.add_game_draft = AddGameDraft::default();
        self.persist_config();
        self.select_game(id);
        self.set_status("Game added.");
    }
}

#[derive(Default)]
struct ScanBannerActions {
    dismiss: bool,
    apply_all: bool,
    review_one: bool,
}

fn scan_banner_frame(
    pal: &JizihubPalette,
    compact: bool,
    has_suggestions: bool,
) -> egui::Frame {
    egui::Frame::new()
        .fill(pal.glass_2)
        .stroke(egui::Stroke::new(
            1.0,
            if has_suggestions {
                pal.accent_border
            } else {
                pal.border_glass
            },
        ))
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(if compact {
            egui::Margin::symmetric(8, 5)
        } else {
            egui::Margin::symmetric(10, 6)
        })
}

fn render_scan_banner_contents(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
    compact: bool,
    has_suggestions: bool,
    btn_state: ButtonState,
    actions: &mut ScanBannerActions,
) {
    let badge = if has_suggestions {
        Badge::accent("Scan")
    } else {
        Badge::subtle("Scan")
    };
    if compact {
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                badge.show(ui, pal);
                ui.add(egui::Label::new(egui::RichText::new(text).small()).truncate())
                    .on_hover_text(text);
            },
            |ui| {
                if ActionButton::icon("scan_banner_dismiss_compact", VectorIcon::Close)
                    .show(ui, pal)
                    .on_hover_text("Dismiss")
                    .clicked()
                {
                    actions.dismiss = true;
                }
            },
        );
        if has_suggestions {
            ui.horizontal(|ui| {
                if ActionButton::secondary("Use all precise")
                    .state(btn_state)
                    .show(ui, pal)
                    .on_hover_text("Switch these games to the exact save folder from the save database. Their history is kept.")
                    .clicked()
                {
                    actions.apply_all = true;
                }
                if ui.button("Review").clicked() {
                    actions.review_one = true;
                }
            });
        }
    } else {
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                badge.show(ui, pal);
                ui.add(egui::Label::new(text).truncate()).on_hover_text(text);
            },
            |ui| {
                if ui.button("Dismiss").clicked() {
                    actions.dismiss = true;
                }
                if has_suggestions && ui.button("Review one by one").clicked() {
                    actions.review_one = true;
                }
                if has_suggestions
                    && ActionButton::secondary("Use all precise locations")
                        .state(btn_state)
                        .show(ui, pal)
                        .on_hover_text("Switch these games to the exact save folder from the save database. Their history is kept.")
                        .clicked()
                {
                    actions.apply_all = true;
                }
            },
        );
    }
}

fn render_untracked_game_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    g: &GameEntry,
    track: &mut Vec<GameId>,
    ignore: &mut Vec<GameId>,
) {
    ui.horizontal_wrapped(|ui| {
        if ActionButton::ghost("Protect")
            .compact()
            .show(ui, pal)
            .clicked()
        {
            track.push(g.id.clone());
        }
        if ActionButton::ghost("Never")
            .compact()
            .show(ui, pal)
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
                _ => format!("{} · saves not located yet", g.provider.display_name()),
            })
            .small()
            .color(pal.text_3),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::CollapsiblePanelState;

    #[test]
    fn collapsible_panel_defaults_by_breakpoint_and_preserves_manual_toggles() {
        let mut state = CollapsiblePanelState {
            last_compact: None,
            is_open: true,
        };

        assert!(GAMES_COLLAPSE_SPEC.sync(700.0, &mut state).is_compact());
        assert!(!state.is_open);

        state.is_open = true;
        assert!(GAMES_COLLAPSE_SPEC.sync(620.0, &mut state).is_compact());
        assert!(state.is_open);

        assert!(!GAMES_COLLAPSE_SPEC.sync(920.0, &mut state).is_compact());
        assert!(state.is_open);

        state.is_open = false;
        assert!(!GAMES_COLLAPSE_SPEC.sync(1200.0, &mut state).is_compact());
        assert!(!state.is_open);

        assert!(GAMES_COLLAPSE_SPEC.sync(680.0, &mut state).is_compact());
        assert!(!state.is_open);
    }

    #[test]
    fn split_layout_fits_within_available_width_and_collapses_below_side_by_side_min() {
        let gap = 10.0;
        assert_eq!(
            SIDE_BY_SIDE_SPEC.compute(860.0, gap, ListVisibility::Hidden),
            SplitLayout::DetailOnly { detail_w: 860.0 }
        );
        assert_eq!(
            SIDE_BY_SIDE_SPEC.compute(620.0, gap, ListVisibility::Visible),
            SplitLayout::ListOnly { list_w: 620.0 }
        );

        for avail_x in [760.0_f32, 900.0, 1200.0, 1600.0] {
            match SIDE_BY_SIDE_SPEC.compute(avail_x, gap, ListVisibility::Visible) {
                SplitLayout::SideBySide { list_w, detail_w } => {
                    assert!(
                        list_w + gap + detail_w <= avail_x + 0.01,
                        "avail_x={avail_x}: list_w={list_w} + gap={gap} + detail_w={detail_w} exceeded avail_x"
                    );
                    assert!(
                        detail_w >= 420.0,
                        "avail_x={avail_x}: detail_w={detail_w} below 420"
                    );
                }
                other => {
                    panic!("expected SideBySide at avail_x={avail_x}, got {other:?}")
                }
            }
        }
    }
}
