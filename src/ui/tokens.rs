//! Color tokens, theme application, surface frames, and typography helpers.

use crate::models::ThemeMode;
use crate::ui::layout::ViewportClass;
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Frame, Margin, Stroke, TextStyle, pos2, vec2,
};

/// Responsive spacing and surface density tokens derived from [`ViewportClass`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiDensity {
    pub viewport: ViewportClass,
    pub shell_margin: i8,
    pub panel_margin: i8,
    pub subcard_margin: i8,
    pub section_gap: f32,
    pub control_height: f32,
}

impl UiDensity {
    pub fn from_viewport(viewport: ViewportClass) -> Self {
        match viewport {
            ViewportClass::Compact => Self {
                viewport,
                shell_margin: 6,
                panel_margin: 10,
                subcard_margin: 8,
                section_gap: 6.0,
                control_height: 28.0,
            },
            ViewportClass::Medium | ViewportClass::Wide => Self {
                viewport,
                shell_margin: 10,
                panel_margin: 12,
                subcard_margin: 10,
                section_gap: 8.0,
                control_height: 28.0,
            },
        }
    }

    pub fn from_width(width: f32) -> Self {
        Self::from_viewport(ViewportClass::from_width(width))
    }

    /// Combined left+right stroke and inner margin of a Tier-1 [`panel_frame`].
    pub fn panel_inset(self) -> f32 {
        2.0 * (self.panel_margin as f32) + 2.0
    }
}

/// Color tokens and geometry translated from `jizihub.tokens.json` and `jizihub.css`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JizihubPalette {
    pub mode: ThemeMode,
    pub bg_canvas: Color32,
    pub bg_orb_1: Color32,
    pub bg_orb_2: Color32,
    pub bg_orb_3: Color32,
    pub grid_color: Color32,
    pub glass_1: Color32,
    pub glass_2: Color32,
    pub glass_3: Color32,
    pub glass_hover: Color32,
    pub control_bg: Color32,
    pub slider_rail_bg: Color32,
    pub surface_solid_1: Color32,
    pub surface_solid_2: Color32,
    pub surface_solid_3: Color32,
    pub border_glass: Color32,
    pub border_strong: Color32,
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

