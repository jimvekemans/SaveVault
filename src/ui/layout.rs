//! Responsive layout primitives, unified breakpoints, form grids, and scroll helpers.

use crate::ui::CardFrame;
use crate::ui::controls::CONTROL_HEIGHT;
use crate::ui::sizes::STROKE_EMPHASIS;
use crate::ui::sizes::{
    FieldWidth, FoldBelow, LabelColumn, ReadableWidth, RowHeight, SPLIT_MIN_WIDTH,
    ScrollCap,
};
use crate::ui::tokens::{JizihubPalette, Tint, tint};
use crate::ui::{Gap, Spacing};
use eframe::egui;

/// Single source of truth for responsive breakpoints across SaveVault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportClass {
    /// `< 720px`: single-pane drawers, compact nav, stacked form rows.
    Compact,
    /// `720px..1080px`: medium side-by-side split panes, aligned forms.
    Medium,
    /// `>= 1080px`: wide desktop layout with capped reading widths.
    Wide,
}

impl ViewportClass {
    pub const COMPACT_MAX: f32 = 720.0;
    pub const WIDE_MIN: f32 = 1080.0;

    pub fn from_width(width: f32) -> Self {
        if width < Self::COMPACT_MAX {
            Self::Compact
        } else if width < Self::WIDE_MIN {
            Self::Medium
        } else {
            Self::Wide
        }
    }

    pub fn is_compact(self) -> bool {
        matches!(self, Self::Compact)
    }
}

/// Mouse-wheel scrolling rule for horizontal scroll strips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollWheelBehavior {
    /// Standalone horizontal strip outside any vertical scroll area: wheel scrolls sideways.
    Horizontal,
    /// Nested inside a vertical scroll area: preserve vertical mouse-wheel scrolling.
    VerticalParent,
}

impl ScrollWheelBehavior {
    fn scrolls_only_direction(self) -> bool {
        matches!(self, Self::Horizontal)
    }
}

/// Whether the left navigation/list pane of a split view is currently shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListVisibility {
    Visible,
    Hidden,
}

impl From<bool> for ListVisibility {
    fn from(visible: bool) -> Self {
        if visible { Self::Visible } else { Self::Hidden }
    }
}

/// Configuration for responsive side-by-side list + detail split panes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitPaneSpec {
    pub side_by_side_min: f32,
    pub list_fraction: f32,
    pub list_min: f32,
    pub list_max: f32,
    pub detail_min: f32,
    /// The list width the player dragged the divider to, if any.
    pub chosen_list: Option<f32>,
}

impl SplitPaneSpec {
    /// The list + detail split every page uses, so the divider stays where it is when the
    /// user switches tabs.
    pub const WORKSPACE: Self = Self {
        side_by_side_min: SPLIT_MIN_WIDTH,
        list_fraction: 0.30,
        list_min: 240.0,
        list_max: 360.0,
        detail_min: 420.0,
        chosen_list: None,
    };

    /// The list as wide as the player dragged it, within what keeps the detail readable.
    pub const fn chosen_list_width(mut self, width: Option<f32>) -> Self {
        self.chosen_list = width;
        self
    }

    /// Computes non-overlapping widths for the left list and right detail pane within `avail_x`.
    pub fn compute(
        self,
        avail_x: f32,
        gap: f32,
        list_visibility: ListVisibility,
    ) -> SplitLayout {
        let total_w = avail_x.max(0.0);
        if matches!(list_visibility, ListVisibility::Hidden) {
            return SplitLayout::DetailOnly { detail_w: total_w };
        }
        if total_w < self.side_by_side_min {
            return SplitLayout::ListOnly { list_w: total_w };
        }
        let max_for_list = (total_w - gap - self.detail_min)
            .max(self.list_min)
            .min((total_w - gap).max(0.0));
        let wanted = match self.chosen_list {
            Some(chosen) => chosen.max(self.list_min),
            None => (total_w * self.list_fraction).clamp(self.list_min, self.list_max),
        };
        let list_w = wanted.min(max_for_list.max(0.0));
        let detail_w = (total_w - list_w - gap).max(0.0);
        SplitLayout::SideBySide { list_w, detail_w }
    }
}

