//! Crisp vector icon painters, favourite star buttons, and chevron menu triggers.

use crate::ui::controls::{ActionButton, ButtonState, ButtonTone};
use crate::ui::sizes::{STROKE_HAIRLINE, STROKE_ICON};
use crate::ui::tokens::JizihubPalette;
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2, pos2};

/// Vector icons painted directly via `egui::Painter`, independent of system font glyphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorIcon {
    ChevronRight,
    ChevronDown,
    ChevronDoubleLeft,
    StarFilled,
    StarOutline,
    Plus,
    Close,
    Bullet,
    /// A game controller: the Games page.
    Gamepad,
    /// A circular arrow: restoring and importing.
    Restore,
    /// A pencil: the save editor.
    Pencil,
    /// A heartbeat line: the activity log.
    Activity,
    /// A cog: settings.
    Gear,
    /// A cloud: cloud backup.
    Cloud,
    /// A magnifying glass: finding games.
    Search,
    /// A power plug: something a plugin adds.
    Plug,
    /// A sheet of paper with a folded corner: a file.
    File,
}

impl VectorIcon {
    /// Paints this icon centered inside `rect`.
    pub fn paint_in(self, painter: &egui::Painter, rect: Rect, color: Color32) {
        let c = rect.center();
        let r = (rect.width().min(rect.height()) * 0.34).max(2.5);
        let stroke = Stroke::new(STROKE_ICON, color);
        match self {
            Self::ChevronRight => {
                let pts = vec![
                    pos2(c.x - r * 0.35, c.y - r * 0.75),
                    pos2(c.x + r * 0.45, c.y),
                    pos2(c.x - r * 0.35, c.y + r * 0.75),
                ];
                painter.add(egui::Shape::line(pts, stroke));
            }
            Self::ChevronDown => {
                let pts = vec![
                    pos2(c.x - r * 0.75, c.y - r * 0.35),
                    pos2(c.x, c.y + r * 0.45),
                    pos2(c.x + r * 0.75, c.y - r * 0.35),
                ];
                painter.add(egui::Shape::line(pts, stroke));
            }
            Self::ChevronDoubleLeft => {
                for offset in [-r * 0.38, r * 0.34] {
                    let pts = vec![
                        pos2(c.x + offset + r * 0.28, c.y - r * 0.65),
                        pos2(c.x + offset - r * 0.32, c.y),
                        pos2(c.x + offset + r * 0.28, c.y + r * 0.65),
                    ];
                    painter.add(egui::Shape::line(pts, stroke));
                }
            }
            Self::StarFilled => StarShape {
                center: c,
                radius: r * 1.15,
                fill: Some(color),
                stroke: Stroke::new(STROKE_HAIRLINE, color),
            }
            .paint(painter),
            Self::StarOutline => StarShape {
                center: c,
                radius: r * 1.15,
                fill: None,
                stroke: Stroke::new(STROKE_ICON, color),
            }
            .paint(painter),
            Self::Plus => {
                painter.line_segment([pos2(c.x - r, c.y), pos2(c.x + r, c.y)], stroke);
                painter.line_segment([pos2(c.x, c.y - r), pos2(c.x, c.y + r)], stroke);
            }
            Self::Close => {
                let d = r * 0.72;
                painter.line_segment(
                    [pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)],
                    stroke,
                );
                painter.line_segment(
                    [pos2(c.x + d, c.y - d), pos2(c.x - d, c.y + d)],
                    stroke,
                );
            }
            Self::Bullet => {
                painter.circle_filled(c, (r * 0.55).max(2.0), color);
            }
            Self::Gamepad => paint_gamepad(painter, rect, color),
            Self::Restore => paint_restore(painter, rect, color),
            Self::Pencil => paint_pencil(painter, rect, color),
            Self::Activity => {
                let s = rect.width().min(rect.height()) * 0.5;
                let pts = [
                    (-0.85, 0.0),
                    (-0.4, 0.0),
                    (-0.2, -0.55),
                    (0.1, 0.6),
                    (0.35, -0.2),
                    (0.5, 0.0),
                    (0.85, 0.0),
                ]
                .map(|(x, y)| pos2(c.x + x * s, c.y + y * s));
                painter.add(egui::Shape::line(pts.to_vec(), stroke));
            }
            Self::Gear => paint_gear(painter, rect, color),
            Self::Cloud => paint_cloud(painter, rect, color),
            Self::Plug => paint_plug(painter, rect, color),
            Self::File => paint_file(painter, rect, color),
            Self::Search => {
                let s = rect.width().min(rect.height()) * 0.5;
                let lens = pos2(c.x - s * 0.15, c.y - s * 0.15);
                painter.circle_stroke(lens, s * 0.5, stroke);
                let d = s * 0.5 * std::f32::consts::FRAC_1_SQRT_2;
                painter.line_segment(
                    [
                        pos2(lens.x + d, lens.y + d),
                        pos2(c.x + s * 0.75, c.y + s * 0.75),
                    ],
                    stroke,
                );
            }
        }
    }
}

