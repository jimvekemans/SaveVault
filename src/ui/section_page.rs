//! A page made of named sections: the page's title, a row of tabs, and the chosen section
//! below them at a readable width.

use crate::ui::controls::{PillSelection, SegmentedPill};
use crate::ui::layout::VerticalScroll;
use crate::ui::sizes::ReadableWidth;
use crate::ui::tokens::{Gap, JizihubPalette, Spacing, page_title};
use eframe::egui;

/// Whether a tab asks for the user's attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionNotice {
    None,
    NeedsAttention,
}

/// One tab of a [`SectionPage`].
#[derive(Debug, Clone, Copy)]
pub struct SectionItem<K> {
    pub key: K,
    pub title: &'static str,
    pub summary: &'static str,
    pub notice: SectionNotice,
}

/// Fluent builder for the title + tabs + section layout shared by every page with sections.
pub struct SectionPage<'a, K> {
    title: &'static str,
    items: &'a [SectionItem<K>],
    active: &'a mut K,
}

impl<'a, K: Copy + PartialEq> SectionPage<'a, K> {
    pub fn new(
        title: &'static str,
        items: &'a [SectionItem<K>],
        active: &'a mut K,
    ) -> Self {
        Self {
            title,
            items,
            active,
        }
    }

    pub fn show<R>(
        self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        add_section: impl FnOnce(&mut egui::Ui) -> R,
    ) -> R {
        // Each section keeps its own scroll position, so a new one opens at its top.
        let section_index = self.items.iter().position(|i| i.key == *self.active);
        let scroll_id = (self.title, section_index);
        page_title(ui, pal, self.title);
        ui.gap(Gap::Item);
        self.show_tabs(ui, pal);
        ui.gap(Gap::Section);
        let width = ui.available_width().min(ReadableWidth::Page.points());
        let height = ui.available_height();
        ui.allocate_ui_with_layout(
            egui::vec2(width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| VerticalScroll::new(scroll_id).show(ui, add_section),
        )
        .inner
    }

    fn show_tabs(self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = ui.density().gap_tight;
            for item in self.items {
                let selection = PillSelection::from(*self.active == item.key);
                if SegmentedPill::new(item.title, selection)
                    .notice(item.notice)
                    .show(ui, pal)
                    .on_hover_text(item.summary)
                    .clicked()
                {
                    *self.active = item.key;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::tokens::palette;

    const ITEMS: [SectionItem<u8>; 2] = [
        SectionItem {
            key: 1,
            title: "First",
            summary: "The first section",
            notice: SectionNotice::None,
        },
        SectionItem {
            key: 2,
            title: "Second",
            summary: "The second section",
            notice: SectionNotice::NeedsAttention,
        },
    ];

    fn section_rect_at(width: f32) -> egui::Rect {
        let pal = palette(ThemeMode::Dark);
        let ctx = egui::Context::default();
        let mut active = 1_u8;
        let mut section = egui::Rect::NOTHING;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 600.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    section = SectionPage::new("Page", &ITEMS, &mut active).show(
                        ui,
                        &pal,
                        |ui| ui.max_rect(),
                    );
                });
            });
            out.textures_delta.clear();
        }
        section
    }

    #[test]
    fn the_section_sits_below_the_tabs_at_every_width() {
        for width in [560.0_f32, 900.0, 1900.0] {
            let section = section_rect_at(width);
            assert!(section.left() < 1.0, "width={width}: {section:?}");
            assert!(
                section.top() > 50.0,
                "width={width}: title and tabs come first"
            );
        }
    }

    #[test]
    fn the_section_never_grows_past_a_readable_width() {
        let section = section_rect_at(1900.0);
        assert!(section.width() <= ReadableWidth::Page.points() + 0.5);
    }
}
