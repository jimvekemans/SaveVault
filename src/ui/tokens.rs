//! Color tokens, theme application, surface frames, and typography helpers.

use crate::models::ThemeMode;
use crate::ui::fonts::{heading_family_in, heading_font};
use crate::ui::layout::ViewportClass;
use crate::ui::sizes::{
    BAR_RADIUS, CARD_RADIUS, CONTROL_HEIGHT, CONTROL_RADIUS, DIALOG_RADIUS, ROW_RADIUS,
    STROKE_HAIRLINE, STROKE_ICON, SUBCARD_RADIUS, TextSize, text_styles,
};
use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, Stroke, vec2};

/// The kind of surface a margin pads. Each has one margin per window size in [`UiDensity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inset {
    /// The content area's distance from the window and sidebar edges.
    Page,
    /// Inside the navigation sidebar.
    Sidebar,
    /// Inside a card ([`panel_frame`], [`glass_frame_1`]).
    Card,
    /// Inside a card nested in a card ([`subcard_frame`], [`glass_frame_2`]).
    Subcard,
    /// Inside a notice or banner ([`notice_frame`]).
    Notice,
    /// Inside one row of a list or menu.
    Row,
    /// Inside a toolbar or filter strip ([`strip_frame`]).
    Strip,
    /// Inside a dialog.
    Dialog,
}

/// Space between two things, from closest to furthest apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    /// A label and its caption, a heading and its subtitle.
    Tight,
    /// Controls next to or below each other in one group.
    Item,
    /// Groups inside one card.
    Group,
    /// Cards and page sections.
    Section,
}

/// The app's one spacing scale. Every margin and gap comes from here, and depends only on
/// the window's size, so the same kind of element is spaced the same way on every screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiDensity {
    pub viewport: ViewportClass,
    pub page: Margin,
    pub sidebar: Margin,
    pub card: Margin,
    pub subcard: Margin,
    pub notice: Margin,
    pub row: Margin,
    pub strip: Margin,
    pub dialog: Margin,
    pub gap_tight: f32,
    pub gap_item: f32,
    pub gap_group: f32,
    pub gap_section: f32,
    pub control_height: f32,
}

impl UiDensity {
    pub fn from_viewport(viewport: ViewportClass) -> Self {
        match viewport {
            ViewportClass::Compact => Self {
                viewport,
                page: Margin::symmetric(14, 12),
                sidebar: Margin::symmetric(8, 12),
                card: Margin::same(14),
                subcard: Margin::same(10),
                notice: Margin::symmetric(12, 10),
                row: Margin::symmetric(8, 6),
                strip: Margin::symmetric(6, 4),
                dialog: Margin::same(18),
                gap_tight: 3.0,
                gap_item: 6.0,
                gap_group: 10.0,
                gap_section: 14.0,
                control_height: CONTROL_HEIGHT,
            },
            ViewportClass::Medium => Self {
                viewport,
                page: Margin::symmetric(22, 18),
                sidebar: Margin::symmetric(12, 16),
                card: Margin::same(18),
                subcard: Margin::same(12),
                notice: Margin::symmetric(16, 12),
                row: Margin::symmetric(10, 7),
                strip: Margin::symmetric(8, 6),
                dialog: Margin::same(22),
                gap_tight: 4.0,
                gap_item: 8.0,
                gap_group: 14.0,
                gap_section: 18.0,
                control_height: CONTROL_HEIGHT,
            },
            ViewportClass::Wide => Self {
                viewport,
                page: Margin::symmetric(30, 22),
                sidebar: Margin::symmetric(14, 18),
                card: Margin::same(20),
                subcard: Margin::same(14),
                notice: Margin::symmetric(18, 14),
                row: Margin::symmetric(10, 7),
                strip: Margin::symmetric(8, 6),
                dialog: Margin::same(24),
                gap_tight: 4.0,
                gap_item: 8.0,
                gap_group: 16.0,
                gap_section: 22.0,
                control_height: CONTROL_HEIGHT,
            },
        }
    }

