//! Games tab workspace shell: scan banners, untracked discoveries, add-game drawer, and split view.

use crate::app::sidebar::SidebarWidth;
use crate::app::views::games_list::GameListSelectBehavior;
use crate::app::{
    AddGameDraft, DetailTab, GameFilter, SaveVaultApp, SyncKind, SyncRequest,
};
use crate::detect::apply_detection;
use crate::detect::template::{PathContext, tokenize_path};
use crate::models::{DetectionInfo, DetectionSource, GameEntry, GameId, Provider};
use crate::providers::id_and_slug_for_title;
use crate::ui::notice_frame;
use crate::ui::{
    ActionButton, ButtonState, CollapsiblePanelSpec, DividerChange, FormGrid,
    JizihubPalette, ListVisibility, Noun, SplitDivider, SplitLayout, SplitPaneSpec,
    TrailingActionRow, UiDensity, VectorIcon, VerticalScroll, combo_box, glass_frame_2,
    panel_frame, plural, text_field,
};
use crate::ui::{FoldBelow, LabelColumn, ReadableWidth};
use crate::ui::{FoldingRow, RowLook, TextSize, heading_font, row_frame};
use crate::ui::{Gap, Spacing};
use crate::ui::{SPLIT_MIN_WIDTH, ScrollCap};
use eframe::egui;
use std::path::PathBuf;

