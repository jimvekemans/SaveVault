//! The navigation sidebar: the app's pages, the player's games, and how their backups are
//! doing.

use crate::app::views::games_list::GameListSelectBehavior;
use crate::app::{
    AppTab, SaveVaultApp, SettingsHighlight, SettingsSection, StatusTone, SyncKind,
    SyncRequest, job_rules,
};
use crate::logo::{APP_NAME, paint_logo_mark};
use crate::models::{GameId, SidebarChoice, StoreState};
use crate::sync_engine::GameHealth;
use crate::ui::heading_font;
use crate::ui::{
    ActionButton, ButtonState, Gap, JizihubPalette, NavForm, NavItem, PillSelection,
    Spacing, UiDensity, VectorIcon,
};
use crate::ui::{BarLook, IconSize, SPLIT_MIN_WIDTH, TextSize, paint_bar};
use crate::ui::{ButtonTone, CONTROL_HEIGHT};
use eframe::egui;
use std::time::Instant;

/// Below this window width the sidebar shrinks to an icon rail and the games list moves
/// into the Games page.
pub(crate) const RAIL_BELOW_WINDOW_WIDTH: f32 = SPLIT_MIN_WIDTH;
const FULL_WIDTH: f32 = 260.0;
/// How narrow and how wide the player may drag the sidebar.
const FULL_MIN_WIDTH: f32 = 220.0;
const FULL_MAX_WIDTH: f32 = 440.0;
/// What the sidebar leaves of the window, however wide it is dragged.
const PAGE_MIN_WIDTH: f32 = 480.0;
const RAIL_WIDTH: f32 = 64.0;
const METER_HEIGHT: f32 = 4.0;

/// How much of the sidebar fits the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidebarWidth {
    /// Labels, the games list and the backup summary.
    Full,
    /// Page icons only.
    Rail,
}

impl SidebarWidth {
    /// Icons only when the window is narrow or the player collapsed the sidebar.
    pub(crate) fn for_window(window_width: f32, choice: SidebarChoice) -> Self {
        if window_width < RAIL_BELOW_WINDOW_WIDTH || choice == SidebarChoice::Icons {
            Self::Rail
        } else {
            Self::Full
        }
    }

    fn nav_form(self) -> NavForm {
        match self {
            Self::Full => NavForm::IconAndLabel,
            Self::Rail => NavForm::IconOnly,
        }
    }
}

/// Where the player's backups stand with the cloud, in their words.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CloudState {
    SignInNeeded,
    ThisPcOnly,
    Paused,
    Uploading(usize),
    UpToDate,
}

impl CloudState {
    fn label(&self) -> String {
        match self {
            Self::SignInNeeded => "Cloud sign-in needed".to_string(),
            Self::ThisPcOnly => "Saved on this PC".to_string(),
            Self::Paused => "Cloud backup paused".to_string(),
            Self::Uploading(n) => format!("{n} waiting to upload"),
            Self::UpToDate => "Cloud copy up to date".to_string(),
        }
    }
}

struct PageLink {
    tab: AppTab,
    icon: VectorIcon,
    label: &'static str,
}

const PAGE_LINKS: [PageLink; 5] = [
    PageLink {
        tab: AppTab::Games,
        icon: VectorIcon::Gamepad,
        label: "Games",
    },
    PageLink {
        tab: AppTab::Import,
        icon: VectorIcon::Restore,
        label: "Restore & import",
    },
    PageLink {
        tab: AppTab::SaveEditor,
        icon: VectorIcon::Pencil,
        label: "Save editor",
    },
    PageLink {
        tab: AppTab::Logs,
        icon: VectorIcon::Activity,
        label: "Activity",
    },
    PageLink {
        tab: AppTab::Settings,
        icon: VectorIcon::Gear,
        label: "Settings",
    },
];

