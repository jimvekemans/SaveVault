//! Styled action buttons, badges, size pills, segmented pills, and sliders.

use crate::sync_engine::human_bytes;
use crate::ui::icons::{ButtonIcons, VectorIcon};
use crate::ui::section_page::SectionNotice;
use crate::ui::sizes::{
    CONTROL_RADIUS, DENSE_ROW_HEIGHT, IconSize, PILL_RADIUS, STROKE_HAIRLINE,
    TAG_HEIGHT, TextSize,
};
use crate::ui::tokens::{JizihubPalette, Tint, tint};
use eframe::egui::{self, Atom, Color32, CornerRadius, Stroke, Vec2};

pub use crate::ui::sizes::CONTROL_HEIGHT;

/// How a button's label is laid out: on one line when it fits the room left on the row, so a
/// tight row moves the whole button to the next line instead of squeezing it into a column of
/// letters; wrapped when it is longer than a whole line, so it never makes the page wider.
fn label_wrap(
    ui: &egui::Ui,
    label: &egui::RichText,
    beside: f32,
) -> egui::TextWrapMode {
    let one_line = egui::WidgetText::from(label.clone())
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Button,
        )
        .size()
        .x;
    let needed = one_line + beside + 2.0 * ui.spacing().button_padding.x;
    if needed <= ui.available_width() || ui.available_width() < LABEL_WRAP_MIN_WIDTH {
        egui::TextWrapMode::Extend
    } else {
        egui::TextWrapMode::Wrap
    }
}

/// Narrowest room a button label wraps into; in less it keeps one line (and its row moves it
/// down) rather than become a column of letters.
const LABEL_WRAP_MIN_WIDTH: f32 = 160.0;

/// Visual tone for standard action buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonTone {
    Primary,
    Secondary,
    Ghost,
    Danger,
    /// Neutral surface with error-coloured text: a delete inside a list row, where a filled
    /// [`ButtonTone::Danger`] on every row would shout.
    QuietDanger,
}

/// Height of an [`ActionButton`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonSize {
    /// `30px`, level with text fields and dropdowns.
    #[default]
    Standard,
    /// `24px`, for actions inside a dense list row or next to a heading.
    Compact,
}

impl ButtonSize {
    fn height(self) -> f32 {
        match self {
            Self::Standard => CONTROL_HEIGHT,
            Self::Compact => DENSE_ROW_HEIGHT,
        }
    }

    fn apply_to(self, ui: &mut egui::Ui) {
        if self == Self::Compact {
            ui.spacing_mut().interact_size.y = self.height();
            ui.spacing_mut().button_padding = Vec2::new(10.0, 2.0);
        }
    }
}

/// Whether an [`ActionButton`] hugs its label or fills the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonWidth {
    #[default]
    Fit,
    Fill,
}

/// Interactive state for buttons rendered via [`ActionButton`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonState {
    Enabled,
    Disabled,
}

impl ButtonState {
    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

impl From<bool> for ButtonState {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

/// Resolved visual colors for a styled button.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ButtonColors {
    pub fill: Color32,
    pub stroke: Stroke,
    pub text: Color32,
}

/// Computes `fill`, `stroke`, and `text` colors for a button of `tone` and `state`.
pub fn button_colors(
    pal: &JizihubPalette,
    tone: ButtonTone,
    state: ButtonState,
) -> ButtonColors {
    if !state.is_enabled() {
        return ButtonColors {
            fill: pal.surface_solid_3,
            stroke: Stroke::NONE,
            text: pal.text_3,
        };
    }
    match tone {
        ButtonTone::Primary => ButtonColors {
            fill: pal.accent,
            stroke: Stroke::NONE,
            text: pal.accent_contrast,
        },
        ButtonTone::Secondary => ButtonColors {
            fill: pal.accent_soft,
            stroke: Stroke::NONE,
            text: pal.accent_text,
        },
        ButtonTone::Ghost => ButtonColors {
            fill: pal.control_bg,
            stroke: Stroke::new(STROKE_HAIRLINE, pal.border_strong),
            text: pal.text_1,
        },
        ButtonTone::Danger => ButtonColors {
            fill: tint(pal, pal.error_fg, Tint::Soft),
            stroke: Stroke::NONE,
            text: pal.error_fg,
        },
        ButtonTone::QuietDanger => ButtonColors {
            fill: pal.control_bg,
            stroke: Stroke::new(STROKE_HAIRLINE, pal.border_strong),
            text: pal.error_fg,
        },
    }
}

/// Fluent builder for uniform action buttons (text, text+vector icons, or icon-only).
pub struct ActionButton<'a> {
    id_salt: Option<egui::IdSalt>,
    text: Option<&'a str>,
    icons: Option<ButtonIcons>,
    icon_only: Option<VectorIcon>,
    tone: ButtonTone,
    state: ButtonState,
    size: ButtonSize,
    width: ButtonWidth,
}