pub(crate) const COMPACT_GAMES_WIDTH: f32 = SPLIT_MIN_WIDTH;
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
            ui.gap(Gap::Item);
        }

        self.render_scan_banner(ui, pal);
        self.render_untracked_panel(ui, pal);
        if self.add_game_draft.open {
            self.render_add_game_panel(ui, pal);
            ui.gap(Gap::Item);
        }

        let avail = ui.available_size();
        if self.sidebar_width == SidebarWidth::Full {
            self.render_game_detail(ui, pal);
            return;
        }
        let density = ui.density();
        let inset = density.panel_inset();
        let gap = ui.spacing().item_spacing.x;
        let panel_h = avail.y.max(260.0);
        GAMES_COLLAPSE_SPEC.sync(avail.x, &mut self.games_panel);
        let show_list = ListVisibility::from(
            self.games_panel.is_open || self.selected_game().is_none(),
        );

        match SIDE_BY_SIDE_SPEC
            .chosen_list_width(self.config.layout.games_list_width)
            .compute(avail.x, gap, show_list)
        {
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
                let mut divider = DividerChange::None;
                ui.horizontal_top(|ui| {
                    // The divider takes the place of the gap between the two panes; each pane
                    // keeps the usual spacing inside.
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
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
                    });
                    divider = SplitDivider::new(
                        "games_list_divider",
                        &mut self.config.layout.games_list_width,
                    )
                    .show(
                        ui,
                        pal,
                        list_w,
                        egui::vec2(gap, panel_h),
                    );
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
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
                });
                if divider == DividerChange::Settled {
                    self.persist_config();
                }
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
        let suggestions = if self.suggestions.is_empty() {
            Suggestions::None
        } else {
            Suggestions::Offered
        };
        let actions = ScanBanner {
            text: &text,
            suggestions,
            action_state: ButtonState::from(!self.busy),
        }
        .show(ui, pal);
        ui.gap(Gap::Item);

        match actions.choice {
            BannerChoice::None => {}
            BannerChoice::ReviewOneByOne => {
                self.filter = GameFilter::All;
                if let Some(id) = self.suggestions.keys().next().cloned() {
                    self.select_game(id);
                    self.detail_tab = DetailTab::Overview;
                }
            }
            BannerChoice::UseBetterFolders => self.apply_all_scan_suggestions(),
            BannerChoice::KeepFolders => self.keep_all_current_folders(),
            BannerChoice::Dismiss => self.scan_banner = None,
        }
    }

    /// The player keeps every game's folder: no suggestion now, none from the next scans.
    fn keep_all_current_folders(&mut self) {
        let ids: Vec<GameId> = self.suggestions.keys().cloned().collect();
        for id in &ids {
            self.dismiss_location_suggestion(id);
        }
        self.persist_config();
        self.scan_banner = None;
        self.set_status(format!(
            "Kept the save folders of {}. SaveVault won't suggest others for them.",
            plural(ids.len(), Noun::GAME)
        ));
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
        let mut choices = UntrackedChoices::default();
        notice_frame(pal, ui.density(), pal.accent).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let untracked_noun =
                Noun::new("installed game isn't", "installed games aren't");
            let title = format!(
                "{} protected yet",
                plural(self.untracked.len(), untracked_noun)
            );
            FoldingRow::new(FoldBelow::Form).show(
                ui,
                |ui, fit| {
                    fit.label(
                        ui,
                        egui::RichText::new(title)
                            .font(heading_font(ui.ctx(), TextSize::Section))
                            .color(pal.text_1),
                    );
                },
                |ui| {
                    if ActionButton::ghost("Don't ask again")
                        .show(ui, pal)
                        .on_hover_text(
                            "SaveVault won't offer these games again. You can change that in Settings › Stores.",
                        )
                        .clicked()
                    {
                        choices.whole = WholeList::NeverOffer;
                    }
                    if ActionButton::ghost("Ask me later")
                        .show(ui, pal)
                        .on_hover_text("Hide this until the next scan")
                        .clicked()
                    {
                        choices.whole = WholeList::AskLater;
                    }
                    if ActionButton::primary("Protect all")
                        .state(ButtonState::from(!self.busy))
                        .show(ui, pal)
                        .clicked()
                    {
                        choices.whole = WholeList::ProtectAll;
                    }
                },
            );
            VerticalScroll::new("untracked_scroll")
                .fit_content()
                .cap(ScrollCap::Short)
                .show(ui, |ui| {
                                        for g in &self.untracked {
                        let again = OfferedAgain::from(self.offered_again.contains(&g.id));
                        render_untracked_game_row(ui, pal, g, again, &mut choices);
                    }
                });
        });
        ui.gap(Gap::Item);

        self.apply_untracked_choices(choices);
    }

    fn apply_untracked_choices(&mut self, choices: UntrackedChoices) {
        let UntrackedChoices {
            whole,
            mut track,
            mut ignore,
        } = choices;
        match whole {
            WholeList::AsIs => {}
            WholeList::ProtectAll => {
                track = self.untracked.iter().map(|g| g.id.clone()).collect();
            }
            WholeList::AskLater => self.untracked.clear(),
            WholeList::NeverOffer => {
                ignore = self.untracked.iter().map(|g| g.id.clone()).collect();
            }
        }
        if track.is_empty() && ignore.is_empty() {
            return;
        }
        let mut sync_ids = Vec::new();
        let pending = std::mem::take(&mut self.untracked);
        for g in pending {
            if track.contains(&g.id) {
                // Protecting a game the player had declined takes it off that list.
                self.config.ignored_game_ids.retain(|id| id != &g.id);
                self.offered_again.remove(&g.id);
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
        glass_frame_2(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("Add a game by hand");
            ui.small(
                egui::RichText::new(
                    "For emulators, standalone installs, or anything the scan did not find.",
                )
                .color(pal.text_3),
            );
            ui.gap(Gap::Tight);
            FormGrid::new("add_game_grid")
                .label_width(LabelColumn::Narrow)
                .max_width(ReadableWidth::Standard)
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
                            .stack_below(FoldBelow::Standard)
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
            ui.gap(Gap::Tight);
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

/// What the player chose for the whole list of installed games that are not protected yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum WholeList {
    #[default]
    AsIs,
    ProtectAll,
    /// Hidden until the next scan.
    AskLater,
    /// Every game in it goes on the list of games not to offer again.
    NeverOffer,
}

/// The choices made in the "not protected yet" box this frame.
#[derive(Debug, Default)]
struct UntrackedChoices {
    whole: WholeList,
    track: Vec<GameId>,
    ignore: Vec<GameId>,
}

/// What the player chose in the scan's note this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BannerChoice {
    #[default]
    None,
    /// Hidden until the next scan.
    Dismiss,
    UseBetterFolders,
    ReviewOneByOne,
    /// Keep every current folder; the next scans do not suggest others for these games.
    KeepFolders,
}

#[derive(Default)]
struct ScanBannerActions {
    choice: BannerChoice,
}

/// Whether the last scan found better save folders for games already in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Suggestions {
    Offered,
    None,
}

/// The note a scan leaves at the top of the Games page.
struct ScanBanner<'a> {
    text: &'a str,
    suggestions: Suggestions,
    action_state: ButtonState,
}