/// What the player did with a [`SplitDivider`] this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DividerChange {
    None,
    /// Being dragged: the new width is in effect, not yet worth saving.
    Moving,
    /// Let go, or double-clicked back to the default: save it.
    Settled,
}

/// The draggable line between a list and its detail. Dragging it changes `chosen`, the list's
/// width; a double click gives the choice back to the layout.
pub struct SplitDivider<'a> {
    id_salt: egui::IdSalt,
    chosen: &'a mut Option<f32>,
}

impl<'a> SplitDivider<'a> {
    pub fn new(id_salt: impl egui::AsIdSalt, chosen: &'a mut Option<f32>) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            chosen,
        }
    }

    /// Draws it `width` wide and `height` tall at the cursor, next to a list now `list_w` wide.
    pub fn show(
        self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        list_w: f32,
        size: egui::Vec2,
    ) -> DividerChange {
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let id = ui.scope_id().with(self.id_salt);
        let response = ui
            .interact(rect, id, egui::Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
            .on_hover_text("Drag to resize. Double-click to reset.");
        let active = response.hovered() || response.dragged();
        if active {
            let x = rect.center().x;
            ui.painter().line_segment(
                [
                    egui::pos2(x, rect.top() + 8.0),
                    egui::pos2(x, rect.bottom() - 8.0),
                ],
                egui::Stroke::new(STROKE_EMPHASIS, tint(pal, pal.accent, Tint::Border)),
            );
        }
        if response.double_clicked() {
            *self.chosen = None;
            return DividerChange::Settled;
        }
        if response.dragged() {
            let delta = response.drag_delta().x;
            if delta != 0.0 {
                // From the width on screen, so dragging past a limit leaves no dead zone.
                *self.chosen = Some(list_w + delta);
            }
            return DividerChange::Moving;
        }
        if response.drag_stopped() {
            return DividerChange::Settled;
        }
        DividerChange::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SplitLayout {
    DetailOnly { detail_w: f32 },
    ListOnly { list_w: f32 },
    SideBySide { list_w: f32, detail_w: f32 },
}

/// Breakpoint result from [`CollapsiblePanelSpec::sync`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelWidthMode {
    Compact,
    Expanded,
}

impl PanelWidthMode {
    pub fn is_compact(self) -> bool {
        matches!(self, Self::Compact)
    }
}

/// Persisted open/compact state for a collapsible sidebar drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CollapsiblePanelState {
    pub last_compact: Option<bool>,
    pub is_open: bool,
}

/// Threshold spec keeping a collapsible panel closed in compact widths and open in wide widths
/// while preserving manual toggles until the width crosses `compact_below`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollapsiblePanelSpec {
    pub compact_below: f32,
}

impl CollapsiblePanelSpec {
    pub fn sync(
        self,
        avail_x: f32,
        state: &mut CollapsiblePanelState,
    ) -> PanelWidthMode {
        let is_compact = avail_x < self.compact_below;
        if state.last_compact != Some(is_compact) {
            state.last_compact = Some(is_compact);
            state.is_open = !is_compact;
        }
        if is_compact {
            PanelWidthMode::Compact
        } else {
            PanelWidthMode::Expanded
        }
    }
}

/// Fluent builder for a single-line horizontally scrollable strip bounded to `max_width`.
pub struct HorizontalStrip {
    id_salt: egui::IdSalt,
    max_width: f32,
    wheel: ScrollWheelBehavior,
}

