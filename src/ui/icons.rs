//! Crisp vector icon painters, favourite star buttons, and chevron menu triggers.

use crate::ui::controls::{ActionButton, ButtonState, ButtonTone};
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
}

impl VectorIcon {
    /// Paints this icon centered inside `rect`.
    pub fn paint_in(self, painter: &egui::Painter, rect: Rect, color: Color32) {
        let c = rect.center();
        let r = (rect.width().min(rect.height()) * 0.34).max(2.5);
        let stroke = Stroke::new(1.5, color);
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
                stroke: Stroke::new(1.0, color),
            }
            .paint(painter),
            Self::StarOutline => StarShape {
                center: c,
                radius: r * 1.15,
                fill: None,
                stroke: Stroke::new(1.2, color),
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
        }
    }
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
                Stroke::new(1.0, pal.accent),
            ),
            FavoriteState::NotFavorited => (
                None,
                Stroke::new(1.2, if hovered { pal.accent_text } else { pal.text_3 }),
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
        assert!((icon_only_rect.width() - 28.0).abs() < 1.0);
        assert!((icon_only_rect.height() - 28.0).abs() < 1.0);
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