impl SaveVaultApp {
    /// The sidebar as a panel: the full one can be dragged wider or narrower (the width is
    /// remembered once the player lets go), the rail has a fixed width.
    pub(super) fn show_sidebar_panel(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let density = ui.density();
        let width = self.sidebar_width;
        let shown = match width {
            SidebarWidth::Full => egui::Panel::left("savevault_sidebar")
                .resizable(true)
                .default_size(self.config.layout.sidebar_width.unwrap_or(FULL_WIDTH))
                .size_range(full_width_range(ui.ctx().content_rect().width()))
                .frame(sidebar_frame(pal, density))
                .show(ui, |ui| self.render_sidebar(ui, pal, width)),
            SidebarWidth::Rail => egui::Panel::left("savevault_sidebar_rail")
                .exact_size(RAIL_WIDTH)
                .resizable(false)
                .frame(sidebar_frame(pal, density))
                .show(ui, |ui| self.render_sidebar(ui, pal, width)),
        };
        if width == SidebarWidth::Full && !ui.ctx().input(|i| i.pointer.any_down()) {
            let now = shown.response.rect.width();
            let saved = self.config.layout.sidebar_width.unwrap_or(FULL_WIDTH);
            if (now - saved).abs() > 0.5 {
                self.config.layout.sidebar_width = Some(now);
                self.persist_config();
            }
        }
    }

    fn set_sidebar_choice(&mut self, choice: SidebarChoice) {
        self.config.layout.sidebar = choice;
        self.persist_config();
    }

    pub(super) fn render_sidebar(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        width: SidebarWidth,
    ) {
        egui::Panel::top("sidebar_pages")
            .frame(egui::Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| {
                let window = ui.ctx().content_rect().width();
                let toggle =
                    render_brand(ui, pal, width, window >= RAIL_BELOW_WINDOW_WIDTH);
                if let Some(choice) = toggle {
                    self.set_sidebar_choice(choice);
                }
                ui.gap(Gap::Section);
                self.render_page_links(ui, pal, width);
            });
        egui::Panel::bottom("sidebar_summary")
            .frame(egui::Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| match width {
                SidebarWidth::Full => self.render_backup_summary(ui, pal),
                SidebarWidth::Rail => self.render_rail_backup_button(ui, pal),
            });
        if width == SidebarWidth::Full {
            egui::CentralPanel::no_frame().show(ui, |ui| {
                ui.gap(Gap::Section);
                self.render_game_list(ui, pal, GameListSelectBehavior::OpenGamesPage);
            });
        }
    }

    fn render_page_links(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        width: SidebarWidth,
    ) {
        let attention = self.attention_count();
        ui.spacing_mut().item_spacing.y = ui.density().gap_tight;
        for link in &PAGE_LINKS {
            let count = if link.tab == AppTab::Games {
                attention
            } else {
                0
            };
            let clicked = NavItem::new(link.icon, link.label)
                .selection(PillSelection::from(self.active_tab == link.tab))
                .count(count)
                .form(width.nav_form())
                .show(ui, pal)
                .clicked();
            if clicked {
                self.open_page(link.tab);
            }
        }
        // Each plugin with a tab gets an entry under SaveVault's own pages.
        let plugin_tabs: Vec<(u16, VectorIcon, String)> = self
            .plugins
            .loaded
            .iter()
            .enumerate()
            .filter_map(|(at, plugin)| {
                let (label, icon) = plugin.tab()?;
                Some((
                    u16::try_from(at).ok()?,
                    super::plugins_ui::tab_icon(icon),
                    label.to_string(),
                ))
            })
            .collect();
        for (slot, icon, label) in plugin_tabs {
            let tab = AppTab::Plugin(slot);
            let clicked = NavItem::new(icon, &label)
                .selection(PillSelection::from(self.active_tab == tab))
                .marker(VectorIcon::Plug)
                .form(width.nav_form())
                .show(ui, pal)
                .clicked();
            if clicked {
                self.open_page(tab);
            }
        }
    }

    pub(super) fn open_page(&mut self, tab: AppTab) {
        if tab != AppTab::Settings {
            self.settings_highlight = None;
            self.scroll_to_settings_highlight = false;
        }
        self.active_tab = tab;
    }

