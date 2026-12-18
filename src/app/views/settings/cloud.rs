//! Cloud synchronization repository settings and GitHub SSH/PAT sign-in controls.

use super::{SettingsEffects, SettingsStatus};
use crate::app::cloud_draft::{CloudDraft, CloudFields};
use crate::app::{
    AuthKindChoice, ExternalLink, SaveVaultApp, SettingsHighlight, StatusTone,
    detect_existing_ssh_keys, open_external_url, open_folder, validate_external_url,
};
use crate::auth::{generate_ssh_keypair, public_key_path_for};
use crate::models::{AppConfig, AuthMethod, RemoteMode, Secret};
use crate::ui::CardFrame;
use crate::ui::FieldWidth;
use crate::ui::TextLook;
use crate::ui::{
    ActionButton, Badge, BadgeStyle, ButtonState, CardHeader, Disclosure,
    DisclosureState, FormGrid, JizihubPalette, TrailingActionRow, UiDensity,
    card_title, panel_frame, text_field,
};
use crate::ui::{FoldBelow, LabelColumn, ReadableWidth};
use crate::ui::{Gap, Spacing};
use crate::ui::{STROKE_EMPHASIS, notice_frame};
use eframe::egui;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
enum CloudRepoTarget {
    WebUrl(String),
    LocalPath(PathBuf),
}

impl CloudRepoTarget {
    fn open(&self) {
        match self {
            Self::WebUrl(url) => open_external_url(url),
            Self::LocalPath(path) => open_folder(path),
        }
    }

    fn button_label(&self) -> &'static str {
        match self {
            Self::WebUrl(_) => "Open repository",
            Self::LocalPath(_) => "Open folder",
        }
    }

    fn display_text(&self) -> String {
        match self {
            Self::WebUrl(url) => url.clone(),
            Self::LocalPath(path) => path.display().to_string(),
        }
    }
}

fn strip_git_suffix(s: &str) -> &str {
    let trimmed = s.trim_end_matches('/');
    trimmed
        .strip_suffix(".git")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
}

fn strip_ssh_port(host_port: &str) -> &str {
    if host_port.starts_with('[')
        && let Some((addr, port)) = host_port.rsplit_once("]:")
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return addr;
    }
    if !host_port.starts_with('[')
        && let Some((host, port)) = host_port.split_once(':')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
    {
        return host;
    }
    host_port
}

fn is_windows_drive_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

fn is_local_repo_path(s: &str) -> bool {
    s.starts_with('/')
        || s.starts_with("./")
        || s.starts_with("../")
        || s == "."
        || s == ".."
        || s.starts_with("~/")
        || s == "~"
        || s.starts_with('\\')
        || is_windows_drive_path(s)
        || (!s.contains(':') && Path::new(s).exists())
}

fn parse_remote_to_target(raw: &str) -> Option<CloudRepoTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some((scheme, rest)) = trimmed
        .strip_prefix("https://")
        .map(|r| ("https://", r))
        .or_else(|| trimmed.strip_prefix("http://").map(|r| ("http://", r)))
    {
        let (authority, path_raw) = match rest.split_once('/') {
            Some((auth, path)) => (auth, Some(path)),
            None => (rest, None),
        };
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, h)| h)
            .trim();
        if host.is_empty() {
            return None;
        }
        let url = match path_raw {
            Some(path) => {
                let clean_path = strip_git_suffix(path);
                if clean_path.is_empty() {
                    format!("{scheme}{host}")
                } else {
                    format!("{scheme}{host}/{clean_path}")
                }
            }
            None => format!("{scheme}{host}"),
        };
        validate_external_url(&url).ok()?;
        return Some(CloudRepoTarget::WebUrl(url));
    }

    if let Some(rest) = trimmed.strip_prefix("ssh://") {
        let (authority, path_raw) = rest.split_once('/')?;
        let host_port = authority
            .rsplit_once('@')
            .map_or(authority, |(_, h)| h)
            .trim();
        let host = strip_ssh_port(host_port);
        if host.is_empty() {
            return None;
        }
        let clean_path = strip_git_suffix(path_raw.trim_start_matches('/'));
        if clean_path.is_empty() {
            return None;
        }
        let host_with_brackets = if host.starts_with('[') && !host.ends_with(']') {
            format!("{host}]")
        } else {
            host.to_string()
        };
        let url = format!("https://{host_with_brackets}/{clean_path}");
        validate_external_url(&url).ok()?;
        return Some(CloudRepoTarget::WebUrl(url));
    }

    if let Some(rest) = trimmed.strip_prefix("file://") {
        if rest.is_empty() || rest.chars().any(char::is_control) {
            return None;
        }
        return Some(CloudRepoTarget::LocalPath(PathBuf::from(rest)));
    }

    if !trimmed.contains("://")
        && let Some((user_host, path_raw)) = trimmed.split_once(':')
        && let Some((user, host)) = user_host.split_once('@')
        && !user.is_empty()
        && host.len() > 1
        && !user
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_whitespace())
        && !host
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_whitespace())
    {
        let clean_path = strip_git_suffix(path_raw.trim_start_matches('/'));
        if !clean_path.is_empty() {
            let url = format!("https://{host}/{clean_path}");
            if validate_external_url(&url).is_ok() {
                return Some(CloudRepoTarget::WebUrl(url));
            }
        }
        return None;
    }

    if !trimmed.contains("://") && is_local_repo_path(trimmed) {
        if trimmed.chars().any(char::is_control) {
            return None;
        }
        return Some(CloudRepoTarget::LocalPath(PathBuf::from(trimmed)));
    }

    None
}