impl<'a> ActionButton<'a> {
    pub fn new(tone: ButtonTone, text: &'a str) -> Self {
        Self {
            id_salt: None,
            text: Some(text),
            icons: None,
            icon_only: None,
            tone,
            state: ButtonState::Enabled,
            size: ButtonSize::Standard,
            width: ButtonWidth::Fit,
        }
    }

    pub fn primary(text: &'a str) -> Self {
        Self::new(ButtonTone::Primary, text)
    }

    pub fn secondary(text: &'a str) -> Self {
        Self::new(ButtonTone::Secondary, text)
    }

    pub fn ghost(text: &'a str) -> Self {
        Self::new(ButtonTone::Ghost, text)
    }

    pub fn danger(text: &'a str) -> Self {
        Self::new(ButtonTone::Danger, text)
    }

    pub fn quiet_danger(text: &'a str) -> Self {
        Self::new(ButtonTone::QuietDanger, text)
    }

    pub fn icon(id_salt: impl egui::AsIdSalt, icon: VectorIcon) -> Self {
        Self {
            id_salt: Some(egui::IdSalt::new(id_salt)),
            text: None,
            icons: None,
            icon_only: Some(icon),
            tone: ButtonTone::Ghost,
            state: ButtonState::Enabled,
            size: ButtonSize::Standard,
            width: ButtonWidth::Fit,
        }
    }

    pub fn id_salt(mut self, id_salt: impl egui::AsIdSalt) -> Self {
        self.id_salt = Some(egui::IdSalt::new(id_salt));
        self
    }

