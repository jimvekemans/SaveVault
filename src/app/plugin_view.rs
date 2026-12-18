//! Draws a plugin's [`Node`] tree with SaveVault's own widgets and spacing, and collects what
//! the player did with it (`docs/PLUGINS.md`, section 3).

use crate::ui::{
    ActionButton, Badge, ButtonState, FieldWidth, Gap as UiGap, JizihubPalette,
    PillSelection, SPLIT_MIN_WIDTH, SegmentedPill, Spacing, TextLook,
    TextSize as UiTextSize, notice_frame, page_title, panel_frame, subcard_frame,
    text_field,
};
use eframe::egui;
use savevault_plugin_api::{
    ButtonTone, FieldWidth as PluginWidth, Gap, Interaction, Node, Paint, Shape,
    TextSize, Tone,
};

/// Draws `tree` for plugin `plugin` and returns this frame's interactions.
pub(super) fn draw_tree(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    plugin: &str,
    tree: &Node,
) -> Vec<Interaction> {
    let mut out = Vec::new();
    ui.push_id(("plugin", plugin), |ui| draw(ui, pal, tree, &mut out));
    out
}

fn tone(pal: &JizihubPalette, tone: Tone) -> egui::Color32 {
    match tone {
        Tone::Normal => pal.text_1,
        Tone::Muted => pal.text_3,
        Tone::Accent => pal.accent_text,
        Tone::Ok => pal.ok_fg,
        Tone::Warn => pal.warn_fg,
        Tone::Error => pal.error_fg,
    }
}

fn paint(pal: &JizihubPalette, paint: Paint) -> egui::Color32 {
    match paint {
        Paint::Tone(t) => tone(pal, t),
        Paint::Rgba([r, g, b, a]) => egui::Color32::from_rgba_unmultiplied(r, g, b, a),
    }
}

fn size(size: TextSize) -> UiTextSize {
    match size {
        TextSize::Title => UiTextSize::Title,
        TextSize::Section => UiTextSize::Section,
        TextSize::Body => UiTextSize::Body,
        TextSize::Label => UiTextSize::Label,
        TextSize::Caption => UiTextSize::Caption,
    }
}

fn gap(gap: Gap) -> UiGap {
    match gap {
        Gap::Tight => UiGap::Tight,
        Gap::Item => UiGap::Item,
        Gap::Group => UiGap::Group,
        Gap::Section => UiGap::Section,
    }
}

fn children(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    nodes: &[Node],
    out: &mut Vec<Interaction>,
) {
    for (at, node) in nodes.iter().enumerate() {
        ui.push_id(at, |ui| draw(ui, pal, node, out));
    }
}