fn connected_cloud_repo_target(config: &AppConfig) -> Option<CloudRepoTarget> {
    if config.remote_mode() != RemoteMode::PushAndPull {
        return None;
    }
    if let Some(custom) = config.custom_remote() {
        return parse_remote_to_target(custom);
    }
    let owner = config.auth.github_username().trim();
    if owner.is_empty() {
        return None;
    }
    let raw_repo = config.repo_name.trim();
    let repo = strip_git_suffix(if raw_repo.is_empty() {
        "save_game_manager"
    } else {
        raw_repo
    });
    if repo.is_empty() {
        return None;
    }
    let url = format!("https://github.com/{owner}/{repo}");
    validate_external_url(&url).ok()?;
    Some(CloudRepoTarget::WebUrl(url))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignInFieldHighlight {
    None,
    SectionInset,
    MissingField,
}

impl SignInFieldHighlight {
    fn from_section(section_highlighted: bool, field_missing: bool) -> Self {
        if field_missing {
            Self::MissingField
        } else if section_highlighted {
            Self::SectionInset
        } else {
            Self::None
        }
    }

    fn frame(self, pal: &JizihubPalette, density: UiDensity) -> egui::Frame {
        // The inset keeps unhighlighted fields aligned with the highlighted one.
        let stroke = |color| egui::Stroke::new(STROKE_EMPHASIS, color);
        match self {
            Self::MissingField => {
                notice_frame(pal, density, pal.warn_fg).stroke(stroke(pal.warn_fg))
            }
            Self::SectionInset => {
                notice_frame(pal, density, egui::Color32::TRANSPARENT)
                    .stroke(stroke(egui::Color32::TRANSPARENT))
            }
            Self::None => egui::Frame::NONE,
        }
    }
}

#[derive(Default)]
struct SignInActions {
    generated_ok: Option<String>,
    upload_key_request: Option<(Secret, String)>,
    verify_token_request: Option<Secret>,
    copied_pub_key: bool,
    ensure_repo_clicked: bool,
    pull_remote_clicked: bool,
}

/// The form every sign-in field sits in, lined up with the repository form above it.
fn sign_in_form(id_salt: &str) -> FormGrid<'_> {
    FormGrid::new(id_salt)
        .label_width(LabelColumn::Standard)
        .max_width(ReadableWidth::Standard)
}

/// What the sign-in card draws and fills in.
struct SignInCard<'a> {
    density: UiDensity,
    banner: CloudBannerState,
    fields: &'a mut CloudFields,
    effects: &'a mut SettingsEffects,
    actions: &'a mut SignInActions,
}