    /// The scale for a window `width` points wide.
    pub fn from_width(width: f32) -> Self {
        Self::from_viewport(ViewportClass::from_width(width))
    }

    /// The scale for the window `ctx` draws into.
    pub fn of(ctx: &egui::Context) -> Self {
        Self::from_width(ctx.content_rect().width())
    }

    pub fn margin(self, inset: Inset) -> Margin {
        match inset {
            Inset::Page => self.page,
            Inset::Sidebar => self.sidebar,
            Inset::Card => self.card,
            Inset::Subcard => self.subcard,
            Inset::Notice => self.notice,
            Inset::Row => self.row,
            Inset::Strip => self.strip,
            Inset::Dialog => self.dialog,
        }
    }

    pub fn gap(self, gap: Gap) -> f32 {
        match gap {
            Gap::Tight => self.gap_tight,
            Gap::Item => self.gap_item,
            Gap::Group => self.gap_group,
            Gap::Section => self.gap_section,
        }
    }

    /// Column and row gaps of a grid of labels and values.
    pub fn grid_spacing(self) -> egui::Vec2 {
        vec2(self.gap_group, self.gap_tight)
    }

    /// Combined left+right stroke and inner margin of a [`panel_frame`].
    pub fn panel_inset(self) -> f32 {
        self.card.sum().x + 2.0
    }

    /// Sets egui's own spacing between widgets to this scale.
    pub fn apply_to(self, spacing: &mut egui::style::Spacing) {
        spacing.item_spacing = vec2(self.gap_item, self.gap_item);
        spacing.window_margin = self.dialog;
    }
}

/// Spacing from the app's scale, straight from a `Ui`.
pub trait Spacing {
    /// The spacing scale for this window.
    fn density(&self) -> UiDensity;
    /// Adds `gap` of empty space in the current layout direction.
    fn gap(&mut self, gap: Gap);
}

impl Spacing for egui::Ui {
    fn density(&self) -> UiDensity {
        UiDensity::of(self.ctx())
    }

    fn gap(&mut self, gap: Gap) {
        let space = self.density().gap(gap);
        self.add_space(space);
    }
}

/// The app's colours: warm paper neutrals, one honey accent, and soft status colours.
///
/// Surfaces stack from the sidebar (darkest in light mode) through the canvas to the cards,
/// so a card reads as lifted without a heavy border.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JizihubPalette {
    pub mode: ThemeMode,
    /// The content area behind every page.
    pub bg_canvas: Color32,
    /// The navigation sidebar.
    pub sidebar_bg: Color32,
    /// Cards.
    pub glass_1: Color32,
    /// Cards inside cards, list rows, strips.
    pub glass_2: Color32,
    /// Floating surfaces: menus, popups.
    pub glass_3: Color32,
    pub glass_hover: Color32,
    pub control_bg: Color32,
    pub slider_rail_bg: Color32,
    pub surface_solid_1: Color32,
    pub surface_solid_2: Color32,
    pub surface_solid_3: Color32,
    pub border_glass: Color32,
    pub border_strong: Color32,
    /// The soft drop shadow under cards and dialogs.
    pub shadow: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_text: Color32,
    pub accent_soft: Color32,
    pub accent_border: Color32,
    pub accent_contrast: Color32,
    pub text_1: Color32,
    pub text_2: Color32,
    pub text_3: Color32,
    pub warn_fg: Color32,
    pub error_fg: Color32,
    pub ok_fg: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// Returns the colour palette for the given `ThemeMode`.