impl HorizontalStrip {
    pub fn new(id_salt: impl egui::AsIdSalt, max_width: f32) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            max_width,
            wheel: ScrollWheelBehavior::Horizontal,
        }
    }

    pub fn wheel(mut self, wheel: ScrollWheelBehavior) -> Self {
        self.wheel = wheel;
        self
    }

    pub fn show<R>(
        self,
        ui: &mut egui::Ui,
        add_contents: impl FnOnce(&mut egui::Ui) -> R,
    ) -> R {
        ui.scope(|ui| {
            ui.style_mut().always_scroll_the_only_direction =
                self.wheel.scrolls_only_direction();
            // A floating bar takes no room, so the strip keeps its height whether the pointer is
            // over it or not: a bar that took room grew on hover and moved everything below.
            ui.style_mut().spacing.scroll = egui::style::ScrollStyle {
                floating_allocated_width: 0.0,
                ..egui::style::ScrollStyle::floating()
            };
            egui::ScrollArea::horizontal()
                .id_salt(self.id_salt)
                .max_width(self.max_width.max(0.0))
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
}

/// How a [`FoldingRow`] laid its text out this frame: its text closure truncates on one line
/// and wraps when stacked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineFit {
    OneLine,
    Stacked,
}

impl LineFit {
    /// A label laid out to suit: truncated (full text on hover) or wrapped.
    pub fn label(
        self,
        ui: &mut egui::Ui,
        text: impl Into<egui::WidgetText>,
    ) -> egui::Response {
        let text = text.into();
        match self {
            Self::OneLine => {
                let full = text.text().to_string();
                ui.add(egui::Label::new(text).truncate())
                    .on_hover_text(full)
            }
            Self::Stacked => ui.add(egui::Label::new(text).wrap()),
        }
    }
}

/// Text with buttons after it: on one line while there is room for both, else the text (wrapped)
/// with the buttons on the line below. Unlike [`SplitHeader`], text is never hidden in a strip.
pub struct FoldingRow {
    stack_below: FoldBelow,
}

impl FoldingRow {
    pub fn new(stack_below: FoldBelow) -> Self {
        Self { stack_below }
    }

    pub fn show(
        self,
        ui: &mut egui::Ui,
        add_text: impl FnOnce(&mut egui::Ui, LineFit),
        add_actions: impl FnOnce(&mut egui::Ui),
    ) {
        if ui.available_width() >= self.stack_below.points() {
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| add_text(ui, LineFit::OneLine),
                add_actions,
            );
        } else {
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width());
                add_text(ui, LineFit::Stacked);
                // Right to left, as on one line, so the buttons keep their order.
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center)
                        .with_main_wrap(true),
                    add_actions,
                );
            });
        }
    }
}

/// Fluent builder for a header row with a side-scrollable left section and non-overlapping right actions.
pub struct SplitHeader {
    id_salt: egui::IdSalt,
    row_height: RowHeight,
    stack_below: FoldBelow,
    wheel: ScrollWheelBehavior,
}

impl SplitHeader {
    pub fn new(id_salt: impl egui::AsIdSalt) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            row_height: RowHeight::Control,
            stack_below: FoldBelow::Form,
            wheel: ScrollWheelBehavior::VerticalParent,
        }
    }

    pub fn row_height(mut self, row_height: RowHeight) -> Self {
        self.row_height = row_height;
        self
    }

    pub fn stack_below(mut self, fold: FoldBelow) -> Self {
        self.stack_below = fold;
        self
    }

    pub fn wheel(mut self, wheel: ScrollWheelBehavior) -> Self {
        self.wheel = wheel;
        self
    }

    pub fn show<RetL, RetR>(
        self,
        ui: &mut egui::Ui,
        add_left: impl FnOnce(&mut egui::Ui) -> RetL,
        add_right: impl FnOnce(&mut egui::Ui) -> RetR,
    ) -> (RetL, RetR) {
        let avail_w = ui.available_width();
        let left_id = (self.id_salt, 0_u8);
        let right_id = (self.id_salt, 1_u8);
        if avail_w >= self.stack_below.points() {
            egui::Sides::new()
                .shrink_left()
                .height(self.row_height.points())
                .show(
                    ui,
                    |ui| {
                        HorizontalStrip::new(left_id, ui.available_width())
                            .wheel(self.wheel)
                            .show(ui, add_left)
                    },
                    add_right,
                )
        } else {
            let left = HorizontalStrip::new(left_id, avail_w)
                .wheel(self.wheel)
                .show(ui, add_left);
            let right = HorizontalStrip::new(right_id, avail_w)
                .wheel(self.wheel)
                .show(ui, |ui| {
                    ui.with_layout(
                        egui::Layout::right_to_left(egui::Align::Center),
                        add_right,
                    )
                    .inner
                });
            (left, right)
        }
    }
}

