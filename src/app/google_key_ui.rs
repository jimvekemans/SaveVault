//! The player's own Google key in Settings > Cloud: where to make one, and the two fields
//! it is pasted into. Copies of SaveVault built without a key of their own need it to sign
//! in to Google Drive; the others may use it instead of theirs.

use super::SaveVaultApp;
use crate::browser::open_external_url;
use crate::cloud_storage::{
    GoogleKeyProblem, OAuthClient, StorageProviderKind, standardize_google_key,
};
use crate::ui::{
    ActionButton, Disclosure, DisclosureState, FieldWidth, FormGrid, Gap,
    JizihubPalette, LabelColumn, ReadableWidth, Spacing, text_field,
};
use eframe::egui;

/// Where the Google Drive API is turned on for a project.
const DRIVE_API_PAGE: &str =
    "https://console.cloud.google.com/apis/library/drive.googleapis.com";
/// Where OAuth client IDs are made.
const CREDENTIALS_PAGE: &str = "https://console.cloud.google.com/apis/credentials";

/// What the player typed but has not saved yet.
#[derive(Default)]
pub(super) struct GoogleKeyDraft {
    client_id: String,
    client_secret: String,
    problem: Option<GoogleKeyProblem>,
}

/// Whether signing in can happen with what this copy of SaveVault has now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyNeed {
    /// A built-in key or the player's own one is there.
    Ready,
    /// Neither is: the player has to add a key before connecting.
    Missing,
}

enum KeyAction {
    Save,
    Forget,
}

impl SaveVaultApp {
    pub(super) fn google_key_need(&self) -> KeyNeed {
        let built_in = self
            .ctx
            .storage_providers()
            .get(StorageProviderKind::GoogleDrive)
            .is_ok_and(|provider| provider.has_built_in_client());
        let own = self.saved_google_key().is_some();
        if built_in || own {
            KeyNeed::Ready
        } else {
            KeyNeed::Missing
        }
    }

    fn saved_google_key(&self) -> Option<&OAuthClient> {
        self.config
            .cloud_storage
            .google_client
            .as_ref()
            .filter(|client| client.is_complete())
    }

    pub(super) fn render_google_key(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let need = self.google_key_need();
        let title = match (self.saved_google_key(), need) {
            (Some(_), _) => "Your Google key",
            (None, KeyNeed::Missing) => "Add your Google key to connect",
            (None, KeyNeed::Ready) => "Use your own Google key",
        };
        let state = DisclosureState::from(need == KeyNeed::Missing);
        let mut action = None;
        Disclosure::new("google_key", title)
            .default_state(state)
            .show(ui, pal, |ui| {
                action = match self.saved_google_key().cloned() {
                    Some(saved) => render_saved_key(ui, pal, &saved),
                    None => self.render_key_form(ui, pal),
                };
            });
        match action {
            Some(KeyAction::Save) => self.save_google_key(),
            Some(KeyAction::Forget) => self.forget_google_key(),
            None => {}
        }
    }

    fn render_key_form(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> Option<KeyAction> {
        render_key_steps(ui, pal);
        ui.gap(Gap::Item);
        let draft = &mut self.cloud_storage.google_key;
        FormGrid::new("google_key_grid")
            .label_width(LabelColumn::Standard)
            .max_width(ReadableWidth::Standard)
            .show(ui, pal, |rows| {
                rows.row("Client ID", |ui| {
                    ui.add(
                        text_field(&mut draft.client_id)
                            .hint_text("…apps.googleusercontent.com")
                            .desired_width(FieldWidth::Long.within(ui)),
                    );
                });
                rows.row("Client secret", |ui| {
                    ui.add(
                        text_field(&mut draft.client_secret)
                            .password(true)
                            .hint_text("GOCSPX-…")
                            .desired_width(FieldWidth::Long.within(ui)),
                    );
                });
            });
        if let Some(problem) = &draft.problem {
            ui.label(egui::RichText::new(problem.to_string()).color(pal.warn_fg));
        }
        ui.gap(Gap::Tight);
        ActionButton::secondary("Save key")
            .show(ui, pal)
            .on_hover_text("Kept on this PC only, in the private secrets.json file.")
            .clicked()
            .then_some(KeyAction::Save)
    }

    fn save_google_key(&mut self) {
        let draft = &mut self.cloud_storage.google_key;
        match standardize_google_key(&draft.client_id, &draft.client_secret) {
            Ok(key) => {
                *draft = GoogleKeyDraft::default();
                self.config.cloud_storage.google_client = Some(key);
                self.persist_config();
                self.set_status(
                    "Saved your Google key. You can connect Google Drive now.",
                );
            }
            Err(problem) => draft.problem = Some(problem),
        }
    }

    fn forget_google_key(&mut self) {
        self.config.cloud_storage.google_client = None;
        self.persist_config();
        self.set_status(
            "Removed your Google key from this PC. A connected account keeps working.",
        );
    }
}

/// The three steps on Google's side, each with a button to its page.
fn render_key_steps(ui: &mut egui::Ui, pal: &JizihubPalette) {
    let caption = |text: &str| egui::RichText::new(text).color(pal.text_2);
    ui.label(caption(
        "Google gives everyone a free key for their own use. Making one takes a few minutes:",
    ));
    ui.gap(Gap::Tight);
    // Each step's text wraps on its own; its button sits under it, so a long step never
    // leaves the button a sliver of room.
    let step = |ui: &mut egui::Ui, text: &str, page: Option<(&str, &'static str)>| {
        ui.add(egui::Label::new(caption(text)).wrap());
        if let Some((label, address)) = page
            && ActionButton::ghost(label)
                .compact()
                .show(ui, pal)
                .on_hover_text(address)
                .clicked()
        {
            open_external_url(address);
        }
        ui.gap(Gap::Tight);
    };
    step(
        ui,
        "1. Turn on the Google Drive API (Google asks you to make a project first).",
        Some(("Open the Drive API page", DRIVE_API_PAGE)),
    );
    step(
        ui,
        "2. Create an OAuth client ID of the type \"Desktop app\". If Google asks for a consent screen first, choose External, then publish it (\"In production\"): while it is in testing, Google ends the sign-in every 7 days.",
        Some(("Open the credentials page", CREDENTIALS_PAGE)),
    );
    step(
        ui,
        "3. Copy its client ID and client secret into the fields below.",
        None,
    );
}

fn render_saved_key(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    saved: &OAuthClient,
) -> Option<KeyAction> {
    ui.label(
        egui::RichText::new(
            "Signing in to Google Drive uses your own key. A connected account keeps the key it was made with.",
        )
        .color(pal.text_2),
    );
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(&saved.id).small().color(pal.text_3));
        if ActionButton::quiet_danger("Remove key")
            .compact()
            .show(ui, pal)
            .clicked()
        {
            action = Some(KeyAction::Forget);
        }
    });
    action
}