impl ScanBanner<'_> {
    fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> ScanBannerActions {
        let mut actions = ScanBannerActions::default();
        let tone = match self.suggestions {
            Suggestions::Offered => pal.accent,
            Suggestions::None => pal.text_3,
        };
        notice_frame(pal, ui.density(), tone).show(ui, |ui| {
            ui.set_width(ui.available_width());
            FoldingRow::new(FoldBelow::Form).show(
                ui,
                |ui, fit| {
                    fit.label(ui, egui::RichText::new(self.text).color(pal.text_2));
                },
                |ui| self.show_actions(ui, pal, &mut actions),
            );
        });
        actions
    }

    fn show_actions(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        actions: &mut ScanBannerActions,
    ) {
        if ActionButton::icon("scan_banner_dismiss", VectorIcon::Close)
            .compact()
            .show(ui, pal)
            .on_hover_text("Hide until the next scan")
            .clicked()
        {
            actions.choice = BannerChoice::Dismiss;
        }
        if self.suggestions == Suggestions::None {
            return;
        }
        if ActionButton::ghost("Keep my folders")
            .compact()
            .state(self.action_state)
            .show(ui, pal)
            .on_hover_text("Keep the folders these games use now. SaveVault won't suggest others for them again.")
            .clicked()
        {
            actions.choice = BannerChoice::KeepFolders;
        }
        if ActionButton::ghost("Review one by one")
            .compact()
            .show(ui, pal)
            .clicked()
        {
            actions.choice = BannerChoice::ReviewOneByOne;
        }
        if ActionButton::secondary("Use the better folders")
            .compact()
            .state(self.action_state)
            .show(ui, pal)
            .on_hover_text("Switch these games to the exact save folder from the save database. Their history is kept.")
            .clicked()
        {
            actions.choice = BannerChoice::UseBetterFolders;
        }
    }
}

/// Whether a game in the "not protected yet" box is one the player had declined before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OfferedAgain {
    Yes,
    No,
}

impl From<bool> for OfferedAgain {
    fn from(again: bool) -> Self {
        if again { Self::Yes } else { Self::No }
    }
}

fn render_untracked_game_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    g: &GameEntry,
    again: OfferedAgain,
    choices: &mut UntrackedChoices,
) {
    let where_from = match &g.detection {
        Some(d) if !g.is_placeholder() => {
            format!(
                "{} · {}",
                g.provider.display_name(),
                d.source.display_name()
            )
        }
        _ => format!("{} · saves not located yet", g.provider.display_name()),
    };
    let where_from = match again {
        OfferedAgain::Yes => format!("{where_from} · you said don't ask again before"),
        OfferedAgain::No => where_from,
    };
    row_frame(pal, ui.density(), RowLook::Resting).show(ui, |ui| {
        FoldingRow::new(FoldBelow::Form).show(
            ui,
            |ui, fit| {
                fit.label(ui, egui::RichText::new(&g.name).strong());
                fit.label(
                    ui,
                    egui::RichText::new(where_from).small().color(pal.text_3),
                );
            },
            |ui| {
                if ActionButton::ghost("Don't ask again")
                    .compact()
                    .show(ui, pal)
                    .on_hover_text(
                        "SaveVault won't offer this game again. You can change that in Settings › Stores.",
                    )
                    .clicked()
                {
                    choices.ignore.push(g.id.clone());
                }
                if ActionButton::secondary("Protect")
                    .compact()
                    .show(ui, pal)
                    .clicked()
                {
                    choices.track.push(g.id.clone());
                }
            },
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