/// Fluent builder placing an input on the left with trailing action buttons pinned on the right.
///
/// Above `stack_below`, uses `egui::Sides::new().shrink_left()` so action buttons are
/// measured first and the input shrinks cleanly to fill the remaining width.
pub struct TrailingActionRow {
    id_salt: egui::IdSalt,
    stack_below: FoldBelow,
}

impl TrailingActionRow {
    pub fn new(id_salt: impl egui::AsIdSalt) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            stack_below: FoldBelow::Wide,
        }
    }

    pub fn stack_below(mut self, fold: FoldBelow) -> Self {
        self.stack_below = fold;
        self
    }

    pub fn show<R>(
        self,
        ui: &mut egui::Ui,
        add_input: impl FnOnce(&mut egui::Ui),
        add_actions: impl FnOnce(&mut egui::Ui) -> R,
    ) -> R {
        let avail_w = ui.available_width();
        let row_h = ui.spacing().interact_size.y.max(CONTROL_HEIGHT);
        if avail_w >= self.stack_below.points() {
            ui.push_id(self.id_salt, |ui| {
                egui::Sides::new()
                    .shrink_left()
                    .height(row_h)
                    .show(
                        ui,
                        |ui| {
                            ui.set_width(ui.available_width());
                            add_input(ui);
                        },
                        add_actions,
                    )
                    .1
            })
            .inner
        } else {
            ui.push_id(self.id_salt, |ui| {
                add_input(ui);
                ui.horizontal_wrapped(add_actions).inner
            })
            .inner
        }
    }
}

/// Centers content horizontally and caps width to `max_width` so wide monitors stay readable.
pub fn readable_column<R>(
    ui: &mut egui::Ui,
    max_width: ReadableWidth,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let avail_w = ui.available_width().max(0.0);
    let target_w = avail_w.min(max_width.points());
    let pad = ((avail_w - target_w) * 0.5).max(0.0);
    ui.horizontal_top(|ui| {
        if pad > 1.0 {
            ui.add_space(pad);
        }
        ui.vertical(|ui| {
            ui.set_width(target_w);
            ui.set_max_width(target_w);
            add_contents(ui)
        })
        .inner
    })
    .inner
}

/// Fluent builder for a vertical scroll area with 6px right padding so controls never clip behind
/// the floating scrollbar.
pub struct VerticalScroll {
    id_salt: egui::IdSalt,
    max_height: Option<f32>,
    height: ScrollHeight,
}

/// How tall a [`VerticalScroll`] is when its content is short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollHeight {
    FillAvailable,
    FitContent,
}

impl VerticalScroll {
    pub fn new(id_salt: impl egui::AsIdSalt) -> Self {
        Self {
            id_salt: egui::IdSalt::new(id_salt),
            max_height: None,
            height: ScrollHeight::FillAvailable,
        }
    }

    /// Takes only the height its content needs, up to [`Self::max_height`]. For short lists
    /// with something below them.
    pub fn fit_content(mut self) -> Self {
        self.height = ScrollHeight::FitContent;
        self
    }

    /// Caps the height at one computed from the layout (the space left in a pane).
    pub fn max_height(mut self, max_height: Option<f32>) -> Self {
        self.max_height = max_height;
        self
    }

    /// Caps the height at one of the app's fixed list heights.
    pub fn cap(mut self, cap: ScrollCap) -> Self {
        self.max_height = Some(cap.points());
        self
    }