    pub fn tone(mut self, tone: ButtonTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn state(mut self, state: ButtonState) -> Self {
        self.state = state;
        self
    }

    /// Uses [`ButtonSize::Compact`].
    pub fn compact(mut self) -> Self {
        self.size = ButtonSize::Compact;
        self
    }

    /// Uses [`ButtonWidth::Fill`]: as wide as the row, label centred.
    pub fn full_width(mut self) -> Self {
        self.width = ButtonWidth::Fill;
        self
    }

    pub fn leading_icon(mut self, icon: VectorIcon) -> Self {
        self.icons = Some(match self.icons {
            Some(ButtonIcons::Trailing(trailing))
            | Some(ButtonIcons::Both { trailing, .. }) => ButtonIcons::Both {
                leading: icon,
                trailing,
            },
            _ => ButtonIcons::Leading(icon),
        });
        self
    }

    pub fn trailing_icon(mut self, icon: VectorIcon) -> Self {
        self.icons = Some(match self.icons {
            Some(ButtonIcons::Leading(leading))
            | Some(ButtonIcons::Both { leading, .. }) => ButtonIcons::Both {
                leading,
                trailing: icon,
            },
            _ => ButtonIcons::Trailing(icon),
        });
        self
    }

    pub fn icons(mut self, icons: ButtonIcons) -> Self {
        self.icons = Some(icons);
        self
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> egui::Response {
        ui.scope(|ui| {
            self.size.apply_to(ui);
            self.show_sized(ui, pal)
        })
        .inner
    }

    fn show_sized(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> egui::Response {
        let colors = button_colors(pal, self.tone, self.state);
        let height = self.size.height();
        let min_width = match self.width {
            ButtonWidth::Fit => 0.0,
            ButtonWidth::Fill => ui.available_width(),
        };
        if let Some(icon) = self.icon_only {
            return render_icon_only_button(
                ui,
                self.id_salt
                    .unwrap_or_else(|| egui::IdSalt::new("icon_btn")),
                icon,
                colors,
                self.state,
                height,
            );
        }
        let text = self.text.unwrap_or("");
        let mut rt = egui::RichText::new(text).color(colors.text);
        if matches!(
            self.tone,
            ButtonTone::Primary | ButtonTone::Secondary | ButtonTone::Danger
        ) {
            rt = rt.strong();
        }
        let Some(icons) = self.icons else {
            let wrap = label_wrap(ui, &rt, 0.0);
            let btn = egui::Button::new(rt)
                .wrap_mode(wrap)
                .fill(colors.fill)
                .stroke(colors.stroke)
                .corner_radius(CornerRadius::same(CONTROL_RADIUS))
                .min_size(Vec2::new(min_width, height));
            return ui.add_enabled(self.state.is_enabled(), btn);
        };
        let salt = self.id_salt.unwrap_or_else(|| egui::IdSalt::new(text));
        let look = IconLabelLook {
            colors,
            state: self.state,
            min_size: Vec2::new(min_width, height),
        };
        render_icon_label_button(ui, salt, icons, rt, look)
    }
}

fn render_icon_only_button(
    ui: &mut egui::Ui,
    id_salt: egui::IdSalt,
    icon: VectorIcon,
    colors: ButtonColors,
    state: ButtonState,
    height: f32,
) -> egui::Response {
    let icon_id = egui::IdSalt::new("icon");
    ui.push_id(id_salt, |ui| {
        ui.scope(|ui| {
            ui.spacing_mut().interact_size = Vec2::splat(height);
            ui.spacing_mut().button_padding = Vec2::splat((height - 16.0) * 0.5);
            ui.add_enabled_ui(state.is_enabled(), |ui| {
                let btn =
                    egui::Button::new(Atom::custom(icon_id, IconSize::Button.square()))
                        .fill(colors.fill)
                        .stroke(colors.stroke)
                        .corner_radius(CornerRadius::same(CONTROL_RADIUS))
                        .min_size(Vec2::splat(height));
                let atom_resp = btn.atom_ui(ui);
                if let Some(r) = atom_resp.rect(icon_id) {
                    icon.paint_in(ui.painter(), r, colors.text);
                }
                atom_resp.response
            })
            .inner
        })
        .inner
    })
    .inner
}

struct IconLabelLook {
    colors: ButtonColors,
    state: ButtonState,
    min_size: Vec2,
}

fn render_icon_label_button(
    ui: &mut egui::Ui,
    id_salt: egui::IdSalt,
    icons: ButtonIcons,
    rt: egui::RichText,
    look: IconLabelLook,
) -> egui::Response {
    let IconLabelLook {
        colors,
        state,
        min_size,
    } = look;
    let (leading, trailing) = icons.parts();
    let lead_id = egui::IdSalt::new("lead");
    let trail_id = egui::IdSalt::new("trail");
    let icon_size = IconSize::Inline.square();

    let icons_width = (u8::from(leading.is_some()) + u8::from(trailing.is_some()))
        as f32
        * (icon_size.x + ui.spacing().icon_spacing);
    let wrap = label_wrap(ui, &rt, icons_width);
    ui.push_id(id_salt, |ui| {
        ui.add_enabled_ui(state.is_enabled(), |ui| {
            let btn = match (leading, trailing) {
                (Some(_), Some(_)) => egui::Button::new((
                    Atom::custom(lead_id, icon_size),
                    rt,
                    Atom::custom(trail_id, icon_size),
                )),
                (Some(_), None) => {
                    egui::Button::new((Atom::custom(lead_id, icon_size), rt))
                }
                (None, Some(_)) => {
                    egui::Button::new((rt, Atom::custom(trail_id, icon_size)))
                }
                (None, None) => egui::Button::new(rt),
            }
            .wrap_mode(wrap)
            .fill(colors.fill)
            .stroke(colors.stroke)
            .corner_radius(CornerRadius::same(CONTROL_RADIUS))
            .min_size(min_size);

            let atom_resp = btn.atom_ui(ui);
            if let (Some(icon), Some(r)) = (leading, atom_resp.rect(lead_id)) {
                icon.paint_in(ui.painter(), r, colors.text);
            }
            if let (Some(icon), Some(r)) = (trailing, atom_resp.rect(trail_id)) {
                icon.paint_in(ui.painter(), r, colors.text);
            }
            atom_resp.response
        })
        .inner
    })
    .inner
}

/// Active/selected state for segmented selector pills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillSelection {
    Active,
    Inactive,
}

impl PillSelection {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

impl From<bool> for PillSelection {
    fn from(active: bool) -> Self {
        if active { Self::Active } else { Self::Inactive }
    }
}

/// A rounded tab or filter pill; the chosen one is filled with the soft accent.
pub struct SegmentedPill<'a> {
    label: &'a str,
    selection: PillSelection,
    notice: SectionNotice,
}

impl<'a> SegmentedPill<'a> {
    pub fn new(label: &'a str, selection: PillSelection) -> Self {
        Self {
            label,
            selection,
            notice: SectionNotice::None,
        }
    }

    /// Marks the pill with a small dot when what it opens needs the user.
    pub fn notice(mut self, notice: SectionNotice) -> Self {
        self.notice = notice;
        self
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> egui::Response {
        let active = self.selection.is_active();
        let hovered = !active && was_hovered(ui, ui.next_auto_id());
        let text = egui::RichText::new(self.label)
            .size(TextSize::Label.points())
            .strong()
            .color(if active {
                pal.accent_text
            } else if hovered {
                pal.text_1
            } else {
                pal.text_2
            });
        let fill = if active {
            pal.accent_soft
        } else if hovered {
            pal.glass_hover
        } else {
            Color32::TRANSPARENT
        };
        // A pill keeps its label on one line; a row of pills wraps whole pills instead.
        let btn = egui::Button::new(text)
            .wrap_mode(egui::TextWrapMode::Extend)
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(PILL_RADIUS))
            .min_size(Vec2::new(0.0, CONTROL_HEIGHT));
        // No hover outline: the soft fill above is the hover cue. Set and put back around the
        // one button rather than in a child scope, which a wrapping row cannot wrap.
        let saved = ui.visuals().widgets.clone();
        let widgets = &mut ui.visuals_mut().widgets;
        // The same width in every state (only invisible), so hovering never resizes the pill.
        let invisible =
            Stroke::new(widgets.inactive.bg_stroke.width, Color32::TRANSPARENT);
        widgets.inactive.bg_stroke = invisible;
        widgets.hovered.bg_stroke = invisible;
        widgets.active.bg_stroke = invisible;
        let resp = ui.add(btn);
        ui.visuals_mut().widgets = saved;
        if self.notice == SectionNotice::NeedsAttention {
            let dot = egui::pos2(resp.rect.right() - 6.0, resp.rect.top() + 6.0);
            ui.painter().circle_filled(dot, 3.0, pal.warn_fg);
        }
        resp
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeStyle {
    /// Accent orange.
    Accent,
    /// Subtle glass.
    Subtle,
}

/// Semi-rectangular pill badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Badge<'a> {
    pub text: &'a str,
    pub style: BadgeStyle,
}

impl<'a> Badge<'a> {
    pub fn new(text: &'a str, style: BadgeStyle) -> Self {
        Self { text, style }
    }

    pub fn accent(text: &'a str) -> Self {
        Self::new(text, BadgeStyle::Accent)
    }

    pub fn subtle(text: &'a str) -> Self {
        Self::new(text, BadgeStyle::Subtle)
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> egui::Response {
        let (fill, border, fg) = match self.style {
            BadgeStyle::Accent => {
                (pal.accent_soft, Color32::TRANSPARENT, pal.accent_text)
            }
            BadgeStyle::Subtle => (pal.glass_2, pal.border_glass, pal.text_2),
        };
        paint_tag(
            ui,
            TagLook {
                text: self.text,
                font: TextSize::Caption.font(),
                fill,
                border,
                fg,
            },
        )
    }
}

const TAG_PAD_X: f32 = 8.0;

struct TagLook<'a> {
    text: &'a str,
    font: egui::FontId,
    fill: Color32,
    border: Color32,
    fg: Color32,
}

/// Paints a small bordered tag. It is painted rather than built from a `Frame` + `Label`
/// because a frame inherits the row's `interact_size` and would grow as tall as a button.
fn paint_tag(ui: &mut egui::Ui, look: TagLook<'_>) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(look.text.to_owned(), look.font, look.fg);
    let size = Vec2::new(galley.size().x + 2.0 * TAG_PAD_X, TAG_HEIGHT);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, look.text));
    ui.painter().rect(
        rect,
        CornerRadius::same(PILL_RADIUS),
        look.fill,
        Stroke::new(STROKE_HAIRLINE, look.border),
        egui::StrokeKind::Inside,
    );
    let text_pos = rect.center() - galley.size() * 0.5;
    ui.painter().galley(text_pos, galley, look.fg);
    resp
}

/// What the user did with a [`RemovableChip`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipAction {
    Untouched,
    Removed,
}

