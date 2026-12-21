// SPDX-License-Identifier: GPL-3.0-or-later
//! Colours and egui styling for the two looks. The palette follows owsware's
//! mockups (dark #1c1a1d, light #f3eef1, pink accent); text colours are chosen to
//! meet WCAG AA against the surfaces they are drawn on, which the tests check.

use crate::core::config::Theme;
use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, RichText, Stroke, TextStyle};
use std::sync::Arc;

/// Inter (SIL Open Font License 1.1, see `assets/fonts/OFL.txt`), cut down to Latin.
/// egui's own font has one light weight; the mockups need a regular, a semibold and a bold.
const INTER_REGULAR: &[u8] = include_bytes!("../../assets/fonts/Inter-Regular.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../../assets/fonts/Inter-SemiBold.ttf");
const INTER_BOLD: &[u8] = include_bytes!("../../assets/fonts/Inter-Bold.ttf");

pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

/// Semibold text: labels of rows, names, button-like words.
pub fn strong(text: impl Into<String>) -> RichText {
    RichText::new(text).family(semibold())
}

/// Bold text: titles and the values of statistics.
pub fn heavy(text: impl Into<String>) -> RichText {
    RichText::new(text).family(bold())
}

fn fonts_flag() -> egui::Id {
    egui::Id::new("larpcity-fonts")
}

/// Registers the fonts. They take effect when the next pass begins, so `before_first_pass`
/// says whether that is still ahead (start-up) or a pass is already running.
pub fn install_fonts(ctx: &egui::Context, before_first_pass: bool) {
    let mut fonts = egui::FontDefinitions::default();
    // egui's fonts stay as fall-backs: they carry the symbols and the emoji.
    let fallbacks = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for (name, bytes, family) in [
        ("inter", INTER_REGULAR, FontFamily::Proportional),
        ("inter-semibold", INTER_SEMIBOLD, semibold()),
        ("inter-bold", INTER_BOLD, bold()),
    ] {
        fonts.font_data.insert(
            name.to_owned(),
            Arc::new(egui::FontData::from_static(bytes)),
        );
        let mut list = vec![name.to_owned()];
        list.extend(fallbacks.iter().cloned());
        fonts.families.insert(family, list);
    }
    ctx.set_fonts(fonts);
    ctx.data_mut(|d| d.insert_temp(fonts_flag(), before_first_pass));
}

/// Makes sure the fonts are usable in this pass. `false` means: draw nothing this
/// pass, they arrive with the next one.
pub fn fonts_ready(ctx: &egui::Context) -> bool {
    match ctx.data(|d| d.get_temp::<bool>(fonts_flag())) {
        Some(true) => true,
        Some(false) => {
            ctx.data_mut(|d| d.insert_temp(fonts_flag(), true));
            true
        }
        None => {
            install_fonts(ctx, false);
            ctx.request_repaint();
            false
        }
    }
}

fn focus_flag() -> egui::Id {
    egui::Id::new("larpcity-keyboard-focus")
}

/// Whether focus rings are drawn: only while the keyboard is being used to move around.
pub fn focus_visible(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(focus_flag()))
        .unwrap_or(false)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub bg: Color32,
    /// Bars, cards and inputs.
    pub surface: Color32,
    pub surface_hover: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    /// Fill of the primary (pill) buttons.
    pub accent: Color32,
    pub on_accent: Color32,
    /// Accent used for text, the focus ring and selected outlines.
    pub accent_text: Color32,
    pub danger: Color32,
    pub success: Color32,
    /// Onboarding glow colour (drawn with low alpha over `bg`).
    pub glow: Color32,
    /// Fill of the close button under the pointer; its glyph is drawn white.
    pub close_hover: Color32,
}

pub const ACCENT: Color32 = Color32::from_rgb(0xF2, 0x97, 0xC3);

