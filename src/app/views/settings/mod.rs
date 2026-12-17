//! Settings workspace with 5-category navigation rail and responsive strip layout.

mod cloud;
mod general;
mod protection;
mod retroarch;
mod stores;

use crate::app::{SaveVaultApp, SettingsSection, StatusTone};
use crate::autostart::{Autostart, set_system_autostart};
use crate::ui::{
    JizihubPalette, PillSelection, SegmentedPill, UiDensity, VerticalScroll,
    ViewportClass, card_title, panel_frame, readable_column, strip_frame,
};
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
            Self::Cloud => "Cloud & Sync",
            Self::Stores => "Stores & Accounts",
            Self::Protection => "Protection & History",
            Self::RetroArch => "RetroArch & KBM",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::General => "Theme, scaling, startup & categories",
            Self::Cloud => "GitHub / remote backup & sign-in",
            Self::Stores => "Install paths, stores & Steam labels",
            Self::Protection => "Auto-snapshots, conflicts & compaction",
            Self::RetroArch => "Launcher command & default KBM template",
        }
    }

    const ALL: [Self; 5] = [
        Self::General,
        Self::Cloud,
        Self::Stores,
        Self::Protection,
        Self::RetroArch,
    ];
}

impl SaveVaultApp {
    pub(crate) fn render_settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let density = UiDensity::from_width(ui.available_width());
        let effects = if density.viewport == ViewportClass::Compact {
            self.render_settings_strip(ui, pal);
            ui.add_space(density.section_gap);
            VerticalScroll::new("settings_workspace_scroll").show(ui, |ui| {
                readable_column(ui, 780.0, |ui| {
                    self.render_active_settings_section(ui, pal)
                })
            })
        } else {
            let panel_h = ui.available_height().max(320.0);
            readable_column(ui, 1000.0, |ui| {
                let rail_w = 198.0;
                let gap = ui.spacing().item_spacing.x;
                let work_w = (ui.available_width() - rail_w - gap).max(200.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(rail_w, panel_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            self.render_settings_rail(ui, pal, density);
                        },
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(work_w, panel_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            VerticalScroll::new("settings_workspace_scroll")
                                .show(ui, |ui| {
                                    self.render_active_settings_section(ui, pal)
                                })
                        },
                    )
                    .inner
                })
                .inner
            })
        };

        self.apply_settings_effects(effects);
    }

    fn render_settings_rail(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
    ) {
        let cloud_alert = self.settings_highlight.is_some() || self.cloud_needs_sign_in;
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_title(ui, pal, "Settings");
            ui.add_space(6.0);
            for sec in SettingsSection::ALL {
                let selected = self.settings_section == sec;
                let warn_border =
                    sec == SettingsSection::Cloud && cloud_alert && !selected;
                let frame = settings_rail_item_frame(pal, selected, warn_border);
                let resp = frame
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(egui::RichText::new(sec.title()).strong().color(
                            if selected {
                                pal.accent_text
                            } else {
                                pal.text_1
                            },
                        ));
                        ui.small(egui::RichText::new(sec.summary()).color(pal.text_3));
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    self.settings_section = sec;
                }
                ui.add_space(3.0);
            }
        });
    }

    fn render_settings_strip(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        strip_frame(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                for sec in SettingsSection::ALL {
                    let selection = PillSelection::from(self.settings_section == sec);
                    if SegmentedPill::new(sec.title(), selection)
                        .show(ui, pal)
                        .clicked()
                    {
                        self.settings_section = sec;
                    }
                }
            });
        });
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

fn settings_rail_item_frame(
    pal: &JizihubPalette,
    selected: bool,
    warn_border: bool,
) -> egui::Frame {
    egui::Frame::new()
        .fill(if selected {
            pal.accent_soft
        } else {
            egui::Color32::TRANSPARENT
        })
        .stroke(egui::Stroke::new(
            1.0,
            if selected {
                pal.accent_border
            } else if warn_border {
                pal.warn_fg
            } else {
                egui::Color32::TRANSPARENT
            },
        ))
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(8, 6))
}