/// A tag with a close icon, for values the user can take off again.
pub struct RemovableChip<'a> {
    text: &'a str,
    remove_hint: &'a str,
}

impl<'a> RemovableChip<'a> {
    pub fn new(text: &'a str, remove_hint: &'a str) -> Self {
        Self { text, remove_hint }
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> ChipAction {
        const ICON: f32 = IconSize::Tiny.points();
        const GAP: f32 = 6.0;
        let font = TextSize::Label.font();
        let galley =
            ui.painter()
                .layout_no_wrap(self.text.to_owned(), font, pal.text_1);
        let width = galley.size().x + GAP + ICON + 2.0 * TAG_PAD_X;
        let (rect, resp) = ui.allocate_exact_size(
            Vec2::new(width, ButtonSize::Compact.height()),
            egui::Sense::click(),
        );
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                format!("{}: {}", self.remove_hint, self.text),
            )
        });
        let active = resp.hovered() || resp.has_focus();
        let (border, icon_color) = if active {
            (pal.accent_border, pal.accent_text)
        } else {
            (pal.border_glass, pal.text_3)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(PILL_RADIUS),
            pal.glass_2,
            Stroke::new(STROKE_HAIRLINE, border),
            egui::StrokeKind::Inside,
        );
        let text_pos = egui::pos2(
            rect.left() + TAG_PAD_X,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, pal.text_1);
        let icon_center =
            egui::pos2(rect.right() - TAG_PAD_X - ICON * 0.5, rect.center().y);
        VectorIcon::Close.paint_in(
            ui.painter(),
            egui::Rect::from_center_size(icon_center, Vec2::splat(ICON)),
            icon_color,
        );
        let removed = resp
            .on_hover_text(self.remove_hint)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked();
        if removed {
            ChipAction::Removed
        } else {
            ChipAction::Untouched
        }
    }
}