impl SignInActions {
    /// True when a button was pressed that starts a job from the cloud settings: what the
    /// player typed is put into the settings first.
    fn starts_a_job(&self) -> bool {
        self.upload_key_request.is_some()
            || self.verify_token_request.is_some()
            || self.ensure_repo_clicked
            || self.pull_remote_clicked
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudBannerState {
    Hidden,
    NeedsCredentials,
    ReadyToConnect,
}

impl SaveVaultApp {
    pub(super) fn render_settings_cloud(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> SettingsEffects {
        let mut effects = SettingsEffects::default();
        let highlight_cloud = self.settings_highlight
            == Some(SettingsHighlight::CloudSignIn)
            || self.cloud_needs_sign_in;
        let needs_credentials = !self.config.remote_configured();
        let banner = match (highlight_cloud, needs_credentials) {
            (false, _) => CloudBannerState::Hidden,
            (true, true) => CloudBannerState::NeedsCredentials,
            (true, false) => CloudBannerState::ReadyToConnect,
        };
        let density = ui.density();

        // The fields edit this draft, not the settings: see [`CloudDraft`].
        let mut draft = self
            .cloud_draft
            .take()
            .unwrap_or_else(|| CloudDraft::start(&self.config));
        self.cloud_draft_shown = true;
        self.render_cloud_repo_card(ui, pal, density, banner, &mut draft, &mut effects);
        ui.add_space(density.gap_section);

        let mut actions = SignInActions::default();
        self.render_github_sign_in_card(
            ui,
            pal,
            SignInCard {
                density,
                banner,
                fields: &mut draft.edited,
                effects: &mut effects,
                actions: &mut actions,
            },
        );
        self.settle_cloud_draft(ui, draft, actions.starts_a_job(), &mut effects);
        self.apply_cloud_sign_in_actions(actions);
        ui.add_space(density.gap_section);
        self.render_cloud_storage_card(ui, pal, density, &mut effects.changed);
        effects
    }

    /// What the player typed goes into the settings once they leave the field (or press a
    /// button that needs it); until then nothing is saved and no git command runs.
    fn settle_cloud_draft(
        &mut self,
        ui: &egui::Ui,
        mut draft: CloudDraft,
        needed_now: bool,
        effects: &mut SettingsEffects,
    ) {
        let typing = ui.ctx().text_edit_focused() && !needed_now;
        if typing {
            effects.changed = false;
            effects.refresh_storage = false;
            effects.refresh_ssh = false;
        } else if draft.has_news() {
            self.commit_cloud_draft(&mut draft, effects);
        }
        self.cloud_draft = (!draft.is_unchanged()).then_some(draft);
    }

    /// Puts the draft's complete values into the settings and says what was refused.
    fn commit_cloud_draft(
        &mut self,
        draft: &mut CloudDraft,
        effects: &mut SettingsEffects,
    ) {
        let committed = draft.commit(&mut self.config);
        effects.changed |= committed.changed;
        effects.refresh_storage |= committed.repository_changed;
        effects.refresh_ssh |= committed.sign_in_changed;
        if committed.repository_changed {
            self.refresh_repo_folder_problem();
        }
        for problem in committed.problems {
            self.set_error_status(problem);
        }
    }

    fn render_cloud_repo_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        banner: CloudBannerState,
        draft: &mut CloudDraft,
        effects: &mut SettingsEffects,
    ) {
        let mut browse_local_repo = false;
        let mut cloud_frame = panel_frame(pal, density);
        if banner != CloudBannerState::Hidden {
            let stroke_color = if banner == CloudBannerState::NeedsCredentials {
                pal.warn_fg
            } else {
                pal.accent
            };
            cloud_frame =
                cloud_frame.stroke(egui::Stroke::new(STROKE_EMPHASIS, stroke_color));
        }

        let active_repo = connected_cloud_repo_target(&self.config);
        let cloud_card_resp = cloud_frame.show_card(ui, |ui| {
            let mut header = CardHeader::new("Cloud copy & repository").subtitle(
                "Snapshots are always saved locally on this PC. Connect GitHub (or any git remote) to sync across computers.",
            );
            match banner {
                CloudBannerState::NeedsCredentials => {
                    header = header.badge("Sign-in needed", BadgeStyle::Accent);
                }
                CloudBannerState::ReadyToConnect => {
                    header = header.badge("Ready to connect", BadgeStyle::Accent);
                }
                CloudBannerState::Hidden => {
                    if active_repo.is_some() {
                        header = header.badge("Connected", BadgeStyle::Accent);
                    }
                }
            }
            header.show(ui, pal);

            render_cloud_sign_in_banner(ui, pal, banner);
            self.render_cloud_sync_toggles(ui, effects);
            ui.gap(Gap::Item);
            self.render_cloud_repo_form(
                ui,
                pal,
                active_repo.as_ref(),
                &mut draft.edited,
                &mut browse_local_repo,
            );
        });

        if self.scroll_to_settings_highlight {
            cloud_card_resp
                .response
                .scroll_to_me(Some(egui::Align::Center));
            self.scroll_to_settings_highlight = false;
        }
        if browse_local_repo && let Some(dir) = rfd::FileDialog::new().pick_folder() {
            // A git project that is not SaveVault's is never taken, so nothing is saved.
            match crate::repo_folder::check_folder(&dir) {
                Ok(_) => draft.edited.local_repo_path = dir,
                Err(refusal) => self.set_error_status(refusal.to_string()),
            }
        }
    }

    fn render_cloud_sync_toggles(
        &mut self,
        ui: &mut egui::Ui,
        effects: &mut SettingsEffects,
    ) {
        if ui
            .checkbox(
                &mut self.config.sync_enabled,
                "Keep a cloud copy (upload snapshots and sync with other PCs)",
            )
            .on_hover_text(
                "Snapshots are always kept on this PC. With this on, they are also uploaded, and saves from your other PCs are brought here.",
            )
            .changed()
        {
            effects.changed = true;
            let message = if self.config.sync_enabled {
                if self.config.remote_configured() {
                    "Cloud sync is on.".to_string()
                } else {
                    "Cloud sync is on. Connect GitHub (or a custom remote) below to start uploading."
                        .to_string()
                }
            } else {
                "Cloud sync is off. Snapshots stay on this PC.".to_string()
            };
            effects.pending_status = Some(SettingsStatus {
                message,
                tone: StatusTone::Normal,
            });
        }
        if ui
            .checkbox(
                &mut self.config.separate_folder_per_provider,
                "Make a separate folder in the repo per provider, per game (e.g. epic_games/metro_exodus and steam/metro_exodus)",
            )
            .changed()
        {
            effects.changed = true;
            effects.refresh_storage = true;
        }
    }

    fn render_cloud_repo_form(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        active_repo: Option<&CloudRepoTarget>,
        fields: &mut CloudFields,
        browse_local_repo: &mut bool,
    ) {
        FormGrid::new("settings_cloud_repo_grid")
            .label_width(LabelColumn::Standard)
            .max_width(ReadableWidth::Standard)
            .show(ui, pal, |rows| {
                if let Some(target) = active_repo {
                    rows.value_row("Connected repository", |ui| {
                        render_connected_repo_row(ui, pal, target);
                    });
                }

                rows.row("GitHub private repository", |ui| {
                    ui.vertical(|ui| {
                        ui.add(
                            text_field(&mut fields.repo_name)
                                .desired_width(FieldWidth::Medium.within(ui)),
                        );
                        ExternalLink {
                            label: "Create a new repository on GitHub (github.com/new)",
                            url: "https://github.com/new",
                        }
                        .show(ui, pal);
                    });
                });

                rows.row("Local repository path", |ui| {
                    ui.vertical(|ui| {
                        TrailingActionRow::new("settings_local_repo_path")
                            .stack_below(FoldBelow::Standard)
                            .show(
                                ui,
                                |ui| {
                                    let mut repo_str =
                                        fields.local_repo_path.display().to_string();
                                    if ui
                                        .add(
                                            text_field(&mut repo_str)
                                                .desired_width(ui.available_width()),
                                        )
                                        .changed()
                                    {
                                        fields.local_repo_path =
                                            PathBuf::from(repo_str);
                                    }
                                },
                                |ui| {
                                    if ui.button("Browse...").clicked() {
                                        *browse_local_repo = true;
                                    }
                                },
                            );
                        if let Some(problem) = &self.repo_folder_problem {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(problem).color(pal.warn_fg),
                                )
                                .wrap(),
                            );
                        }
                    });
                });

                rows.row("Custom remote URL", |ui| {
                    ui.add(
                        text_field(&mut fields.custom_remote_url)
                            .hint_text(
                                "Optional instead of GitHub, e.g. /mnt/nas/saves.git",
                            )
                            .desired_width(FieldWidth::Long.within(ui)),
                    );
                });
            });
    }