/// A page whose top right corner is folded over, with two lines of text.
fn paint_file(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.5;
    let stroke = Stroke::new(STROKE_ICON, color);
    let (l, r, t, b) = (c.x - s * 0.6, c.x + s * 0.6, c.y - s * 0.85, c.y + s * 0.85);
    let fold = s * 0.45;
    painter.add(egui::Shape::closed_line(
        vec![
            pos2(l, t),
            pos2(r - fold, t),
            pos2(r, t + fold),
            pos2(r, b),
            pos2(l, b),
        ],
        stroke,
    ));
    painter.add(egui::Shape::line(
        vec![
            pos2(r - fold, t),
            pos2(r - fold, t + fold),
            pos2(r, t + fold),
        ],
        stroke,
    ));
    for y in [c.y + s * 0.1, c.y + s * 0.45] {
        painter.line_segment([pos2(l + s * 0.3, y), pos2(r - s * 0.3, y)], stroke);
    }
}

/// Two prongs, a rounded body and a cord.
fn paint_plug(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.5;
    let stroke = Stroke::new(STROKE_ICON, color);
    for x in [c.x - s * 0.3, c.x + s * 0.3] {
        painter.line_segment([pos2(x, c.y - s * 0.85), pos2(x, c.y - s * 0.4)], stroke);
    }
    let body = Rect::from_min_max(
        pos2(c.x - s * 0.6, c.y - s * 0.4),
        pos2(c.x + s * 0.6, c.y + s * 0.25),
    );
    painter.rect_stroke(
        body,
        egui::CornerRadius::same((s * 0.3) as u8),
        stroke,
        egui::StrokeKind::Middle,
    );
    painter.line_segment(
        [pos2(c.x, c.y + s * 0.25), pos2(c.x, c.y + s * 0.9)],
        stroke,
    );
}

/// Points along a circle arc, `from` to `to` in radians (0 = right, clockwise on screen).
fn arc_points(center: Pos2, radius: f32, from: f32, to: f32) -> Vec<Pos2> {
    let steps = (((to - from).abs() * radius) / 1.5).ceil().max(4.0) as usize;
    (0..=steps)
        .map(|i| {
            let t = from + (to - from) * i as f32 / steps as f32;
            pos2(center.x + radius * t.cos(), center.y + radius * t.sin())
        })
        .collect()
}

fn paint_gamepad(painter: &egui::Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height()) * 0.5;
    let c = rect.center();
    let stroke = Stroke::new(STROKE_ICON, color);
    let body = Rect::from_center_size(c, egui::vec2(s * 1.8, s * 1.15));
    painter.rect_stroke(
        body,
        egui::CornerRadius::same((s * 0.55) as u8),
        stroke,
        egui::StrokeKind::Middle,
    );
    let pad = pos2(c.x - s * 0.45, c.y);
    let arm = s * 0.22;
    painter.line_segment([pos2(pad.x - arm, pad.y), pos2(pad.x + arm, pad.y)], stroke);
    painter.line_segment([pos2(pad.x, pad.y - arm), pos2(pad.x, pad.y + arm)], stroke);
    painter.circle_filled(pos2(c.x + s * 0.38, c.y - s * 0.12), s * 0.11, color);
    painter.circle_filled(pos2(c.x + s * 0.58, c.y + s * 0.14), s * 0.11, color);
}

