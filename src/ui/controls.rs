//! Styled action buttons, badges, size pills, segmented pills, and sliders.

use crate::sync_engine::human_bytes;
use crate::ui::icons::{ButtonIcons, VectorIcon};
use crate::ui::tokens::JizihubPalette;
use eframe::egui::{self, Atom, Color32, CornerRadius, Stroke, Vec2};

/// Height shared by buttons, text fields, dropdowns and form labels.
pub const CONTROL_HEIGHT: f32 = 28.0;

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
    /// `28px`, level with text fields and dropdowns.
    #[default]
    Standard,
    /// `22px`, for actions inside a dense list row or next to a heading.
    Compact,
}

impl ButtonSize {
    fn height(self) -> f32 {
        match self {
            Self::Standard => CONTROL_HEIGHT,
            Self::Compact => 22.0,
        }
    }

    fn apply_to(self, ui: &mut egui::Ui) {
        if self == Self::Compact {
            ui.spacing_mut().interact_size.y = self.height();
            ui.spacing_mut().button_padding = Vec2::new(8.0, 2.0);
        }
    }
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
            stroke: Stroke::new(1.0, pal.border_glass),
            text: pal.text_3,
        };
    }
    match tone {
        ButtonTone::Primary => ButtonColors {
            fill: pal.accent,
            stroke: Stroke::new(1.0, pal.accent),
            text: pal.accent_contrast,
        },
        ButtonTone::Secondary => ButtonColors {
            fill: pal.accent_soft,
            stroke: Stroke::new(1.0, pal.accent_border),
            text: pal.accent_text,
        },
        ButtonTone::Ghost => ButtonColors {
            fill: pal.control_bg,
            stroke: Stroke::new(1.0, pal.border_strong),
            text: pal.text_1,
        },
        ButtonTone::Danger => ButtonColors {
            fill: Color32::from_rgba_unmultiplied(
                pal.error_fg.r(),
                pal.error_fg.g(),
                pal.error_fg.b(),
                32,
            ),
            stroke: Stroke::new(1.0, pal.error_fg),
            text: pal.error_fg,
        },
        ButtonTone::QuietDanger => ButtonColors {
            fill: pal.control_bg,
            stroke: Stroke::new(1.0, pal.border_strong),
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
            let btn = egui::Button::new(rt)
                .fill(colors.fill)
                .stroke(colors.stroke)
                .corner_radius(CornerRadius::same(4))
                .min_size(Vec2::new(0.0, height));
            return ui.add_enabled(self.state.is_enabled(), btn);
        };
        let salt = self.id_salt.unwrap_or_else(|| egui::IdSalt::new(text));
        render_icon_label_button(ui, salt, icons, rt, colors, self.state, height)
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
                let btn = egui::Button::new(Atom::custom(icon_id, Vec2::splat(14.0)))
                    .fill(colors.fill)
                    .stroke(colors.stroke)
                    .corner_radius(CornerRadius::same(4))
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

fn render_icon_label_button(
    ui: &mut egui::Ui,
    id_salt: egui::IdSalt,
    icons: ButtonIcons,
    rt: egui::RichText,
    colors: ButtonColors,
    state: ButtonState,
    height: f32,
) -> egui::Response {
    let (leading, trailing) = icons.parts();
    let lead_id = egui::IdSalt::new("lead");
    let trail_id = egui::IdSalt::new("trail");
    let icon_size = Vec2::splat(13.0);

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
            .fill(colors.fill)
            .stroke(colors.stroke)
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(0.0, height));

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

/// Compact segmented selector pill used in nav rails, detail subtabs, and filter strips.
pub struct SegmentedPill<'a> {
    label: &'a str,
    selection: PillSelection,
}

impl<'a> SegmentedPill<'a> {
    pub fn new(label: &'a str, selection: PillSelection) -> Self {
        Self { label, selection }
    }

    pub fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) -> egui::Response {
        let active = self.selection.is_active();
        let text = egui::RichText::new(self.label)
            .size(12.0)
            .strong()
            .color(if active { pal.accent_text } else { pal.text_2 });
        let btn = egui::Button::new(text)
            .fill(if active {
                pal.accent_soft
            } else {
                Color32::TRANSPARENT
            })
            .stroke(Stroke::new(
                1.0,
                if active {
                    pal.accent_border
                } else {
                    pal.border_glass
                },
            ))
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(0.0, 26.0));
        ui.add(btn)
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
            BadgeStyle::Accent => (pal.accent_soft, pal.accent_border, pal.accent_text),
            BadgeStyle::Subtle => (pal.glass_1, pal.border_strong, pal.text_2),
        };
        paint_tag(
            ui,
            TagLook {
                text: self.text,
                font: egui::FontId::proportional(11.0),
                fill,
                border,
                fg,
            },
        )
    }
}

/// Height of every badge, size pill and chip, whatever row it sits in.
const TAG_HEIGHT: f32 = 20.0;
const TAG_PAD_X: f32 = 7.0;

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
        CornerRadius::same(3),
        look.fill,
        Stroke::new(1.0, look.border),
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
        const ICON: f32 = 8.0;
        const GAP: f32 = 6.0;
        let font = egui::FontId::proportional(12.0);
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
            (pal.border_strong, pal.text_3)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(4),
            pal.glass_2,
            Stroke::new(1.0, border),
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

/// Single-line text field with its text centred on the same line as buttons and labels.
pub fn text_field(text: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).align(egui::Align2::LEFT_CENTER)
}

/// Gives form controls inside a menu their outline back. A menu draws its entries flat, which
/// makes an unticked checkbox or an empty text field invisible.
pub fn outline_controls_in_menu(ui: &mut egui::Ui, pal: &JizihubPalette) {
    ui.spacing_mut().button_padding = Vec2::new(10.0, 4.0);
    let inactive = &mut ui.visuals_mut().widgets.inactive;
    inactive.bg_stroke = Stroke::new(1.0, pal.border_strong);
    inactive.bg_fill = pal.surface_solid_2;
}

/// Dropdown that shows the same chevron as [`crate::ui::MenuButton`].
pub fn combo_box(id_salt: impl egui::AsIdSalt) -> egui::ComboBox<'static> {
    egui::ComboBox::from_id_salt(id_salt).icon(|ui, rect, visuals, _is_open| {
        VectorIcon::ChevronDown.paint_in(
            ui.painter(),
            egui::Rect::from_center_size(rect.center(), Vec2::splat(13.0)),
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
        let border = if heavy { pal.warn_fg } else { pal.border_glass };
        paint_tag(
            ui,
            TagLook {
                text: &human_bytes(self.bytes),
                font: egui::FontId::proportional(11.0),
                fill: pal.surface_solid_1,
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
        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(
            pal.accent.r(),
            pal.accent.g(),
            pal.accent.b(),
            165,
        );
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
            [CONTROL_HEIGHT, CONTROL_HEIGHT, CONTROL_HEIGHT, 22.0]
        );
    }
}
