//! Settings workspace with 6-category navigation rail and responsive strip layout.

mod cloud;
mod general;
mod plugins;
mod protection;
mod retroarch;
mod stores;

use crate::app::{SaveVaultApp, SettingsSection, StatusTone};
use crate::autostart::{Autostart, set_system_autostart};
use crate::ui::{JizihubPalette, SectionItem, SectionNotice, SectionPage};
use eframe::egui;

pub(super) struct SettingsStatus {
    pub message: String,
    pub tone: StatusTone,
}

#[derive(Default)]
pub(super) struct SettingsEffects {
    pub changed: bool,
    pub refresh_storage: bool,
    pub refresh_ssh: bool,
    pub toggle_autostart: Option<Autostart>,
    pub pending_status: Option<SettingsStatus>,
}

impl SettingsSection {
    fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Cloud => "Cloud & sync",
            Self::Stores => "Stores & accounts",
            Self::Protection => "Protection & history",
            Self::RetroArch => "RetroArch",
            Self::Plugins => "Plugins",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::General => "Theme, scaling, startup & categories",
            Self::Cloud => "GitHub sync & cloud storage backups",
            Self::Stores => "Install paths, stores & Steam labels",
            Self::Protection => "Auto-snapshots, conflicts & compaction",
            Self::RetroArch => "Launcher command & mouse controls",
            Self::Plugins => "Extra tabs and helpers, and their updates",
        }
    }

    const ALL: [Self; 6] = [
        Self::General,
        Self::Cloud,
        Self::Stores,
        Self::Protection,
        Self::RetroArch,
        Self::Plugins,
    ];
}

impl SaveVaultApp {
    pub(crate) fn render_settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let cloud_alert = self.settings_highlight.is_some() || self.cloud_needs_sign_in;
        let plugin_updates = self.plugin_updates() > 0;
        let items = SettingsSection::ALL.map(|section| SectionItem {
            key: section,
            title: section.title(),
            summary: section.summary(),
            notice: match section {
                SettingsSection::Cloud if cloud_alert => SectionNotice::NeedsAttention,
                SettingsSection::Plugins if plugin_updates => {
                    SectionNotice::NeedsAttention
                }
                _ => SectionNotice::None,
            },
        });
        let mut active = self.settings_section;
        let effects =
            SectionPage::new("Settings", &items, &mut active)
                .show(ui, pal, |ui| self.render_active_settings_section(ui, pal));
        self.settings_section = active;
        self.apply_settings_effects(effects);
    }

    fn render_active_settings_section(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> SettingsEffects {
        match self.settings_section {
            SettingsSection::General => self.render_settings_general(ui, pal),
            SettingsSection::Cloud => self.render_settings_cloud(ui, pal),
            SettingsSection::Stores => self.render_settings_stores(ui, pal),
            SettingsSection::Protection => self.render_settings_protection(ui, pal),
            SettingsSection::RetroArch => self.render_settings_retroarch(ui, pal),
            SettingsSection::Plugins => self.render_settings_plugins(ui, pal),
        }
    }

    fn apply_settings_effects(&mut self, effects: SettingsEffects) {
        if effects.changed {
            self.persist_config();
        }
        if effects.refresh_storage {
            self.request_storage_refresh();
        }
        if effects.refresh_ssh {
            self.refresh_ssh_preview();
        }
        if let Some(autostart) = effects.toggle_autostart {
            match set_system_autostart(autostart) {
                Ok(path) => {
                    let msg = if autostart == Autostart::Enabled {
                        format!("Enabled startup launch entry at {}", path.display())
                    } else {
                        format!("Disabled startup launch entry ({})", path.display())
                    };
                    self.set_status(msg);
                }
                Err(err) => {
                    self.config.run_on_system_startup =
                        autostart == Autostart::Disabled;
                    self.persist_config();
                    self.set_error_status(format!(
                        "Failed to update system startup setting: {err}"
                    ));
                }
            }
        }
        if let Some(status) = effects.pending_status {
            self.set_status_with_tone(status.message, status.tone);
        }
    }
}