pub fn palette(mode: ThemeMode) -> JizihubPalette {
    match mode {
        ThemeMode::Dark => JizihubPalette {
            mode,
            // Night tea: warm charcoal, honey accent.
            bg_canvas: hex(0x1e1c1a),
            sidebar_bg: hex(0x181614),
            glass_1: hex(0x262320),
            glass_2: hex(0x2c2926),
            glass_3: hex(0x2a2724),
            glass_hover: hex(0x34302c),
            control_bg: hex(0x2c2926),
            slider_rail_bg: hex(0x403b35),
            surface_solid_1: hex(0x221f1c),
            surface_solid_2: hex(0x221f1c),
            surface_solid_3: hex(0x302c28),
            border_glass: hex(0x332f2a),
            border_strong: hex(0x433d37),
            shadow: Color32::from_black_alpha(70),
            accent: hex(0xe3a35a),
            accent_hover: hex(0xedb373),
            accent_text: hex(0xedb777),
            accent_soft: Color32::from_rgba_unmultiplied(227, 163, 90, 36),
            accent_border: Color32::from_rgba_unmultiplied(227, 163, 90, 110),
            accent_contrast: hex(0x241a0f),
            text_1: hex(0xf1ece5),
            text_2: hex(0xbdb4a9),
            text_3: hex(0x958c82),
            warn_fg: hex(0xe8b25e),
            error_fg: hex(0xee8a80),
            ok_fg: hex(0x8cc79a),
        },
        ThemeMode::Light => JizihubPalette {
            mode,
            // Mochi: warm paper, honey accent.
            bg_canvas: hex(0xfbf9f6),
            sidebar_bg: hex(0xf4f0ea),
            glass_1: hex(0xffffff),
            glass_2: hex(0xf7f3ee),
            glass_3: hex(0xffffff),
            glass_hover: hex(0xefe9e1),
            control_bg: hex(0xffffff),
            slider_rail_bg: hex(0xe6ded3),
            surface_solid_1: hex(0xf7f3ee),
            surface_solid_2: hex(0xffffff),
            surface_solid_3: hex(0xf1ece5),
            border_glass: hex(0xece5dc),
            border_strong: hex(0xddd4c8),
            shadow: Color32::from_rgba_unmultiplied(92, 70, 40, 18),
            accent: hex(0xb06c25),
            accent_hover: hex(0x9e5f1d),
            accent_text: hex(0x9a5b12),
            accent_soft: Color32::from_rgba_unmultiplied(196, 128, 52, 30),
            accent_border: Color32::from_rgba_unmultiplied(176, 108, 37, 90),
            accent_contrast: hex(0xffffff),
            text_1: hex(0x2e2a25),
            text_2: hex(0x6b635a),
            text_3: hex(0x857c72),
            warn_fg: hex(0x9a6410),
            error_fg: hex(0xb4473f),
            ok_fg: hex(0x3f7d52),
        },
    }
}

/// The colorway to draw: the user's choice, or the system's when they follow it (`None`).
/// A system that reports no preference gets the light theme.
pub fn resolve_theme(
    choice: Option<ThemeMode>,
    system: Option<egui::Theme>,
) -> ThemeMode {
    choice.unwrap_or(match system {
        Some(egui::Theme::Dark) => ThemeMode::Dark,
        Some(egui::Theme::Light) | None => ThemeMode::Light,
    })
}

/// The desktop's light or dark preference on Linux. winit reports none there, so this asks the
/// XDG desktop portal (`org.freedesktop.appearance color-scheme`, published by GNOME, KDE and
/// others) through `dbus-send`. `None` without a portal or without a preference.
#[cfg(target_os = "linux")]
pub fn read_desktop_theme() -> Option<egui::Theme> {
    let reply = std::process::Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply=literal",
            "--reply-timeout=500",
            "--dest=org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings.Read",
            "string:org.freedesktop.appearance",
            "string:color-scheme",
        ])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !reply.status.success() {
        return None;
    }
    standardize_color_scheme(&String::from_utf8_lossy(&reply.stdout))
}

/// Windows and macOS report their theme through egui already.
#[cfg(not(target_os = "linux"))]
pub fn read_desktop_theme() -> Option<egui::Theme> {
    None
}