    fn render_github_sign_in_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        card: SignInCard<'_>,
    ) {
        let SignInCard {
            density,
            banner,
            fields,
            effects,
            actions,
        } = card;
        let is_busy = self.busy;
        let pub_preview_snapshot = self.ssh_pub_key_preview.clone();
        let detected_keys = detect_existing_ssh_keys();
        let highlight_section = banner != CloudBannerState::Hidden;
        let missing_creds = banner == CloudBannerState::NeedsCredentials;

        panel_frame(pal, density).show_card(ui, |ui| {
            CardHeader::new("GitHub sign-in")
                .subtitle(
                    "Choose SSH keys or a personal access token to push and pull cloud snapshots.",
                )
                .show(ui, pal);

            render_auth_method_selector(&mut fields.auth, ui, effects);
            ui.gap(Gap::Item);
            ui.separator();
            ui.gap(Gap::Item);

            let mut view = AuthMethodFieldsView {
                auth: &mut fields.auth,
                pub_preview: &pub_preview_snapshot,
                detected_keys: &detected_keys,
                busy_state: ButtonState::from(!is_busy),
                highlight_section,
                missing_creds,
                effects,
                actions,
            };
            view.show(ui, pal);

            ui.add_space(density.gap_section);
            self.render_cloud_connect_actions(ui, pal, actions);
        });
    }

    fn render_cloud_connect_actions(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        actions: &mut SignInActions,
    ) {
        let repo_btn_label = if self.config.custom_remote().is_some() {
            "Test connection to the custom remote".to_string()
        } else {
            let name = if self.config.repo_name.is_empty() {
                "save_game_manager"
            } else {
                &self.config.repo_name
            };
            format!("Connect: make sure private repository '{name}' exists")
        };
        ui.horizontal_wrapped(|ui| {
            if ActionButton::primary(&repo_btn_label)
                .state(ButtonState::from(!self.busy))
                .show(ui, pal)
                .clicked()
            {
                actions.ensure_repo_clicked = true;
            }
            if ui
                .add_enabled(
                    !self.busy,
                    egui::Button::new("Check the cloud for games from my other PCs"),
                )
                .clicked()
            {
                actions.pull_remote_clicked = true;
            }
        });
    }

    fn apply_cloud_sign_in_actions(&mut self, actions: SignInActions) {
        if actions.copied_pub_key {
            self.set_status("Copied public SSH key to clipboard.");
        }
        if let Some(res) = actions.generated_ok {
            if let Some(err) = res.strip_prefix("ERR:") {
                self.set_error_status(err.to_string());
            } else {
                self.ssh_pub_key_preview = res;
                self.set_status("Generated new Ed25519 SSH keypair.");
            }
        }
        if let Some((tok, pub_key)) = actions.upload_key_request {
            self.start_upload_ssh_key(tok, pub_key);
        }
        if let Some(tok) = actions.verify_token_request {
            self.start_verify_token(tok);
        }
        if actions.ensure_repo_clicked {
            self.start_ensure_repo();
        }
        if actions.pull_remote_clicked {
            self.start_pull_from_remote();
        }
    }
}

fn render_cloud_sign_in_banner(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    banner: CloudBannerState,
) {
    if banner == CloudBannerState::Hidden {
        return;
    }
    let needs_creds = banner == CloudBannerState::NeedsCredentials;
    let tone = if needs_creds { pal.warn_fg } else { pal.accent };
    notice_frame(pal, ui.density(), tone)
        .show(ui, |ui| {
            let msg = if needs_creds {
                "Your local repository has a cloud remote, but SaveVault has no working sign-in for it. Fill in the highlighted GitHub sign-in fields below (or set a custom remote) to resume cloud sync."
            } else {
                "Sign-in details are filled in. Click Connect below to verify your cloud repository."
            };
            ui.label(egui::RichText::new(msg).color(if needs_creds {
                pal.warn_fg
            } else {
                pal.accent_text
            }));
        });
    ui.gap(Gap::Item);
}

fn render_auth_method_selector(
    auth: &mut AuthMethod,
    ui: &mut egui::Ui,
    effects: &mut SettingsEffects,
) {
    let mut choice = match auth {
        AuthMethod::ExistingSshKey { .. } => AuthKindChoice::ExistingSshKey,
        AuthMethod::NewSshKey { .. } => AuthKindChoice::NewSshKey,
        AuthMethod::PersonalAccessToken { .. } => AuthKindChoice::PersonalAccessToken,
    };
    let prev_choice = choice;

    ui.horizontal_wrapped(|ui| {
        ui.radio_value(
            &mut choice,
            AuthKindChoice::ExistingSshKey,
            "Use existing SSH key",
        );
        ui.radio_value(&mut choice, AuthKindChoice::NewSshKey, "Create new SSH key");
        ui.radio_value(
            &mut choice,
            AuthKindChoice::PersonalAccessToken,
            "Personal access token (PAT)",
        );
    });

    if choice == prev_choice {
        return;
    }
    let ssh_dir = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ssh");
    let existing_user = auth.github_username().to_string();
    let existing_pat = auth.pat_token().map(Secret::new);
    *auth = match choice {
        AuthKindChoice::ExistingSshKey => AuthMethod::ExistingSshKey {
            private_key_path: ssh_dir.join("id_ed25519"),
            public_key_path: Some(ssh_dir.join("id_ed25519.pub")),
            passphrase: Secret::default(),
            github_username: existing_user,
            pat_for_api: existing_pat,
        },
        AuthKindChoice::NewSshKey => {
            let priv_path = ssh_dir.join("save_game_manager_ed25519");
            AuthMethod::NewSshKey {
                public_key_path: public_key_path_for(&priv_path),
                private_key_path: priv_path,
                passphrase: Secret::default(),
                github_username: existing_user,
                pat_for_api: existing_pat,
                key_generated: false,
            }
        }
        AuthKindChoice::PersonalAccessToken => AuthMethod::PersonalAccessToken {
            token: existing_pat.unwrap_or_default(),
            github_username: existing_user,
        },
    };
    effects.changed = true;
    effects.refresh_ssh = true;
}