fn paint_restore(painter: &egui::Painter, rect: Rect, color: Color32) {
    use std::f32::consts::PI;
    let s = rect.width().min(rect.height()) * 0.5;
    let c = rect.center();
    let stroke = Stroke::new(STROKE_ICON, color);
    let r = s * 0.68;
    painter.add(egui::Shape::line(
        arc_points(c, r, -PI * 0.75, PI * 0.95),
        stroke,
    ));
    // Arrow head at the arc's start, pointing back along it.
    let tip = pos2(c.x + r * (-PI * 0.75).cos(), c.y + r * (-PI * 0.75).sin());
    painter.add(egui::Shape::line(
        vec![
            pos2(tip.x - s * 0.02, tip.y - s * 0.42),
            tip,
            pos2(tip.x + s * 0.4, tip.y + s * 0.02),
        ],
        stroke,
    ));
    painter.line_segment([c, pos2(c.x, c.y - r * 0.5)], stroke);
    painter.line_segment([c, pos2(c.x + r * 0.38, c.y + r * 0.22)], stroke);
}

fn paint_pencil(painter: &egui::Painter, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height()) * 0.5;
    let c = rect.center();
    let stroke = Stroke::new(STROKE_ICON, color);
    let along = egui::vec2(1.0, -1.0).normalized();
    let across = egui::vec2(1.0, 1.0).normalized() * (s * 0.24);
    let tip = c - along * (s * 0.85);
    let shoulder = c - along * (s * 0.45);
    let end = c + along * (s * 0.85);
    painter.add(egui::Shape::closed_line(
        vec![
            tip,
            shoulder + across,
            end + across,
            end - across,
            shoulder - across,
        ],
        stroke,
    ));
    painter.line_segment(
        [
            end - along * (s * 0.35) + across,
            end - along * (s * 0.35) - across,
        ],
        stroke,
    );
}

fn paint_gear(painter: &egui::Painter, rect: Rect, color: Color32) {
    use std::f32::consts::TAU;
    let s = rect.width().min(rect.height()) * 0.5;
    let c = rect.center();
    let stroke = Stroke::new(STROKE_ICON, color);
    let teeth = 8;
    let (outer, inner) = (s * 0.82, s * 0.6);
    let mut pts = Vec::with_capacity(teeth * 4);
    for i in 0..teeth {
        let a = TAU * i as f32 / teeth as f32;
        let half = TAU / teeth as f32 * 0.22;
        for (angle, radius) in [
            (a - half * 1.6, inner),
            (a - half, outer),
            (a + half, outer),
            (a + half * 1.6, inner),
        ] {
            pts.push(pos2(c.x + radius * angle.cos(), c.y + radius * angle.sin()));
        }
    }
    painter.add(egui::Shape::closed_line(pts, stroke));
    painter.circle_stroke(c, s * 0.26, stroke);
}

fn paint_cloud(painter: &egui::Painter, rect: Rect, color: Color32) {
    use std::f32::consts::PI;
    let s = rect.width().min(rect.height()) * 0.5;
    let c = rect.center();
    let stroke = Stroke::new(STROKE_ICON, color);
    let base = c.y + s * 0.5;
    let left = pos2(c.x - s * 0.45, c.y + s * 0.12);
    let top = pos2(c.x + s * 0.08, c.y - s * 0.12);
    let right = pos2(c.x + s * 0.55, c.y + s * 0.18);
    let mut pts = arc_points(left, s * 0.38, PI * 0.5, PI * 1.45);
    pts.extend(arc_points(top, s * 0.5, PI * 1.12, PI * 1.95));
    pts.extend(arc_points(right, s * 0.32, PI * 1.6, PI * 2.5));
    if let Some(last) = pts.last_mut() {
        last.y = base;
    }
    if let Some(first) = pts.first_mut() {
        first.y = base;
    }
    painter.add(egui::Shape::closed_line(pts, stroke));
}

