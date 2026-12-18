//! Every size the window uses: text, icons, corners, strokes, row heights, and the widths
//! at which a layout folds. Views pick a named size from here instead of writing a number,
//! so the same kind of element looks the same on every page.

use eframe::egui::{self, FontId, TextStyle, Vec2};

/// Text sizes, from the page heading down to captions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSize {
    /// A page's heading: the game's name, "Settings".
    Title,
    /// A card's or section's heading.
    Section,
    /// Running text, buttons and fields.
    Body,
    /// Pills, tabs and chips.
    Label,
    /// Captions, badges and hints.
    Caption,
}

impl TextSize {
    pub const fn points(self) -> f32 {
        match self {
            Self::Title => 20.0,
            Self::Section => 15.5,
            Self::Body => 13.5,
            Self::Label => 12.5,
            Self::Caption => 11.5,
        }
    }

    pub fn font(self) -> FontId {
        FontId::proportional(self.points())
    }
}

/// Size of monospace text everywhere except code blocks: paths, hashes, log lines.
const SMALL_MONO_POINTS: f32 = 11.5;
const SMALL_MONO_STYLE: &str = "SmallMono";
/// Name of the text style that holds section headings.
pub(crate) const SECTION_STYLE: &str = "Heading2";

/// The text styles the theme installs, one per [`TextSize`] plus monospace. Headings use
/// `heading_family` (see [`crate::ui::fonts::heading_family_in`]).
pub(crate) fn text_styles(
    heading_family: &egui::FontFamily,
) -> std::collections::BTreeMap<TextStyle, FontId> {
    let heading = |size: TextSize| FontId::new(size.points(), heading_family.clone());
    [
        (TextStyle::Heading, heading(TextSize::Title)),
        (
            TextStyle::Name(SECTION_STYLE.into()),
            heading(TextSize::Section),
        ),
        (TextStyle::Body, TextSize::Body.font()),
        (TextStyle::Button, TextSize::Body.font()),
        (TextStyle::Small, TextSize::Caption.font()),
        (TextStyle::Monospace, FontId::monospace(12.0)),
        (
            TextStyle::Name(SMALL_MONO_STYLE.into()),
            FontId::monospace(SMALL_MONO_POINTS),
        ),
    ]
    .into()
}

/// Text looks egui's `RichText` cannot combine on its own.
pub trait TextLook {
    /// Small monospace. egui's `.monospace().small()` keeps only the last of the two styles.
    fn small_mono(self) -> Self;
}

impl TextLook for egui::RichText {
    fn small_mono(self) -> Self {
        self.text_style(TextStyle::Name(SMALL_MONO_STYLE.into()))
    }
}

/// Square sizes for painted icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSize {
    /// Inside a chip or next to a legend entry.
    Tiny,
    /// Beside a button's label or in a dropdown.
    Inline,
    /// Alone on a button, or a chevron and star in a list row.
    Button,
    /// In the sidebar and as a page's favourite star.
    Nav,
}

impl IconSize {
    pub const fn points(self) -> f32 {
        match self {
            Self::Tiny => 8.0,
            Self::Inline => 13.0,
            Self::Button => 14.0,
            Self::Nav => 18.0,
        }
    }

    pub fn square(self) -> Vec2 {
        Vec2::splat(self.points())
    }
}

/// Corner radius of cards and notices.
pub const CARD_RADIUS: u8 = 14;
/// Corner radius of nested cards and strips.
pub const SUBCARD_RADIUS: u8 = 10;
/// Corner radius of list rows and navigation rows.
pub const ROW_RADIUS: u8 = 8;
/// Corner radius of buttons, fields and dropdowns.
pub const CONTROL_RADIUS: u8 = 8;
/// Fully rounded ends for pills, tags and chips.
pub const PILL_RADIUS: u8 = 14;
/// Corner radius of dialogs and windows.
pub const DIALOG_RADIUS: u8 = 18;
/// Corner radius of thin bars and swatches.
pub const BAR_RADIUS: u8 = 2;

/// Outlines, separators and borders.
pub const STROKE_HAIRLINE: f32 = 1.0;
/// Painted icons and the foreground of hovered controls.
pub const STROKE_ICON: f32 = 1.5;
/// An outline that must catch the eye: the setting a link pointed to.
pub const STROKE_EMPHASIS: f32 = 2.0;

/// Height shared by buttons, text fields, dropdowns, pills and form labels.
pub const CONTROL_HEIGHT: f32 = 30.0;
/// Height of compact buttons and dense list rows.
pub const DENSE_ROW_HEIGHT: f32 = 24.0;
/// Height of every badge, size pill and tag.
pub const TAG_HEIGHT: f32 = 20.0;
/// Height of one sidebar navigation row.
pub const NAV_ROW_HEIGHT: f32 = 34.0;

