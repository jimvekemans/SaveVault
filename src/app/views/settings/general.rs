//! General settings: theme, UI zoom scale, system startup, categories, and chunking.

use super::SettingsEffects;
use crate::app::{SaveVaultApp, ScalePersistence};
use crate::autostart::{Autostart, MenuEntry};
use crate::models::{Platform, ThemeMode};
use crate::ui::{
    BadgeStyle, CardHeader, FormGrid, JizihubPalette, Noun, PillSelection,
    SegmentedPill, UiDensity, add_styled_slider, panel_frame, plural,
};
use crate::ui::{Gap, Spacing};
use crate::ui::{LabelColumn, ReadableWidth};
use eframe::egui;

impl SaveVaultApp {
    pub(super) fn render_settings_general(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) -> SettingsEffects {
        let mut effects = SettingsEffects::default();
        let density = ui.density();

        self.render_appearance_startup_card(ui, pal, density, &mut effects);
        ui.add_space(density.gap_section);
        self.render_categories_card(ui, pal, density);
        ui.add_space(density.gap_section);
        self.render_large_save_splitting_card(ui, pal, density, &mut effects);
        effects
    }

    fn render_appearance_startup_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        effects: &mut SettingsEffects,
    ) {
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Appearance & startup")
                .subtitle(
                    "Customize how SaveVault looks and whether it starts automatically.",
                )
                .show(ui, pal);

            FormGrid::new("settings_appearance_grid")
                .label_width(LabelColumn::Standard)
                .max_width(ReadableWidth::Standard)
                .show(ui, pal, |rows| {
                    rows.row("Theme", |ui| {
                        self.render_theme_selector(ui, pal, effects);
                    });
                    rows.row("UI scale", |ui| {
                        self.render_ui_scale_slider(ui, pal);
                    });
                });

            ui.gap(Gap::Item);
            if ui
                .checkbox(
                    &mut self.config.run_on_system_startup,
                    "Start SaveVault when I log in (minimized)",
                )
                .changed()
            {
                effects.changed = true;
                effects.toggle_autostart = Some(if self.config.run_on_system_startup {
                    Autostart::Enabled
                } else {
                    Autostart::Disabled
                });
            }
            if Platform::current() == Platform::Linux {
                self.render_app_menu_switch(ui);
            }
        });
    }

    fn render_theme_selector(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        effects: &mut SettingsEffects,
    ) {
        ui.horizontal_wrapped(|ui| {
            for (mode, label) in [
                (None, "System"),
                (Some(ThemeMode::Light), "Light"),
                (Some(ThemeMode::Dark), "Dark"),
            ] {
                let selection = PillSelection::from(self.config.theme_mode == mode);
                if SegmentedPill::new(label, selection)
                    .show(ui, pal)
                    .on_hover_text(
                        "System follows your desktop's light or dark setting",
                    )
                    .clicked()
                {
                    self.config.theme_mode = mode;
                    effects.changed = true;
                }
            }
        });
    }

    fn render_ui_scale_slider(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        ui.horizontal_wrapped(|ui| {
            let slider_w = 190.0_f32.min(ui.available_width().max(120.0));
            ui.spacing_mut().slider_width = slider_w;
            let mut pct = (self.ui_scale_draft * 100.0).round();
            let resp = add_styled_slider(
                ui,
                pal,
                egui::Slider::new(
                    &mut pct,
                    (crate::models::MIN_UI_SCALE * 100.0)
                        ..=(crate::models::MAX_UI_SCALE * 100.0),
                )
                .step_by(5.0)
                .suffix("%")
                .max_decimals(0),
            )
            .on_hover_text(
                "Scales text, buttons, and spacing across the app (75%–200%). Applies when you release the slider. Shortcuts: Ctrl +, Ctrl -, Ctrl 0.",
            );
            let ctx = ui.ctx().clone();
            self.ui_scale_dragging = resp.dragged();
            if resp.changed() {
                self.ui_scale_draft = crate::models::clamp_ui_scale(pct / 100.0);
                if resp.dragged() {
                    self.ui_scale_dirty = true;
                } else {
                    let target = self.ui_scale_draft;
                    self.apply_ui_scale(&ctx, target, ScalePersistence::Save);
                }
            }
            if resp.drag_stopped() {
                let target = self.ui_scale_draft;
                self.apply_ui_scale(&ctx, target, ScalePersistence::Save);
            }
            let is_default = (self.ui_scale_draft
                - crate::models::DEFAULT_UI_SCALE)
                .abs()
                < 0.001;
            if ui
                .add_enabled(!is_default, egui::Button::new("Reset (100%)"))
                .clicked()
            {
                self.apply_ui_scale(
                    &ctx,
                    crate::models::DEFAULT_UI_SCALE,
                    ScalePersistence::Save,
                );
            }
            if self.ui_scale_dragging {
                ui.small(egui::RichText::new("Release to apply").color(pal.text_3));
            }
        });
    }

    fn render_categories_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
    ) {
        let cat_count = self.config.all_categories().len();
        let cat_badge = (cat_count > 0).then(|| plural(cat_count, Noun::CATEGORY));
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut header = CardHeader::new("Categories");
            if let Some(badge) = cat_badge.as_deref() {
                header = header.badge(badge, BadgeStyle::Subtle);
            }
            header.show(ui, pal);
            self.render_categories_panel(ui, pal);
        });
    }

    fn render_large_save_splitting_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        effects: &mut SettingsEffects,
    ) {
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            CardHeader::new("Large save splitting")
                .subtitle(
                    "GitHub rejects single files over 100 MB (and LFS caps files at 2 GB). Splitting breaks huge saves into verified chunks that reassemble automatically on restore.",
                )
                .show(ui, pal);
            if ui
                .checkbox(
                    &mut self.config.split_large_saves,
                    "Split saves that exceed GitHub limits (with user warning)",
                )
                .changed()
            {
                effects.changed = true;
            }
            ui.gap(Gap::Tight);
            FormGrid::new("settings_large_saves_grid")
                .label_width(LabelColumn::Standard)
                .max_width(ReadableWidth::Standard)
                .show(ui, pal, |rows| {
                    rows.row("Warning & split threshold", |ui| {
                        if ui
                            .add(
                                egui::DragValue::new(
                                    &mut self.config.lfs_warning_threshold_mb,
                                )
                                .range(1..=2048)
                                .suffix(" MB"),
                            )
                            .changed()
                        {
                            effects.changed = true;
                        }
                    });
                    rows.row("Chunk size", |ui| {
                        if ui
                            .add(
                                egui::DragValue::new(&mut self.config.chunk_size_mb)
                                    .range(1..=95)
                                    .suffix(" MB"),
                            )
                            .changed()
                        {
                            effects.changed = true;
                        }
                    });
                });
        });
    }

    /// "Show SaveVault in the app menu": adds or removes the menu entry and icons (Linux).
    fn render_app_menu_switch(&mut self, ui: &mut egui::Ui) {
        let mut shown = crate::autostart::app_menu_entry() == MenuEntry::Present;
        let response = ui
            .checkbox(&mut shown, "Show SaveVault in the app menu")
            .on_hover_text(
                "Adds a launcher with the SaveVault icon to your desktop's app menu. Off removes it again.",
            );
        if !response.changed() {
            return;
        }
        let entry = if shown {
            MenuEntry::Present
        } else {
            MenuEntry::Absent
        };
        match crate::autostart::set_app_menu_entry(entry) {
            Ok(path) if shown => self.set_status(format!(
                "Added SaveVault to the app menu ({}).",
                path.display()
            )),
            Ok(_) => self.set_status("Removed SaveVault from the app menu."),
            Err(err) => self.set_error_status(format!(
                "Could not change the app-menu entry: {err:#}"
            )),
        }
    }
}