/// The portal's reply, `variant variant uint32 <n>`: 1 prefers dark, 2 prefers light, 0 has no
/// preference.
#[cfg(any(target_os = "linux", test))]
fn standardize_color_scheme(reply: &str) -> Option<egui::Theme> {
    match reply.split_whitespace().last()?.parse::<u32>().ok()? {
        1 => Some(egui::Theme::Dark),
        2 => Some(egui::Theme::Light),
        _ => None,
    }
}

/// Applies the app's typography, spacing, rounded shapes and colours to `egui`.
pub fn apply_jizihub_theme(ctx: &egui::Context, mode: ThemeMode) {
    let pal = palette(mode);
    let egui_theme = match mode {
        ThemeMode::Dark => egui::Theme::Dark,
        ThemeMode::Light => egui::Theme::Light,
    };
    ctx.set_theme(egui_theme);
    let heading_family = heading_family_in(ctx);

    ctx.style_mut_of(egui_theme, |style| {
        style.text_styles = text_styles(&heading_family);

        UiDensity::from_viewport(ViewportClass::Medium).apply_to(&mut style.spacing);
        style.spacing.button_padding = vec2(12.0, 4.0);
        style.spacing.interact_size = vec2(36.0, CONTROL_HEIGHT);
        style.spacing.menu_margin = Margin::same(8);
        style.spacing.icon_width = 16.0;
        style.spacing.icon_width_inner = 9.0;
        style.spacing.scroll = egui::style::ScrollStyle {
            bar_width: 6.0,
            floating_width: 3.0,
            ..egui::style::ScrollStyle::floating()
        };

        let mut visuals = match mode {
            ThemeMode::Dark => egui::Visuals::dark(),
            ThemeMode::Light => egui::Visuals::light(),
        };

        let control = CornerRadius::same(CONTROL_RADIUS);
        let shadow = soft_shadow(&pal, 20);
        visuals.override_text_color = Some(pal.text_1);
        visuals.weak_text_color = Some(pal.text_3);
        visuals.panel_fill = pal.bg_canvas;
        visuals.window_fill = pal.glass_1;
        visuals.window_stroke = Stroke::new(STROKE_HAIRLINE, pal.border_glass);
        visuals.window_corner_radius = CornerRadius::same(DIALOG_RADIUS);
        visuals.window_shadow = shadow;
        visuals.popup_shadow = soft_shadow(&pal, 14);
        visuals.menu_corner_radius = CornerRadius::same(SUBCARD_RADIUS);
        visuals.faint_bg_color = pal.glass_2;
        visuals.extreme_bg_color = pal.surface_solid_2;
        visuals.text_edit_bg_color = Some(pal.surface_solid_2);
        visuals.code_bg_color = pal.glass_2;
        visuals.warn_fg_color = pal.warn_fg;
        visuals.error_fg_color = pal.error_fg;
        visuals.hyperlink_color = pal.accent_text;
        visuals.window_highlight_topmost = false;

        visuals.selection.bg_fill = pal.accent_soft;
        visuals.selection.stroke = Stroke::new(STROKE_HAIRLINE, pal.accent);

        // Non-interactive borders (separators, frames) and text.
        visuals.widgets.noninteractive.bg_fill = pal.glass_1;
        visuals.widgets.noninteractive.weak_bg_fill = pal.glass_2;
        visuals.widgets.noninteractive.bg_stroke =
            Stroke::new(STROKE_HAIRLINE, pal.border_glass);
        visuals.widgets.noninteractive.fg_stroke =
            Stroke::new(STROKE_HAIRLINE, pal.text_2);
        visuals.widgets.noninteractive.corner_radius = control;

        // Resting buttons and fields: a white face with a hairline outline.
        visuals.widgets.inactive.bg_fill = pal.control_bg;
        visuals.widgets.inactive.weak_bg_fill = pal.control_bg;
        visuals.widgets.inactive.bg_stroke =
            Stroke::new(STROKE_HAIRLINE, pal.border_strong);
        visuals.widgets.inactive.fg_stroke = Stroke::new(STROKE_HAIRLINE, pal.text_1);
        visuals.widgets.inactive.corner_radius = control;
        visuals.widgets.inactive.expansion = 0.0;

        visuals.widgets.hovered.bg_fill = pal.glass_hover;
        visuals.widgets.hovered.weak_bg_fill = pal.glass_hover;
        visuals.widgets.hovered.bg_stroke =
            Stroke::new(STROKE_HAIRLINE, pal.border_strong);
        visuals.widgets.hovered.fg_stroke = Stroke::new(STROKE_ICON, pal.text_1);
        visuals.widgets.hovered.corner_radius = control;
        visuals.widgets.hovered.expansion = 0.0;

        // Keep `fg_stroke` on `pal.text_1` because egui derives `Visuals::strong_text_color()`
        // from `widgets.active.text_color()`. Accent text is applied explicitly on accent controls.
        visuals.widgets.active.bg_fill = pal.accent_soft;
        visuals.widgets.active.weak_bg_fill = pal.accent_soft;
        visuals.widgets.active.bg_stroke =
            Stroke::new(STROKE_HAIRLINE, pal.accent_border);
        visuals.widgets.active.fg_stroke = Stroke::new(STROKE_ICON, pal.text_1);
        visuals.widgets.active.corner_radius = control;
        visuals.widgets.active.expansion = 0.0;

        visuals.widgets.open.bg_fill = pal.glass_3;
        visuals.widgets.open.weak_bg_fill = pal.glass_3;
        visuals.widgets.open.bg_stroke =
            Stroke::new(STROKE_HAIRLINE, pal.accent_border);
        visuals.widgets.open.fg_stroke = Stroke::new(STROKE_HAIRLINE, pal.text_1);
        visuals.widgets.open.corner_radius = control;

        visuals.slider_trailing_fill = true;
        visuals.handle_shape = egui::style::HandleShape::Circle;
        style.visuals = visuals;
    });
}

