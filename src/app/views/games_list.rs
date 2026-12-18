//! Searchable, filterable games sidebar sorted by attention needed, favourites, and name.

use crate::app::views::game_detail::{
    STATUS_DOT_WIDTH, health_color, needs_attention, status_dot,
};
use crate::app::{AppTab, GameFilter, SaveVaultApp, ScanMode};
use crate::models::{GameId, Provider, StoreState};
use crate::sync_engine::{GameHealth, GameStorageStats, human_bytes};
use crate::ui::DENSE_ROW_HEIGHT;
use crate::ui::FoldBelow;
use crate::ui::Spacing;
use crate::ui::{
    ActionButton, ButtonState, ButtonTone, FavoriteState, JizihubPalette, MenuButton,
    Noun, PillSelection, SegmentedPill, SizePill, SizeSeverity, StarButton,
    TrailingActionRow, VectorIcon, VerticalScroll, glass_frame_2, plural, text_field,
};
use crate::ui::{CONTROL_HEIGHT, IconSize, MENU_MIN_WIDTH, TAG_HEIGHT};
use crate::ui::{RowLook, row_frame, was_hovered};
use eframe::egui;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GameListSelectBehavior {
    /// The list is a drawer on the Games page; picking a game closes it.
    CollapseDrawer,
    /// The list sits beside the game on the Games page.
    KeepOpen,
    /// The list is in the sidebar; picking a game opens the Games page.
    OpenGamesPage,
}

fn compare_game_row_keys(
    a: (bool, bool, &str),
    b: (bool, bool, &str),
) -> std::cmp::Ordering {
    b.0.cmp(&a.0)
        .then(b.1.cmp(&a.1))
        .then_with(|| a.2.to_lowercase().cmp(&b.2.to_lowercase()))
}

struct GameListRowView {
    id: GameId,
    name: String,
    store: &'static str,
    health: GameHealth,
    favorite: bool,
    categories: Vec<String>,
    profile: Option<String>,
    label: Option<String>,
    suggestion: bool,
    tracked: bool,
    live_bytes: Option<u64>,
    live_files: usize,
    storage: Option<GameStorageStats>,
    /// Other games tracking one of its save folders as a whole.
    shares_folder_with: Vec<String>,
}

