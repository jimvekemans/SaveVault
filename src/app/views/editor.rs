//! Save File Viewer & Editor with adaptive file list drawer and text/hex/strings inspection.

use crate::app::{BinaryViewMode, EditorMessage, SaveVaultApp, StatusTone};
use crate::save_editor::{
    EditBackup, FoundString, LoadedSaveFile, SaveFileFormat, TextEncoding,
    format_json_content, validate_save_content,
};
use crate::ui::CardFrame;
use crate::ui::SPLIT_MIN_WIDTH;
use crate::ui::TextLook;
use crate::ui::page_title;
use crate::ui::{
    ActionButton, Badge, BadgeStyle, CollapsiblePanelSpec, DividerChange, EmptyState,
    HorizontalStrip, JizihubPalette, ListVisibility, Noun, PillSelection,
    ScrollWheelBehavior, SegmentedPill, SplitDivider, SplitHeader, SplitLayout,
    SplitPaneSpec, UiDensity, VectorIcon, VerticalScroll, ViewportClass, card_title,
    combo_box, panel_frame, plural, text_field,
};
use crate::ui::{FoldBelow, RowHeight};
use crate::ui::{Gap, Spacing};
use crate::ui::{RowLook, row_frame};
use eframe::egui;
use std::path::{Path, PathBuf};

