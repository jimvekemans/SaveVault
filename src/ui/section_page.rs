//! A page made of named sections: a menu pane on the left and the chosen section on the
//! right, with the menu as a strip of pills above the section when the window is narrow.

use crate::ui::controls::{PillSelection, SegmentedPill};
use crate::ui::layout::{ListVisibility, SplitLayout, SplitPaneSpec, VerticalScroll};
use crate::ui::tokens::{
    JizihubPalette, UiDensity, card_title, panel_frame, strip_frame,
};
use eframe::egui;

/// Widest a section's content grows; beyond this, lines and fields get hard to follow.
const SECTION_MAX_WIDTH: f32 = 1000.0;

/// Whether a menu item asks for the user's attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionNotice {
    None,
    NeedsAttention,
}

/// One entry of a [`SectionPage`] menu.
#[derive(Debug, Clone, Copy)]
pub struct SectionItem<K> {
    pub key: K,
    pub title: &'static str,
    pub summary: &'static str,
    pub notice: SectionNotice,
}

/// Fluent builder for the menu + section layout shared by every page with sections.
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
        let density = UiDensity::from_width(ui.available_width());
        let gap = ui.spacing().item_spacing.x;
        // Each section keeps its own scroll position, so a new one opens at its top.
        let section_index = self.items.iter().position(|i| i.key == *self.active);
        let scroll_id = (self.title, section_index);
        let layout = SplitPaneSpec::WORKSPACE.compute(
            ui.available_width(),
            gap,
            ListVisibility::Visible,
        );
        let SplitLayout::SideBySide { list_w, detail_w } = layout else {
            self.show_strip(ui, pal);
            ui.add_space(density.section_gap);
            return VerticalScroll::new(scroll_id).show(ui, add_section);
        };
        let height = ui.available_height().max(320.0);
        ui.horizontal_top(|ui| {
            let top_down = egui::Layout::top_down(egui::Align::Min);
            ui.allocate_ui_with_layout(egui::vec2(list_w, height), top_down, |ui| {
                self.show_menu(ui, pal, density);
            });
            let section_w = detail_w.min(SECTION_MAX_WIDTH);
            ui.allocate_ui_with_layout(egui::vec2(section_w, height), top_down, |ui| {
                VerticalScroll::new(scroll_id).show(ui, add_section)
            })
            .inner
        })
        .inner
    }

    fn show_menu(self, ui: &mut egui::Ui, pal: &JizihubPalette, density: UiDensity) {
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            card_title(ui, pal, self.title);
            ui.add_space(6.0);
            for item in self.items {
                if show_menu_item(ui, pal, item, *self.active == item.key).clicked() {
                    *self.active = item.key;
                }
            }
        });
    }

    fn show_strip(self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        strip_frame(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                for item in self.items {
                    let selection = PillSelection::from(*self.active == item.key);
                    let label = match item.notice {
                        SectionNotice::None => item.title.to_string(),
                        SectionNotice::NeedsAttention => format!("{} !", item.title),
                    };
                    if SegmentedPill::new(&label, selection)
                        .show(ui, pal)
                        .on_hover_text(item.summary)
                        .clicked()
                    {
                        *self.active = item.key;
                    }
                }
            });
        });
    }
}

fn show_menu_item<K>(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    item: &SectionItem<K>,
    selected: bool,
) -> egui::Response {
    let id = ui.make_persistent_id(("section_item", item.title));
    let hovered = ui
        .ctx()
        .read_response(id)
        .is_some_and(|r| r.hovered() || r.has_focus());
    let fill = match (selected, hovered) {
        (true, _) => pal.accent_soft,
        (false, true) => pal.glass_hover,
        (false, false) => egui::Color32::TRANSPARENT,
    };
    let border = match (selected, item.notice) {
        (true, _) => pal.accent_border,
        (false, SectionNotice::NeedsAttention) => pal.warn_fg,
        (false, SectionNotice::None) => egui::Color32::TRANSPARENT,
    };
    let title_color = if selected {
        pal.accent_text
    } else {
        pal.text_1
    };
    let rect = egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, border))
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            let title = egui::RichText::new(item.title).strong().color(title_color);
            ui.add(egui::Label::new(title).selectable(false));
            let summary = egui::RichText::new(item.summary).small().color(pal.text_3);
            ui.add(egui::Label::new(summary).selectable(false));
        })
        .response
        .rect;
    let resp = ui
        .interact(rect, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, true, selected, item.title)
    });
    resp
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
    fn the_section_starts_where_the_games_list_ends_so_tabs_do_not_shift() {
        for width in [900.0_f32, 1280.0, 1900.0] {
            let SplitLayout::SideBySide { list_w, .. } =
                SplitPaneSpec::WORKSPACE.compute(width, 8.0, ListVisibility::Visible)
            else {
                panic!("expected two panes at {width}");
            };
            let section = section_rect_at(width);
            assert!(
                (section.left() - (list_w + 8.0)).abs() < 1.0,
                "width={width}: section starts at {}",
                section.left()
            );
            assert!(section.width() <= SECTION_MAX_WIDTH);
            assert!(section.right() <= width + 0.5);
        }
    }

    #[test]
    fn a_narrow_window_puts_the_menu_above_the_section() {
        let section = section_rect_at(600.0);
        assert!(section.left() < 1.0);
        assert!(section.top() > 30.0, "menu strip is above the section");
    }
}
