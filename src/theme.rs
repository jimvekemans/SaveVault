use crate::models::ThemeMode;
use eframe::egui::{
    self, Color32, CornerRadius, Frame, Margin, Stroke, Vec2, pos2, vec2,
};

/// Color tokens and geometry translated from `jizihub.tokens.json` and `jizihub.css`.
#[derive(Debug, Clone)]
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
            bg_orb_1: Color32::from_rgba_unmultiplied(255, 106, 43, 46),
            bg_orb_2: Color32::from_rgba_unmultiplied(56, 76, 110, 44),
            bg_orb_3: Color32::from_rgba_unmultiplied(234, 88, 12, 32),
            grid_color: Color32::from_rgba_unmultiplied(255, 255, 255, 12),
            glass_1: Color32::from_rgba_unmultiplied(22, 25, 32, 212),
            glass_2: Color32::from_rgba_unmultiplied(30, 34, 43, 226),
            glass_3: Color32::from_rgba_unmultiplied(36, 40, 52, 242),
            glass_hover: Color32::from_rgba_unmultiplied(48, 54, 68, 232),
            surface_solid_1: Color32::from_rgb(0x16, 0x19, 0x20),
            surface_solid_2: Color32::from_rgb(0x1e, 0x22, 0x2b),
            surface_solid_3: Color32::from_rgb(0x24, 0x28, 0x34),
            border_glass: Color32::from_rgba_unmultiplied(255, 255, 255, 24),
            border_strong: Color32::from_rgba_unmultiplied(255, 255, 255, 44),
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
            bg_orb_1: Color32::from_rgba_unmultiplied(224, 98, 36, 48),
            bg_orb_2: Color32::from_rgba_unmultiplied(168, 149, 126, 60),
            bg_orb_3: Color32::from_rgba_unmultiplied(245, 158, 92, 54),
            grid_color: Color32::from_rgba_unmultiplied(66, 52, 38, 15),
            glass_1: Color32::from_rgba_unmultiplied(250, 245, 238, 214),
            glass_2: Color32::from_rgba_unmultiplied(252, 248, 243, 228),
            glass_3: Color32::from_rgba_unmultiplied(255, 252, 248, 244),
            glass_hover: Color32::from_rgba_unmultiplied(255, 252, 248, 252),
            surface_solid_1: Color32::from_rgb(0xf4, 0xed, 0xe3),
            surface_solid_2: Color32::from_rgb(0xfa, 0xf6, 0xf0),
            surface_solid_3: Color32::from_rgb(0xff, 0xfc, 0xf8),
            border_glass: Color32::from_rgba_unmultiplied(72, 54, 38, 28),
            border_strong: Color32::from_rgba_unmultiplied(72, 54, 38, 54),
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
        style.spacing.item_spacing = vec2(10.0, 8.0);
        style.spacing.button_padding = vec2(12.0, 6.0);
        style.spacing.interact_size = vec2(40.0, 26.0);
        style.spacing.window_margin = Margin::same(16);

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

        // Inactive buttons / controls
        visuals.widgets.inactive.bg_fill = pal.glass_2;
        visuals.widgets.inactive.weak_bg_fill = pal.glass_2;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.border_strong);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text_1);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(4);

        // Hovered buttons / controls
        visuals.widgets.hovered.bg_fill = pal.glass_hover;
        visuals.widgets.hovered.weak_bg_fill = pal.glass_hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.accent_border);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, pal.text_1);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(4);

        // Active / pressed controls
        visuals.widgets.active.bg_fill = pal.accent_soft;
        visuals.widgets.active.weak_bg_fill = pal.accent_soft;
        visuals.widgets.active.bg_stroke = Stroke::new(1.5, pal.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.5, pal.accent_text);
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