    fn render_backup_summary(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let density = ui.density();
        ui.add_space(density.gap_group);
        ui.separator();
        ui.add_space(density.gap_item);
        ui.spacing_mut().item_spacing.y = density.gap_tight;
        self.render_cloud_line(ui, pal);
        self.render_protected_meter(ui, pal);
        self.render_live_notes(ui, pal);
        ui.add_space(density.gap_item);
        self.render_backup_everything_button(ui, pal);
        self.render_status_line(ui, pal);
    }

    fn render_cloud_line(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let cloud = self.cloud_state();
        let tone = match cloud {
            CloudState::SignInNeeded | CloudState::Paused => pal.warn_fg,
            CloudState::Uploading(_) => pal.accent_text,
            CloudState::ThisPcOnly | CloudState::UpToDate => pal.text_2,
        };
        let mut fix_clicked = false;
        ui.horizontal(|ui| {
            let (icon_rect, _) =
                ui.allocate_exact_size(IconSize::Button.square(), egui::Sense::hover());
            VectorIcon::Cloud.paint_in(ui.painter(), icon_rect, tone);
            ui.label(egui::RichText::new(cloud.label()).small().color(tone));
            if cloud == CloudState::SignInNeeded {
                fix_clicked = ui
                    .link(egui::RichText::new("Fix").small())
                    .on_hover_text("Your snapshots stay on this PC until SaveVault can sign in to your cloud repository again.")
                    .clicked();
            }
        });
        if fix_clicked {
            self.open_page(AppTab::Settings);
            self.settings_section = SettingsSection::Cloud;
            self.settings_highlight = Some(SettingsHighlight::CloudSignIn);
            self.scroll_to_settings_highlight = true;
        }
    }

    fn render_protected_meter(&self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let protected = self
            .config
            .games
            .iter()
            .filter(|g| matches!(self.health_of(g), GameHealth::Protected))
            .count();
        let enabled = self.config.games.iter().filter(|g| g.enabled).count();
        ui.label(
            egui::RichText::new(format!("{protected} of {enabled} games protected"))
                .small()
                .color(pal.text_3),
        );
        let share = if enabled == 0 {
            0.0
        } else {
            protected as f32 / enabled as f32
        };
        paint_meter(ui, pal, share);
    }

    fn render_live_notes(&self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let playing = self.running.len();
        if playing > 0 {
            let noun = if playing == 1 { "game" } else { "games" };
            ui.label(
                egui::RichText::new(format!("Playing {playing} {noun} now"))
                    .small()
                    .color(pal.accent_text),
            );
        }
        if let Some(notice) = self.watcher_supervisor.notice(Instant::now()) {
            ui.label(
                egui::RichText::new("Automatic backup paused")
                    .small()
                    .color(pal.warn_fg),
            )
            .on_hover_text(notice);
        }
    }