impl SaveVaultApp {
    pub(crate) fn render_game_list(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        select_behavior: GameListSelectBehavior,
    ) {
        self.render_game_list_header(ui, pal, select_behavior);
        ui.add(
            text_field(&mut self.search)
                .hint_text("Search games or categories...")
                .desired_width(ui.available_width()),
        );
        self.render_game_list_filters(ui, pal);
        ui.separator();

        let large_threshold_bytes = self
            .config
            .lfs_warning_threshold_mb
            .saturating_mul(1024 * 1024);
        let rows = self.gather_filtered_game_rows();
        let mut clicked: Option<GameId> = None;
        let mut toggled_favorite: Option<GameId> = None;
        let scroll_h = ui.available_height().max(120.0);
        let is_empty_library = self.config.games.is_empty();

        VerticalScroll::new("games_list_scroll")
            .max_height(Some(scroll_h))
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.label(
                        egui::RichText::new(if is_empty_library {
                            "No games yet. Use Find games to look for them."
                        } else {
                            "No games match."
                        })
                        .color(pal.text_3),
                    );
                }
                ui.spacing_mut().item_spacing.y = ui.density().gap_tight;
                for row in &rows {
                    let selected = self.selected_game_id.as_ref() == Some(&row.id);
                    render_game_list_row_card(
                        ui,
                        pal,
                        row,
                        selected,
                        large_threshold_bytes,
                        &mut clicked,
                        &mut toggled_favorite,
                    );
                }
            });

        if let Some(fav_id) = toggled_favorite
            && self.config.toggle_game_favorite(&fav_id).is_some()
        {
            self.persist_config();
        }
        if let Some(id) = clicked {
            self.select_game(id);
            match select_behavior {
                GameListSelectBehavior::CollapseDrawer => {
                    self.games_panel.is_open = false
                }
                GameListSelectBehavior::KeepOpen => {}
                GameListSelectBehavior::OpenGamesPage => self.open_page(AppTab::Games),
            }
        }
    }

    fn render_game_list_header(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        select_behavior: GameListSelectBehavior,
    ) {
        if select_behavior == GameListSelectBehavior::OpenGamesPage {
            self.render_sidebar_list_header(ui, pal);
            return;
        }
        let games_count = self.config.games.len();
        let is_busy = self.busy;
        let can_collapse = self.selected_game().is_some();
        let mut collapse_clicked = false;
        let mut scan_clicked = false;
        let mut add_clicked = false;
        let scan_label = if ui.available_width() < 265.0 {
            "Scan"
        } else {
            "Find games"
        };
        egui::Sides::new()
            .shrink_left()
            .height(CONTROL_HEIGHT)
            .show(
                ui,
                |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(format!("Games ({games_count})"))
                                .strong()
                                .color(pal.text_1),
                        )
                        .truncate(),
                    );
                },
                |ui| {
                    if ActionButton::icon(
                        "collapse_games_btn",
                        VectorIcon::ChevronDoubleLeft,
                    )
                    .state(ButtonState::from(can_collapse))
                    .show(ui, pal)
                    .on_hover_text("Collapse games list")
                    .clicked()
                    {
                        collapse_clicked = true;
                    }
                    if ActionButton::icon("add_game_btn", VectorIcon::Plus)
                        .show(ui, pal)
                        .on_hover_text("Add a game by hand")
                        .clicked()
                    {
                        add_clicked = true;
                    }
                    if ActionButton::secondary(scan_label)
                        .state(ButtonState::from(!is_busy))
                        .show(ui, pal)
                        .on_hover_text(
                            "Look for installed games and their save folders",
                        )
                        .clicked()
                    {
                        scan_clicked = true;
                    }
                },
            );
        if collapse_clicked {
            self.games_panel.is_open = false;
        }
        if scan_clicked {
            self.start_scan(ScanMode::Interactive);
        }
        if add_clicked {
            self.add_game_draft.open = !self.add_game_draft.open;
        }
    }

    /// "Games 18" with quiet find and add buttons: the sidebar has no room for labels.
    fn render_sidebar_list_header(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let games_count = self.config.games.len();
        let mut scan_clicked = false;
        let mut add_clicked = false;
        egui::Sides::new()
            .shrink_left()
            .height(DENSE_ROW_HEIGHT)
            .show(
                ui,
                |ui| {
                    ui.label(egui::RichText::new("Games").strong().color(pal.text_2));
                    ui.label(
                        egui::RichText::new(games_count.to_string())
                            .small()
                            .color(pal.text_3),
                    );
                },
                |ui| {
                    add_clicked =
                        ActionButton::icon("sidebar_add_game", VectorIcon::Plus)
                            .compact()
                            .show(ui, pal)
                            .on_hover_text("Add a game by hand")
                            .clicked();
                    scan_clicked =
                        ActionButton::icon("sidebar_find_games", VectorIcon::Search)
                            .compact()
                            .state(ButtonState::from(!self.busy))
                            .show(ui, pal)
                            .on_hover_text(
                                "Find games: look for installed games and their saves",
                            )
                            .clicked();
                },
            );
        if scan_clicked {
            self.start_scan(ScanMode::Interactive);
        }
        if add_clicked {
            self.open_page(AppTab::Games);
            self.add_game_draft.open = !self.add_game_draft.open;
        }
    }

    fn gather_filtered_game_rows(&self) -> Vec<GameListRowView> {
        let needle = self.search.trim().to_lowercase();
        let mut rows: Vec<GameListRowView> = self
            .config
            .games
            .iter()
            .filter(|g| {
                needle.is_empty()
                    || g.name.to_lowercase().contains(&needle)
                    || g.categories
                        .iter()
                        .any(|c| c.to_lowercase().contains(&needle))
            })
            .map(|g| {
                let tracked = self.is_tracking_enabled(g);
                let live = tracked.then(|| self.live_states.get(&g.id)).flatten();
                let storage = tracked
                    .then(|| self.storage_stats.get(&g.id).cloned())
                    .flatten();
                GameListRowView {
                    id: g.id.clone(),
                    name: g.name.clone(),
                    store: g.provider.display_name(),
                    health: self.health_of(g),
                    favorite: g.favorite,
                    categories: g.categories.clone(),
                    profile: (!g.profiles.is_empty())
                        .then(|| g.profile_name(&g.active_profile)),
                    label: g.active_save_label.clone(),
                    suggestion: self.suggestions.contains_key(&g.id),
                    tracked,
                    live_bytes: live.map(|l| l.bytes),
                    live_files: live.map_or(0, |l| l.files),
                    storage,
                    shares_folder_with: self.shares_folder_with(&g.id),
                }
            })
            .filter(|r| match &self.filter {
                GameFilter::All => true,
                GameFilter::Favorites => r.favorite,
                GameFilter::Attention => needs_attention(&r.health),
                GameFilter::StorePaused => r.health == GameHealth::StorePaused,
                GameFilter::Store(p) => r.store == p.display_name(),
                GameFilter::Category(cat) => r
                    .categories
                    .iter()
                    .any(|c| crate::models::categories_match(c, cat)),
            })
            .collect();
        rows.sort_by(|a, b| {
            compare_game_row_keys(
                (needs_attention(&a.health), a.favorite, &a.name),
                (needs_attention(&b.health), b.favorite, &b.name),
            )
        });
        rows
    }

    /// Compact single-row filter bar (`All`, `Favourites`, `Needs you`, `Filter` popover + active chip).
    fn render_game_list_filters(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let stores: BTreeSet<Provider> =
            self.config.games.iter().map(|g| g.provider).collect();
        let favorites_count = self.config.games.iter().filter(|g| g.favorite).count();
        let attention_count = self
            .config
            .games
            .iter()
            .filter(|g| needs_attention(&self.health_of(g)))
            .count();
        let paused_count = self
            .config
            .games
            .iter()
            .filter(|g| self.config.store_state(g.provider) == StoreState::Off)
            .count();
        let all_categories = self.config.all_categories();

        self.normalize_active_filter(attention_count, paused_count, &all_categories);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = ui.density().gap_tight;
            if SegmentedPill::new(
                "All",
                PillSelection::from(self.filter == GameFilter::All),
            )
            .show(ui, pal)
            .clicked()
            {
                self.filter = GameFilter::All;
            }
            if (favorites_count > 0 || self.filter == GameFilter::Favorites)
                && SegmentedPill::new(
                    "Favourites",
                    PillSelection::from(self.filter == GameFilter::Favorites),
                )
                .show(ui, pal)
                .clicked()
            {
                self.filter = GameFilter::Favorites;
            }
            if attention_count > 0
                && ui
                    .selectable_value(
                        &mut self.filter,
                        GameFilter::Attention,
                        egui::RichText::new(format!("Needs you {attention_count}"))
                            .small()
                            .color(pal.warn_fg),
                    )
                    .clicked()
            {
                self.filter = GameFilter::Attention;
            }

            self.render_game_filter_popover(
                ui,
                pal,
                &stores,
                paused_count,
                &all_categories,
            );

            let active_chip = match &self.filter {
                GameFilter::Store(p) => Some(format!("{} ×", p.display_name())),
                GameFilter::StorePaused => Some("Paused ×".to_string()),
                GameFilter::Category(c) => Some(format!("{c} ×")),
                _ => None,
            };
            if let Some(chip_label) = active_chip
                && SegmentedPill::new(&chip_label, PillSelection::Active)
                    .show(ui, pal)
                    .on_hover_text("Clear filter")
                    .clicked()
            {
                self.filter = GameFilter::All;
            }
        });

        if self.add_category_open {
            self.render_quick_add_category_card(ui, pal);
        }
    }

    fn normalize_active_filter(
        &mut self,
        attention_count: usize,
        paused_count: usize,
        all_categories: &[String],
    ) {
        if attention_count == 0 && self.filter == GameFilter::Attention {
            self.filter = GameFilter::All;
        }
        if paused_count == 0 && self.filter == GameFilter::StorePaused {
            self.filter = GameFilter::All;
        }
        if matches!(
            &self.filter,
            GameFilter::Category(c)
                if !all_categories
                    .iter()
                    .any(|k| crate::models::categories_match(k, c))
        ) {
            self.filter = GameFilter::All;
        }
    }

    fn render_game_filter_popover(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        stores: &BTreeSet<Provider>,
        paused_count: usize,
        all_categories: &[String],
    ) {
        let filter_active = matches!(
            self.filter,
            GameFilter::Store(_) | GameFilter::StorePaused | GameFilter::Category(_)
        );
        let tone = if filter_active {
            ButtonTone::Secondary
        } else {
            ButtonTone::Ghost
        };
        MenuButton::new("games_filter_popover", "Filter")
            .tone(tone)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(ui, pal, |ui| {
                ui.set_min_width(MENU_MIN_WIDTH);
                if stores.len() > 1 || paused_count > 0 {
                    ui.small(egui::RichText::new("By store").color(pal.text_3));
                    for p in stores {
                        let count = self
                            .config
                            .games
                            .iter()
                            .filter(|g| g.provider == *p)
                            .count();
                        if ui
                            .selectable_label(
                                self.filter == GameFilter::Store(*p),
                                format!("{} ({count})", p.display_name()),
                            )
                            .clicked()
                        {
                            self.filter = GameFilter::Store(*p);
                            ui.close();
                        }
                    }
                    if paused_count > 0
                        && ui
                            .selectable_label(
                                self.filter == GameFilter::StorePaused,
                                format!("Paused stores ({paused_count})"),
                            )
                            .clicked()
                    {
                        self.filter = GameFilter::StorePaused;
                        ui.close();
                    }
                    ui.separator();
                }
                ui.small(egui::RichText::new("By category").color(pal.text_3));
                for cat in all_categories {
                    let count = self
                        .config
                        .games
                        .iter()
                        .filter(|g| g.has_category(cat))
                        .count();
                    let active = matches!(
                        &self.filter,
                        GameFilter::Category(c) if crate::models::categories_match(c, cat)
                    );
                    if ui
                        .selectable_label(active, format!("{cat} ({count})"))
                        .clicked()
                    {
                        self.filter = GameFilter::Category(cat.clone());
                        ui.close();
                    }
                }
                if all_categories.is_empty() {
                    ui.small(
                        egui::RichText::new("No categories yet").color(pal.text_3),
                    );
                }
                ui.separator();
                if ui.button("+ New category...").clicked() {
                    self.add_category_open = !self.add_category_open;
                    ui.close();
                }
                if ui.button("Manage categories...").clicked() {
                    self.manage_categories_open = true;
                    ui.close();
                }
            });
    }

    fn render_quick_add_category_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        glass_frame_2(pal, ui.density()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let can_add =
                crate::models::normalize_category_name(&self.new_category_input)
                    .is_some();
            let mut submit_enter = false;
            let mut submit_clicked = false;
            let mut open_manage = false;
            TrailingActionRow::new("sidebar_new_category")
                .stack_below(FoldBelow::Narrow)
                .show(
                    ui,
                    |ui| {
                        let resp = ui.add(
                            text_field(&mut self.new_category_input)
                                .hint_text("New category...")
                                .desired_width(ui.available_width()),
                        );
                        if resp.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            submit_enter = true;
                        }
                    },
                    |ui| {
                        if ui.button("Manage...").clicked() {
                            open_manage = true;
                        }
                        if ui.add_enabled(can_add, egui::Button::new("Add")).clicked() {
                            submit_clicked = true;
                        }
                    },
                );
            if open_manage {
                self.manage_categories_open = true;
                self.add_category_open = false;
            }
            if (submit_enter || submit_clicked)
                && can_add
                && let Some(added) =
                    self.config.add_category(&self.new_category_input.clone())
            {
                self.new_category_input.clear();
                self.add_category_open = false;
                self.persist_config();
                self.set_status(format!("Added category '{added}'."));
            }
        });
    }
}