/// Returns the `jizihub` colorway palette for the given `ThemeMode`.
pub fn palette(mode: ThemeMode) -> JizihubPalette {
    match mode {
        ThemeMode::Dark => JizihubPalette {
            mode,
            // Smoked Obsidian
            bg_canvas: Color32::from_rgb(0x0c, 0x0e, 0x12),
            bg_orb_1: Color32::from_rgba_unmultiplied(255, 106, 43, 42),
            bg_orb_2: Color32::from_rgba_unmultiplied(56, 76, 110, 40),
            bg_orb_3: Color32::from_rgba_unmultiplied(234, 88, 12, 28),
            grid_color: Color32::from_rgba_unmultiplied(255, 255, 255, 11),
            glass_1: Color32::from_rgba_unmultiplied(20, 23, 30, 214),
            glass_2: Color32::from_rgba_unmultiplied(28, 32, 41, 226),
            glass_3: Color32::from_rgba_unmultiplied(36, 40, 52, 242),
            glass_hover: Color32::from_rgba_unmultiplied(52, 58, 74, 236),
            control_bg: Color32::from_rgba_unmultiplied(44, 49, 63, 232),
            slider_rail_bg: Color32::from_rgba_unmultiplied(68, 76, 96, 224),
            surface_solid_1: Color32::from_rgb(0x16, 0x19, 0x20),
            surface_solid_2: Color32::from_rgb(0x1e, 0x22, 0x2b),
            surface_solid_3: Color32::from_rgb(0x26, 0x2b, 0x37),
            border_glass: Color32::from_rgba_unmultiplied(255, 255, 255, 24),
            border_strong: Color32::from_rgba_unmultiplied(255, 255, 255, 48),
            accent: Color32::from_rgb(0xff, 0x6a, 0x2b),
            accent_hover: Color32::from_rgb(0xff, 0x81, 0x4a),
            accent_text: Color32::from_rgb(0xff, 0x82, 0x4d),
            accent_soft: Color32::from_rgba_unmultiplied(255, 106, 43, 38),
            accent_border: Color32::from_rgba_unmultiplied(255, 106, 43, 120),
            accent_contrast: Color32::from_rgb(0x11, 0x0c, 0x09),
            text_1: Color32::from_rgb(0xf4, 0xf2, 0xee),
            text_2: Color32::from_rgb(0xb8, 0xbd, 0xc8),
            text_3: Color32::from_rgb(0x8c, 0x93, 0xa3),
            warn_fg: Color32::from_rgb(245, 190, 72),
            error_fg: Color32::from_rgb(240, 98, 92),
            ok_fg: Color32::from_rgb(112, 206, 146),
        },
        ThemeMode::Light => JizihubPalette {
            mode,
            // Warm Sandstone
            bg_canvas: Color32::from_rgb(0xe7, 0xdf, 0xd4),
            bg_orb_1: Color32::from_rgba_unmultiplied(224, 98, 36, 42),
            bg_orb_2: Color32::from_rgba_unmultiplied(168, 149, 126, 52),
            bg_orb_3: Color32::from_rgba_unmultiplied(245, 158, 92, 46),
            grid_color: Color32::from_rgba_unmultiplied(66, 52, 38, 14),
            glass_1: Color32::from_rgba_unmultiplied(250, 245, 238, 216),
            glass_2: Color32::from_rgba_unmultiplied(252, 248, 243, 228),
            glass_3: Color32::from_rgba_unmultiplied(255, 252, 248, 244),
            glass_hover: Color32::from_rgba_unmultiplied(238, 229, 218, 246),
            control_bg: Color32::from_rgba_unmultiplied(228, 219, 208, 238),
            slider_rail_bg: Color32::from_rgba_unmultiplied(194, 181, 166, 238),
            surface_solid_1: Color32::from_rgb(0xf4, 0xed, 0xe3),
            surface_solid_2: Color32::from_rgb(0xfa, 0xf6, 0xf0),
            surface_solid_3: Color32::from_rgb(0xe9, 0xe0, 0xd4),
            border_glass: Color32::from_rgba_unmultiplied(72, 54, 38, 28),
            border_strong: Color32::from_rgba_unmultiplied(72, 54, 38, 58),
            accent: Color32::from_rgb(0xd9, 0x4e, 0x14),
            accent_hover: Color32::from_rgb(0xbf, 0x42, 0x0e),
            accent_text: Color32::from_rgb(0xb8, 0x3d, 0x0b),
            accent_soft: Color32::from_rgba_unmultiplied(217, 78, 20, 32),
            accent_border: Color32::from_rgba_unmultiplied(217, 78, 20, 98),
            accent_contrast: Color32::from_rgb(0xff, 0xfa, 0xf6),
            text_1: Color32::from_rgb(0x24, 0x1c, 0x15),
            text_2: Color32::from_rgb(0x52, 0x45, 0x39),
            text_3: Color32::from_rgb(0x68, 0x5a, 0x4d),
            warn_fg: Color32::from_rgb(168, 92, 10),
            error_fg: Color32::from_rgb(185, 42, 36),
            ok_fg: Color32::from_rgb(32, 128, 72),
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

/// Applies `jizihub` typography spacing, semi-rectangular radii, and colorway visuals to `egui`.
pub fn apply_jizihub_theme(ctx: &egui::Context, mode: ThemeMode) {
    let pal = palette(mode);
    let egui_theme = match mode {
        ThemeMode::Dark => egui::Theme::Dark,
        ThemeMode::Light => egui::Theme::Light,
    };
    ctx.set_theme(egui_theme);

    ctx.style_mut_of(egui_theme, |style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::proportional(16.0)),
            (
                TextStyle::Name("Heading2".into()),
                FontId::proportional(14.0),
            ),
            (TextStyle::Body, FontId::proportional(13.0)),
            (TextStyle::Button, FontId::proportional(13.0)),
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Monospace, FontId::monospace(12.0)),
        ]
        .into();

        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(10.0, 4.0);
        style.spacing.interact_size = vec2(36.0, 28.0);
        style.spacing.window_margin = Margin::same(12);

        let mut visuals = match mode {
            ThemeMode::Dark => egui::Visuals::dark(),
            ThemeMode::Light => egui::Visuals::light(),
        };

        visuals.override_text_color = Some(pal.text_1);
        visuals.weak_text_color = Some(pal.text_3);
        visuals.panel_fill = pal.bg_canvas;
        visuals.window_fill = pal.surface_solid_3;
        visuals.window_stroke = Stroke::new(1.0, pal.border_strong);
        visuals.window_corner_radius = CornerRadius::same(6);
        visuals.menu_corner_radius = CornerRadius::same(5);
        visuals.faint_bg_color = pal.glass_1;
        visuals.extreme_bg_color = pal.surface_solid_1;
        visuals.text_edit_bg_color = Some(pal.surface_solid_2);
        visuals.code_bg_color = pal.surface_solid_2;
        visuals.warn_fg_color = pal.warn_fg;
        visuals.error_fg_color = pal.error_fg;
        visuals.hyperlink_color = pal.accent_text;

        visuals.selection.bg_fill = pal.accent_soft;
        visuals.selection.stroke = Stroke::new(1.0, pal.accent);

        // Non-interactive borders and text
        visuals.widgets.noninteractive.bg_fill = pal.glass_1;
        visuals.widgets.noninteractive.weak_bg_fill = pal.surface_solid_1;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.border_glass);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text_2);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(4);

        // Inactive buttons / controls (contrasting fill so controls & slider rails stand out on glass_2)
        visuals.widgets.inactive.bg_fill = pal.control_bg;
        visuals.widgets.inactive.weak_bg_fill = pal.control_bg;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.border_strong);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text_1);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(4);

        // Hovered buttons / controls
        visuals.widgets.hovered.bg_fill = pal.glass_hover;
        visuals.widgets.hovered.weak_bg_fill = pal.glass_hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.accent_border);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, pal.text_1);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(4);

        // Active / pressed controls.
        // Keep `fg_stroke` on `pal.text_1` because egui derives `Visuals::strong_text_color()`
        // from `widgets.active.text_color()`. Accent text is applied explicitly on accent controls.
        visuals.widgets.active.bg_fill = pal.accent_soft;
        visuals.widgets.active.weak_bg_fill = pal.accent_soft;
        visuals.widgets.active.bg_stroke = Stroke::new(1.5, pal.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.5, pal.text_1);
        visuals.widgets.active.corner_radius = CornerRadius::same(4);

        // Open menus / combos
        visuals.widgets.open.bg_fill = pal.glass_3;
        visuals.widgets.open.weak_bg_fill = pal.glass_3;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, pal.accent_border);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, pal.text_1);
        visuals.widgets.open.corner_radius = CornerRadius::same(5);

        visuals.slider_trailing_fill = true;
        style.visuals = visuals;
    });
}