    fn render_backup_everything_button(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        if let Some(busy_title) = self.busy_title_shown() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&busy_title)
                            .small()
                            .color(pal.accent_text),
                    )
                    .truncate(),
                )
                .on_hover_text(&busy_title);
            });
            return;
        }
        let protectable = self.protectable_game_ids();
        let clicked = ActionButton::secondary("Back up everything")
            .leading_icon(VectorIcon::Cloud)
            .state(ButtonState::from(!protectable.is_empty()))
            .full_width()
            .show(ui, pal)
            .on_hover_text("Snapshot every game now. Only what changed is stored.")
            .clicked();
        if clicked {
            self.start_backup_everything(protectable);
        }
    }

    /// The last message from the current page, floating at the bottom of the page for a
    /// moment: it never moves the page's content. Clicking it closes it.
    pub(super) fn render_page_notice(
        &mut self,
        ctx: &egui::Context,
        pal: &JizihubPalette,
        page: egui::Rect,
    ) {
        let Some(notice) = &self.page_notice else {
            return;
        };
        let now = std::time::Instant::now();
        if notice.tab != self.active_tab || now >= notice.until {
            self.page_notice = None;
            return;
        }
        ctx.request_repaint_after(notice.until - now);
        let density = UiDensity::of(ctx);
        let width = (page.width() - 2.0 * density.page.left as f32)
            .min(crate::ui::ReadableWidth::Standard.points());
        let tone_color = match notice.tone {
            StatusTone::Error => pal.error_fg,
            StatusTone::Normal => pal.accent,
        };
        let (text, tone) = (notice.text.clone(), notice.tone);
        let shown = egui::Area::new(egui::Id::unique("page_notice"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(egui::pos2(
                page.center().x,
                page.bottom() - density.gap_section,
            ))
            .show(ctx, |ui| {
                ui.set_max_width(width);
                crate::ui::elevated_notice_frame(pal, density, tone_color)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(&text).color(
                                match tone {
                                    StatusTone::Error => pal.error_fg,
                                    StatusTone::Normal => pal.text_1,
                                },
                            ))
                            .wrap()
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text("Click to close. Activity keeps every message.")
                    })
                    .inner
            });
        if shown.inner.clicked() {
            self.page_notice = None;
        }
    }

    fn render_status_line(&self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let color = match self.status_tone {
            StatusTone::Error => pal.error_fg,
            StatusTone::Normal => pal.text_3,
        };
        ui.add(
            egui::Label::new(
                egui::RichText::new(&self.status_message)
                    .small()
                    .color(color),
            )
            .truncate(),
        )
        .on_hover_text(&self.status_message);
    }

    fn render_rail_backup_button(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        ui.vertical_centered(|ui| {
            if self.busy_title_shown().is_some() {
                ui.spinner();
                return;
            }
            let protectable = self.protectable_game_ids();
            let clicked = ActionButton::icon("rail_backup", VectorIcon::Cloud)
                .state(ButtonState::from(!protectable.is_empty()))
                .show(ui, pal)
                .on_hover_text(format!(
                    "Back up everything\n{}",
                    self.cloud_state().label()
                ))
                .clicked();
            if clicked {
                self.start_backup_everything(protectable);
            }
        });
    }

    fn cloud_state(&self) -> CloudState {
        if self.cloud_needs_sign_in {
            CloudState::SignInNeeded
        } else if !self.config.remote_configured() {
            CloudState::ThisPcOnly
        } else if !self.config.sync_enabled {
            CloudState::Paused
        } else if self.unpushed > 0 {
            CloudState::Uploading(self.unpushed)
        } else {
            CloudState::UpToDate
        }
    }

    fn busy_title_shown(&self) -> Option<String> {
        match (self.busy, self.close_after_job) {
            (false, _) => None,
            (true, false) => Some(self.busy_title.clone()),
            (true, true) => Some(job_rules::waiting_to_close_label(&self.busy_title)),
        }
    }

    pub(super) fn attention_count(&self) -> usize {
        self.config
            .games
            .iter()
            .filter(|g| {
                matches!(
                    self.health_of(g),
                    GameHealth::Conflict | GameHealth::NeedsReview
                )
            })
            .count()
    }

    fn protectable_game_ids(&self) -> Vec<GameId> {
        self.config
            .games
            .iter()
            .filter(|g| g.enabled && !g.is_placeholder())
            .filter(|g| self.config.store_state(g.provider) == StoreState::On)
            .map(|g| g.id.clone())
            .collect()
    }

    fn start_backup_everything(&mut self, ids: Vec<GameId>) {
        self.start_sync(SyncRequest {
            ids,
            label: None,
            title: "Back up everything".to_string(),
            kind: SyncKind::Bulk,
        });
    }
}

/// How wide the full sidebar may be dragged in a window `window` wide: never so wide that the
/// page gets narrower than [`PAGE_MIN_WIDTH`].
fn full_width_range(window: f32) -> egui::Rangef {
    let max = FULL_MAX_WIDTH
        .min(window - PAGE_MIN_WIDTH)
        .max(FULL_MIN_WIDTH);
    egui::Rangef::new(FULL_MIN_WIDTH, max)
}