/// A soft, warm drop shadow `blur` pixels wide.
pub fn soft_shadow(pal: &JizihubPalette, blur: u8) -> egui::Shadow {
    egui::Shadow {
        offset: [0, 2],
        blur,
        spread: 0,
        color: pal.shadow,
    }
}

/// How strongly [`tint`] lays a colour over the surface below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tint {
    /// The fill of a notice, a danger button or a warning pill.
    Soft,
    /// An outline in that colour.
    Border,
    /// A filled bar that must read as the colour itself (a slider's track).
    Strong,
}

/// `color` made see-through by `strength`. Dark surfaces need a little more of it to show.
pub fn tint(pal: &JizihubPalette, color: Color32, strength: Tint) -> Color32 {
    let alpha = match (strength, pal.mode) {
        (Tint::Soft, ThemeMode::Dark) => 30,
        (Tint::Soft, ThemeMode::Light) => 22,
        (Tint::Border, _) => 110,
        (Tint::Strong, _) => 165,
    };
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// What a list row is showing, for [`row_frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLook {
    Resting,
    /// Every other row of a long table, so the eye can follow a line.
    Striped,
    Hovered,
    Selected,
}

impl RowLook {
    /// [`RowLook::Striped`] on every other row of a table, counting from 0.
    pub fn striped_at(index: usize) -> Self {
        if index % 2 == 1 {
            Self::Striped
        } else {
            Self::Resting
        }
    }

    /// [`RowLook::Selected`] for the chosen row, [`RowLook::Resting`] for the others.
    pub fn chosen_if(selection: crate::ui::PillSelection) -> Self {
        if selection.is_active() {
            Self::Selected
        } else {
            Self::Resting
        }
    }
}