/// Whether the widget `id` was hovered or focused last frame: immediate-mode widgets
/// paint their fill before they know this frame's pointer state.
pub fn was_hovered(ui: &egui::Ui, id: egui::Id) -> bool {
    ui.ctx()
        .read_response(id)
        .is_some_and(|r| r.hovered() || r.has_focus())
}

/// Single-line text field with its text centred on the same line as buttons and labels.
pub fn text_field(text: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).align(egui::Align2::LEFT_CENTER)
}

/// Gives form controls inside a menu their outline back. A menu draws its entries flat, which
/// makes an unticked checkbox or an empty text field invisible.
pub fn outline_controls_in_menu(ui: &mut egui::Ui, pal: &JizihubPalette) {
    ui.spacing_mut().button_padding = Vec2::new(10.0, 4.0);
    let inactive = &mut ui.visuals_mut().widgets.inactive;
    inactive.bg_stroke = Stroke::new(STROKE_HAIRLINE, pal.border_strong);
    inactive.bg_fill = pal.control_bg;
}

/// Dropdown that shows the same chevron as [`crate::ui::MenuButton`].
pub fn combo_box(id_salt: impl egui::AsIdSalt) -> egui::ComboBox<'static> {
    egui::ComboBox::from_id_salt(id_salt).icon(|ui, rect, visuals, _is_open| {
        VectorIcon::ChevronDown.paint_in(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), IconSize::Inline.square()),
            visuals.fg_stroke.color,
        );
    })
}

/// Severity tinting for compact save-size pills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeSeverity {
    Normal,
    Heavy,
}

impl From<bool> for SizeSeverity {
    fn from(heavy: bool) -> Self {
        if heavy { Self::Heavy } else { Self::Normal }
    }
}

/// Compact pill displaying a byte count; tints amber when [`SizeSeverity::Heavy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizePill {
    pub bytes: u64,
    pub severity: SizeSeverity,
}