/// Paints the `jizihub` Ambient Orbs + 48px architectural grid behind a panel.
pub fn paint_ambient_backdrop(ui: &egui::Ui, pal: &JizihubPalette) {
    let rect = ui.max_rect();
    let painter = ui.painter();

    painter.rect_filled(rect, 0.0, pal.bg_canvas);

    // Soft radial orbs rendered via layered concentric translucent circles.
    paint_radial_orb(
        painter,
        pos2(rect.right() - rect.width() * 0.14, rect.top() + 90.0),
        340.0,
        pal.bg_orb_1,
    );
    paint_radial_orb(
        painter,
        pos2(rect.left() + rect.width() * 0.14, rect.bottom() - 80.0),
        320.0,
        pal.bg_orb_2,
    );
    paint_radial_orb(
        painter,
        pos2(rect.left() + rect.width() * 0.45, rect.center().y),
        260.0,
        pal.bg_orb_3,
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

fn paint_radial_orb(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    color: Color32,
) {
    let rings = 6;
    for i in (1..=rings).rev() {
        let t = i as f32 / rings as f32;
        let r = radius * t;
        let alpha = ((color.a() as f32) * (1.0 - t * 0.72) / rings as f32 * 2.2)
            .clamp(0.0, 255.0) as u8;
        let ring_color =
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
        painter.circle_filled(center, r, ring_color);
    }
}

/// Tier-1 outer frosted glass panel (`6px` radius, `16px` margin).
pub fn glass_frame_1(pal: &JizihubPalette) -> Frame {
    Frame::new()
        .fill(pal.glass_1)
        .stroke(Stroke::new(1.0, pal.border_glass))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(16))
}

/// Tier-2 nested interactive panel (`5px` radius, `12px` margin).
pub fn glass_frame_2(pal: &JizihubPalette) -> Frame {
    Frame::new()
        .fill(pal.glass_2)
        .stroke(Stroke::new(1.0, pal.border_glass))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::same(12))
}

/// Tier-3 floating top bar / modal / highlighted card (`5px` radius, `12px` margin, stronger border).
pub fn glass_frame_3(pal: &JizihubPalette) -> Frame {
    Frame::new()
        .fill(pal.glass_3)
        .stroke(Stroke::new(1.0, pal.border_strong))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::same(12))
}

/// Renders an orange primary action button matching `.btn-accent`.
pub fn accent_button(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    enabled: bool,
    text: &str,
) -> egui::Response {
    let label = egui::RichText::new(text)
        .color(pal.accent_contrast)
        .strong();
    let btn = egui::Button::new(label)
        .fill(pal.accent)
        .stroke(Stroke::new(1.0, pal.accent))
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(0.0, 30.0));
    ui.add_enabled(enabled, btn)
}

/// Renders an outlined orange secondary action button matching `.btn-outline-orange`.
pub fn outline_orange_button(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    enabled: bool,
    text: &str,
) -> egui::Response {
    let label = egui::RichText::new(text).color(pal.accent_text).strong();
    let btn = egui::Button::new(label)
        .fill(pal.accent_soft)
        .stroke(Stroke::new(1.0, pal.accent_border))
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(0.0, 28.0));
    ui.add_enabled(enabled, btn)
}

/// Renders a red destructive action button.
pub fn danger_button(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    enabled: bool,
    text: &str,
) -> egui::Response {
    let fill = Color32::from_rgba_unmultiplied(
        pal.error_fg.r(),
        pal.error_fg.g(),
        pal.error_fg.b(),
        32,
    );
    let label = egui::RichText::new(text).color(pal.error_fg).strong();
    let btn = egui::Button::new(label)
        .fill(fill)
        .stroke(Stroke::new(1.0, pal.error_fg))
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(0.0, 28.0));
    ui.add_enabled(enabled, btn)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeStyle {
    /// Accent orange.
    Accent,
    /// Subtle glass.
    Subtle,
}

/// Renders a semi-rectangular pill badge.
pub fn render_badge(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    text: &str,
    style: BadgeStyle,
) {
    let (fill, border, fg) = if style == BadgeStyle::Accent {
        (pal.accent_soft, pal.accent_border, pal.accent_text)
    } else {
        (pal.glass_1, pal.border_strong, pal.text_2)
    };
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).small().strong().color(fg));
        });
}

/// Renders a single-line horizontally scrollable strip bounded to `max_width`.
///
/// Set `wheel_scrolls_horizontally` to `true` for standalone bars outside vertical scroll areas,
/// and `false` when nested inside a vertical `ScrollArea` so mouse-wheel scrolling stays vertical.
pub fn horizontal_scroll_strip<R>(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    max_width: f32,
    wheel_scrolls_horizontally: bool,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    ui.scope(|ui| {
        ui.style_mut().always_scroll_the_only_direction = wheel_scrolls_horizontally;
        ui.style_mut().spacing.scroll = egui::style::ScrollStyle {
            bar_width: 4.0,
            ..egui::style::ScrollStyle::solid()
        };
        egui::ScrollArea::horizontal()
            .id_salt(id_salt)
            .max_width(max_width.max(0.0))
            .min_scrolled_width(0.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    add_contents(ui)
                })
                .inner
            })
            .inner
    })
    .inner
}

