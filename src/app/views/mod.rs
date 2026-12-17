//! Desktop workspace views organized by tab and settings category.

pub(super) mod categories;
pub(super) mod editor;
pub(super) mod game_detail;
pub(super) mod games_list;
pub(super) mod games_tab;
pub(super) mod import;
pub(super) mod logs;
pub(super) mod onboarding;
pub(super) mod settings;

use crate::app::draft_text::FieldFocus;
use crate::models::SyncRate;
use eframe::egui;

/// What a text field did in this frame, for [`crate::app::draft_text::DraftText`]: Escape
/// gives the typing up, Enter (in a one-line field) or a click elsewhere hands it in.
pub(super) fn field_focus(ui: &egui::Ui, response: &egui::Response) -> FieldFocus {
    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        FieldFocus::Cancelled
    } else if response.lost_focus() {
        FieldFocus::Left
    } else if response.has_focus() {
        FieldFocus::Typing
    } else {
        FieldFocus::Idle
    }
}

/// How the window words a schedule, the same in a dropdown's list and in its closed state.
fn sync_rate_text(rate: SyncRate) -> String {
    match rate {
        SyncRate::OnStartup => "When SaveVault starts".to_string(),
        SyncRate::Manual => "Only when I click".to_string(),
        SyncRate::EveryMinutes(60) => "Every hour".to_string(),
        SyncRate::EveryMinutes(minutes) => format!("Every {minutes} min"),
    }
}