struct AuthMethodFieldsView<'a> {
    auth: &'a mut AuthMethod,
    pub_preview: &'a str,
    detected_keys: &'a [PathBuf],
    busy_state: ButtonState,
    highlight_section: bool,
    missing_creds: bool,
    effects: &'a mut SettingsEffects,
    actions: &'a mut SignInActions,
}

impl AuthMethodFieldsView<'_> {
    fn show(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let highlight_section = self.highlight_section;
        let missing_creds = self.missing_creds;
        let pub_preview = self.pub_preview;
        let detected_keys = self.detected_keys;
        let busy_state = self.busy_state;

        match self.auth {
            AuthMethod::ExistingSshKey {
                private_key_path,
                public_key_path,
                github_username,
                pat_for_api,
                ..
            } => {
                render_existing_ssh_fields(
                    ui,
                    pal,
                    ExistingSshFields {
                        private_key_path,
                        public_key_path,
                        github_username,
                        pat_for_api,
                        detected_keys,
                        pub_preview,
                        highlight_section,
                        missing_creds,
                        effects: self.effects,
                        actions: self.actions,
                    },
                );
            }
            AuthMethod::NewSshKey {
                private_key_path,
                public_key_path,
                passphrase,
                github_username,
                pat_for_api,
                key_generated,
            } => {
                render_new_ssh_fields(
                    ui,
                    pal,
                    NewSshFields {
                        private_key_path,
                        public_key_path,
                        passphrase,
                        github_username,
                        pat_for_api,
                        key_generated,
                        pub_preview,
                        busy_state,
                        highlight_section,
                        missing_creds,
                        effects: self.effects,
                        actions: self.actions,
                    },
                );
            }
            AuthMethod::PersonalAccessToken {
                token,
                github_username,
            } => {
                render_pat_fields(
                    ui,
                    pal,
                    PatFields {
                        token,
                        github_username,
                        busy_state,
                        highlight_section,
                        missing_creds,
                        effects: self.effects,
                        actions: self.actions,
                    },
                );
            }
        }
    }
}

struct ExistingSshFields<'a> {
    private_key_path: &'a mut PathBuf,
    public_key_path: &'a mut Option<PathBuf>,
    github_username: &'a mut String,
    pat_for_api: &'a mut Option<Secret>,
    detected_keys: &'a [PathBuf],
    pub_preview: &'a str,
    highlight_section: bool,
    missing_creds: bool,
    effects: &'a mut SettingsEffects,
    actions: &'a mut SignInActions,
}

fn render_existing_ssh_fields(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    fields: ExistingSshFields<'_>,
) {
    ui.small(
        egui::RichText::new(
            "Uses your existing local SSH private key over git@github.com:<user>/<repo>.git.",
        )
        .color(pal.text_3),
    );
    GithubUsernameRow {
        github_username: fields.github_username,
        highlight_section: fields.highlight_section,
        missing_creds: fields.missing_creds,
        changed: &mut fields.effects.changed,
    }
    .show(ui, pal);

    let key_missing = fields.missing_creds && !fields.private_key_path.exists();
    let highlight =
        SignInFieldHighlight::from_section(fields.highlight_section, key_missing);
    let mut browse_key = false;
    highlight.frame(pal, ui.density()).show_card(ui, |ui| {
        sign_in_form("existing_ssh_key_form").show(ui, pal, |rows| {
            if !fields.detected_keys.is_empty() {
                // On a row of its own, lined up with the fields below it.
                rows.value_row("Keys on this PC", |ui| {
                    for candidate in fields.detected_keys {
                        let label = candidate
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("key");
                        let selected = *fields.private_key_path == *candidate;
                        if ui
                            .selectable_label(selected, label)
                            .on_hover_text(candidate.display().to_string())
                            .clicked()
                        {
                            *fields.private_key_path = candidate.clone();
                            *fields.public_key_path =
                                Some(public_key_path_for(fields.private_key_path));
                            fields.effects.changed = true;
                            fields.effects.refresh_ssh = true;
                        }
                    }
                });
            }
            rows.row("SSH private key", |ui| {
                TrailingActionRow::new("existing_ssh_key_path")
                    .stack_below(FoldBelow::Standard)
                    .show(
                        ui,
                        |ui| {
                            let mut p = fields.private_key_path.display().to_string();
                            if ui
                                .add(
                                    text_field(&mut p)
                                        .desired_width(ui.available_width()),
                                )
                                .changed()
                            {
                                *fields.private_key_path = PathBuf::from(p);
                                *fields.public_key_path =
                                    Some(public_key_path_for(fields.private_key_path));
                                fields.effects.changed = true;
                                fields.effects.refresh_ssh = true;
                            }
                        },
                        |ui| {
                            if key_missing {
                                Badge::accent("Missing key").show(ui, pal);
                            }
                            if ui.button("Browse...").clicked() {
                                browse_key = true;
                            }
                        },
                    );
            })
        });
    });
    if browse_key && let Some(file) = rfd::FileDialog::new().pick_file() {
        *fields.private_key_path = file;
        *fields.public_key_path = Some(public_key_path_for(fields.private_key_path));
        fields.effects.changed = true;
        fields.effects.refresh_ssh = true;
    }
    SshKeyPreviewRow {
        pub_preview: fields.pub_preview,
        copied_pub_key: &mut fields.actions.copied_pub_key,
    }
    .show(ui, pal);
    ui.gap(Gap::Item);
    Disclosure::new(
        "cloud_optional_pat_disclosure",
        "Optional: personal access token, to create the private repository for you",
    )
    .default_state(DisclosureState::Collapsed)
    .show(ui, pal, |ui| {
        ui.small(
            egui::RichText::new(
                "Only needed if SaveVault should create the private GitHub repository via API; if you created it on github.com/new yourself, leave this blank.",
            )
            .color(pal.text_3),
        );
        let mut pat_buf = fields
            .pat_for_api
            .as_ref()
            .map(|pat| pat.expose().to_string())
            .unwrap_or_default();
        sign_in_form("optional_pat_form").show(ui, pal, |rows| rows.row("Token", |ui| {
            if ui
                .add(
                    text_field(&mut pat_buf)
                        .password(true)
                        .desired_width(FieldWidth::Long.within(ui)),
                )
                .changed()
            {
                *fields.pat_for_api = if pat_buf.is_empty() {
                    None
                } else {
                    Some(Secret::new(pat_buf))
                };
                fields.effects.changed = true;
            }
        }));
    });
}