/// The logo, and the button that collapses the sidebar (or expands it again when the window
/// is wide enough). Returns what the player asked for.
fn render_brand(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    width: SidebarWidth,
    can_expand: bool,
) -> Option<SidebarChoice> {
    let mut choice = None;
    match width {
        SidebarWidth::Full => {
            egui::Sides::new().height(CONTROL_HEIGHT).show(
                ui,
                |ui| {
                    ui.add_space(f32::from(ui.density().row.left) * 0.5);
                    paint_logo_mark(ui, pal);
                    ui.label(
                        egui::RichText::new(APP_NAME)
                            .font(heading_font(ui.ctx(), TextSize::Section))
                            .color(pal.text_1),
                    );
                },
                |ui| {
                    if ActionButton::icon(
                        "collapse_sidebar",
                        VectorIcon::ChevronDoubleLeft,
                    )
                    .tone(ButtonTone::Ghost)
                    .show(ui, pal)
                    .on_hover_text("Collapse the sidebar")
                    .clicked()
                    {
                        choice = Some(SidebarChoice::Icons);
                    }
                },
            );
        }
        SidebarWidth::Rail => {
            ui.vertical_centered(|ui| {
                paint_logo_mark(ui, pal);
                if can_expand {
                    ui.gap(Gap::Tight);
                    if ActionButton::icon("expand_sidebar", VectorIcon::ChevronRight)
                        .tone(ButtonTone::Ghost)
                        .show(ui, pal)
                        .on_hover_text("Show the sidebar with labels and your games")
                        .clicked()
                    {
                        choice = Some(SidebarChoice::Full);
                    }
                }
            });
        }
    }
    choice
}

/// A thin rounded bar, `share` of it filled in the calm "protected" green.
fn paint_meter(ui: &mut egui::Ui, pal: &JizihubPalette, share: f32) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), METER_HEIGHT),
        egui::Sense::hover(),
    );
    let look = BarLook {
        track: pal.slider_rail_bg,
        fill: pal.ok_fg,
    };
    paint_bar(ui.painter(), rect, share, look);
}

/// The sidebar panel's frame: its own warm colour, padded from the spacing scale.
pub(crate) fn sidebar_frame(pal: &JizihubPalette, density: UiDensity) -> egui::Frame {
    egui::Frame::NONE
        .fill(pal.sidebar_bg)
        .inner_margin(density.sidebar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrow_window_gets_the_icon_rail_and_a_wide_one_the_full_sidebar() {
        let full = SidebarChoice::Full;
        assert_eq!(SidebarWidth::for_window(560.0, full), SidebarWidth::Rail);
        assert_eq!(SidebarWidth::for_window(759.0, full), SidebarWidth::Rail);
        assert_eq!(SidebarWidth::for_window(760.0, full), SidebarWidth::Full);
        assert_eq!(SidebarWidth::for_window(1920.0, full), SidebarWidth::Full);
    }

    #[test]
    fn a_collapsed_sidebar_stays_icons_however_wide_the_window_is() {
        assert_eq!(
            SidebarWidth::for_window(3840.0, SidebarChoice::Icons),
            SidebarWidth::Rail
        );
    }

    #[test]
    fn the_sidebar_can_never_be_dragged_so_wide_that_the_page_gets_unreadable() {
        for window in [RAIL_BELOW_WINDOW_WIDTH, 900.0, 1220.0, 3840.0] {
            let range = full_width_range(window);
            assert!(range.min <= range.max, "window {window}: {range:?}");
            assert!(
                window - range.max >= PAGE_MIN_WIDTH,
                "window {window}: {range:?}"
            );
        }
        assert_eq!(full_width_range(3840.0).max, FULL_MAX_WIDTH);
        const { assert!(RAIL_BELOW_WINDOW_WIDTH - FULL_WIDTH >= PAGE_MIN_WIDTH) };
    }

    #[test]
    fn cloud_states_read_as_plain_sentences() {
        assert_eq!(CloudState::Uploading(3).label(), "3 waiting to upload");
        assert_eq!(CloudState::ThisPcOnly.label(), "Saved on this PC");
    }
}
