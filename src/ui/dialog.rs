//! The one modal dialog every question in the app is asked with.

use crate::ui::sizes::{DIALOG_RADIUS, STROKE_HAIRLINE};
use crate::ui::tokens::{JizihubPalette, UiDensity, page_title, soft_shadow};
use crate::ui::{Gap, Spacing};
use eframe::egui;

/// Whether a dialog is still being read or was waved away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogState {
    Open,
    /// The user pressed Escape or clicked beside the dialog. Treat it as "Cancel".
    Dismissed,
}

impl DialogState {
    pub fn is_dismissed(self) -> bool {
        matches!(self, Self::Dismissed)
    }
}

/// Fluent builder for a centered modal: a question as its title, then body and buttons.
pub struct Dialog<'a> {
    title: &'a str,
    width: f32,
}

impl<'a> Dialog<'a> {
    pub fn new(title: &'a str) -> Self {
        Self {
            title,
            width: 520.0,
        }
    }

    pub fn show(
        self,
        ctx: &egui::Context,
        pal: &JizihubPalette,
        add_contents: impl FnOnce(&mut egui::Ui),
    ) -> DialogState {
        let density = UiDensity::of(ctx);
        let frame = egui::Frame::new()
            .fill(pal.glass_1)
            .stroke(egui::Stroke::new(STROKE_HAIRLINE, pal.border_glass))
            .corner_radius(egui::CornerRadius::same(DIALOG_RADIUS))
            .shadow(soft_shadow(pal, 20))
            .inner_margin(density.dialog);
        let screen_gap = density.gap_section;
        let widest =
            ctx.content_rect().width() - density.dialog.sum().x - 2.0 * screen_gap;
        let response = egui::Modal::new(egui::Id::unique("savevault_dialog"))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(self.width.min(widest));
                page_title(ui, pal, self.title);
                ui.gap(Gap::Item);
                add_contents(ui);
            });
        if response.should_close() {
            DialogState::Dismissed
        } else {
            DialogState::Open
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::tokens::palette;

    fn state_after(events: Vec<egui::Event>) -> (DialogState, egui::Rect) {
        let pal = palette(ThemeMode::Dark);
        let ctx = egui::Context::default();
        let mut state = DialogState::Open;
        let mut body = egui::Rect::NOTHING;
        for frame_events in [Vec::new(), Vec::new(), events] {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(560.0, 480.0),
                )),
                events: frame_events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                state = Dialog::new("Delete this?").show(ui.ctx(), &pal, |ui| {
                    body = ui.max_rect();
                    ui.label("It cannot be undone.");
                });
            });
            out.textures_delta.clear();
        }
        (state, body)
    }

    #[test]
    fn escape_dismisses_the_dialog_and_nothing_else_does() {
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        };
        assert_eq!(state_after(vec![escape]).0, DialogState::Dismissed);
        assert_eq!(state_after(Vec::new()).0, DialogState::Open);
    }

    #[test]
    fn the_dialog_fits_the_smallest_window() {
        let (_, body) = state_after(Vec::new());
        assert!(body.left() >= 18.0 && body.right() <= 542.0, "{body:?}");
    }
}