fn draw(
    ui: &mut egui::Ui,
    pal: &JizihubPalette,
    node: &Node,
    out: &mut Vec<Interaction>,
) {
    let density = ui.density();
    match node {
        Node::Column { children: nodes } => {
            ui.vertical(|ui| children(ui, pal, nodes, out));
        }
        Node::Heading { text } => {
            page_title(ui, pal, text);
        }
        Node::Text {
            text,
            tone: t,
            size: s,
        } => {
            ui.label(
                egui::RichText::new(text)
                    .size(size(*s).points())
                    .color(tone(pal, *t)),
            );
        }
        Node::Mono { text } => {
            ui.label(egui::RichText::new(text).small_mono().color(pal.text_2));
        }
        Node::Badge { text, tone: t } => {
            match t {
                Tone::Normal | Tone::Muted => Badge::subtle(text),
                _ => Badge::accent(text),
            }
            .show(ui, pal);
        }
        Node::Button {
            key,
            text,
            tone: t,
            enabled,
        } => {
            let button = match t {
                ButtonTone::Primary => ActionButton::primary(text),
                ButtonTone::Secondary => ActionButton::secondary(text),
                ButtonTone::Ghost => ActionButton::ghost(text),
                ButtonTone::Danger => ActionButton::danger(text),
            };
            if button
                .state(ButtonState::from(*enabled))
                .show(ui, pal)
                .clicked()
            {
                out.push(Interaction::Clicked { key: key.clone() });
            }
        }
        Node::Checkbox { key, text, value } => {
            let mut value = *value;
            if ui.checkbox(&mut value, text.as_str()).changed() {
                out.push(Interaction::Toggled {
                    key: key.clone(),
                    value,
                });
            }
        }
        Node::Slider {
            key,
            value,
            min,
            max,
            suffix,
        } => {
            let mut value = *value;
            let mut slider = egui::Slider::new(&mut value, *min..=*max);
            if let Some(suffix) = suffix {
                slider = slider.suffix(suffix.as_str());
            }
            if ui.add(slider).changed() {
                out.push(Interaction::Value {
                    key: key.clone(),
                    value,
                });
            }
        }
        Node::TextField {
            key,
            value,
            hint,
            width,
            multiline,
        } => {
            let mut text = value.clone();
            let width = match width {
                PluginWidth::Short => FieldWidth::Short.within(ui),
                PluginWidth::Medium => FieldWidth::Medium.within(ui),
                PluginWidth::Long => FieldWidth::Long.within(ui),
                PluginWidth::Fill => ui.available_width(),
            };
            let edit = if *multiline {
                egui::TextEdit::multiline(&mut text).desired_rows(4)
            } else {
                text_field(&mut text)
            };
            let changed = ui
                .add(
                    edit.id_salt(("field", key.as_str()))
                        .hint_text(hint.as_str())
                        .desired_width(width),
                )
                .changed();
            if changed {
                out.push(Interaction::Text {
                    key: key.clone(),
                    value: text,
                });
            }
        }
        Node::Choice {
            key,
            options,
            selected,
        } => {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = density.gap_tight;
                for (at, option) in options.iter().enumerate() {
                    if SegmentedPill::new(option, PillSelection::from(at == *selected))
                        .show(ui, pal)
                        .clicked()
                        && at != *selected
                    {
                        out.push(Interaction::Chose {
                            key: key.clone(),
                            index: at,
                        });
                    }
                }
            });
        }
        Node::Card { children: nodes } => {
            panel_frame(pal, density).show(ui, |ui| {
                ui.set_width(ui.available_width());
                children(ui, pal, nodes, out);
            });
        }
        Node::Subcard { children: nodes } => {
            subcard_frame(pal, density).show(ui, |ui| {
                ui.set_width(ui.available_width());
                children(ui, pal, nodes, out);
            });
        }
        Node::Notice {
            tone: t,
            children: nodes,
        } => {
            notice_frame(pal, density, tone(pal, *t)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                children(ui, pal, nodes, out);
            });
        }
        Node::Row { children: nodes } => {
            // Drawn straight into the row: a child scope per widget would stop it wrapping.
            ui.horizontal_wrapped(|ui| {
                for node in nodes {
                    draw(ui, pal, node, out);
                }
            });
        }
        Node::Columns { columns } => {
            if ui.available_width() < SPLIT_MIN_WIDTH || columns.len() < 2 {
                for (at, column) in columns.iter().enumerate() {
                    ui.push_id(("column", at), |ui| children(ui, pal, column, out));
                }
            } else {
                ui.columns(columns.len(), |uis| {
                    for (at, (ui, column)) in uis.iter_mut().zip(columns).enumerate() {
                        ui.push_id(("column", at), |ui| children(ui, pal, column, out));
                    }
                });
            }
        }
        Node::Gap { size: g } => ui.gap(gap(*g)),
        Node::Separator => {
            ui.separator();
        }
        Node::Spinner => {
            ui.spinner();
        }
        Node::Canvas {
            key,
            height,
            shapes,
        } => {
            let height = height.clamp(1.0, 4000.0);
            let (rect, response) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), height),
                egui::Sense::click_and_drag(),
            );
            let painter = ui.painter_at(rect);
            let at = |x: f32, y: f32| rect.min + egui::vec2(x, y);
            for shape in shapes {
                match shape {
                    Shape::Rect {
                        x,
                        y,
                        w,
                        h,
                        fill,
                        radius,
                    } => {
                        painter.rect_filled(
                            egui::Rect::from_min_size(at(*x, *y), egui::vec2(*w, *h)),
                            *radius,
                            paint(pal, *fill),
                        );
                    }
                    Shape::Circle { x, y, r, fill } => {
                        painter.circle_filled(at(*x, *y), *r, paint(pal, *fill));
                    }
                    Shape::Line {
                        from,
                        to,
                        width,
                        color,
                    } => {
                        painter.line_segment(
                            [at(from[0], from[1]), at(to[0], to[1])],
                            egui::Stroke::new(*width, paint(pal, *color)),
                        );
                    }
                    Shape::Text {
                        x,
                        y,
                        text,
                        size: s,
                        color,
                    } => {
                        painter.text(
                            at(*x, *y),
                            egui::Align2::LEFT_TOP,
                            text,
                            size(*s).font(),
                            paint(pal, *color),
                        );
                    }
                }
            }
            if let Some(pointer) = response.hover_pos() {
                let local = pointer - rect.min;
                out.push(Interaction::Pointer {
                    key: key.clone(),
                    x: local.x,
                    y: local.y,
                    pressed: response.is_pointer_button_down_on(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ThemeMode;
    use crate::ui::palette;

    /// The rect the drawn tree takes in a window `width` points wide.
    fn drawn_width(width: f32, tree: &Node) -> f32 {
        let pal = palette(ThemeMode::Light);
        let ctx = egui::Context::default();
        let mut used = 0.0;
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 600.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::no_frame().show(ui, |ui| {
                    let response =
                        ui.scope(|ui| draw_tree(ui, &pal, "test", tree)).response;
                    used = response.rect.width();
                });
            });
            out.textures_delta.clear();
        }
        used
    }

    #[test]
    fn a_long_row_of_choices_wraps_inside_the_tab() {
        let options = (0..30).map(|i| format!("Game number {i}")).collect();
        let tree = Node::Column {
            children: vec![Node::Choice {
                key: "game".into(),
                options,
                selected: 0,
            }],
        };
        let used = drawn_width(500.0, &tree);
        assert!(used <= 500.5, "used {used}");
    }

    #[test]
    fn a_row_of_widgets_wraps_inside_the_tab() {
        let tree = Node::Column {
            children: vec![Node::Row {
                children: (0..30)
                    .map(|i| Node::Badge {
                        text: format!("Badge {i}"),
                        tone: Tone::Muted,
                    })
                    .collect(),
            }],
        };
        let used = drawn_width(500.0, &tree);
        assert!(used <= 500.5, "used {used}");
    }
}