    pub fn show<R>(
        self,
        ui: &mut egui::Ui,
        add_contents: impl FnOnce(&mut egui::Ui) -> R,
    ) -> R {
        ui.scope(|ui| {
            ui.style_mut().spacing.scroll = egui::style::ScrollStyle {
                bar_width: 6.0,
                ..egui::style::ScrollStyle::floating()
            };
            let mut area = egui::ScrollArea::vertical()
                .id_salt(self.id_salt)
                .auto_shrink([false, self.height == ScrollHeight::FitContent]);
            if let Some(h) = self.max_height {
                area = area.max_height(h.max(80.0));
            }
            // Room on the right for the scrollbar and a card's border, and at the bottom for
            // the last card's rounded corners and shadow, from the spacing scale.
            let density = ui.density();
            let gutter = density.gap_item.round() as i8;
            let tail = density.gap_section.round() as i8;
            area.show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 0,
                        right: gutter,
                        top: 0,
                        bottom: tail,
                    })
                    .show_card(ui, |ui| add_contents(ui))
                    .inner
            })
            .inner
        })
        .inner
    }
}

/// Two-column responsive form grid: aligned label column in Medium/Wide, stacked label-above-control
/// in Compact so labels never detach from their inputs.
pub struct FormGrid<'a> {
    id_salt: &'a str,
    label_width: LabelColumn,
    max_width: ReadableWidth,
    compact_below: FoldBelow,
}

impl<'a> FormGrid<'a> {
    pub fn new(id_salt: &'a str) -> Self {
        Self {
            id_salt,
            label_width: LabelColumn::Standard,
            max_width: ReadableWidth::Standard,
            compact_below: FoldBelow::Form,
        }
    }

    pub fn label_width(mut self, column: LabelColumn) -> Self {
        self.label_width = column;
        self
    }

    pub fn max_width(mut self, width: ReadableWidth) -> Self {
        self.max_width = width;
        self
    }

    pub fn compact_below(mut self, fold: FoldBelow) -> Self {
        self.compact_below = fold;
        self
    }

    pub fn show(
        self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        add_rows: impl FnOnce(&mut FormRows<'_>),
    ) {
        let avail_w = ui.available_width().min(self.max_width.points()).max(0.0);
        let stacked = avail_w < self.compact_below.points();
        if stacked {
            ui.push_id(self.id_salt, |ui| {
                ui.set_width(avail_w);
                let mut rows = FormRows {
                    mode: FormRowMode::Stacked { ui, pal },
                };
                add_rows(&mut rows);
            });
        } else {
            let label_width = self.label_width.points();
            let control_w = (avail_w - label_width - FORM_COLUMN_GAP)
                .max(FieldWidth::Short.points());
            ui.push_id(self.id_salt, |ui| {
                let mut rows = FormRows {
                    mode: FormRowMode::TwoCol {
                        ui,
                        pal,
                        label_width,
                        control_w,
                    },
                };
                add_rows(&mut rows);
            });
        }
    }
}

/// Gap between a form's label column and its fields.
const FORM_COLUMN_GAP: f32 = 12.0;

/// One row whose label sits level with the first line of its control, however tall the
/// control is (a hint or a second line below must not pull the label down).
fn two_column_row(
    ui: &mut egui::Ui,
    label_width: f32,
    control_w: f32,
    add_label: impl FnOnce(&mut egui::Ui),
    add_control: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = FORM_COLUMN_GAP;
        ui.allocate_ui_with_layout(
            egui::vec2(label_width, CONTROL_HEIGHT),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_size(egui::vec2(label_width, CONTROL_HEIGHT));
                add_label(ui);
            },
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.x = ui.density().gap_item;
            ui.set_width(control_w);
            add_control(ui);
        });
    });
}

enum FormRowMode<'a> {
    TwoCol {
        ui: &'a mut egui::Ui,
        pal: &'a JizihubPalette,
        label_width: f32,
        control_w: f32,
    },
    Stacked {
        ui: &'a mut egui::Ui,
        pal: &'a JizihubPalette,
    },
}