struct NewSshFields<'a> {
    private_key_path: &'a mut PathBuf,
    public_key_path: &'a mut PathBuf,
    passphrase: &'a mut Secret,
    github_username: &'a mut String,
    pat_for_api: &'a mut Option<Secret>,
    key_generated: &'a mut bool,
    pub_preview: &'a str,
    busy_state: ButtonState,
    highlight_section: bool,
    missing_creds: bool,
    effects: &'a mut SettingsEffects,
    actions: &'a mut SignInActions,
}

fn render_new_ssh_fields(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    fields: NewSshFields<'_>,
) {
    ui.small(
        egui::RichText::new(
            "Generates a dedicated Ed25519 SSH keypair for SaveVault and helps you register it on GitHub.",
        )
        .color(pal.text_3),
    );
    GithubUsernameRow {
        github_username: fields.github_username,
        highlight_section: fields.highlight_section,
        missing_creds: fields.missing_creds,
        changed: &mut fields.effects.changed,
    }
    .show(ui, pal);

    let new_key_missing = fields.missing_creds
        && !(*fields.key_generated && fields.private_key_path.exists());
    let highlight =
        SignInFieldHighlight::from_section(fields.highlight_section, new_key_missing);
    let mut choose_key_loc = false;
    highlight.frame(pal, ui.density()).show_card(ui, |ui| {
        sign_in_form("new_ssh_key_form").show(ui, pal, |rows| {
            rows.row("New key file", |ui| {
                TrailingActionRow::new("new_ssh_key_path")
                    .stack_below(FoldBelow::Standard)
                    .show(
                        ui,
                        |ui| {
                            let mut p = fields.private_key_path.display().to_string();
                            if ui
                                .add(
                                    text_field(&mut p)
                                        .desired_width(ui.available_width()),
                                )
                                .changed()
                            {
                                *fields.private_key_path = PathBuf::from(p);
                                *fields.public_key_path =
                                    public_key_path_for(fields.private_key_path);
                                fields.effects.changed = true;
                                fields.effects.refresh_ssh = true;
                            }
                        },
                        |ui| {
                            if ui.button("Choose location...").clicked() {
                                choose_key_loc = true;
                            }
                        },
                    );
            })
        });

        ui.gap(Gap::Tight);
        sign_in_form("new_ssh_extras_grid").show(ui, pal, |rows| {
            rows.row("Passphrase (optional)", |ui| {
                if ui
                    .add(
                        text_field(fields.passphrase.expose_mut())
                            .password(true)
                            .desired_width(FieldWidth::Medium.within(ui)),
                    )
                    .changed()
                {
                    fields.effects.changed = true;
                }
            });
            rows.row("Token (optional)", |ui| {
                let mut pat_buf = fields
                    .pat_for_api
                    .as_ref()
                    .map(|pat| pat.expose().to_string())
                    .unwrap_or_default();
                if ui
                    .add(
                        text_field(&mut pat_buf)
                            .password(true)
                            .desired_width(FieldWidth::Medium.within(ui)),
                    )
                    .changed()
                {
                    *fields.pat_for_api = if pat_buf.is_empty() {
                        None
                    } else {
                        Some(Secret::new(pat_buf))
                    };
                    fields.effects.changed = true;
                }
            });
        });

        let priv_clone = fields.private_key_path.clone();
        let pass_clone = fields.passphrase.clone();
        let pat_clone = fields.pat_for_api.clone();

        ui.gap(Gap::Item);
        ui.horizontal_wrapped(|ui| {
            if ActionButton::secondary("Generate new SSH key pair")
                .show(ui, pal)
                .clicked()
            {
                match generate_ssh_keypair(&priv_clone, pass_clone.expose()) {
                    Ok(pub_key) => {
                        *fields.key_generated = true;
                        fields.actions.generated_ok = Some(pub_key);
                        fields.effects.changed = true;
                    }
                    Err(err) => {
                        fields.actions.generated_ok = Some(format!("ERR:{err}"));
                    }
                }
            }
            if *fields.key_generated || priv_clone.is_file() {
                Badge::accent("Key ready").show(ui, pal);
            } else if new_key_missing {
                Badge::accent("Key needed").show(ui, pal);
            }
            if let Some(tok) = pat_clone.as_ref().filter(|pat| !pat.is_blank())
                && !fields.pub_preview.is_empty()
                && ui
                    .add_enabled(
                        fields.busy_state.is_enabled(),
                        egui::Button::new("Upload key to GitHub (via PAT)"),
                    )
                    .clicked()
            {
                fields.actions.upload_key_request =
                    Some((tok.clone(), fields.pub_preview.to_string()));
            }
        });
    });
    if choose_key_loc
        && let Some(file) = rfd::FileDialog::new()
            .set_file_name("save_game_manager_ed25519")
            .save_file()
    {
        *fields.private_key_path = file;
        *fields.public_key_path = public_key_path_for(fields.private_key_path);
        fields.effects.changed = true;
        fields.effects.refresh_ssh = true;
    }
    SshKeyPreviewRow {
        pub_preview: fields.pub_preview,
        copied_pub_key: &mut fields.actions.copied_pub_key,
    }
    .show(ui, pal);
}

