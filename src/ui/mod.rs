//! Stateless egui design-system primitives, color tokens, vector icons, and layout helpers.

pub mod chrome;
pub mod controls;
pub mod dialog;
pub mod icons;
pub mod layout;
pub mod section_page;
pub mod text;
pub mod tokens;

pub use chrome::{
    CardHeader, Disclosure, DisclosureState, EmptyState, danger_zone_frame,
};
pub use controls::{
    ActionButton, Badge, BadgeStyle, ButtonColors, ButtonSize, ButtonState, ButtonTone,
    CONTROL_HEIGHT, ChipAction, PillSelection, RemovableChip, SegmentedPill, SizePill,
    SizeSeverity, add_styled_slider, button_colors, combo_box,
    outline_controls_in_menu, text_field,
};
pub use dialog::{Dialog, DialogState};
pub use icons::{
    ButtonIcons, FavoriteState, MenuButton, StarButton, StarShape, VectorIcon,
};
pub use layout::{
    CollapsiblePanelSpec, CollapsiblePanelState, FormGrid, FormRows, HorizontalStrip,
    ListVisibility, PanelWidthMode, ScrollWheelBehavior, SplitHeader, SplitLayout,
    SplitPaneSpec, TrailingActionRow, VerticalScroll, ViewportClass, readable_column,
};
pub use section_page::{SectionItem, SectionNotice, SectionPage};
pub use text::{
    Noun, humanize_commit_subject, plural, relative_time_human,
    relative_time_human_from,
};
pub use tokens::{
    JizihubPalette, UiDensity, apply_jizihub_theme, card_title, glass_frame_1,
    glass_frame_2, glass_frame_3, muted_caption, page_title, paint_ambient_backdrop,
    paint_ambient_backdrop_in, palette, panel_frame, read_desktop_theme, resolve_theme,
    section_title, strip_frame, subcard_frame,
};
