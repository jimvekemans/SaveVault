//! Category creation, renaming, deletion panel, and modal dialog.

use crate::app::{GameFilter, SaveVaultApp};
use crate::ui::{
    ActionButton, Badge, ButtonState, JizihubPalette, Noun, TrailingActionRow,
    VerticalScroll, glass_frame_2, plural,
};
use eframe::egui;

#[derive(Default)]
struct CategoryMutation {
    rename: Option<(String, String)>,
    delete: Option<String>,
}

impl SaveVaultApp {
    pub(crate) fn render_categories_panel(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        ui.label(
            egui::RichText::new(
                "Organize your games into custom categories. Assign categories on any game's Overview tab or filter by them in the Games list.",
            )
            .color(pal.text_2),
        );
        ui.add_space(6.0);
        self.render_add_category_row(ui);
        ui.add_space(6.0);

        let categories = self.config.all_categories();
        if categories.is_empty() {
            ui.small(egui::RichText::new("No categories yet.").color(pal.text_3));
            return;
        }
        let mut mutation = CategoryMutation::default();
        for cat in &categories {
            let count = self
                .config
                .games
                .iter()
                .filter(|g| g.has_category(cat))
                .count();
            self.render_category_item_card(ui, pal, cat, count, &mut mutation);
            ui.add_space(4.0);
        }
        self.apply_category_mutation(mutation);
    }

    fn render_add_category_row(&mut self, ui: &mut egui::Ui) {
        let can_add =
            crate::models::normalize_category_name(&self.new_category_input).is_some();
        let mut add_enter = false;
        let mut add_clicked = false;
        TrailingActionRow::new("categories_add_row")
            .stack_below(320.0)
            .show(
                ui,
                |ui| {
                    let edit_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.new_category_input)
                            .hint_text("e.g. RPG, Co-op, Currently Playing")
                            .desired_width(ui.available_width()),
                    );
                    if edit_resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    {
                        add_enter = true;
                    }
                },
                |ui| {
                    if ui.add_enabled(can_add, egui::Button::new("Add")).clicked() {
                        add_clicked = true;
                    }
                },
            );
        if (add_enter || add_clicked)
            && can_add
            && let Some(added) =
                self.config.add_category(&self.new_category_input.clone())
        {
            self.new_category_input.clear();
            self.persist_config();
            self.set_status(format!("Added category '{added}'."));
        }
    }

    fn render_category_item_card(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        cat: &str,
        count: usize,
        mutation: &mut CategoryMutation,
    ) {
        let is_renaming = self
            .renaming_category
            .as_ref()
            .is_some_and(|(old, _)| crate::models::categories_match(old, cat));
        let is_confirming_delete = self
            .confirm_delete_category
            .as_ref()
            .is_some_and(|target| crate::models::categories_match(target, cat));

        glass_frame_2(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if is_renaming {
                self.render_category_rename_row(ui, pal, &mut mutation.rename);
                return;
            }
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    ui.strong(cat);
                    Badge::subtle(&plural(count, Noun::GAME)).show(ui, pal);
                },
                |ui| {
                    if is_confirming_delete {
                        if ui.small_button("Cancel").clicked() {
                            self.confirm_delete_category = None;
                        }
                        if ui
                            .small_button(
                                egui::RichText::new("Delete?")
                                    .color(pal.error_fg)
                                    .strong(),
                            )
                            .clicked()
                        {
                            mutation.delete = Some(cat.to_string());
                        }
                    } else if ui
                        .small_button(egui::RichText::new("Delete").color(pal.error_fg))
                        .clicked()
                    {
                        if count == 0 {
                            mutation.delete = Some(cat.to_string());
                        } else {
                            self.confirm_delete_category = Some(cat.to_string());
                            self.renaming_category = None;
                        }
                    }
                    if ui.small_button("Rename").clicked() {
                        self.renaming_category =
                            Some((cat.to_string(), cat.to_string()));
                        self.confirm_delete_category = None;
                    }
                },
            );
        });
    }

    fn render_category_rename_row(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        rename_commit: &mut Option<(String, String)>,
    ) {
        let Some((old_name, draft)) = self.renaming_category.as_mut() else {
            return;
        };
        let mut save_enter = false;
        let mut save_clicked = false;
        let mut cancel = false;
        let valid = crate::models::normalize_category_name(draft).is_some();
        TrailingActionRow::new(("rename_cat", old_name.as_str()))
            .stack_below(300.0)
            .show(
                ui,
                |ui| {
                    let edit_resp = ui.add(
                        egui::TextEdit::singleline(draft)
                            .desired_width(ui.available_width()),
                    );
                    if edit_resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    {
                        save_enter = true;
                    }
                },
                |ui| {
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                    if ActionButton::primary("Save")
                        .state(ButtonState::from(valid))
                        .show(ui, pal)
                        .clicked()
                    {
                        save_clicked = true;
                    }
                },
            );
        if (save_enter || save_clicked) && valid {
            *rename_commit = Some((old_name.clone(), draft.clone()));
        } else if cancel {
            self.renaming_category = None;
        }
    }

    fn apply_category_mutation(&mut self, mutation: CategoryMutation) {
        if let Some((old_name, new_name)) = mutation.rename {
            if let Some(final_name) = self.config.rename_category(&old_name, &new_name)
            {
                if matches!(
                    &self.filter,
                    GameFilter::Category(c) if crate::models::categories_match(c, &old_name)
                ) {
                    self.filter = GameFilter::Category(final_name.clone());
                }
                self.persist_config();
                self.set_status(format!(
                    "Renamed category '{old_name}' to '{final_name}'."
                ));
            }
            self.renaming_category = None;
        }
        if let Some(cat_name) = mutation.delete {
            if self.config.delete_category(&cat_name) {
                if matches!(
                    &self.filter,
                    GameFilter::Category(c) if crate::models::categories_match(c, &cat_name)
                ) {
                    self.filter = GameFilter::All;
                }
                self.persist_config();
                self.set_status(format!("Deleted category '{cat_name}'."));
            }
            self.confirm_delete_category = None;
        }
    }

    pub(crate) fn render_categories_modal(
        &mut self,
        ctx: &egui::Context,
        pal: &JizihubPalette,
    ) {
        if !self.manage_categories_open {
            return;
        }
        let mut open = self.manage_categories_open;
        let mut done_clicked = false;
        egui::Window::new("Manage categories")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_max_width(520.0);
                VerticalScroll::new("manage_categories_scroll")
                    .max_height(Some(380.0))
                    .show(ui, |ui| {
                        self.render_categories_panel(ui, pal);
                    });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ActionButton::primary("Done").show(ui, pal).clicked() {
                        done_clicked = true;
                    }
                });
            });
        if !open || done_clicked {
            self.manage_categories_open = false;
            self.renaming_category = None;
            self.confirm_delete_category = None;
        }
    }
}
