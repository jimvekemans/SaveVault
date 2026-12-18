//! Settings › Plugins: every plugin on offer or installed, what it may do, and its own
//! Install / Update / Uninstall (`docs/PLUGINS.md`).

use super::SettingsEffects;
use crate::app::SaveVaultApp;
use crate::app::plugins_ui::{OfferLook, describe_permissions};
use crate::ui::{
    ActionButton, Badge, JizihubPalette, card_title, muted_caption, panel_frame,
    relative_time_human,
};
use crate::ui::{Gap, IconSize, Spacing, VectorIcon};
use eframe::egui;

impl SaveVaultApp {
    pub(super) fn render_settings_plugins(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> SettingsEffects {
        self.plugins_page_opened();
        let density = ui.density();
        muted_caption(
            ui,
            pal,
            "Plugins add a tab or a helper to SaveVault. Each one comes from SaveVault's own signed plugin list and is updated on its own, never without your click. A plugin's tab runs in a sandbox: it can only do what its card says.",
        );
        ui.gap(Gap::Tight);
        let mut check = false;
        ui.horizontal_wrapped(|ui| {
            if self.plugin_index_fetching() {
                ui.spinner();
                muted_caption(ui, pal, "Looking for plugins and updates...");
            } else {
                check = ActionButton::ghost("Check for updates")
                    .compact()
                    .show(ui, pal)
                    .clicked();
                if let Some(at) = self.plugin_index_checked_at()
                    && let Ok(since) = at.duration_since(std::time::UNIX_EPOCH)
                {
                    let when = relative_time_human(since.as_secs() as i64);
                    muted_caption(ui, pal, &format!("Last checked {when}"));
                }
            }
        });
        if check {
            self.fetch_plugin_index();
        }
        if let Some(problem) = self.plugin_index_problem() {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(problem).small().color(pal.warn_fg),
                )
                .wrap(),
            );
        }
        let ids = self.plugin_ids();
        if ids.is_empty() && !self.plugin_index_fetching() {
            ui.gap(Gap::Group);
            muted_caption(ui, pal, "No plugins are available yet.");
        }
        for id in ids {
            let Some(manifest) = self.plugin_manifest(&id) else {
                continue;
            };
            ui.gap(Gap::Group);
            panel_frame(pal, density).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let size = egui::Vec2::splat(IconSize::Button.points());
                    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                    VectorIcon::Plug.paint_in(ui.painter(), rect, pal.accent_text);
                    card_title(ui, pal, &manifest.name);
                    Badge::subtle(&manifest.version).show(ui, pal);
                    if let Some(tab) = &manifest.tab {
                        Badge::subtle(&format!("Tab: {}", tab.label)).show(ui, pal);
                    }
                });
                ui.label(egui::RichText::new(&manifest.summary).color(pal.text_2));
                ui.gap(Gap::Tight);
                for line in describe_permissions(&manifest) {
                    ui.label(
                        egui::RichText::new(format!("•  {line}"))
                            .small()
                            .color(pal.text_2),
                    );
                }
                ui.gap(Gap::Tight);
                self.render_plugin_offer(ui, pal, &id, OfferLook::Card);
            });
        }
        SettingsEffects::default()
    }
}