/// Renders a header row with a side-scrollable left section and right-aligned actions that never overlap.
///
/// When `ui.available_width() >= stack_below_width`, the left strip shrinks to whatever width remains
/// after laying out the right actions; below `stack_below_width`, the two sections stack vertically as
/// separate side-scrollable strips.
pub fn split_header_row<RetL, RetR>(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    row_height: f32,
    stack_below_width: f32,
    wheel_scrolls_horizontally: bool,
    add_left: impl FnOnce(&mut egui::Ui) -> RetL,
    add_right: impl FnOnce(&mut egui::Ui) -> RetR,
) -> (RetL, RetR) {
    let avail_w = ui.available_width();
    if avail_w >= stack_below_width {
        egui::Sides::new().shrink_left().height(row_height).show(
            ui,
            |ui| {
                horizontal_scroll_strip(
                    ui,
                    (&id_salt, 0_u8),
                    ui.available_width(),
                    wheel_scrolls_horizontally,
                    add_left,
                )
            },
            add_right,
        )
    } else {
        let left = horizontal_scroll_strip(
            ui,
            (&id_salt, 0_u8),
            avail_w,
            wheel_scrolls_horizontally,
            add_left,
        );
        let right = horizontal_scroll_strip(
            ui,
            (&id_salt, 1_u8),
            avail_w,
            wheel_scrolls_horizontally,
            |ui| {
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    add_right,
                )
                .inner
            },
        );
        (left, right)
    }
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
    fn horizontal_scroll_strip_stays_within_max_width_for_wide_content() {
        let ctx = egui::Context::default();
        let mut outer_rect = egui::Rect::NOTHING;
        let max_w = 240.0;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.set_max_width(400.0);
                    let resp = ui.scope(|ui| {
                        horizontal_scroll_strip(ui, "test_strip", max_w, true, |ui| {
                            for i in 0..8 {
                                let _ = ui.button(format!("Wide button item {i}"));
                            }
                        });
                    });
                    outer_rect = resp.response.rect;
                });
            });
            out.textures_delta.clear();
        }
        assert!(
            outer_rect.width() <= max_w + 1.0,
            "expected strip width <= {max_w}, got {}",
            outer_rect.width()
        );
    }

    #[test]
    fn split_header_row_never_overlaps_or_exceeds_panel_width() {
        for panel_width in [800.0_f32, 540.0, 520.0, 340.0] {
            let ctx = egui::Context::default();
            let mut panel_rect = egui::Rect::NOTHING;
            let mut left_clip_rect = egui::Rect::NOTHING;
            let mut left_widgets_rect = egui::Rect::NOTHING;
            let mut right_rect = egui::Rect::NOTHING;
            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(panel_width + 64.0, 400.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.set_width(panel_width);
                        ui.set_max_width(panel_width);
                        let resp = ui.vertical(|ui| {
                            ui.set_width(panel_width);
                            split_header_row(
                                ui,
                                ("test_split", panel_width as i32),
                                28.0,
                                520.0,
                                false,
                                |ui| {
                                    left_clip_rect = ui.clip_rect();
                                    let r1 = ui.label(
                                        "14 day(s) ago 2026-11-16 16:56:58 +0100",
                                    );
                                    let r2 = ui.label(
                                        "Very long custom snapshot label badge text",
                                    );
                                    left_widgets_rect = r1.rect.union(r2.rect);
                                },
                                |ui| {
                                    let b1 = ui.button("Restore...");
                                    let b2 = ui.button("New profile from this");
                                    let b3 = ui.button("Label");
                                    right_rect = b1.rect.union(b2.rect).union(b3.rect);
                                },
                            );
                        });
                        panel_rect = resp.response.rect;
                    });
                });
                out.textures_delta.clear();
            }
            assert!(
                panel_rect.width() <= panel_width + 1.0,
                "panel_width={panel_width}: outer width {} exceeded panel_width",
                panel_rect.width()
            );
            if panel_width >= 520.0 {
                assert!(
                    left_clip_rect.right() <= right_rect.left() + 1.0,
                    "panel_width={panel_width}: left clip {left_clip_rect:?} overlapped right {right_rect:?}"
                );
            } else {
                assert!(
                    left_widgets_rect.bottom() <= right_rect.top() + 1.0,
                    "panel_width={panel_width}: stacked rows overlapped left={left_widgets_rect:?}, right={right_rect:?}"
                );
            }
        }
    }
}