/// One row of a list: rounded, padded from the spacing scale, filled by what it shows.
pub fn row_frame(pal: &JizihubPalette, density: UiDensity, look: RowLook) -> Frame {
    let fill = match look {
        RowLook::Resting => Color32::TRANSPARENT,
        RowLook::Striped => pal.glass_2,
        RowLook::Hovered => pal.glass_hover,
        RowLook::Selected => pal.accent_soft,
    };
    Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(ROW_RADIUS))
        .inner_margin(density.row)
}

/// A thin rounded bar painted `share` full of `fill`, for meters and storage bars.
pub fn paint_bar(painter: &egui::Painter, rect: egui::Rect, share: f32, look: BarLook) {
    let radius = CornerRadius::same(BAR_RADIUS);
    painter.rect_filled(rect, radius, look.track);
    let mut filled = rect;
    filled.set_width(rect.width() * share.clamp(0.0, 1.0));
    painter.rect_filled(filled, radius, look.fill);
}

/// Colours of a [`paint_bar`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarLook {
    pub track: Color32,
    pub fill: Color32,
}

/// Paints the calm canvas behind the pages: one flat, warm colour.
pub fn paint_ambient_backdrop_in(
    painter: &egui::Painter,
    rect: egui::Rect,
    pal: &JizihubPalette,
) {
    painter.rect_filled(rect, 0.0, pal.bg_canvas);
}

/// Paints the canvas behind a panel.
pub fn paint_ambient_backdrop(ui: &egui::Ui, pal: &JizihubPalette) {
    paint_ambient_backdrop_in(ui.painter(), ui.max_rect(), pal);
}

/// A card: the main surface of a page, lifted off the canvas by a soft shadow.
/// What every card does with its frame: fill the row it is in, and lay its content out within
/// that width. One place for it, instead of each card setting its own width.
pub trait CardFrame {
    fn show_card<R>(
        self,
        ui: &mut egui::Ui,
        add_contents: impl FnOnce(&mut egui::Ui) -> R,
    ) -> egui::InnerResponse<R>;
}

impl CardFrame for Frame {
    fn show_card<R>(
        self,
        ui: &mut egui::Ui,
        add_contents: impl FnOnce(&mut egui::Ui) -> R,
    ) -> egui::InnerResponse<R> {
        self.show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui)
        })
    }
}

pub fn panel_frame(pal: &JizihubPalette, density: UiDensity) -> Frame {
    Frame::new()
        .fill(pal.glass_1)
        .stroke(Stroke::new(STROKE_HAIRLINE, pal.border_glass))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .shadow(soft_shadow(pal, 12))
        .inner_margin(density.card)
}

/// A card inside a card: a faint tint, no outline.
pub fn subcard_frame(pal: &JizihubPalette, density: UiDensity) -> Frame {
    Frame::new()
        .fill(pal.glass_2)
        .corner_radius(CornerRadius::same(SUBCARD_RADIUS))
        .inner_margin(density.subcard)
}

/// A quiet strip for toolbars, filters and sub-navigation.
pub fn strip_frame(pal: &JizihubPalette, density: UiDensity) -> Frame {
    Frame::new()
        .fill(pal.glass_2)
        .corner_radius(CornerRadius::same(SUBCARD_RADIUS))
        .inner_margin(density.strip)
}

/// A card, padded from the window's spacing scale.
pub fn glass_frame_1(pal: &JizihubPalette, density: UiDensity) -> Frame {
    panel_frame(pal, density)
}

/// A tinted block inside a card.
pub fn glass_frame_2(pal: &JizihubPalette, density: UiDensity) -> Frame {
    subcard_frame(pal, density)
}

/// A highlighted, floating card.
pub fn glass_frame_3(pal: &JizihubPalette, density: UiDensity) -> Frame {
    Frame::new()
        .fill(pal.glass_3)
        .stroke(Stroke::new(STROKE_HAIRLINE, pal.border_glass))
        .corner_radius(CornerRadius::same(SUBCARD_RADIUS))
        .shadow(soft_shadow(pal, 12))
        .inner_margin(density.subcard)
}

