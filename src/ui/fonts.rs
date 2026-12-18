//! The window's fonts: Nunito for all text, with egui's own fonts behind it for the glyphs
//! Nunito lacks (emoji, CJK).

use crate::ui::sizes::TextSize;
use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::{self, FontData, FontDefinitions, FontFamily, FontId, FontTweak};
use std::sync::Arc;

/// Nunito as a variable font: one file holds every weight.
const NUNITO: &[u8] = include_bytes!("../../assets/fonts/Nunito-wght.ttf");
const HEADING_FAMILY: &str = "Heading";

/// The weights the window draws Nunito at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontWeight {
    /// Running text, buttons, captions: a touch heavier than regular, so small sizes stay
    /// crisp.
    Text,
    /// Page and card headings.
    Heading,
}

impl FontWeight {
    const fn wght(self) -> f32 {
        match self {
            Self::Text => 500.0,
            Self::Heading => 700.0,
        }
    }

    const fn font_name(self) -> &'static str {
        match self {
            Self::Text => "nunito-text",
            Self::Heading => "nunito-heading",
        }
    }
}

/// Left in the context's data by [`install_fonts`], so heading helpers know the heading
/// family exists. egui panics on an unknown named family, and its font list cannot be read
/// before the first frame.
#[derive(Debug, Clone, Copy)]
struct NunitoInstalled;

fn installed_marker() -> egui::Id {
    egui::Id::unique("savevault_nunito_installed")
}

/// Makes Nunito the window's text font. Call once, before the first frame.
pub fn install_fonts(ctx: &egui::Context) {
    ctx.set_fonts(prepare_font_definitions());
    ctx.data_mut(|data| data.insert_temp(installed_marker(), NunitoInstalled));
}

fn prepare_font_definitions() -> FontDefinitions {
    let mut definitions = FontDefinitions::default();
    let fallback = definitions
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for weight in [FontWeight::Text, FontWeight::Heading] {
        definitions
            .font_data
            .insert(weight.font_name().into(), Arc::new(nunito_at(weight)));
    }
    definitions.families.insert(
        FontFamily::Proportional,
        first_then(FontWeight::Text, &fallback),
    );
    definitions
        .families
        .insert(heading_family(), first_then(FontWeight::Heading, &fallback));
    definitions
}

fn nunito_at(weight: FontWeight) -> FontData {
    FontData::from_static(NUNITO).tweak(FontTweak {
        coords: VariationCoords::new([(b"wght", weight.wght())]),
        ..FontTweak::default()
    })
}

fn first_then(weight: FontWeight, fallback: &[String]) -> Vec<String> {
    std::iter::once(weight.font_name().to_owned())
        .chain(fallback.iter().cloned())
        .collect()
}

fn heading_family() -> FontFamily {
    FontFamily::Name(HEADING_FAMILY.into())
}

/// The family headings are drawn in: Nunito Bold once [`install_fonts`] ran, otherwise the
/// regular text family.
pub fn heading_family_in(ctx: &egui::Context) -> FontFamily {
    let installed =
        ctx.data(|data| data.get_temp::<NunitoInstalled>(installed_marker()));
    match installed {
        Some(NunitoInstalled) => heading_family(),
        None => FontFamily::Proportional,
    }
}

/// A heading font of `size` for the window `ctx` draws into.
pub fn heading_font(ctx: &egui::Context, size: TextSize) -> FontId {
    FontId::new(size.points(), heading_family_in(ctx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installing_the_fonts_puts_nunito_first_for_text_and_registers_the_heading_family()
     {
        let definitions = prepare_font_definitions();
        let text = &definitions.families[&FontFamily::Proportional];
        let headings = &definitions.families[&heading_family()];
        assert_eq!(text[0], FontWeight::Text.font_name());
        assert_eq!(headings[0], FontWeight::Heading.font_name());
        assert!(
            text.len() > 1,
            "egui's fonts stay behind Nunito for missing glyphs"
        );
        assert_eq!(
            text[1..],
            headings[1..],
            "both weights fall back the same way"
        );
        assert_ne!(
            definitions.families[&FontFamily::Monospace][0],
            FontWeight::Text.font_name(),
            "monospace keeps egui's own font"
        );
    }

    #[test]
    fn the_bundled_font_is_variable_in_weight() {
        let axes = FontData::from_static(NUNITO).variation_axes();
        let weight = axes
            .iter()
            .find(|axis| axis.tag == "wght")
            .expect("Nunito has a weight axis");
        for wanted in [FontWeight::Text, FontWeight::Heading] {
            assert!(
                weight.range.contains(wanted.wght()),
                "{wanted:?} weight is inside the font's range"
            );
        }
    }

    fn heading_rect(ctx: &egui::Context) -> egui::Rect {
        let mut rect = egui::Rect::NOTHING;
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let font = heading_font(ui.ctx(), TextSize::Title);
                rect = ui.label(egui::RichText::new("Baby Steps").font(font)).rect;
            });
            out.textures_delta.clear();
        }
        rect
    }

    #[test]
    fn a_heading_laid_out_on_a_bare_context_does_not_panic() {
        let rect = heading_rect(&egui::Context::default());
        assert!(rect.width() > 0.0);
    }

    #[test]
    fn a_heading_uses_the_bold_family_once_the_fonts_are_installed() {
        let ctx = egui::Context::default();
        assert_eq!(heading_family_in(&ctx), FontFamily::Proportional);
        install_fonts(&ctx);
        assert_eq!(heading_family_in(&ctx), heading_family());
        assert!(heading_rect(&ctx).width() > 0.0);
    }
}
