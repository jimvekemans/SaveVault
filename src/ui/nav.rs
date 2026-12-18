//! Navigation rows for the sidebar: an icon, a label and an optional count.

use crate::ui::controls::PillSelection;
use crate::ui::icons::VectorIcon;
use crate::ui::sizes::{
    IconSize, NAV_ROW_HEIGHT, PILL_RADIUS, ROW_RADIUS, TAG_HEIGHT, TextSize,
};
use crate::ui::tokens::{JizihubPalette, Spacing, Tint, tint};
use eframe::egui::{self, Color32, CornerRadius, Vec2};

const NAV_ICON_SIZE: f32 = IconSize::Nav.points();

/// Whether a navigation row shows its label or only its icon (the narrow-window rail).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavForm {
    IconAndLabel,
    IconOnly,
}

/// Fluent builder for one sidebar navigation row.
pub struct NavItem<'a> {
    icon: VectorIcon,
    label: &'a str,
    selection: PillSelection,
    count: Option<usize>,
    form: NavForm,
    marker: Option<VectorIcon>,
}

impl<'a> NavItem<'a> {
    pub fn new(icon: VectorIcon, label: &'a str) -> Self {
        Self {
            icon,
            label,
            selection: PillSelection::Inactive,
            count: None,
            form: NavForm::IconAndLabel,
            marker: None,
        }
    }

    /// A small icon at the end of the row (or on the corner of the icon in the rail) that
    /// says what kind of page it is, such as [`VectorIcon::Plug`] for a plugin's tab.
    pub fn marker(mut self, marker: VectorIcon) -> Self {
        self.marker = Some(marker);
        self
    }

    pub fn selection(mut self, selection: PillSelection) -> Self {
        self.selection = selection;
        self
    }

    /// Shows `count` in a small bubble when it is above zero (things that need the player).
    pub fn count(mut self, count: usize) -> Self {
        self.count = (count > 0).then_some(count);
        self
    }

    pub fn form(mut self, form: NavForm) -> Self {
        self.form = form;
        self
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> egui::Response {
        let row = ui.density().row;
        let size = Vec2::new(ui.available_width(), NAV_ROW_HEIGHT);
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        let active = self.selection.is_active();
        resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, active, self.label)
        });
        let look = NavLook::of(pal, self.selection, resp.hovered() || resp.has_focus());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(ROW_RADIUS), look.fill);

        let icon_left = match self.form {
            NavForm::IconAndLabel => rect.left() + f32::from(row.left),
            NavForm::IconOnly => rect.center().x - NAV_ICON_SIZE * 0.5,
        };
        let icon_rect = egui::Rect::from_min_size(
            egui::pos2(icon_left, rect.center().y - NAV_ICON_SIZE * 0.5),
            Vec2::splat(NAV_ICON_SIZE),
        );
        self.icon.paint_in(ui.painter(), icon_rect, look.icon);
        if let Some(marker) = self.marker {
            let size = IconSize::Inline.points();
            let at = match self.form {
                NavForm::IconAndLabel => egui::pos2(
                    rect.right() - f32::from(row.right) - size,
                    rect.center().y - size * 0.5,
                ),
                NavForm::IconOnly => {
                    icon_rect.right_bottom() - Vec2::splat(size * 0.45)
                }
            };
            let marker_rect = egui::Rect::from_min_size(at, Vec2::splat(size));
            if self.form == NavForm::IconOnly {
                // A disc of the row's colour keeps the marker readable over the icon.
                ui.painter().circle_filled(
                    marker_rect.center(),
                    size * 0.55,
                    if look.fill == Color32::TRANSPARENT {
                        pal.sidebar_bg
                    } else {
                        look.fill
                    },
                );
            }
            marker.paint_in(ui.painter(), marker_rect, look.icon.gamma_multiply(0.85));
        }
        match self.form {
            NavForm::IconAndLabel => {
                self.paint_label(ui, pal, rect, icon_rect, look.text);
                resp
            }
            NavForm::IconOnly => resp.on_hover_text(self.label),
        }
    }

    fn paint_label(
        &self,
        ui: &egui::Ui,
        pal: &JizihubPalette,
        row_rect: egui::Rect,
        icon_rect: egui::Rect,
        text_color: Color32,
    ) {
        let font = TextSize::Body.font();
        let galley =
            ui.painter()
                .layout_no_wrap(self.label.to_owned(), font, text_color);
        let text_left = icon_rect.right() + ui.density().gap_group * 0.75;
        let text_pos =
            egui::pos2(text_left, row_rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(text_pos, galley, text_color);
        if let Some(count) = self.count {
            paint_count_bubble(ui, pal, row_rect, count);
        }
    }
}

struct NavLook {
    fill: Color32,
    icon: Color32,
    text: Color32,
}

impl NavLook {
    fn of(pal: &JizihubPalette, selection: PillSelection, hovered: bool) -> Self {
        match (selection, hovered) {
            (PillSelection::Active, _) => Self {
                fill: pal.accent_soft,
                icon: pal.accent_text,
                text: pal.accent_text,
            },
            (PillSelection::Inactive, true) => Self {
                fill: pal.glass_hover,
                icon: pal.text_1,
                text: pal.text_1,
            },
            (PillSelection::Inactive, false) => Self {
                fill: Color32::TRANSPARENT,
                icon: pal.text_2,
                text: pal.text_2,
            },
        }
    }
}

fn paint_count_bubble(
    ui: &egui::Ui,
    pal: &JizihubPalette,
    row_rect: egui::Rect,
    count: usize,
) {
    let font = TextSize::Caption.font();
    let galley = ui
        .painter()
        .layout_no_wrap(count.to_string(), font, pal.warn_fg);
    let height = TAG_HEIGHT - 2.0;
    let width = (galley.size().x + 12.0).max(height);
    let right = row_rect.right() - f32::from(ui.density().row.right);
    let bubble = egui::Rect::from_min_size(
        egui::pos2(right - width, row_rect.center().y - height * 0.5),
        Vec2::new(width, height),
    );
    ui.painter().rect_filled(
        bubble,
        CornerRadius::same(PILL_RADIUS),
        tint(pal, pal.warn_fg, Tint::Soft),
    );
    let pos = bubble.center() - galley.size() * 0.5;
    ui.painter().galley(pos, galley, pal.warn_fg);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::tokens::palette;

    fn rects_at(width: f32, form: NavForm) -> Vec<egui::Rect> {
        let pal = palette(ThemeMode::Light);
        let ctx = egui::Context::default();
        let mut rects = Vec::new();
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 400.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                rects = ["Games", "Settings"]
                    .map(|label| {
                        NavItem::new(VectorIcon::Gear, label)
                            .form(form)
                            .count(3)
                            .show(ui, &pal)
                            .rect
                    })
                    .to_vec();
            });
            out.textures_delta.clear();
        }
        rects
    }

    #[test]
    fn nav_rows_fill_the_sidebar_width_at_one_height() {
        for rect in rects_at(240.0, NavForm::IconAndLabel) {
            assert_eq!(rect.height(), NAV_ROW_HEIGHT);
            assert!((rect.width() - 240.0).abs() < 1.0, "{rect:?}");
        }
    }

    #[test]
    fn an_icon_only_row_fits_the_narrow_rail() {
        for rect in rects_at(48.0, NavForm::IconOnly) {
            assert!(rect.width() <= 48.0 + 0.5, "{rect:?}");
        }
    }
}
