//! Stateless egui design-system primitives, color tokens, vector icons, and layout helpers.

pub mod chrome;
pub mod controls;
pub mod dialog;
pub mod fonts;
pub mod icons;
pub mod layout;
pub mod nav;
pub mod section_page;
pub mod sizes;
pub mod text;
pub mod tokens;

pub use chrome::{
    CardHeader, Disclosure, DisclosureState, EmptyState, danger_zone_frame,
};
pub use controls::{
    ActionButton, Badge, BadgeStyle, ButtonColors, ButtonSize, ButtonState, ButtonTone,
    ButtonWidth, CONTROL_HEIGHT, ChipAction, PillSelection, RemovableChip,
    SegmentedPill, SizePill, SizeSeverity, add_styled_slider, button_colors, combo_box,
    outline_controls_in_menu, text_field, was_hovered,
};
pub use dialog::{Dialog, DialogState};
pub use fonts::{FontWeight, heading_family_in, heading_font, install_fonts};
pub use icons::{
    ButtonIcons, FavoriteState, MenuButton, StarButton, StarShape, VectorIcon,
};
pub use layout::{
    CollapsiblePanelSpec, CollapsiblePanelState, DividerChange, FoldingRow, FormGrid,
    FormRows, HorizontalStrip, LineFit, ListVisibility, PanelWidthMode,
    ScrollWheelBehavior, SplitDivider, SplitHeader, SplitLayout, SplitPaneSpec,
    TrailingActionRow, VerticalScroll, ViewportClass, readable_column,
};
pub use nav::{NavForm, NavItem};
pub use section_page::{SectionItem, SectionNotice, SectionPage};
pub use sizes::{
    BAR_RADIUS, CARD_RADIUS, CONTROL_RADIUS, DENSE_ROW_HEIGHT, DIALOG_RADIUS,
    FieldWidth, FoldBelow, IconSize, KEY_BUTTON_WIDTH, LabelColumn, MENU_MIN_WIDTH,
    NAV_ROW_HEIGHT, PILL_RADIUS, ROW_RADIUS, ReadableWidth, RowHeight, SPLIT_MIN_WIDTH,
    STROKE_EMPHASIS, STROKE_HAIRLINE, STROKE_ICON, SUBCARD_RADIUS, ScrollCap,
    TAG_HEIGHT, TextLook, TextSize,
};
pub use text::{
    Noun, humanize_commit_subject, plural, relative_time_human,
    relative_time_human_from,
};
pub use tokens::{
    BarLook, CardFrame, Gap, Inset, JizihubPalette, RowLook, Spacing, Tint, UiDensity,
    apply_jizihub_theme, card_title, elevated_notice_frame, glass_frame_1,
    glass_frame_2, glass_frame_3, muted_caption, notice_frame, page_title,
    paint_ambient_backdrop, paint_ambient_backdrop_in, paint_bar, palette, panel_frame,
    read_desktop_theme, resolve_theme, row_frame, section_title, soft_shadow,
    strip_frame, subcard_frame, tint,
};