struct RadialOrb {
    center: egui::Pos2,
    radius: f32,
    color: Color32,
}

/// Paints the `jizihub` Ambient Orbs + 48px architectural grid across `rect`.
pub fn paint_ambient_backdrop_in(
    painter: &egui::Painter,
    rect: egui::Rect,
    pal: &JizihubPalette,
) {
    painter.rect_filled(rect, 0.0, pal.bg_canvas);

    paint_radial_orb(
        painter,
        RadialOrb {
            center: pos2(rect.right() - rect.width() * 0.14, rect.top() + 90.0),
            radius: 340.0,
            color: pal.bg_orb_1,
        },
    );
    paint_radial_orb(
        painter,
        RadialOrb {
            center: pos2(rect.left() + rect.width() * 0.14, rect.bottom() - 80.0),
            radius: 320.0,
            color: pal.bg_orb_2,
        },
    );
    paint_radial_orb(
        painter,
        RadialOrb {
            center: pos2(rect.left() + rect.width() * 0.45, rect.center().y),
            radius: 260.0,
            color: pal.bg_orb_3,
        },
    );

    // 48px architectural grid
    let step = 48.0_f32;
    let stroke = Stroke::new(1.0, pal.grid_color);
    let mut x = rect.left();
    while x <= rect.right() {
        painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], stroke);
        x += step;
    }
    let mut y = rect.top();
    while y <= rect.bottom() {
        painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], stroke);
        y += step;
    }
}