struct PatFields<'a> {
    token: &'a mut Secret,
    github_username: &'a mut String,
    busy_state: ButtonState,
    highlight_section: bool,
    missing_creds: bool,
    effects: &'a mut SettingsEffects,
    actions: &'a mut SignInActions,
}

fn render_pat_fields(ui: &mut egui::Ui, pal: &JizihubPalette, fields: PatFields<'_>) {
    ui.small(
        egui::RichText::new(
            "Connects over HTTPS using your personal access token (https://github.com/<user>/<repo>.git). No SSH keys are required.",
        )
        .color(pal.text_3),
    );
    ExternalLink {
        label: "Generate a personal access token on GitHub (repo scope)",
        url: "https://github.com/settings/tokens/new",
    }
    .show(ui, pal);
    GithubUsernameRow {
        github_username: fields.github_username,
        highlight_section: fields.highlight_section,
        missing_creds: fields.missing_creds,
        changed: &mut fields.effects.changed,
    }
    .show(ui, pal);

    let pat_missing = fields.missing_creds && fields.token.is_blank();
    let highlight =
        SignInFieldHighlight::from_section(fields.highlight_section, pat_missing);
    highlight.frame(pal, ui.density()).show_card(ui, |ui| {
        let mut verify_clicked = false;
        sign_in_form("pat_token_form").show(ui, pal, |rows| {
            rows.row("Personal access token", |ui| {
                TrailingActionRow::new("pat_token_input_row")
                    .stack_below(FoldBelow::Standard)
                    .show(
                        ui,
                        |ui| {
                            if ui
                                .add(
                                    text_field(fields.token.expose_mut())
                                        .password(true)
                                        .desired_width(ui.available_width()),
                                )
                                .changed()
                            {
                                fields.effects.changed = true;
                            }
                        },
                        |ui| {
                            if pat_missing {
                                Badge::accent("Required").show(ui, pal);
                            }
                            if ActionButton::secondary("Verify token")
                                .state(fields.busy_state)
                                .show(ui, pal)
                                .clicked()
                            {
                                verify_clicked = true;
                            }
                        },
                    );
            })
        });
        if verify_clicked {
            fields.actions.verify_token_request = Some(fields.token.clone());
        }
    });
}

struct GithubUsernameRow<'a> {
    github_username: &'a mut String,
    highlight_section: bool,
    missing_creds: bool,
    changed: &'a mut bool,
}

impl GithubUsernameRow<'_> {
    fn show(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let username_missing =
            self.missing_creds && self.github_username.trim().is_empty();
        let highlight = SignInFieldHighlight::from_section(
            self.highlight_section,
            username_missing,
        );
        highlight.frame(pal, ui.density()).show_card(ui, |ui| {
            sign_in_form("github_username_form").show(ui, pal, |rows| {
                rows.row("GitHub username", |ui| {
                    TrailingActionRow::new("github_username_row")
                        .stack_below(FoldBelow::Standard)
                        .show(
                            ui,
                            |ui| {
                                if ui
                                    .add(
                                        text_field(self.github_username).desired_width(
                                            FieldWidth::Medium.within(ui),
                                        ),
                                    )
                                    .changed()
                                {
                                    *self.changed = true;
                                }
                            },
                            |ui| {
                                if username_missing {
                                    Badge::accent("Required").show(ui, pal);
                                }
                            },
                        );
                })
            });
        });
    }
}

struct SshKeyPreviewRow<'a> {
    pub_preview: &'a str,
    copied_pub_key: &'a mut bool,
}

impl SshKeyPreviewRow<'_> {
    fn show(self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        ui.gap(Gap::Item);
        ui.horizontal_wrapped(|ui| {
            card_title(ui, pal, "Public key");
            ExternalLink {
                label: "Add or manage SSH keys on GitHub",
                url: "https://github.com/settings/keys",
            }
            .show(ui, pal);
        });
        if self.pub_preview.is_empty() {
            ui.small(
                egui::RichText::new(
                    "No matching .pub file found yet at the selected path.",
                )
                .color(pal.text_3),
            );
            return;
        }
        TrailingActionRow::new("ssh_pub_key_preview_row")
            .stack_below(FoldBelow::Wide)
            .show(
                ui,
                |ui| {
                    let mut preview = self.pub_preview.to_string();
                    ui.add(
                        egui::TextEdit::multiline(&mut preview)
                            .desired_rows(2)
                            .desired_width(ui.available_width()),
                    );
                },
                |ui| {
                    if ui.button("Copy public key").clicked() {
                        ui.ctx().copy_text(self.pub_preview.to_string());
                        *self.copied_pub_key = true;
                    }
                },
            );
    }
}