fn render_game_list_row_card(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    row: &GameListRowView,
    selected: bool,
    large_threshold_bytes: u64,
    clicked: &mut Option<GameId>,
    toggled_favorite: &mut Option<GameId>,
) {
    let color = health_color(&row.health, pal);
    let row_id = ui.make_persistent_id(("game_row", row.id.as_str()));
    let look = if selected {
        RowLook::Selected
    } else if was_hovered(ui, row_id) {
        RowLook::Hovered
    } else {
        RowLook::Resting
    };
    let frame = row_frame(pal, ui.density(), look);
    let mut star_rect: Option<egui::Rect> = None;
    let resp = frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.spacing_mut().interact_size.y = 14.0;
            star_rect =
                render_game_row_title_line(ui, pal, row, color, large_threshold_bytes);
            render_game_row_subtitle(ui, pal, row, color);
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(build_game_row_tooltip(row));
    if let Some(rect) = star_rect {
        // Placed after the row click-rect so the star sits on top in z-order.
        let mut star_ui = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("game_row_star", row.id.as_str()))
                .layout(egui::Layout::left_to_right(egui::Align::Center))
                .max_rect(rect),
        );
        if StarButton::new(FavoriteState::from(row.favorite))
            .size(IconSize::Button.points())
            .show(&mut star_ui, pal)
            .clicked()
        {
            *toggled_favorite = Some(row.id.clone());
        }
    }
    if resp.clicked() && toggled_favorite.as_ref() != Some(&row.id) {
        *clicked = Some(row.id.clone());
    }
}