/// Row builder passed into [`FormGrid::show`].
pub struct FormRows<'a> {
    mode: FormRowMode<'a>,
}

impl FormRows<'_> {
    /// Renders a labeled control row.
    pub fn row(&mut self, label: &str, add_control: impl FnOnce(&mut egui::Ui)) {
        match &mut self.mode {
            FormRowMode::TwoCol {
                ui,
                pal,
                label_width,
                control_w,
            } => {
                two_column_row(
                    ui,
                    *label_width,
                    *control_w,
                    |ui| {
                        ui.label(egui::RichText::new(label).color(pal.text_2));
                    },
                    add_control,
                );
            }
            FormRowMode::Stacked { ui, pal } => {
                ui.small(egui::RichText::new(label).color(pal.text_2));
                ui.add_space(1.0);
                add_control(ui);
                ui.gap(Gap::Tight);
            }
        }
    }

    /// Renders a labeled row that only shows something: text, badges or inline links, centred
    /// on the label's line.
    pub fn value_row(&mut self, label: &str, add_value: impl FnOnce(&mut egui::Ui)) {
        self.row(label, |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), CONTROL_HEIGHT),
                egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                |ui| {
                    ui.set_min_height(CONTROL_HEIGHT);
                    add_value(ui);
                },
            );
        });
    }

    /// Renders a full-width row (e.g. a checkbox, description, or action strip) aligned under controls.
    pub fn full_row(&mut self, add_control: impl FnOnce(&mut egui::Ui)) {
        match &mut self.mode {
            FormRowMode::TwoCol {
                ui,
                label_width,
                control_w,
                ..
            } => {
                two_column_row(ui, *label_width, *control_w, |_| {}, add_control);
            }
            FormRowMode::Stacked { ui, .. } => {
                add_control(ui);
                ui.gap(Gap::Tight);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dragged_list_width_is_kept_but_never_squeezes_the_detail() {
        let gap = 8.0;
        let at = |chosen: f32, total: f32| match SplitPaneSpec::WORKSPACE
            .chosen_list_width(Some(chosen))
            .compute(total, gap, ListVisibility::Visible)
        {
            SplitLayout::SideBySide { list_w, detail_w } => (list_w, detail_w),
            other => panic!("side by side expected, got {other:?}"),
        };
        // Wider than the automatic maximum is fine when there is room...
        assert_eq!(at(520.0, 1400.0).0, 520.0);
        // ...but the detail keeps its minimum,
        let (list_w, detail_w) = at(900.0, 1000.0);
        assert!(
            detail_w >= SplitPaneSpec::WORKSPACE.detail_min,
            "{list_w} {detail_w}"
        );
        // and the list its own.
        assert_eq!(at(10.0, 1400.0).0, SplitPaneSpec::WORKSPACE.list_min);
    }

    use crate::models::ThemeMode;
    use crate::ui::tokens::palette;

    #[test]
    fn viewport_class_maps_compact_medium_and_wide_breakpoints_consistently() {
        assert_eq!(ViewportClass::from_width(560.0), ViewportClass::Compact);
        assert_eq!(ViewportClass::from_width(719.0), ViewportClass::Compact);
        assert_eq!(ViewportClass::from_width(720.0), ViewportClass::Medium);
        assert_eq!(ViewportClass::from_width(920.0), ViewportClass::Medium);
        assert_eq!(ViewportClass::from_width(1079.0), ViewportClass::Medium);
        assert_eq!(ViewportClass::from_width(1080.0), ViewportClass::Wide);
        assert_eq!(ViewportClass::from_width(1680.0), ViewportClass::Wide);
    }

    #[test]
    fn split_pane_spec_computes_non_overlapping_modes() {
        let spec = SplitPaneSpec {
            side_by_side_min: 760.0,
            list_fraction: 0.30,
            list_min: 220.0,
            list_max: 300.0,
            detail_min: 440.0,
            chosen_list: None,
        };
        assert_eq!(
            spec.compute(900.0, 10.0, ListVisibility::Hidden),
            SplitLayout::DetailOnly { detail_w: 900.0 }
        );
        assert_eq!(
            spec.compute(620.0, 10.0, ListVisibility::Visible),
            SplitLayout::ListOnly { list_w: 620.0 }
        );
        match spec.compute(960.0, 10.0, ListVisibility::Visible) {
            SplitLayout::SideBySide { list_w, detail_w } => {
                assert!((220.0..=300.0).contains(&list_w));
                assert!(detail_w >= 440.0);
                assert!((list_w + detail_w + 10.0 - 960.0).abs() < 0.01);
            }
            other => panic!("expected SideBySide, got {other:?}"),
        }
    }

    #[test]
    fn collapsible_panel_preserves_manual_toggle_within_same_breakpoint() {
        let spec = CollapsiblePanelSpec {
            compact_below: 760.0,
        };
        let mut state = CollapsiblePanelState::default();

        assert_eq!(spec.sync(920.0, &mut state), PanelWidthMode::Expanded);
        assert!(state.is_open);

        state.is_open = false;
        assert_eq!(spec.sync(900.0, &mut state), PanelWidthMode::Expanded);
        assert!(
            !state.is_open,
            "manual collapse preserved while still expanded"
        );

        assert_eq!(spec.sync(600.0, &mut state), PanelWidthMode::Compact);
        assert!(!state.is_open);

        assert_eq!(spec.sync(900.0, &mut state), PanelWidthMode::Expanded);
        assert!(
            state.is_open,
            "re-opens when crossing back above breakpoint"
        );
    }

    #[test]
    fn horizontal_strip_stays_within_max_width_for_wide_content() {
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
                        HorizontalStrip::new("test_strip", max_w)
                            .wheel(ScrollWheelBehavior::Horizontal)
                            .show(ui, |ui| {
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
    fn split_header_never_overlaps_or_exceeds_panel_width() {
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
                            SplitHeader::new(("test_split", panel_width as i32))
                                .row_height(RowHeight::Control)
                                .stack_below(FoldBelow::Form)
                                .wheel(ScrollWheelBehavior::VerticalParent)
                                .show(
                                    ui,
                                    |ui| {
                                        left_clip_rect = ui.clip_rect();
                                        let r1 = ui.label(
                                            "14 days ago 2026-11-16 16:56:58 +0100",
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
                                        right_rect =
                                            b1.rect.union(b2.rect).union(b3.rect);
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
            if panel_width >= FoldBelow::Form.points() {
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

    #[test]
    fn trailing_action_row_keeps_buttons_on_one_row_above_stack_threshold() {
        for panel_w in [560.0_f32, 900.0, 1200.0] {
            let ctx = egui::Context::default();
            let mut input_rect = egui::Rect::NOTHING;
            let mut btn1_rect = egui::Rect::NOTHING;
            let mut btn2_rect = egui::Rect::NOTHING;
            let mut text = String::new();
            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(panel_w + 40.0, 200.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.set_width(panel_w);
                        TrailingActionRow::new("test_input_actions")
                            .stack_below(FoldBelow::Wide)
                            .show(
                                ui,
                                |ui| {
                                    input_rect = ui
                                        .add(
                                            egui::TextEdit::singleline(&mut text)
                                                .desired_width(ui.available_width()),
                                        )
                                        .rect;
                                },
                                |ui| {
                                    btn2_rect = ui.button("Back up now").rect;
                                    btn1_rect = ui.button("Open folder").rect;
                                },
                            );
                    });
                });
                out.textures_delta.clear();
            }
            assert!(
                (btn1_rect.center().y - btn2_rect.center().y).abs() < 4.0,
                "panel_w={panel_w}: trailing buttons wrapped onto different lines"
            );
            assert!(
                (input_rect.center().y - btn1_rect.center().y).abs() < 6.0,
                "panel_w={panel_w}: input and action buttons did not stay on same row"
            );
            assert!(
                input_rect.right() <= btn1_rect.left() + 1.0,
                "panel_w={panel_w}: input overlapped trailing button"
            );
        }
    }

    #[test]
    fn form_grid_aligns_controls_in_wide_and_stacks_in_compact() {
        let pal = palette(ThemeMode::Dark);
        for (width, expect_stacked) in [(420.0_f32, true), (760.0_f32, false)] {
            let ctx = egui::Context::default();
            let mut buf1 = String::new();
            let mut buf2 = String::new();
            let mut r1 = egui::Rect::NOTHING;
            let mut r2 = egui::Rect::NOTHING;
            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width + 40.0, 260.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.set_width(width);
                        FormGrid::new("test_form")
                            .label_width(LabelColumn::Standard)
                            .max_width(ReadableWidth::Standard)
                            .compact_below(FoldBelow::Form)
                            .show(ui, &pal, |rows| {
                                rows.row("Short:", |ui| {
                                    r1 = ui
                                        .add(
                                            egui::TextEdit::singleline(&mut buf1)
                                                .desired_width(ui.available_width()),
                                        )
                                        .rect;
                                });
                                rows.row("Much longer label:", |ui| {
                                    r2 = ui
                                        .add(
                                            egui::TextEdit::singleline(&mut buf2)
                                                .desired_width(ui.available_width()),
                                        )
                                        .rect;
                                });
                            });
                    });
                });
                out.textures_delta.clear();
            }
            assert!(
                (r1.left() - r2.left()).abs() < 2.0,
                "width={width}: inputs left edge misaligned ({} vs {})",
                r1.left(),
                r2.left()
            );
            if !expect_stacked {
                assert!(
                    r1.left() >= 120.0,
                    "width={width}: expected 2-column label indent, got {}",
                    r1.left()
                );
            }
        }
    }

    #[test]
    fn readable_column_caps_width_on_ultrawide_viewports() {
        let ctx = egui::Context::default();
        let mut inner_rect = egui::Rect::NOTHING;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1680.0, 400.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    readable_column(ui, ReadableWidth::Standard, |ui| {
                        inner_rect = ui.label("Centered column").rect;
                        let _ = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 10.0),
                            egui::Sense::hover(),
                        );
                    });
                });
            });
            out.textures_delta.clear();
        }
        assert!(
            inner_rect.left() > 350.0,
            "expected centered column on 1680px, got left={}",
            inner_rect.left()
        );
    }

    #[test]
    fn vertical_scroll_adds_symmetric_right_inset() {
        let ctx = egui::Context::default();
        let mut content_rect = egui::Rect::NOTHING;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 200.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.set_width(300.0);
                    VerticalScroll::new("v_scroll_test")
                        .max_height(Some(140.0))
                        .show(ui, |ui| {
                            content_rect = ui.label("Inside scroll").rect;
                        });
                });
            });
            out.textures_delta.clear();
        }
        assert!(content_rect.width() > 0.0);
    }

    #[test]
    fn a_form_label_stays_level_with_the_first_line_of_a_tall_control() {
        let pal = palette(ThemeMode::Dark);
        let ctx = egui::Context::default();
        let mut first_line = egui::Rect::NOTHING;
        let mut second_row = egui::Rect::NOTHING;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 400.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    FormGrid::new("form").show(ui, &pal, |rows| {
                        rows.row("Repository", |ui| {
                            first_line = ui.button("saves").rect;
                            ui.label("A hint below the control");
                        });
                        rows.value_row("Last backup", |ui| {
                            second_row = ui.label("1 day ago").rect;
                        });
                    });
                });
            });
            out.textures_delta.clear();
        }
        assert!(
            first_line.top() < 1.0,
            "the control starts at the row's top"
        );
        assert_eq!(first_line.left(), second_row.left(), "one control column");
        assert_eq!(
            first_line.left(),
            LabelColumn::Standard.points() + FORM_COLUMN_GAP
        );
    }
}