pub fn palette(theme: Theme) -> Palette {
    match theme {
        Theme::Dark => Palette {
            bg: Color32::from_rgb(0x1C, 0x1A, 0x1D),
            surface: Color32::from_rgb(0x27, 0x24, 0x28),
            surface_hover: Color32::from_rgb(0x35, 0x30, 0x36),
            border: Color32::from_rgb(0x8A, 0x82, 0x88),
            text: Color32::from_rgb(0xF6, 0xF2, 0xF4),
            text_muted: Color32::from_rgb(0xC4, 0xBC, 0xC1),
            accent: ACCENT,
            on_accent: Color32::from_rgb(0x1C, 0x1A, 0x1D),
            accent_text: ACCENT,
            danger: Color32::from_rgb(0xFF, 0x9C, 0x9C),
            success: Color32::from_rgb(0x8C, 0xE0, 0xA8),
            glow: Color32::from_rgb(0x9A, 0x5F, 0x86),
            close_hover: Color32::from_rgb(0xC4, 0x2B, 0x1C),
        },
        Theme::Light => Palette {
            bg: Color32::from_rgb(0xF3, 0xEE, 0xF1),
            surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            surface_hover: Color32::from_rgb(0xF7, 0xE4, 0xEE),
            border: Color32::from_rgb(0x7A, 0x70, 0x76),
            text: Color32::from_rgb(0x1C, 0x1A, 0x1D),
            text_muted: Color32::from_rgb(0x54, 0x4C, 0x52),
            accent: ACCENT,
            on_accent: Color32::from_rgb(0x1C, 0x1A, 0x1D),
            accent_text: Color32::from_rgb(0xA3, 0x2A, 0x66),
            danger: Color32::from_rgb(0xA8, 0x1C, 0x1C),
            success: Color32::from_rgb(0x17, 0x6B, 0x3A),
            glow: Color32::from_rgb(0xE4, 0x8F, 0xB8),
            close_hover: Color32::from_rgb(0xC4, 0x2B, 0x1C),
        },
    }
}