fn render_game_row_title_line(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    row: &GameListRowView,
    color: egui::Color32,
    large_threshold_bytes: u64,
) -> Option<egui::Rect> {
    let mut star_rect = None;
    egui::Sides::new().shrink_left().height(TAG_HEIGHT).show(
        ui,
        |ui| {
            let (rect, _) =
                ui.allocate_exact_size(IconSize::Button.square(), egui::Sense::hover());
            star_rect = Some(rect);
            status_dot(ui, color);
            let name = egui::RichText::new(&row.name).strong().color(pal.text_1);
            ui.add(egui::Label::new(name).truncate().selectable(false));
        },
        |ui| {
            if !row.shares_folder_with.is_empty() {
                shared_folder_mark(ui, pal, &row.shares_folder_with);
            }
            let Some(bytes) = row.live_bytes.filter(|b| *b >= large_threshold_bytes)
            else {
                return;
            };
            SizePill::new(bytes, SizeSeverity::Heavy)
                .show(ui, pal)
                .on_hover_text(format!(
                    "Current live saves: {} ({})",
                    human_bytes(bytes),
                    plural(row.live_files, Noun::FILE)
                ));
        },
    );
    star_rect
}

/// The "!" of a game whose save folder another game tracks too.
pub(crate) fn shared_folder_mark(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    others: &[String],
) {
    ui.label(egui::RichText::new("!").strong().color(pal.warn_fg))
        .on_hover_text(format!(
            "Shares its save folder with {}. Restoring one would roll the other back too: see its Folders tab.",
            others.join(", ")
        ));
}