/// A gentle notice: a tinted card in `tone` with no hard outline.
pub fn notice_frame(pal: &JizihubPalette, density: UiDensity, tone: Color32) -> Frame {
    Frame::new()
        .fill(tint(pal, tone, Tint::Soft))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(density.notice)
}

/// A notice floating over the page: the notice's tint over the card colour, so it reads on
/// top of anything, with a shadow.
pub fn elevated_notice_frame(
    pal: &JizihubPalette,
    density: UiDensity,
    tone: Color32,
) -> Frame {
    Frame::new()
        .fill(pal.glass_3)
        .stroke(Stroke::new(STROKE_HAIRLINE, tint(pal, tone, Tint::Border)))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .shadow(soft_shadow(pal, 16))
        .inner_margin(density.notice)
}

/// Page heading ([`TextSize::Title`]).
pub fn page_title(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
) -> egui::Response {
    let font = heading_font(ui.ctx(), TextSize::Title);
    ui.label(egui::RichText::new(text).font(font).color(pal.text_1))
}

/// Section heading ([`TextSize::Section`]).
pub fn section_title(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
) -> egui::Response {
    let font = heading_font(ui.ctx(), TextSize::Section);
    ui.label(egui::RichText::new(text).font(font).color(pal.text_1))
}

/// Card heading ([`TextSize::Section`]).
pub fn card_title(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
) -> egui::Response {
    let font = heading_font(ui.ctx(), TextSize::Section);
    ui.label(egui::RichText::new(text).font(font).color(pal.text_1))
}

/// Muted helper caption ([`TextSize::Caption`], `text_3`).
pub fn muted_caption(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
) -> egui::Response {
    ui.small(egui::RichText::new(text).color(pal.text_3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_theme_follows_the_system_unless_the_user_picked_one() {
        assert_eq!(
            resolve_theme(None, None),
            ThemeMode::Light,
            "no system preference: light"
        );
        assert_eq!(
            resolve_theme(None, Some(egui::Theme::Light)),
            ThemeMode::Light
        );
        assert_eq!(
            resolve_theme(None, Some(egui::Theme::Dark)),
            ThemeMode::Dark
        );
        assert_eq!(
            resolve_theme(Some(ThemeMode::Dark), Some(egui::Theme::Light)),
            ThemeMode::Dark
        );
        assert_eq!(
            resolve_theme(Some(ThemeMode::Light), Some(egui::Theme::Dark)),
            ThemeMode::Light
        );
    }

    #[test]
    fn the_portal_color_scheme_reply_is_read() {
        assert_eq!(
            standardize_color_scheme("   variant       variant          uint32 1\n"),
            Some(egui::Theme::Dark)
        );
        assert_eq!(
            standardize_color_scheme("   variant       variant          uint32 2\n"),
            Some(egui::Theme::Light)
        );
        assert_eq!(
            standardize_color_scheme("   variant       variant          uint32 0\n"),
            None
        );
        assert_eq!(standardize_color_scheme(""), None);
        assert_eq!(
            standardize_color_scheme("Error org.freedesktop.DBus.Error.ServiceUnknown"),
            None
        );
    }

    #[test]
    fn strong_text_color_uses_neutral_text_1_not_accent_orange() {
        let ctx = egui::Context::default();
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            apply_jizihub_theme(&ctx, mode);
            let pal = palette(mode);
            let theme = match mode {
                ThemeMode::Dark => egui::Theme::Dark,
                ThemeMode::Light => egui::Theme::Light,
            };
            ctx.style_of(theme).visuals.strong_text_color();
            assert_eq!(ctx.style_of(theme).visuals.strong_text_color(), pal.text_1);
        }
    }
}
