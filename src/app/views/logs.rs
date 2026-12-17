//! Activity & Logs viewer with level filters, search input, and clipboard export.

use crate::app::{SaveVaultApp, open_folder};
use crate::models::{LogEntry, LogLevel};
use crate::ui::{
    ActionButton, Badge, EmptyState, JizihubPalette, Noun, PillSelection,
    ScrollWheelBehavior, SegmentedPill, SplitHeader, TrailingActionRow, UiDensity,
    VerticalScroll, ViewportClass, card_title, panel_frame, plural, strip_frame,
    text_field,
};
use eframe::egui;

#[derive(Default)]
struct LogsToolbarActions {
    copy_filtered: bool,
    clear_logs: bool,
    open_log_file: bool,
}

impl SaveVaultApp {
    pub(crate) fn render_logs_tab(&mut self, ui: &mut egui::Ui, pal: &JizihubPalette) {
        let density = UiDensity::from_width(ui.available_width());
        let compact = matches!(density.viewport, ViewportClass::Compact);
        let log_path_text = format!("Log file: {}", self.log_file_path.display());

        let actions = self.render_logs_toolbar(ui, pal, compact, &log_path_text);
        ui.add_space(density.section_gap);

        let filtered = self.filter_log_entries();
        if actions.open_log_file {
            open_folder(&self.log_file_path);
        }
        if actions.copy_filtered {
            self.copy_logs_to_clipboard(ui, &filtered);
        }
        if actions.clear_logs {
            self.logs.clear();
            self.push_log(LogLevel::Info, "logs", "Cleared in-app log view.");
            return;
        }

        self.render_logs_list_panel(ui, pal, density, &filtered);
    }

    fn render_logs_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        compact: bool,
        log_path_text: &str,
    ) -> LogsToolbarActions {
        let mut actions = LogsToolbarActions::default();
        strip_frame(pal).show(ui, |ui| {
            ui.set_width(ui.available_width());
            SplitHeader::new("logs_header_bar")
                .row_height(28.0)
                .stack_below(520.0)
                .wheel(ScrollWheelBehavior::VerticalParent)
                .show(
                    ui,
                    |ui| self.render_logs_level_pills(ui, pal, compact),
                    |ui| {
                        if ui
                            .button(if compact { "Open" } else { "Open log file" })
                            .on_hover_text(log_path_text)
                            .clicked()
                        {
                            actions.open_log_file = true;
                        }
                        if ui.button("Clear").clicked() {
                            actions.clear_logs = true;
                        }
                        let copy_label = if compact { "Copy" } else { "Copy shown" };
                        if ActionButton::secondary(copy_label).show(ui, pal).clicked() {
                            actions.copy_filtered = true;
                        }
                    },
                );

            ui.add_space(4.0);
            self.render_logs_search_bar(ui, pal, compact, log_path_text);
        });
        actions
    }

    fn render_logs_level_pills(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        compact: bool,
    ) {
        if !compact {
            card_title(ui, pal, "Activity");
            Badge::subtle(&plural(self.logs.len(), Noun::ENTRY)).show(ui, pal);
            ui.separator();
        }
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            ui.spacing_mut().button_padding = egui::vec2(7.0, 4.0);
            for (lvl_opt, label) in [
                (None, "All"),
                (Some(LogLevel::Info), "Info"),
                (Some(LogLevel::Success), "OK"),
                (Some(LogLevel::Warning), "Warnings"),
                (Some(LogLevel::Error), "Errors"),
            ] {
                let selection = PillSelection::from(self.log_filter_level == lvl_opt);
                if SegmentedPill::new(label, selection).show(ui, pal).clicked() {
                    self.log_filter_level = lvl_opt;
                }
            }
        });
    }

    fn render_logs_search_bar(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        compact: bool,
        log_path_text: &str,
    ) {
        if compact {
            let mut reset_search = false;
            let has_search = !self.log_search.trim().is_empty();
            let logs_len = self.logs.len();
            TrailingActionRow::new("logs_search_compact_row")
                .stack_below(200.0)
                .show(
                    ui,
                    |ui| {
                        ui.add(
                            text_field(&mut self.log_search)
                                .hint_text("Search message, source, or level...")
                                .desired_width(ui.available_width()),
                        );
                    },
                    |ui| {
                        if has_search
                            && ActionButton::ghost("Reset")
                                .compact()
                                .show(ui, pal)
                                .clicked()
                        {
                            reset_search = true;
                        }
                        Badge::subtle(&plural(logs_len, Noun::ENTRY)).show(ui, pal);
                    },
                );
            if reset_search {
                self.log_search.clear();
            }
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Filter").color(pal.text_2));
                let search_w = 340.0_f32.min(ui.available_width().max(160.0));
                ui.add(
                    text_field(&mut self.log_search)
                        .hint_text("Search message, source, or level...")
                        .desired_width(search_w),
                );
                if !self.log_search.trim().is_empty()
                    && ActionButton::ghost("Reset")
                        .compact()
                        .show(ui, pal)
                        .clicked()
                {
                    self.log_search.clear();
                }
                ui.label(
                    egui::RichText::new(log_path_text)
                        .monospace()
                        .small()
                        .color(pal.text_3),
                );
            });
        }
    }

    fn filter_log_entries(&self) -> Vec<LogEntry> {
        let search_lower = self.log_search.trim().to_lowercase();
        self.logs
            .iter()
            .filter(|entry| {
                if let Some(lvl) = self.log_filter_level
                    && entry.level != lvl
                {
                    return false;
                }
                search_lower.is_empty()
                    || entry.message.to_lowercase().contains(&search_lower)
                    || entry.source.to_lowercase().contains(&search_lower)
                    || entry.level.label().to_lowercase().contains(&search_lower)
            })
            .cloned()
            .collect()
    }

    fn copy_logs_to_clipboard(&mut self, ui: &egui::Ui, filtered: &[LogEntry]) {
        let joined = filtered
            .iter()
            .map(|e| {
                format!(
                    "[{}] [{}] [{}] {}",
                    e.timestamp,
                    e.level.label(),
                    e.source,
                    e.message
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        ui.ctx().copy_text(joined);
        let log_noun = Noun::new("filtered log entry", "filtered log entries");
        self.set_status(format!(
            "Copied {} to clipboard.",
            plural(filtered.len(), log_noun)
        ));
    }

    fn render_logs_list_panel(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
        filtered: &[LogEntry],
    ) {
        panel_frame(pal, density).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let avail_h = ui.available_height().max(220.0);
            ui.set_min_height(avail_h);
            VerticalScroll::new("logs_table_scroll")
                .max_height(Some(avail_h))
                .show(ui, |ui| {
                    if filtered.is_empty() {
                        EmptyState::new("No matching log entries")
                            .description(
                                "Try clearing the level filter or search query.",
                            )
                            .show(ui, pal, |ui| {
                                if (self.log_filter_level.is_some()
                                    || !self.log_search.trim().is_empty())
                                    && ui.button("Show all logs").clicked()
                                {
                                    self.log_filter_level = None;
                                    self.log_search.clear();
                                }
                            });
                        return;
                    }

                    let row_compact = matches!(
                        ViewportClass::from_width(ui.available_width()),
                        ViewportClass::Compact
                    );
                    for (idx, entry) in filtered.iter().enumerate() {
                        render_log_entry_row(ui, pal, idx, entry, row_compact);
                    }
                });
        });
    }
}