fn render_game_row_subtitle(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    row: &GameListRowView,
    color: egui::Color32,
) {
    let small_font = egui::TextStyle::Small.resolve(ui.style());
    let mut job = egui::text::LayoutJob::default();
    let append_seg =
        |job: &mut egui::text::LayoutJob, text: &str, seg_color: egui::Color32| {
            job.append(
                text,
                0.0,
                egui::TextFormat::simple(small_font.clone(), seg_color),
            );
        };
    let health_color = if row.health == GameHealth::Protected {
        pal.text_3
    } else {
        color
    };
    append_seg(&mut job, row.health.label(), health_color);
    append_seg(&mut job, &format!(" · {}", row.store), pal.text_3);
    if !row.categories.is_empty() {
        append_seg(
            &mut job,
            &format!(" · {}", row.categories.join(", ")),
            pal.text_3,
        );
    }
    if let Some(p) = &row.profile {
        append_seg(&mut job, &format!(" · {p}"), pal.text_3);
    }
    if let Some(l) = &row.label {
        append_seg(&mut job, &format!(" · {l}"), pal.accent_text);
    }
    if row.suggestion {
        append_seg(&mut job, " · tip", pal.warn_fg);
    }
    ui.horizontal(|ui| {
        // Line the subtitle up under the name: past the star, the dot and their gaps.
        let gap = ui.spacing().item_spacing.x;
        ui.add_space(IconSize::Button.points() + STATUS_DOT_WIDTH + 2.0 * gap);
        ui.add(egui::Label::new(job).truncate().selectable(false));
    });
}