/// Height of a row built with [`crate::ui::SplitHeader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowHeight {
    #[default]
    Control,
    Dense,
}

impl RowHeight {
    pub const fn points(self) -> f32 {
        match self {
            Self::Control => CONTROL_HEIGHT,
            Self::Dense => DENSE_ROW_HEIGHT,
        }
    }
}

/// Widths of single-line text fields and dropdowns (never wider than the row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldWidth {
    /// A search box in a toolbar, a short name.
    Short,
    /// A label, a token, a path picked with a button beside it.
    Medium,
    /// A URL or a long path.
    Long,
}

impl FieldWidth {
    pub const fn points(self) -> f32 {
        match self {
            Self::Short => 180.0,
            Self::Medium => 320.0,
            Self::Long => 420.0,
        }
    }

    /// This width, or the row's width when the row is narrower.
    pub fn within(self, ui: &egui::Ui) -> f32 {
        ui.available_width().min(self.points())
    }
}

/// Width of a key binding button in the controls editor: room for "LCtrl+Space".
pub const KEY_BUTTON_WIDTH: f32 = 124.0;

/// Narrowest a dropdown menu or popover opens.
pub const MENU_MIN_WIDTH: f32 = 180.0;

/// Width of the label column of a [`crate::ui::FormGrid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabelColumn {
    /// One-word labels ("Name", "Store").
    Narrow,
    #[default]
    Standard,
}

impl LabelColumn {
    pub const fn points(self) -> f32 {
        match self {
            Self::Narrow => 96.0,
            Self::Standard => 160.0,
        }
    }
}

/// Widest a column of text and fields grows; beyond this, lines get hard to follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadableWidth {
    /// A short form inside a tab.
    Narrow,
    /// Forms and prose.
    #[default]
    Standard,
    /// A whole page of cards.
    Page,
}

impl ReadableWidth {
    pub const fn points(self) -> f32 {
        match self {
            Self::Narrow => 600.0,
            Self::Standard => 760.0,
            Self::Page => 1000.0,
        }
    }
}

/// Below this width a row stacks its parts, or a form puts labels above fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldBelow {
    /// A short field with one small button.
    Narrow,
    /// A field with one or two buttons.
    Standard,
    /// A field with several or long-labelled buttons.
    Wide,
    /// A two-column form, or a heading with actions beside it.
    Form,
}

impl FoldBelow {
    pub const fn points(self) -> f32 {
        match self {
            Self::Narrow => 300.0,
            Self::Standard => 360.0,
            Self::Wide => 440.0,
            Self::Form => 560.0,
        }
    }
}

/// Tallest a scrolling list inside a card grows before it scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollCap {
    /// A handful of rows under a notice.
    Short,
    /// A list in a card or menu.
    Medium,
    /// A list that is most of a dialog.
    Tall,
}

impl ScrollCap {
    pub const fn points(self) -> f32 {
        match self {
            Self::Short => 140.0,
            Self::Medium => 260.0,
            Self::Tall => 380.0,
        }
    }
}

/// Below this window width the sidebar shrinks to icons, and lists and their details share
/// one pane instead of sitting side by side.
pub const SPLIT_MIN_WIDTH: f32 = 760.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_sizes_step_down_from_title_to_caption() {
        let sizes = [
            TextSize::Title,
            TextSize::Section,
            TextSize::Body,
            TextSize::Label,
            TextSize::Caption,
        ]
        .map(TextSize::points);
        assert!(sizes.windows(2).all(|pair| pair[0] > pair[1]), "{sizes:?}");
    }

    #[test]
    fn small_mono_text_is_both_small_and_monospace() {
        let ctx = egui::Context::default();
        ctx.all_styles_mut(|style| {
            style.text_styles = text_styles(&egui::FontFamily::Proportional);
        });
        let style = ctx.global_style();
        let job = egui::WidgetText::from(egui::RichText::new("2c1d13c").small_mono())
            .into_layout_job(&style, egui::FontSelection::Default, egui::Align::LEFT);
        let font = &job.sections[0].format.font_id;
        assert_eq!(font.family, egui::FontFamily::Monospace);
        assert_eq!(font.size, SMALL_MONO_POINTS);
    }

    #[test]
    fn rows_fold_before_forms_do() {
        assert!(FoldBelow::Narrow.points() < FoldBelow::Standard.points());
        assert!(FoldBelow::Wide.points() < FoldBelow::Form.points());
    }
}