/// Paints the `jizihub` Ambient Orbs + 48px architectural grid behind a panel.
pub fn paint_ambient_backdrop(ui: &egui::Ui, pal: &JizihubPalette) {
    paint_ambient_backdrop_in(ui.painter(), ui.max_rect(), pal);
}

fn paint_radial_orb(painter: &egui::Painter, orb: RadialOrb) {
    // 16 layered concentric rings give a smooth radial falloff without visible banding in Light mode.
    let rings = 16;
    for i in (1..=rings).rev() {
        let t = i as f32 / rings as f32;
        let r = orb.radius * t;
        let falloff = (1.0 - t * 0.85).powi(2);
        let alpha = ((orb.color.a() as f32) * (0.25 + 0.75 * falloff)
            / (rings as f32 * 0.45))
            .clamp(0.0, 255.0) as u8;
        if alpha == 0 {
            continue;
        }
        let ring_color = Color32::from_rgba_unmultiplied(
            orb.color.r(),
            orb.color.g(),
            orb.color.b(),
            alpha,
        );
        painter.circle_filled(orb.center, r, ring_color);
    }
}

/// Responsive Tier-1 outer frosted glass panel (`6px` radius).
pub fn panel_frame(pal: &JizihubPalette, density: UiDensity) -> Frame {
    Frame::new()
        .fill(pal.glass_1)
        .stroke(Stroke::new(1.0, pal.border_glass))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(density.panel_margin))
}

/// Responsive Tier-2 nested interactive panel (`5px` radius).
pub fn subcard_frame(pal: &JizihubPalette, density: UiDensity) -> Frame {
    Frame::new()
        .fill(pal.glass_2)
        .stroke(Stroke::new(1.0, pal.border_glass))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::same(density.subcard_margin))
}

/// Compact strip frame for horizontal toolbars, filters, and sub-navigation bars.
pub fn strip_frame(pal: &JizihubPalette) -> Frame {
    Frame::new()
        .fill(pal.glass_1)
        .stroke(Stroke::new(1.0, pal.border_glass))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(8, 5))
}

/// Tier-1 outer frosted glass panel (`6px` radius, `12px` margin).
pub fn glass_frame_1(pal: &JizihubPalette) -> Frame {
    Frame::new()
        .fill(pal.glass_1)
        .stroke(Stroke::new(1.0, pal.border_glass))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(12))
}

/// Tier-2 nested interactive panel (`5px` radius, `10px` margin).
pub fn glass_frame_2(pal: &JizihubPalette) -> Frame {
    Frame::new()
        .fill(pal.glass_2)
        .stroke(Stroke::new(1.0, pal.border_glass))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::same(10))
}

/// Tier-3 floating top bar / modal / highlighted card (`5px` radius, `10px` margin, stronger border).
pub fn glass_frame_3(pal: &JizihubPalette) -> Frame {
    Frame::new()
        .fill(pal.glass_3)
        .stroke(Stroke::new(1.0, pal.border_strong))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::same(10))
}

/// Primary page / header heading (`16px` strong `pal.text_1`).
pub fn page_title(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
) -> egui::Response {
    ui.label(
        egui::RichText::new(text)
            .size(16.0)
            .strong()
            .color(pal.text_1),
    )
}

/// Section heading (`14.5px`, crisp primary text).
pub fn section_title(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
) -> egui::Response {
    ui.label(
        egui::RichText::new(text)
            .size(14.5)
            .strong()
            .color(pal.text_1),
    )
}

/// Card sub-heading (`14px`, crisp primary text).
pub fn card_title(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
) -> egui::Response {
    ui.label(
        egui::RichText::new(text)
            .size(14.0)
            .strong()
            .color(pal.text_1),
    )
}

/// Muted helper caption (`text_3`).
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