const EDITOR_SIDE_BY_SIDE_MIN_WIDTH: f32 = SPLIT_MIN_WIDTH;
const EDITOR_COLLAPSE_SPEC: CollapsiblePanelSpec = CollapsiblePanelSpec {
    compact_below: EDITOR_SIDE_BY_SIDE_MIN_WIDTH,
};
const EDITOR_SPLIT_SPEC: SplitPaneSpec = SplitPaneSpec {
    side_by_side_min: EDITOR_SIDE_BY_SIDE_MIN_WIDTH,
    detail_min: 380.0,
    ..SplitPaneSpec::WORKSPACE
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorAction {
    None,
    Save,
    Reload,
    FormatJson,
    Validate,
    BrowseFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnFileSelect {
    CollapseDrawer,
    KeepOpen,
}

struct FilesPanelOptions<'a> {
    width: f32,
    height: f32,
    selected_game_dir: Option<&'a Path>,
    on_select: OnFileSelect,
}

struct DetailPaneSize {
    width: f32,
    height: f32,
}

impl SaveVaultApp {
    pub(crate) fn render_save_editor_tab(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
    ) {
        let mut open_path: Option<PathBuf> = None;
        let density = ui.density();
        let browse_file_clicked = self.render_editor_toolbar(ui, pal, density);

        if browse_file_clicked {
            self.browse_editor_file(&mut open_path);
        }
        if let Some(path) = open_path.take() {
            self.open_file_in_editor(&path);
        }

        ui.add_space(density.gap_section);
        let selected_game_dir = self
            .selected_game_id
            .as_ref()
            .and_then(|id| self.config.games.iter().find(|g| g.id == id))
            .map(|g| g.save_dir.clone());
        let avail = ui.available_size();
        let gap = ui.spacing().item_spacing.x;
        let panel_h = avail.y.max(260.0);
        EDITOR_COLLAPSE_SPEC.sync(avail.x, &mut self.editor_panel);

        let action = match EDITOR_SPLIT_SPEC
            .chosen_list_width(self.config.layout.editor_files_width)
            .compute(
                avail.x,
                gap,
                ListVisibility::from(self.editor_panel.is_open),
            ) {
            SplitLayout::DetailOnly { detail_w } => self.render_editor_detail_panel(
                ui,
                pal,
                DetailPaneSize {
                    width: detail_w,
                    height: panel_h,
                },
            ),
            SplitLayout::ListOnly { list_w } => {
                if let Some(path) = self.render_editor_files_panel(
                    ui,
                    pal,
                    FilesPanelOptions {
                        width: list_w,
                        height: panel_h,
                        selected_game_dir: selected_game_dir.as_deref(),
                        on_select: OnFileSelect::CollapseDrawer,
                    },
                ) {
                    self.open_file_in_editor(&path);
                }
                EditorAction::None
            }
            SplitLayout::SideBySide { list_w, detail_w } => {
                let mut inner_action = EditorAction::None;
                let mut divider = DividerChange::None;
                ui.horizontal_top(|ui| {
                    // The divider takes the place of the gap between the two panes; each pane
                    // keeps the usual spacing inside.
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let picked = ui
                        .scope(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            self.render_editor_files_panel(
                                ui,
                                pal,
                                FilesPanelOptions {
                                    width: list_w,
                                    height: panel_h,
                                    selected_game_dir: selected_game_dir.as_deref(),
                                    on_select: OnFileSelect::KeepOpen,
                                },
                            )
                        })
                        .inner;
                    if let Some(path) = picked {
                        open_path = Some(path);
                    }
                    if let Some(path) = open_path.take() {
                        self.open_file_in_editor(&path);
                    }
                    divider = SplitDivider::new(
                        "editor_files_divider",
                        &mut self.config.layout.editor_files_width,
                    )
                    .show(
                        ui,
                        pal,
                        list_w,
                        egui::vec2(gap, panel_h),
                    );
                    inner_action = ui
                        .scope(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            self.render_editor_detail_panel(
                                ui,
                                pal,
                                DetailPaneSize {
                                    width: detail_w,
                                    height: panel_h,
                                },
                            )
                        })
                        .inner;
                });
                if divider == DividerChange::Settled {
                    self.persist_config();
                }
                inner_action
            }
        };

        self.apply_editor_action(action, selected_game_dir.as_deref());
    }

    fn render_editor_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        density: UiDensity,
    ) -> bool {
        let compact = matches!(density.viewport, ViewportClass::Compact);
        let subtitle = "Look inside a game's save files. Text saves can be edited, with a backup kept next to them; other saves open read-only.";
        let mut browse_clicked = false;
        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            page_title(ui, pal, "Save editor");
            if !compact {
                ui.label(egui::RichText::new(subtitle).color(pal.text_2));
            }
            ui.gap(Gap::Item);

            let has_game_dir = self
                .selected_game_id
                .as_ref()
                .and_then(|id| self.config.games.iter().find(|g| g.id == id))
                .is_some();
            let mut game_changed = false;
            let mut refresh_files_clicked = false;

            SplitHeader::new("editor_toolbar")
                .row_height(RowHeight::Control)
                .stack_below(FoldBelow::Form)
                .wheel(ScrollWheelBehavior::VerticalParent)
                .show(
                    ui,
                    |ui| {
                        ui.label(egui::RichText::new("Game").color(pal.text_2))
                            .on_hover_text(subtitle);
                        self.render_editor_game_combo(ui, compact, &mut game_changed);
                    },
                    |ui| {
                        let browse_label = if compact {
                            "Browse..."
                        } else {
                            "Browse file..."
                        };
                        if ActionButton::secondary(browse_label)
                            .show(ui, pal)
                            .clicked()
                        {
                            browse_clicked = true;
                        }
                        if has_game_dir && ui.button("Refresh").clicked() {
                            refresh_files_clicked = true;
                        }
                    },
                );

            if game_changed || refresh_files_clicked {
                self.refresh_selected_game_files();
            }
        });
        browse_clicked
    }

    fn render_editor_game_combo(
        &mut self,
        ui: &mut egui::Ui,
        compact: bool,
        game_changed: &mut bool,
    ) {
        let current_game_label = self
            .selected_game_id
            .as_ref()
            .and_then(|id| self.config.games.iter().find(|g| g.id == id))
            .map(|g| format!("[{}] {}", g.provider.display_name(), g.name))
            .unwrap_or_else(|| "Select a game...".to_string());

        combo_box("editor_game_selector")
            .width(if compact { 200.0 } else { 240.0 })
            .selected_text(current_game_label)
            .show_ui(ui, |ui| {
                for game in &self.config.games {
                    let label =
                        format!("[{}] {}", game.provider.display_name(), game.name);
                    if ui
                        .selectable_value(
                            &mut self.selected_game_id,
                            Some(game.id.clone()),
                            label,
                        )
                        .changed()
                    {
                        *game_changed = true;
                    }
                }
            });
    }

    fn browse_editor_file(&self, open_path: &mut Option<PathBuf>) {
        let mut dialog = rfd::FileDialog::new();
        if let Some(id) = &self.selected_game_id
            && let Some(g) = self.config.games.iter().find(|g| g.id == id)
            && g.save_dir.exists()
        {
            dialog = dialog.set_directory(&g.save_dir);
        }
        if let Some(file) = dialog.pick_file() {
            *open_path = Some(file);
        }
    }

    fn apply_editor_action(
        &mut self,
        action: EditorAction,
        selected_game_dir: Option<&Path>,
    ) {
        if action == EditorAction::BrowseFile {
            let mut dialog = rfd::FileDialog::new();
            if let Some(dir) = selected_game_dir
                && dir.exists()
            {
                dialog = dialog.set_directory(dir);
            }
            if let Some(file) = dialog.pick_file() {
                self.open_file_in_editor(&file);
            }
            return;
        }
        let Some(loaded) = self.save_editor.loaded.clone() else {
            return;
        };
        match action {
            EditorAction::None | EditorAction::BrowseFile => {}
            EditorAction::FormatJson => self.handle_editor_format_json(),
            EditorAction::Validate => self.handle_editor_validate(&loaded),
            EditorAction::Save => self.handle_editor_save(&loaded),
            EditorAction::Reload => self.open_file_in_editor(&loaded.path),
        }
    }

    fn handle_editor_format_json(&mut self) {
        match format_json_content(&self.save_editor.edit_buffer) {
            Ok(pretty) => {
                self.save_editor.edit_buffer = pretty;
                self.save_editor.dirty = true;
                self.set_editor_message("Formatted JSON content.", StatusTone::Normal);
            }
            Err(err) => {
                self.set_editor_message(
                    format!("JSON format error: {err}"),
                    StatusTone::Error,
                );
            }
        }
    }

    fn handle_editor_validate(&mut self, loaded: &LoadedSaveFile) {
        match validate_save_content(loaded.format, &self.save_editor.edit_buffer) {
            Ok(()) => self
                .set_editor_message("Validation passed cleanly.", StatusTone::Normal),
            Err(err) => self.set_editor_message(
                format!("Validation failed: {err}"),
                StatusTone::Error,
            ),
        }
    }

    fn handle_editor_save(&mut self, loaded: &LoadedSaveFile) {
        let Some(opened_as) = loaded.disk_hash.clone() else {
            self.set_editor_message(
                "This file cannot be saved from the editor.",
                StatusTone::Error,
            );
            return;
        };
        let backup = if self.save_editor.create_backup_on_save {
            EditBackup::Create
        } else {
            EditBackup::Skip
        };
        // Written in a job: it waits for the job lock, takes the safety zip and checks the
        // file is still what was opened. The text stays here until it is saved.
        self.start_editor_save(crate::app::EditorSave {
            path: loaded.path.clone(),
            format: loaded.format,
            content: self.save_editor.edit_buffer.clone(),
            opened_as,
            backup,
        });
    }

    pub(in crate::app) fn set_editor_message(
        &mut self,
        msg: impl Into<String>,
        tone: StatusTone,
    ) {
        let text = msg.into();
        self.save_editor.last_message = Some(EditorMessage {
            text: text.clone(),
            tone,
        });
        // The editor shows it itself; Activity keeps it.
        self.log_status(text, tone);
    }

    fn render_editor_files_panel(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        opts: FilesPanelOptions<'_>,
    ) -> Option<PathBuf> {
        let mut open_path = None;
        let files_count = self.available_files_cache.len();
        let mut collapse_clicked = false;
        let filter_id = ui.make_persistent_id("editor_files_filter");
        let mut filter_text = ui
            .data_mut(|d| d.get_temp::<String>(filter_id))
            .unwrap_or_default();
        let density = ui.density();
        let inset = density.panel_inset();

        ui.allocate_ui_with_layout(
            egui::vec2(opts.width, opts.height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                panel_frame(pal, density).show(ui, |ui| {
                    ui.set_width((opts.width - inset).max(0.0));
                    ui.set_min_height((opts.height - inset).max(0.0));
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            card_title(ui, pal, "Files");
                            Badge::subtle(&format!("{files_count}")).show(ui, pal);
                        },
                        |ui| {
                            if ActionButton::icon(
                                "editor_collapse_files",
                                VectorIcon::ChevronDoubleLeft,
                            )
                            .show(ui, pal)
                            .on_hover_text("Collapse file list")
                            .clicked()
                            {
                                collapse_clicked = true;
                            }
                        },
                    );
                    ui.gap(Gap::Tight);
                    if ui
                        .add(
                            text_field(&mut filter_text)
                                .hint_text("Filter files...")
                                .desired_width(ui.available_width()),
                        )
                        .changed()
                    {
                        ui.data_mut(|d| d.insert_temp(filter_id, filter_text.clone()));
                    }
                    ui.gap(Gap::Tight);
                    ui.separator();

                    let list_h = ui.available_height().max(120.0);
                    self.render_editor_file_list(
                        ui,
                        pal,
                        list_h,
                        &filter_text,
                        opts.selected_game_dir,
                        &mut open_path,
                    );
                });
            },
        );
        if collapse_clicked
            || (opts.on_select == OnFileSelect::CollapseDrawer && open_path.is_some())
        {
            self.editor_panel.is_open = false;
        }
        open_path
    }

    fn render_editor_file_list(
        &self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        list_h: f32,
        filter_text: &str,
        selected_game_dir: Option<&Path>,
        open_path: &mut Option<PathBuf>,
    ) {
        let needle = filter_text.trim().to_lowercase();
        VerticalScroll::new("editor_files_list_scroll")
            .max_height(Some(list_h))
            .show(ui, |ui| {
                let Some(save_dir) = selected_game_dir else {
                    ui.label(
                        egui::RichText::new(
                            "Select a game above to browse its save files.",
                        )
                        .color(pal.text_3),
                    );
                    return;
                };
                if self.available_files_cache.is_empty() {
                    ui.label(
                        egui::RichText::new("No files found in save folder.")
                            .color(pal.text_3),
                    );
                    return;
                }
                ui.spacing_mut().item_spacing.y = ui.density().gap_tight;
                let mut shown = 0usize;
                for rel in &self.available_files_cache {
                    if !needle.is_empty() && !rel.to_lowercase().contains(&needle) {
                        continue;
                    }
                    shown += 1;
                    let candidate = save_dir.join(rel);
                    let is_cur = self
                        .save_editor
                        .loaded
                        .as_ref()
                        .is_some_and(|f| f.path == candidate);
                    if render_editor_file_row(ui, pal, rel, is_cur).clicked() {
                        *open_path = Some(candidate);
                    }
                }
                if shown == 0 {
                    ui.small(
                        egui::RichText::new("No files match the filter.")
                            .color(pal.text_3),
                    );
                }
            });
    }

    fn render_editor_detail_panel(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        pane: DetailPaneSize,
    ) -> EditorAction {
        let files_count = self.available_files_cache.len();
        let mut action = EditorAction::None;
        let density = ui.density();
        let inset = density.panel_inset();

        ui.allocate_ui_with_layout(
            egui::vec2(pane.width, pane.height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                panel_frame(pal, density).show(ui, |ui| {
                    ui.set_width((pane.width - inset).max(0.0));
                    ui.set_min_height((pane.height - inset).max(0.0));

                    let Some(loaded) = self.save_editor.loaded.clone() else {
                        self.render_editor_empty_detail(
                            ui,
                            pal,
                            files_count,
                            &mut action,
                        );
                        return;
                    };

                    self.render_editor_file_header(ui, pal, files_count, &loaded);
                    ui.gap(Gap::Item);
                    self.render_editor_action_bar(ui, pal, &loaded, &mut action);

                    if let Some(msg) = &self.save_editor.last_message {
                        ui.gap(Gap::Tight);
                        ui.label(egui::RichText::new(&msg.text).small().color(
                            match msg.tone {
                                StatusTone::Error => pal.error_fg,
                                StatusTone::Normal => pal.ok_fg,
                            },
                        ));
                    }

                    ui.gap(Gap::Item);
                    self.render_editor_body(ui, pal, &loaded);
                });
            },
        );

        action
    }

    fn render_editor_empty_detail(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        files_count: usize,
        action: &mut EditorAction,
    ) {
        if !self.editor_panel.is_open
            && ActionButton::secondary(&format!("Files ({files_count})"))
                .id_salt("editor_show_files")
                .leading_icon(VectorIcon::ChevronRight)
                .show(ui, pal)
                .on_hover_text("Show files list")
                .clicked()
        {
            self.editor_panel.is_open = true;
        }
        EmptyState::new("No save file loaded")
            .description("Pick one of this game's files, or browse for another.")
            .show(ui, pal, |ui| {
                if ActionButton::secondary("Browse file...")
                    .show(ui, pal)
                    .clicked()
                {
                    *action = EditorAction::BrowseFile;
                }
            });
    }

    fn render_editor_file_header(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        files_count: usize,
        loaded: &LoadedSaveFile,
    ) {
        ui.horizontal(|ui| {
            if !self.editor_panel.is_open
                && ActionButton::secondary(&format!("Files ({files_count})"))
                    .id_salt("editor_show_files_loaded")
                    .leading_icon(VectorIcon::ChevronRight)
                    .show(ui, pal)
                    .on_hover_text("Show files list")
                    .clicked()
            {
                self.editor_panel.is_open = true;
            }
            let is_dirty = self.save_editor.dirty;
            let byte_noun = Noun::new("byte", "bytes");
            HorizontalStrip::new("editor_file_header", ui.available_width())
                .wheel(ScrollWheelBehavior::VerticalParent)
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(loaded.path.display().to_string())
                            .monospace()
                            .strong()
                            .color(pal.text_1),
                    );
                    Badge::new(
                        loaded.format.display_name(),
                        if loaded.editable {
                            BadgeStyle::Accent
                        } else {
                            BadgeStyle::Subtle
                        },
                    )
                    .show(ui, pal);
                    Badge::subtle(&plural(loaded.size_bytes as usize, byte_noun))
                        .show(ui, pal);
                    if is_dirty {
                        Badge::accent("Unsaved changes").show(ui, pal);
                    }
                });
        });
    }

    fn render_editor_action_bar(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        loaded: &LoadedSaveFile,
        action: &mut EditorAction,
    ) {
        if loaded.editable {
            ui.horizontal_wrapped(|ui| {
                if ActionButton::primary("Save changes")
                    .show(ui, pal)
                    .clicked()
                {
                    *action = EditorAction::Save;
                }
                if loaded.format == SaveFileFormat::Json {
                    if ui.button("Format JSON").clicked() {
                        *action = EditorAction::FormatJson;
                    }
                    if ui.button("Validate JSON").clicked() {
                        *action = EditorAction::Validate;
                    }
                } else if ui.button("Validate").clicked() {
                    *action = EditorAction::Validate;
                }
                if ui.button("Reload from disk").clicked() {
                    *action = EditorAction::Reload;
                }
                ui.checkbox(
                    &mut self.save_editor.create_backup_on_save,
                    "Create .sgm.bak backup before saving",
                );
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Reload from disk").clicked() {
                    *action = EditorAction::Reload;
                }
                if SegmentedPill::new(
                    "Hex + ASCII",
                    PillSelection::from(
                        self.save_editor.binary_view == BinaryViewMode::HexDump,
                    ),
                )
                .show(ui, pal)
                .clicked()
                {
                    self.save_editor.binary_view = BinaryViewMode::HexDump;
                }
                if SegmentedPill::new(
                    &format!("Extracted strings ({})", loaded.extracted_strings.len()),
                    PillSelection::from(
                        self.save_editor.binary_view == BinaryViewMode::Strings,
                    ),
                )
                .show(ui, pal)
                .clicked()
                {
                    self.save_editor.binary_view = BinaryViewMode::Strings;
                }
                ui.small(
                    egui::RichText::new(
                        "Binary save format is read-only to prevent corrupting game checksums or layouts.",
                    )
                    .color(pal.text_3),
                );
            });
        }
    }

    fn render_editor_body(
        &mut self,
        ui: &mut egui::Ui,
        pal: &JizihubPalette,
        loaded: &LoadedSaveFile,
    ) {
        let editor_h = ui.available_height().max(200.0);
        let desired_rows = ((editor_h / 18.0).ceil() as usize).max(24);
        if loaded.editable {
            VerticalScroll::new("save_editor_text_scroll")
                .max_height(Some(editor_h))
                .show(ui, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::multiline(&mut self.save_editor.edit_buffer)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(desired_rows),
                    );
                    if resp.changed() {
                        self.save_editor.dirty = true;
                    }
                });
            return;
        }
        match self.save_editor.binary_view {
            BinaryViewMode::HexDump => {
                let mut hex_copy = loaded.hex_preview.clone();
                VerticalScroll::new("save_editor_hex_scroll")
                    .max_height(Some(editor_h))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut hex_copy)
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(desired_rows),
                        );
                    });
            }
            BinaryViewMode::Strings => {
                ui.horizontal(|ui| {
                    ui.label("Filter strings");
                    ui.add(
                        text_field(&mut self.save_editor.string_filter)
                            .desired_width(ui.available_width()),
                    );
                });
                let needle = self.save_editor.string_filter.trim().to_lowercase();
                VerticalScroll::new("save_editor_strings_scroll")
                    .max_height(Some(ui.available_height().max(160.0)))
                    .show(ui, |ui| {
                        let mut shown = 0usize;
                        for found in &loaded.extracted_strings {
                            if !needle.is_empty()
                                && !found.text.to_lowercase().contains(&needle)
                            {
                                continue;
                            }
                            shown += 1;
                            render_found_string(ui, pal, found);
                        }
                        if shown == 0 {
                            ui.small("No matching text found.");
                        }
                    });
            }
        }
    }
}