fn linear(c: u8) -> f64 {
    let v = f64::from(c) / 255.0;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub fn luminance(c: Color32) -> f64 {
    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
}

/// How strongly the onboarding glows are laid over the background, at their centres.
pub fn glow_strength(dark: bool) -> f32 {
    if dark { 0.42 } else { 0.55 }
}

/// WCAG 2 contrast ratio, 1.0 to 21.0.
pub fn contrast(a: Color32, b: Color32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Applies the look, text sizes and the motion preference to the whole context.
/// `keyboard` says whether focus rings are drawn (see `focus_visible`).
pub fn apply(ctx: &egui::Context, theme: Theme, reduced_motion: bool, keyboard: bool) {
    let p = palette(theme);
    ctx.data_mut(|d| d.insert_temp(focus_flag(), keyboard));
    ctx.set_theme(match theme {
        Theme::Dark => egui::Theme::Dark,
        Theme::Light => egui::Theme::Light,
    });
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (
                TextStyle::Small,
                FontId::new(12.5, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.5, semibold())),
            (TextStyle::Heading, FontId::new(26.0, bold())),
            (
                TextStyle::Monospace,
                FontId::new(13.5, FontFamily::Monospace),
            ),
        ]
        .into();
        // One 8 px grid: gaps of 8, paddings of 8 and 16, controls 32 high.
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 32.0;
        style.spacing.combo_width = 240.0;
        style.spacing.icon_width = 18.0;
        style.animation_time = if reduced_motion { 0.0 } else { 0.12 };
        style.interaction.selectable_labels = false;

        let v = &mut style.visuals;
        *v = if theme == Theme::Dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        v.override_text_color = Some(p.text);
        v.panel_fill = p.bg;
        v.window_fill = p.surface;
        v.extreme_bg_color = if theme == Theme::Dark {
            Color32::from_rgb(0x12, 0x11, 0x13)
        } else {
            Color32::WHITE
        };
        v.faint_bg_color = p.surface;
        v.window_stroke = Stroke::new(1.0_f32, p.border);
        v.hyperlink_color = p.accent_text;
        v.warn_fg_color = p.danger;
        v.error_fg_color = p.danger;
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(8);
        // Keyboard focus and selection: a 2 px accent outline that does not rely on fill colour.
        v.selection.bg_fill = if theme == Theme::Dark {
            Color32::from_rgb(0x5E, 0x34, 0x4C)
        } else {
            Color32::from_rgb(0xF7, 0xC9, 0xDF)
        };
        v.selection.stroke = Stroke::new(2.0_f32, p.accent_text);
        let radius = CornerRadius::same(8);
        for (w, fill, stroke) in [
            (
                &mut v.widgets.noninteractive,
                p.surface,
                Stroke::new(1.0_f32, p.border.gamma_multiply(0.5)),
            ),
            (
                &mut v.widgets.inactive,
                p.surface,
                Stroke::new(1.0_f32, p.border),
            ),
            (
                &mut v.widgets.hovered,
                p.surface_hover,
                Stroke::new(1.5_f32, p.text),
            ),
            (
                // Pressed, and (egui draws it the same) focused: the ring only for the keyboard.
                &mut v.widgets.active,
                p.surface_hover,
                if keyboard {
                    Stroke::new(2.0_f32, p.accent_text)
                } else {
                    Stroke::new(1.0_f32, p.border)
                },
            ),
            (
                &mut v.widgets.open,
                p.surface_hover,
                Stroke::new(1.5_f32, p.text),
            ),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = stroke;
            w.fg_stroke = Stroke::new(1.5_f32, p.text);
            w.corner_radius = radius;
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_maths_matches_wcag() {
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 0.01);
        assert!((contrast(Color32::WHITE, Color32::WHITE) - 1.0).abs() < 1e-9);
        assert!(
            (contrast(Color32::from_rgb(0x77, 0x77, 0x77), Color32::WHITE) - 4.48).abs() < 0.01
        );
    }

    #[test]
    fn both_themes_meet_wcag_aa() {
        for theme in [Theme::Dark, Theme::Light] {
            let p = palette(theme);
            // Normal text: 4.5:1 on every surface it is drawn on.
            for (name, fg) in [
                ("text", p.text),
                ("muted text", p.text_muted),
                ("accent text", p.accent_text),
                ("error text", p.danger),
                ("success text", p.success),
            ] {
                for (surface_name, bg) in [
                    ("background", p.bg),
                    ("surface", p.surface),
                    ("hovered surface", p.surface_hover),
                ] {
                    let ratio = contrast(fg, bg);
                    assert!(
                        ratio >= 4.5,
                        "{theme:?}: {name} on {surface_name} is {ratio:.2}:1"
                    );
                }
            }
            // Onboarding draws on glows: where they are strongest (two overlapping a
            // little) words keep 4.5:1 and the coloured marks beside them 3:1.
            let strength = (glow_strength(theme == Theme::Dark) * 1.15).min(1.0);
            let glow = p.bg.lerp_to_gamma(p.glow, strength);
            for (name, fg) in [("text", p.text), ("muted text", p.text_muted)] {
                let ratio = contrast(fg, glow);
                assert!(ratio >= 4.5, "{theme:?}: {name} on a glow is {ratio:.2}:1");
            }
            for (name, fg) in [("done mark", p.success), ("problem mark", p.danger)] {
                let ratio = contrast(fg, glow);
                assert!(ratio >= 3.0, "{theme:?}: {name} on a glow is {ratio:.2}:1");
            }
            let on_accent = contrast(p.on_accent, p.accent);
            assert!(
                on_accent >= 4.5,
                "{theme:?}: primary button text is {on_accent:.2}:1"
            );
            // Non-text parts (control borders, the focus ring): 3:1 against what is next to them.
            let on_close = contrast(Color32::WHITE, p.close_hover);
            assert!(on_close >= 4.5, "{theme:?}: close glyph is {on_close:.2}:1");
            for (name, c) in [("control border", p.border), ("focus ring", p.accent_text)] {
                for bg in [p.bg, p.surface] {
                    let ratio = contrast(c, bg);
                    assert!(ratio >= 3.0, "{theme:?}: {name} is {ratio:.2}:1");
                }
            }
        }
    }
}