/// Geometry and styling for a crisp 5-point vector star.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarShape {
    pub center: Pos2,
    pub radius: f32,
    pub fill: Option<Color32>,
    pub stroke: Stroke,
}

impl StarShape {
    /// Paints this 5-point vector star (avoids font glyph gaps).
    pub fn paint(self, painter: &egui::Painter) {
        let mut pts = Vec::with_capacity(10);
        let inner_r = self.radius * 0.42;
        let step = std::f32::consts::TAU / 10.0;
        for i in 0..10 {
            let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * step;
            let r = if i % 2 == 0 { self.radius } else { inner_r };
            pts.push(pos2(
                self.center.x + r * angle.cos(),
                self.center.y + r * angle.sin(),
            ));
        }
        if let Some(color) = self.fill {
            for i in 0..10 {
                painter.add(egui::Shape::convex_polygon(
                    vec![self.center, pts[i], pts[(i + 1) % 10]],
                    color,
                    Stroke::NONE,
                ));
            }
        }
        painter.add(egui::Shape::closed_line(pts, self.stroke));
    }
}

/// Whether a game is starred as a favourite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FavoriteState {
    Favorited,
    NotFavorited,
}

impl FavoriteState {
    pub fn is_favorited(self) -> bool {
        matches!(self, Self::Favorited)
    }
}

impl From<bool> for FavoriteState {
    fn from(favorited: bool) -> Self {
        if favorited {
            Self::Favorited
        } else {
            Self::NotFavorited
        }
    }
}

/// Fluent builder for an interactive favourite star toggle button.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarButton {
    state: FavoriteState,
    size: f32,
}

impl StarButton {
    pub fn new(state: FavoriteState) -> Self {
        Self { state, size: 18.0 }
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> egui::Response {
        let (rect, resp) =
            ui.allocate_exact_size(Vec2::splat(self.size), egui::Sense::click());
        let hovered = resp.hovered();
        let (fill, stroke) = match self.state {
            FavoriteState::Favorited => (
                Some(if hovered {
                    pal.accent_hover
                } else {
                    pal.accent
                }),
                Stroke::new(STROKE_HAIRLINE, pal.accent),
            ),
            FavoriteState::NotFavorited => (
                None,
                Stroke::new(
                    STROKE_ICON,
                    if hovered { pal.accent_text } else { pal.text_3 },
                ),
            ),
        };
        if ui.is_rect_visible(rect) {
            StarShape {
                center: rect.center(),
                radius: self.size * 0.42,
                fill,
                stroke,
            }
            .paint(ui.painter());
        }
        let tip = match self.state {
            FavoriteState::Favorited => "Remove from favourites",
            FavoriteState::NotFavorited => "Add to favourites",
        };
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tip)
    }
}

/// Where vector icons sit around a button label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonIcons {
    Leading(VectorIcon),
    Trailing(VectorIcon),
    Both {
        leading: VectorIcon,
        trailing: VectorIcon,
    },
}

impl ButtonIcons {
    pub fn parts(self) -> (Option<VectorIcon>, Option<VectorIcon>) {
        match self {
            Self::Leading(l) => (Some(l), None),
            Self::Trailing(t) => (None, Some(t)),
            Self::Both { leading, trailing } => (Some(leading), Some(trailing)),
        }
    }
}

/// Fluent builder for a dropdown menu button with a crisp vector down-chevron.
pub struct MenuButton<'a> {
    id_salt: egui::IdSalt,
    text: &'a str,
    tone: ButtonTone,
    state: ButtonState,
    close_behavior: egui::PopupCloseBehavior,
}

