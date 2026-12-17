//! Unified card headers, disclosures, danger zones, and empty-state blocks.

use crate::ui::controls::{Badge, BadgeStyle};
use crate::ui::icons::VectorIcon;
use crate::ui::tokens::{JizihubPalette, card_title};
use eframe::egui::{self, CornerRadius, Frame, Margin, Stroke};

/// Fluent builder for standardized card headers with optional badge and subtitle.
pub struct CardHeader<'a> {
    title: &'a str,
    badge: Option<Badge<'a>>,
    subtitle: Option<&'a str>,
}

impl<'a> CardHeader<'a> {
    pub fn new(title: &'a str) -> Self {
        Self {
            title,
            badge: None,
            subtitle: None,
        }
    }

    pub fn badge(mut self, text: &'a str, style: BadgeStyle) -> Self {
        self.badge = Some(Badge::new(text, style));
        self
    }

    pub fn subtitle(mut self, subtitle: &'a str) -> Self {
        self.subtitle = Some(subtitle);
        self
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        ui.horizontal_wrapped(|ui| {
            card_title(ui, pal, self.title);
            if let Some(badge) = self.badge {
                badge.show(ui, pal);
            }
        });
        if let Some(sub) = self.subtitle {
            ui.label(egui::RichText::new(sub).color(pal.text_2));
        }
        ui.add_space(2.0);
    }
}

/// Initial expansion state for a [`Disclosure`] section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisclosureState {
    Open,
    Collapsed,
}

impl DisclosureState {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }
}

impl From<bool> for DisclosureState {
    fn from(open: bool) -> Self {
        if open { Self::Open } else { Self::Collapsed }
    }
}

/// Fluent builder for collapsible disclosure sections using stroked vector chevrons
/// (avoids egui's built-in filled triangle conflicting with vector chevrons).
pub struct Disclosure<'a> {
    id_salt: egui::IdSalt,
    title: &'a str,
    default_state: DisclosureState,
}

impl<'a> Disclosure<'a> {
    pub fn new(id_salt: impl egui::AsIdSalt, title: &'a str) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            title,
            default_state: DisclosureState::Collapsed,
        }
    }

    pub fn default_state(mut self, state: DisclosureState) -> Self {
        self.default_state = state;
        self
    }

    pub fn show<R>(
        self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        add_body: impl FnOnce(&mut egui::Ui) -> R,
    ) -> Option<R> {
        let mut state =
            egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                ui.make_persistent_id(self.id_salt),
                self.default_state.is_open(),
            );
        let header_resp = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let icon_rect = ui
                    .allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::click());
                let icon = if state.is_open() {
                    VectorIcon::ChevronDown
                } else {
                    VectorIcon::ChevronRight
                };
                let hovered_icon = icon_rect.1.hovered();
                let chevron_color = if hovered_icon {
                    pal.accent_text
                } else {
                    pal.text_2
                };
                icon.paint_in(ui.painter(), icon_rect.0, chevron_color);
                let title_resp = ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(self.title).strong().color(
                                if hovered_icon {
                                    pal.accent_text
                                } else {
                                    pal.text_1
                                },
                            ),
                        )
                        .frame(false),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if icon_rect
                    .1
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                    || title_resp.clicked()
                {
                    state.toggle(ui);
                }
            })
            .response;
        state
            .show_body_indented(&header_resp, ui, add_body)
            .map(|ir| ir.inner)
    }
}

/// Clearly bordered frame for irreversible / destructive actions.
pub fn danger_zone_frame(pal: &JizihubPalette) -> Frame {
    let fill = egui::Color32::from_rgba_unmultiplied(
        pal.error_fg.r(),
        pal.error_fg.g(),
        pal.error_fg.b(),
        18,
    );
    let border = egui::Color32::from_rgba_unmultiplied(
        pal.error_fg.r(),
        pal.error_fg.g(),
        pal.error_fg.b(),
        115,
    );
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::same(10))
}

/// Fluent builder for a centered empty-state callout block with optional follow-up actions.
pub struct EmptyState<'a> {
    title: &'a str,
    description: &'a str,
}

impl<'a> EmptyState<'a> {
    pub fn new(title: &'a str) -> Self {
        Self {
            title,
            description: "",
        }
    }

    pub fn description(mut self, description: &'a str) -> Self {
        self.description = description;
        self
    }

    pub fn show(
        self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        add_actions: impl FnOnce(&mut egui::Ui),
    ) {
        ui.add_space(16.0);
        ui.vertical_centered(|ui| {
            card_title(ui, pal, self.title);
            ui.add_space(4.0);
            if !self.description.is_empty() {
                ui.label(egui::RichText::new(self.description).color(pal.text_3));
                ui.add_space(8.0);
            }
            add_actions(ui);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::tokens::palette;

    #[test]
    fn disclosure_respects_initial_open_and_collapsed_states() {
        let pal = palette(ThemeMode::Dark);
        let ctx = egui::Context::default();
        let mut closed_ran = false;
        let mut open_ran = false;
        let mut empty_rect = egui::Rect::NOTHING;
        for _ in 0..2 {
            closed_ran = false;
            open_ran = false;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    CardHeader::new("Cloud")
                        .badge("Connected", BadgeStyle::Accent)
                        .subtitle("Sync ready")
                        .show(ui, &pal);
                    Disclosure::new("disc_closed", "Collapsed section")
                        .default_state(DisclosureState::Collapsed)
                        .show(ui, &pal, |_| {
                            closed_ran = true;
                        });
                    Disclosure::new("disc_open", "Open section")
                        .default_state(DisclosureState::Open)
                        .show(ui, &pal, |ui| {
                            open_ran = true;
                            ui.label("Body text");
                        });
                    EmptyState::new("Nothing here")
                        .description("Add an item to begin.")
                        .show(ui, &pal, |ui| {
                            empty_rect = ui.button("Add").rect;
                        });
                });
            });
            out.textures_delta.clear();
        }
        assert!(!closed_ran);
        assert!(open_ran);
        assert!(empty_rect.left() > 100.0, "expected centered action button");
    }

    #[test]
    fn danger_zone_frame_uses_error_tinted_stroke_and_fill() {
        let pal = palette(ThemeMode::Light);
        let frame = danger_zone_frame(&pal);
        let expected_stroke = egui::Color32::from_rgba_unmultiplied(
            pal.error_fg.r(),
            pal.error_fg.g(),
            pal.error_fg.b(),
            115,
        );
        let expected_fill = egui::Color32::from_rgba_unmultiplied(
            pal.error_fg.r(),
            pal.error_fg.g(),
            pal.error_fg.b(),
            18,
        );
        assert_eq!(frame.stroke.color, expected_stroke);
        assert_eq!(frame.fill, expected_fill);
    }
}