fn render_connected_repo_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    target: &CloudRepoTarget,
) {
    let display = target.display_text();
    let btn_label = target.button_label();
    let hover = match target {
        CloudRepoTarget::WebUrl(url) => format!("Open {url} in your browser"),
        CloudRepoTarget::LocalPath(path) => {
            format!("Open {} in your file manager", path.display())
        }
    };
    TrailingActionRow::new("settings_connected_cloud_repo")
        .stack_below(FoldBelow::Standard)
        .show(
            ui,
            |ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&display).small_mono().color(pal.text_2),
                    )
                    .truncate(),
                )
                .on_hover_text(&display);
            },
            |ui| {
                if ActionButton::secondary(btn_label)
                    .show(ui, pal)
                    .on_hover_text(hover)
                    .clicked()
                {
                    target.open();
                }
            },
        );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::RemoteUrl;

    fn pat_config(user: &str, repo: &str, sync_enabled: bool) -> AppConfig {
        AppConfig {
            sync_enabled,
            repo_name: repo.to_string(),
            auth: AuthMethod::PersonalAccessToken {
                github_username: user.to_string(),
                token: Secret::new("ghp_testtoken123"),
            },
            ..crate::config::default_config()
        }
    }

    #[test]
    fn connected_repo_is_none_when_sync_disabled_or_unconfigured() {
        let disabled = pat_config("alice", "saves", false);
        assert_eq!(connected_cloud_repo_target(&disabled), None);

        let mut unconfigured = AppConfig {
            sync_enabled: true,
            ..crate::config::default_config()
        };
        assert_eq!(connected_cloud_repo_target(&unconfigured), None);

        unconfigured.custom_remote_url = Some(RemoteUrl::new("   "));
        assert_eq!(connected_cloud_repo_target(&unconfigured), None);

        let disabled_custom = AppConfig {
            sync_enabled: false,
            custom_remote_url: Some(RemoteUrl::new(
                "https://github.com/alice/saves.git",
            )),
            ..crate::config::default_config()
        };
        assert_eq!(connected_cloud_repo_target(&disabled_custom), None);
    }

    #[test]
    fn connected_repo_resolves_active_github_ssh_and_pat_configs() {
        let pat = pat_config("alice", "my-saves", true);
        assert_eq!(
            connected_cloud_repo_target(&pat),
            Some(CloudRepoTarget::WebUrl(
                "https://github.com/alice/my-saves".to_string()
            ))
        );

        let blank_repo = pat_config("alice", "   ", true);
        assert_eq!(
            connected_cloud_repo_target(&blank_repo),
            Some(CloudRepoTarget::WebUrl(
                "https://github.com/alice/save_game_manager".to_string()
            ))
        );

        let suffix_repo = pat_config("alice", "saves.git", true);
        assert_eq!(
            connected_cloud_repo_target(&suffix_repo),
            Some(CloudRepoTarget::WebUrl(
                "https://github.com/alice/saves".to_string()
            ))
        );

        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("id_ed25519");
        std::fs::write(&key_path, "dummy-key").unwrap();
        let ssh = AppConfig {
            sync_enabled: true,
            repo_name: "vault".to_string(),
            auth: AuthMethod::ExistingSshKey {
                private_key_path: key_path,
                public_key_path: None,
                passphrase: Secret::default(),
                github_username: "bob".to_string(),
                pat_for_api: None,
            },
            ..crate::config::default_config()
        };
        assert_eq!(
            connected_cloud_repo_target(&ssh),
            Some(CloudRepoTarget::WebUrl(
                "https://github.com/bob/vault".to_string()
            ))
        );
    }

    #[test]
    fn parse_remote_handles_custom_web_ssh_local_and_unsafe_urls() {
        assert_eq!(
            parse_remote_to_target("https://token@github.com/alice/saves.git"),
            Some(CloudRepoTarget::WebUrl(
                "https://github.com/alice/saves".to_string()
            ))
        );
        assert_eq!(
            parse_remote_to_target("https://user:pass@gitlab.com/group/sub/saves.git/"),
            Some(CloudRepoTarget::WebUrl(
                "https://gitlab.com/group/sub/saves".to_string()
            ))
        );
        assert_eq!(
            parse_remote_to_target("git@github.com:alice/saves.git"),
            Some(CloudRepoTarget::WebUrl(
                "https://github.com/alice/saves".to_string()
            ))
        );
        assert_eq!(
            parse_remote_to_target("ssh://git@codeberg.org:22/alice/saves.git"),
            Some(CloudRepoTarget::WebUrl(
                "https://codeberg.org/alice/saves".to_string()
            ))
        );
        assert_eq!(
            parse_remote_to_target("/mnt/nas/saves.git"),
            Some(CloudRepoTarget::LocalPath(PathBuf::from(
                "/mnt/nas/saves.git"
            )))
        );
        assert_eq!(
            parse_remote_to_target("file:///mnt/nas/saves.git"),
            Some(CloudRepoTarget::LocalPath(PathBuf::from(
                "/mnt/nas/saves.git"
            )))
        );
        assert_eq!(parse_remote_to_target("javascript:alert(1)"), None);
        assert_eq!(parse_remote_to_target("https://example.com/a|b"), None);
        assert_eq!(parse_remote_to_target("   "), None);
    }
}