fn render_log_entry_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    idx: usize,
    entry: &LogEntry,
    row_compact: bool,
) {
    let lvl_color = match entry.level {
        LogLevel::Error => pal.error_fg,
        LogLevel::Warning => pal.warn_fg,
        LogLevel::Success => pal.ok_fg,
        LogLevel::Info => pal.text_2,
    };
    let bg = if idx % 2 == 1 {
        pal.glass_2
    } else {
        egui::Color32::TRANSPARENT
    };
    egui::Frame::new()
        .fill(bg)
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if row_compact {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(&entry.timestamp)
                            .monospace()
                            .small()
                            .color(pal.text_3),
                    );
                    ui.label(
                        egui::RichText::new(format!("{:5}", entry.level.label()))
                            .monospace()
                            .small()
                            .strong()
                            .color(lvl_color),
                    );
                    ui.label(
                        egui::RichText::new(&entry.source)
                            .monospace()
                            .small()
                            .color(pal.text_3),
                    );
                });
                ui.label(
                    egui::RichText::new(&entry.message)
                        .monospace()
                        .small()
                        .color(pal.text_1),
                );
            } else {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(68.0, 18.0),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.label(
                                egui::RichText::new(&entry.timestamp)
                                    .monospace()
                                    .small()
                                    .color(pal.text_3),
                            );
                        },
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(52.0, 18.0),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{:5}",
                                    entry.level.label()
                                ))
                                .monospace()
                                .small()
                                .strong()
                                .color(lvl_color),
                            );
                        },
                    );
                    ui.allocate_ui_with_layout(
                        egui::vec2(84.0, 18.0),
                        egui::Layout::left_to_right(egui::Align::Min),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&entry.source)
                                        .monospace()
                                        .small()
                                        .color(pal.text_3),
                                )
                                .truncate(),
                            );
                        },
                    );
                    ui.label(
                        egui::RichText::new(&entry.message)
                            .monospace()
                            .small()
                            .color(pal.text_1),
                    );
                });
            }
        });
}