fn render_editor_file_row(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    rel: &str,
    is_cur: bool,
) -> egui::Response {
    let kind_tag = file_kind_tag(rel);
    let look = if is_cur {
        RowLook::Selected
    } else {
        RowLook::Resting
    };
    let frame = row_frame(pal, ui.density(), look);
    frame
        .show_card(ui, |ui| {
            egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(rel).small_mono().color(if is_cur {
                                pal.accent_text
                            } else {
                                pal.text_1
                            }),
                        )
                        .truncate()
                        .selectable(false),
                    );
                },
                |ui| {
                    Badge::new(
                        kind_tag,
                        if kind_tag == "TXT" {
                            BadgeStyle::Accent
                        } else {
                            BadgeStyle::Subtle
                        },
                    )
                    .show(ui, pal);
                },
            );
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(rel)
}

fn file_kind_tag(rel: &str) -> &'static str {
    let ext = Path::new(rel)
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some(
            "json" | "ini" | "cfg" | "txt" | "xml" | "yaml" | "yml" | "toml" | "vdf"
            | "reg",
        ) => "TXT",
        _ => "BIN",
    }
}

/// One row of the text found in a binary save: where it is, how it was stored, and the text,
/// wrapped so a long one never widens the page.
fn render_found_string(ui: &mut egui::Ui, pal: &JizihubPalette, found: &FoundString) {
    ui.horizontal_top(|ui| {
        ui.label(
            egui::RichText::new(format!("{:08x}", found.offset))
                .small_mono()
                .color(pal.text_3),
        )
        .on_hover_text(format!("At byte {} in the file", found.offset));
        let stored = match found.encoding {
            TextEncoding::Ascii => "     ",
            TextEncoding::Utf16 => "UTF16",
        };
        ui.label(egui::RichText::new(stored).small_mono().color(pal.text_3))
            .on_hover_text(match found.encoding {
                TextEncoding::Ascii => "Stored one byte per character",
                TextEncoding::Utf16 => "Stored two bytes per character (UTF-16)",
            });
        ui.add(
            egui::Label::new(
                egui::RichText::new(&found.text)
                    .small_mono()
                    .color(pal.text_1),
            )
            .wrap(),
        );
    });
}