impl SizePill {
    pub fn new(bytes: u64, severity: SizeSeverity) -> Self {
        Self { bytes, severity }
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> egui::Response {
        let heavy = matches!(self.severity, SizeSeverity::Heavy);
        let size_color = if heavy { pal.warn_fg } else { pal.text_2 };
        let border = Color32::TRANSPARENT;
        let fill = if heavy {
            tint(pal, pal.warn_fg, Tint::Soft)
        } else {
            pal.glass_2
        };
        paint_tag(
            ui,
            TagLook {
                text: &human_bytes(self.bytes),
                font: TextSize::Caption.font(),
                fill,
                border,
                fg: size_color,
            },
        )
    }
}

/// Renders a slider inside a scope with an explicitly visible track rail even at `0%`.
pub fn add_styled_slider(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    slider: egui::Slider<'_>,
) -> egui::Response {
    ui.scope(|ui| {
        let visuals = ui.visuals_mut();
        visuals.widgets.inactive.bg_fill = pal.slider_rail_bg;
        visuals.selection.bg_fill = tint(pal, pal.accent, Tint::Strong);
        ui.add(slider)
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::tokens::palette;

    #[test]
    fn disabled_primary_buttons_use_readable_neutral_contrast_in_both_themes() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let pal = palette(mode);
            let colors =
                button_colors(&pal, ButtonTone::Primary, ButtonState::Disabled);
            assert_eq!(colors.fill, pal.surface_solid_3);
            assert_eq!(colors.text, pal.text_3);
            assert_ne!(
                colors.text, pal.accent_contrast,
                "disabled primary must not keep dark accent contrast text"
            );
        }
    }

    #[test]
    fn a_pill_keeps_its_label_on_one_line_when_the_row_is_narrow() {
        let pal = palette(ThemeMode::Light);
        let rect = measure(egui::Rect::NOTHING, |ui| {
            ui.set_max_width(60.0);
            SegmentedPill::new("RetroArch & KBM", PillSelection::Inactive)
                .show(ui, &pal)
                .rect
        });
        assert_eq!(rect.height(), CONTROL_HEIGHT);
    }

    #[test]
    fn pill_and_size_builders_render_without_zero_rects() {
        let pal = palette(ThemeMode::Dark);
        let ctx = egui::Context::default();
        let mut pill_rect = egui::Rect::NOTHING;
        let mut size_rect = egui::Rect::NOTHING;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(260.0, 120.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    pill_rect = SegmentedPill::new("Active tab", PillSelection::Active)
                        .show(ui, &pal)
                        .rect;
                    size_rect =
                        SizePill::new(4096, SizeSeverity::Heavy).show(ui, &pal).rect;
                    Badge::accent("NEW").show(ui, &pal);
                });
            });
            out.textures_delta.clear();
        }
        assert!(pill_rect.width() > 40.0);
        assert!(pill_rect.height() >= 24.0);
        assert!(size_rect.width() > 20.0);
    }

    /// Lays `add` out twice in a window and returns what it measured the second time.
    fn measure<T>(initial: T, mut add: impl FnMut(&mut egui::Ui) -> T) -> T {
        let ctx = egui::Context::default();
        crate::ui::apply_jizihub_theme(&ctx, ThemeMode::Dark);
        let mut measured = initial;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(480.0, 200.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| measured = add(ui));
            });
            out.textures_delta.clear();
        }
        measured
    }

    #[test]
    fn a_badge_keeps_its_height_next_to_a_button_and_sits_on_the_same_line() {
        let pal = palette(ThemeMode::Dark);
        let (badge, button) =
            measure((egui::Rect::NOTHING, egui::Rect::NOTHING), |ui| {
                ui.horizontal(|ui| {
                    let badge = Badge::subtle("Steam").show(ui, &pal).rect;
                    (badge, ActionButton::ghost("Open").show(ui, &pal).rect)
                })
                .inner
            });
        assert_eq!(badge.height(), TAG_HEIGHT);
        assert!((badge.center().y - button.center().y).abs() <= 0.5);
    }

    #[test]
    fn buttons_fields_and_dropdowns_share_one_height_and_compact_buttons_are_not_squashed()
     {
        let pal = palette(ThemeMode::Dark);
        let heights = measure([0.0; 4], |ui| {
            let mut name = "Hades".to_string();
            [
                ActionButton::ghost("Open").show(ui, &pal).rect.height(),
                ui.add(text_field(&mut name)).rect.height(),
                combo_box("store")
                    .selected_text("Steam")
                    .show_ui(ui, |_| {})
                    .response
                    .rect
                    .height(),
                ActionButton::ghost("View")
                    .compact()
                    .show(ui, &pal)
                    .rect
                    .height(),
            ]
        });
        assert_eq!(
            heights,
            [CONTROL_HEIGHT, CONTROL_HEIGHT, CONTROL_HEIGHT, 24.0]
        );
    }
}