impl<'a> MenuButton<'a> {
    pub fn new(id_salt: impl egui::AsIdSalt, text: &'a str) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            text,
            tone: ButtonTone::Ghost,
            state: ButtonState::Enabled,
            close_behavior: egui::PopupCloseBehavior::CloseOnClick,
        }
    }

    pub fn tone(mut self, tone: ButtonTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn state(mut self, state: ButtonState) -> Self {
        self.state = state;
        self
    }

    pub fn close_behavior(mut self, behavior: egui::PopupCloseBehavior) -> Self {
        self.close_behavior = behavior;
        self
    }

    pub fn show(
        self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        add_contents: impl FnOnce(&mut egui::Ui),
    ) -> egui::Response {
        let resp = ActionButton::new(self.tone, self.text)
            .id_salt(self.id_salt)
            .trailing_icon(VectorIcon::ChevronDown)
            .state(self.state)
            .show(ui, pal);
        egui::Popup::menu(&resp)
            .close_behavior(self.close_behavior)
            .show(add_contents);
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::CONTROL_HEIGHT;
    use crate::ui::tokens::palette;

    #[test]
    fn star_button_renders_cleanly_in_both_states_at_scaled_zoom() {
        let pal = palette(ThemeMode::Dark);
        for zoom in [1.0_f32, 1.5] {
            for state in [FavoriteState::NotFavorited, FavoriteState::Favorited] {
                let ctx = egui::Context::default();
                ctx.set_zoom_factor(zoom);
                let mut button_rect = egui::Rect::NOTHING;
                for _ in 0..2 {
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(200.0, 120.0),
                        )),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(raw, |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            button_rect =
                                StarButton::new(state).size(18.0).show(ui, &pal).rect;
                        });
                    });
                    out.textures_delta.clear();
                }
                assert!((button_rect.width() - 18.0).abs() < 0.5);
                assert!((button_rect.height() - 18.0).abs() < 0.5);
            }
        }
    }

    #[test]
    fn action_button_with_icons_renders_without_panic_or_zero_rect() {
        let pal = palette(ThemeMode::Dark);
        let ctx = egui::Context::default();
        let mut labeled_rect = egui::Rect::NOTHING;
        let mut icon_only_rect = egui::Rect::NOTHING;
        let mut menu_rect = egui::Rect::NOTHING;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 160.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    labeled_rect = ActionButton::secondary("Games (18)")
                        .id_salt("test_btn")
                        .icons(ButtonIcons::Both {
                            leading: VectorIcon::ChevronRight,
                            trailing: VectorIcon::ChevronDown,
                        })
                        .show(ui, &pal)
                        .rect;
                    icon_only_rect = ActionButton::icon("close_btn", VectorIcon::Close)
                        .show(ui, &pal)
                        .rect;
                    menu_rect = MenuButton::new("more_menu", "More")
                        .tone(ButtonTone::Ghost)
                        .show(ui, &pal, |ui| {
                            let _ = ui.button("Action");
                        })
                        .rect;
                });
            });
            out.textures_delta.clear();
        }
        assert!(labeled_rect.width() > 60.0);
        assert!(labeled_rect.height() >= 24.0);
        assert!((icon_only_rect.width() - CONTROL_HEIGHT).abs() < 1.0);
        assert!((icon_only_rect.height() - CONTROL_HEIGHT).abs() < 1.0);
        assert!(menu_rect.width() > 40.0);
    }

    #[test]
    fn no_missing_unicode_arrow_glyphs_exist_in_frontend_source() {
        fn visit(dir: &std::path::Path, bad: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, bad);
                } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
                    let src = std::fs::read_to_string(&path).unwrap();
                    let mut in_test_mod = false;
                    for (idx, line) in src.lines().enumerate() {
                        let trimmed = line.trim();
                        if trimmed == "#[cfg(test)]" {
                            in_test_mod = true;
                        }
                        if in_test_mod
                            || trimmed.starts_with("//")
                            || trimmed.starts_with("///")
                        {
                            continue;
                        }
                        for ch in ['▸', '▾', '«'] {
                            if line.contains(ch) {
                                bad.push(format!(
                                    "{}:{} contains U+{:04X}",
                                    path.display(),
                                    idx + 1,
                                    ch as u32
                                ));
                            }
                        }
                    }
                }
            }
        }

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut bad = Vec::new();
        visit(&root.join("ui"), &mut bad);
        visit(&root.join("app"), &mut bad);
        assert!(bad.is_empty(), "Missing glyph literals found: {bad:#?}");
    }
}