fn build_game_row_tooltip(row: &GameListRowView) -> String {
    let mut tip = row.health.explain().to_string();
    if !row.shares_folder_with.is_empty() {
        tip.push_str(&format!(
            "\n! Shares its save folder with {}",
            row.shares_folder_with.join(", ")
        ));
    }
    if row.favorite {
        tip.push_str("\nFavourite");
    }
    if !row.categories.is_empty() {
        tip.push_str(&format!("\nCategories: {}", row.categories.join(", ")));
    }
    if row.tracked {
        if let Some(bytes) = row.live_bytes {
            tip.push_str(&format!(
                "\nLive saves: {} ({})",
                human_bytes(bytes),
                plural(row.live_files, Noun::FILE)
            ));
        }
        if let Some(st) = &row.storage {
            let snap_lbl = plural(st.snapshot_count, Noun::SNAPSHOT);
            let history_line = if st.snapshot_raw_bytes > st.snapshot_bytes {
                format!(
                    "\nVault history: {} on disk ({snap_lbl}, {} uncompressed)",
                    human_bytes(st.snapshot_bytes),
                    human_bytes(st.snapshot_raw_bytes),
                )
            } else {
                format!(
                    "\nVault history: {} on disk ({snap_lbl})",
                    human_bytes(st.snapshot_bytes),
                )
            };
            tip.push_str(&history_line);
            if st.safety_count > 0 {
                let zip_noun = Noun::new("zip", "zips");
                tip.push_str(&format!(
                    "\nSafety zips: {} ({})",
                    human_bytes(st.safety_bytes),
                    plural(st.safety_count, zip_noun)
                ));
            }
        }
    }
    tip
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::palette;

    #[test]
    fn game_list_sorting_pins_attention_then_favorites_then_alphabetical() {
        let mut rows = vec![
            (false, false, "Zelda"),
            (false, true, "Witcher"),
            (true, false, "Outer Wilds"),
            (false, true, "Baldur's Gate"),
            (true, true, "Cyberpunk"),
            (false, false, "Alan Wake"),
        ];
        rows.sort_by(|a, b| compare_game_row_keys(*a, *b));
        let names: Vec<&str> = rows.into_iter().map(|r| r.2).collect();
        assert_eq!(
            names,
            vec![
                "Cyberpunk",
                "Outer Wilds",
                "Baldur's Gate",
                "Witcher",
                "Alan Wake",
                "Zelda",
            ]
        );
    }

    #[test]
    fn row_star_overlay_receives_click_without_triggering_row_click() {
        let pal = palette(ThemeMode::Dark);
        let ctx = egui::Context::default();
        let mut star_pos = egui::Pos2::ZERO;
        let mut row_pos = egui::Pos2::ZERO;

        let run_frame = |ctx: &egui::Context,
                         events: Vec<egui::Event>|
         -> (bool, bool, egui::Pos2, egui::Pos2) {
            let mut star_clicked = false;
            let mut row_clicked = false;
            let mut latest_star = egui::Pos2::ZERO;
            let mut latest_row = egui::Pos2::ZERO;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 120.0),
                )),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let mut star_rect = None;
                    let resp = egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.set_width(240.0);
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(14.0, 14.0),
                                    egui::Sense::hover(),
                                );
                                star_rect = Some(rect);
                                let lbl = ui.label("Elden Ring");
                                latest_row = lbl.rect.center();
                            });
                        })
                        .response
                        .interact(egui::Sense::click());
                    if let Some(rect) = star_rect {
                        latest_star = rect.center();
                        let mut star_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .id_salt("test_row_star")
                                .layout(egui::Layout::left_to_right(
                                    egui::Align::Center,
                                ))
                                .max_rect(rect),
                        );
                        if StarButton::new(FavoriteState::NotFavorited)
                            .size(14.0)
                            .show(&mut star_ui, &pal)
                            .clicked()
                        {
                            star_clicked = true;
                        }
                    }
                    if resp.clicked() {
                        row_clicked = true;
                    }
                });
            });
            out.textures_delta.clear();
            (star_clicked, row_clicked, latest_star, latest_row)
        };

        for _ in 0..2 {
            let (_, _, s, r) = run_frame(&ctx, Vec::new());
            star_pos = s;
            row_pos = r;
        }

        let _ = run_frame(
            &ctx,
            vec![
                egui::Event::PointerMoved(star_pos),
                egui::Event::PointerButton {
                    pos: star_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let (star_clicked, row_clicked, _, _) = run_frame(
            &ctx,
            vec![egui::Event::PointerButton {
                pos: star_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(star_clicked, "expected star overlay click");
        assert!(!row_clicked, "row click must not fire when clicking star");

        let _ = run_frame(
            &ctx,
            vec![
                egui::Event::PointerMoved(row_pos),
                egui::Event::PointerButton {
                    pos: row_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let (star_clicked, row_clicked, _, _) = run_frame(
            &ctx,
            vec![egui::Event::PointerButton {
                pos: row_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(!star_clicked);
        assert!(row_clicked, "expected row click");
    }
}
