// SPDX-License-Identifier: GPL-3.0-or-later
//! Small drawing helpers shared by the screens, and the brand and game textures.

use super::theme::{self, Palette};
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Rect, Response, RichText, Sense, Stroke, StrokeKind,
    TextStyle, TextureHandle, Ui, Vec2, WidgetInfo, WidgetType,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// owsware's palm-L badge and `larpcity` wordmark, scaled down from his PNG exports.
const BADGE_PNG: &[u8] = include_bytes!("../../assets/badge-256.png");
const MARK_PNG: &[u8] = include_bytes!("../../assets/mark-128.png");
const WORDMARK_PINK_PNG: &[u8] = include_bytes!("../../assets/wordmark-pink.png");
const WORDMARK_MONO_PNG: &[u8] = include_bytes!("../../assets/wordmark-mono.png");

pub struct Art {
    pub badge: TextureHandle,
    /// White silhouette; tint it with the text colour.
    pub mark: TextureHandle,
    pub wordmark_pink: TextureHandle,
    /// White silhouette of the wordmark, for the dark look.
    pub wordmark_mono: TextureHandle,
    /// Images from the player's game folder, loaded on first use.
    game: HashMap<PathBuf, Option<TextureHandle>>,
}

fn decode(bytes: &[u8], whiten: bool) -> egui::ColorImage {
    let mut img = image::load_from_memory(bytes)
        .expect("bundled image")
        .to_rgba8();
    if whiten {
        for px in img.pixels_mut() {
            px.0 = [255, 255, 255, px.0[3]];
        }
    }
    egui::ColorImage::from_rgba_unmultiplied(
        [img.width() as usize, img.height() as usize],
        img.as_raw(),
    )
}

pub fn window_icon() -> egui::IconData {
    let img = image::load_from_memory(BADGE_PNG)
        .expect("bundled image")
        .to_rgba8();
    egui::IconData {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    }
}

impl Art {
    pub fn load(ctx: &egui::Context) -> Self {
        let tex = |name: &str, bytes: &[u8], whiten: bool| {
            ctx.load_texture(name, decode(bytes, whiten), egui::TextureOptions::LINEAR)
        };
        Self {
            badge: tex("badge", BADGE_PNG, false),
            mark: tex("mark", MARK_PNG, true),
            wordmark_pink: tex("wordmark-pink", WORDMARK_PINK_PNG, false),
            wordmark_mono: tex("wordmark-mono", WORDMARK_MONO_PNG, true),
            game: HashMap::new(),
        }
    }

    /// A PNG or JPEG from the player's game folder, scaled to at most 1920 px wide.
    /// It lives only in memory; nothing is copied anywhere.
    pub fn game_image(&mut self, ctx: &egui::Context, path: &Path) -> Option<TextureHandle> {
        if let Some(cached) = self.game.get(path) {
            return cached.clone();
        }
        let loaded = image::open(path).ok().map(|img| {
            let img = if img.width() > 1920 {
                img.thumbnail(1920, 1920)
            } else {
                img
            }
            .to_rgba8();
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [img.width() as usize, img.height() as usize],
                img.as_raw(),
            );
            ctx.load_texture(path.to_string_lossy(), color, egui::TextureOptions::LINEAR)
        });
        self.game.insert(path.to_owned(), loaded.clone());
        loaded
    }
}

/// A 2 px outline outside the control, drawn only while the keyboard is in use.
pub fn focus_ring(ui: &Ui, resp: &Response, p: &Palette, radius: u8) {
    if resp.has_focus() && theme::focus_visible(ui.ctx()) {
        ui.painter().rect_stroke(
            resp.rect.expand(3.0),
            CornerRadius::same(radius),
            Stroke::new(2.0_f32, p.text),
            StrokeKind::Outside,
        );
    }
}

fn filled(ui: &mut Ui, p: &Palette, text: &str, size: Vec2, radius: u8, font: f32) -> Response {
    // On the light background the pink alone is too faint an edge, so it gets an outline.
    let edge = if theme::contrast(p.accent, p.bg) < 3.0 {
        Stroke::new(1.0_f32, p.accent_text)
    } else {
        Stroke::NONE
    };
    let resp = ui.add(
        egui::Button::new(theme::strong(text).color(p.on_accent).size(font))
            .fill(p.accent)
            .stroke(edge)
            .corner_radius(CornerRadius::same(radius))
            .min_size(size),
    );
    focus_ring(ui, &resp, p, radius + 2);
    resp
}

/// Primary action of a screen, as the pink pill of the mockups (PLAY, Continue, Get Started).
pub fn primary_pill(ui: &mut Ui, p: &Palette, text: &str, min_width: f32) -> Response {
    filled(ui, p, text, Vec2::new(min_width, 44.0), 22, 15.5)
}

/// Primary action inside a page or a dialog: filled pink, the size of the other buttons.
pub fn primary(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    filled(ui, p, text, Vec2::new(0.0, 32.0), 8, 14.5)
}

/// Secondary action beside a primary pill (Back).
pub fn secondary_pill(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(text)
            .corner_radius(CornerRadius::same(22))
            .min_size(Vec2::new(84.0, 44.0)),
    )
}

/// Tertiary action: words only, with a background under the pointer or the focus.
pub fn text_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).frame_when_inactive(false))
}

/// A square button showing a glyph, with a spoken name and a tooltip.
pub fn icon_button(ui: &mut Ui, glyph: &str, name: &str) -> Response {
    let resp = ui
        .add(egui::Button::new(RichText::new(glyph).size(16.0)).min_size(Vec2::splat(34.0)))
        .on_hover_text(name);
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, name));
    resp
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WindowButton {
    Minimise,
    Close,
}

/// Minimise and close of the frameless window: a bare glyph, a background under the
/// pointer, red for close.
pub fn window_button(ui: &mut Ui, p: &Palette, which: WindowButton) -> Response {
    let name = match which {
        WindowButton::Minimise => "Minimise",
        WindowButton::Close => "Close",
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(44.0, 32.0), Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(move || WidgetInfo::labeled(WidgetType::Button, enabled, name));
    let active = resp.hovered() || (resp.has_focus() && theme::focus_visible(ui.ctx()));
    let mut ink = p.text;
    if active {
        let fill = if which == WindowButton::Close {
            ink = Color32::WHITE;
            p.close_hover
        } else {
            p.surface_hover
        };
        ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    }
    let c = rect.center();
    let stroke = Stroke::new(1.5_f32, ink);
    match which {
        WindowButton::Minimise => {
            ui.painter()
                .line_segment([c + Vec2::new(-6.0, 0.0), c + Vec2::new(6.0, 0.0)], stroke);
        }
        WindowButton::Close => {
            for d in [1.0_f32, -1.0] {
                ui.painter().line_segment(
                    [c + Vec2::new(-5.5, -5.5 * d), c + Vec2::new(5.5, 5.5 * d)],
                    stroke,
                );
            }
        }
    }
    focus_ring(ui, &resp, p, 10);
    resp.on_hover_text(name)
}

/// A tab of the top bar or a page link of the footer: `glyph` and `text` are shown
/// (either may be empty), `name` is spoken. The current one is a filled, outlined
/// pill, so it does not depend on its tint.
pub fn nav_tab(
    ui: &mut Ui,
    p: &Palette,
    selected: bool,
    glyph: &str,
    text: &str,
    name: &str,
) -> Response {
    let text = if glyph.is_empty() || text.is_empty() {
        format!("{glyph}{text}")
    } else {
        format!("{glyph} {text}")
    };
    let font = FontId::new(14.5, theme::semibold());
    let galley = ui.painter().layout_no_wrap(text, font, p.text);
    let size = Vec2::new(galley.size().x + 24.0, 32.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(move || {
        WidgetInfo::selected(WidgetType::SelectableLabel, enabled, selected, name)
    });
    let radius = CornerRadius::same(8);
    if selected {
        ui.painter()
            .rect_filled(rect, radius, ui.visuals().selection.bg_fill);
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, p.accent_text),
            StrokeKind::Inside,
        );
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, radius, p.surface_hover);
    }
    let at = egui::pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(at, galley, p.text);
    focus_ring(ui, &resp, p, 10);
    resp
}

/// An on/off switch. `name` is what a screen reader says; `caption` is the text shown
/// to its right (the name again, or "On" / "Off" when a label stands beside it already).
pub fn toggle(ui: &mut Ui, p: &Palette, on: &mut bool, name: &str, caption: &str) -> Response {
    let track = Vec2::new(38.0, 22.0);
    let gap = if caption.is_empty() { 0.0 } else { 10.0 };
    let wrap = (ui.available_width() - track.x - gap).max(80.0);
    let font = TextStyle::Body.resolve(ui.style());
    let galley = ui.painter().layout(caption.to_owned(), font, p.text, wrap);
    let size = Vec2::new(
        track.x + gap + galley.size().x,
        galley.size().y.max(ui.spacing().interact_size.y),
    );
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let (enabled, state) = (ui.is_enabled(), *on);
    resp.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, state, name));
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let track_rect = Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - track.y / 2.0),
        track,
    );
    // The knob's side says on or off; the fill only repeats it.
    let on_knob = if theme::contrast(p.accent_text, Color32::WHITE)
        > theme::contrast(p.accent_text, p.on_accent)
    {
        Color32::WHITE
    } else {
        p.on_accent
    };
    ui.painter().rect_filled(
        track_rect,
        CornerRadius::same(11),
        p.surface.lerp_to_gamma(p.accent_text, t),
    );
    ui.painter().rect_stroke(
        track_rect,
        CornerRadius::same(11),
        Stroke::new(
            if resp.hovered() { 1.5_f32 } else { 1.0 },
            if resp.hovered() { p.text } else { p.border },
        ),
        StrokeKind::Inside,
    );
    let x = egui::lerp(track_rect.left() + 11.0..=track_rect.right() - 11.0, t);
    ui.painter().circle_filled(
        egui::pos2(x, track_rect.center().y),
        7.0,
        p.text_muted.lerp_to_gamma(on_knob, t),
    );
    let at = egui::pos2(
        track_rect.right() + gap,
        rect.center().y - galley.size().y / 2.0,
    );
    ui.painter().galley(at, galley, p.text);
    focus_ring(ui, &resp, p, 8);
    resp
}

/// A section title: small capitals over a rule.
pub fn heading(ui: &mut Ui, p: &Palette, text: &str) -> Response {
    ui.add_space(16.0);
    let resp = ui.label(
        theme::strong(text.to_uppercase())
            .size(12.0)
            .color(p.text_muted)
            .extra_letter_spacing(0.8),
    );
    ui.separator();
    resp
}

pub fn muted(ui: &mut Ui, p: &Palette, text: impl Into<String>) -> Response {
    ui.label(RichText::new(text).color(p.text_muted).size(13.0))
}

/// A small label over a bold value, as in the statistics rows.
pub fn stat(ui: &mut Ui, p: &Palette, label: &str, value: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.label(RichText::new(label).size(12.5).color(p.text_muted));
        ui.label(theme::heavy(value).size(18.0));
    });
}

pub fn card<R>(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border.gamma_multiply(0.6)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, add)
        .inner
}

/// A text field with a visible label that screen readers announce with it.
pub fn labelled_edit(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    text: &mut String,
    hint: &str,
    width: f32,
) -> Response {
    let l = ui.label(label);
    ui.add(edit(text, width).hint_text(self::hint(p, hint)))
        .labelled_by(l.id)
}

/// A one-line text field as tall as the buttons beside it, `width` wide over all.
pub fn edit(text: &mut String, width: f32) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text)
        .margin(egui::Margin::symmetric(8, 6))
        .desired_width(width - 16.0)
}

/// The grey text of an empty field: in italics, so that it is
/// not taken for a value that cannot be erased.
pub fn hint(p: &Palette, example: &str) -> RichText {
    RichText::new(example)
        .italics()
        .color(p.text_muted)
}

/// Width of the label column of the settings grid.
pub const LABEL_COLUMN: f32 = 280.0;
/// Width of drop-downs and text fields in the control column.
pub const CONTROL_WIDTH: f32 = 340.0;

/// One row of the settings grid: the label with its explanation under it in a fixed
/// column, the control to the right. In a narrow window the control goes underneath.
/// `add` gets the label's id, to tie the control to it for screen readers.
pub fn field<R>(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    tag: &str,
    help: &str,
    tip: &str,
    add: impl FnOnce(&mut Ui, egui::Id) -> R,
) -> (Response, R) {
    let label_block = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        // A text row no taller than the text, so the explanation sits close under it.
        ui.spacing_mut().interact_size.y = 20.0;
        let l = ui
            .horizontal_wrapped(|ui| {
                let l = ui.label(theme::strong(label));
                if !tag.is_empty() {
                    ui.label(RichText::new(tag).color(p.text_muted).size(13.0));
                }
                l
            })
            .inner;
        let l = if tip.is_empty() {
            l
        } else {
            l.on_hover_text(tip)
        };
        if !help.is_empty() {
            muted(ui, p, help);
        }
        l.id
    };
    let side_by_side = ui.available_width() >= LABEL_COLUMN + 16.0 + CONTROL_WIDTH + 90.0;
    let mut out = None;
    let resp = if side_by_side {
        ui.horizontal_top(|ui| {
            let id = ui
                .allocate_ui_with_layout(
                    Vec2::new(LABEL_COLUMN, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(LABEL_COLUMN);
                        // Lines the label up with the text of a 32 px control.
                        ui.add_space(6.0);
                        label_block(ui)
                    },
                )
                .inner;
            ui.add_space(16.0);
            ui.vertical(|ui| out = Some(add(ui, id)));
        })
        .response
    } else {
        ui.vertical(|ui| {
            let id = label_block(ui);
            ui.add_space(4.0);
            out = Some(add(ui, id));
        })
        .response
    };
    ui.add_space(8.0);
    (resp, out.expect("the control was added"))
}

/// A full-width row that opens something: label on the left, the current value and a
/// chevron on the right (the Saves and Cache rows of the mockups).
pub fn nav_row(ui: &mut Ui, p: &Palette, label: &str, value: &str, action: &str) -> Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 44.0), Sense::click());
    let (enabled, name) = (ui.is_enabled(), format!("{label}: {value}. {action}"));
    resp.widget_info(move || WidgetInfo::labeled(WidgetType::Button, enabled, &name));
    if resp.hovered() || resp.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), p.surface_hover);
    }
    let mid = rect.center().y;
    let label_end = ui
        .painter()
        .text(
            egui::pos2(rect.left() + 12.0, mid),
            egui::Align2::LEFT_CENTER,
            label,
            FontId::new(15.0, theme::semibold()),
            p.text,
        )
        .right();
    let chevron = ui
        .painter()
        .text(
            egui::pos2(rect.right() - 12.0, mid),
            egui::Align2::RIGHT_CENTER,
            "›",
            FontId::new(18.0, theme::semibold()),
            p.text,
        )
        .left();
    let room = (chevron - 10.0 - label_end - 16.0).max(40.0);
    let mut job = egui::text::LayoutJob::simple_singleline(
        value.to_owned(),
        FontId::new(14.0, egui::FontFamily::Proportional),
        p.text_muted,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(room);
    let galley = ui.painter().layout_job(job);
    let at = egui::pos2(
        chevron - 10.0 - galley.size().x,
        mid - galley.size().y / 2.0,
    );
    ui.painter().galley(at, galley, p.text_muted);
    focus_ring(ui, &resp, p, 10);
    resp.on_hover_text(action)
}

/// A thin progress bar. The number it stands for is written beside it by the caller.
pub fn progress(ui: &mut Ui, p: &Palette, fraction: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 8.0), Sense::hover());
    let radius = CornerRadius::same(4);
    ui.painter().rect_filled(rect, radius, p.surface_hover);
    let mut fill = rect;
    fill.set_width(rect.width() * fraction.clamp(0.0, 1.0));
    if fill.width() > 0.5 {
        ui.painter().rect_filled(fill, radius, p.accent_text);
    }
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, p.border),
        StrokeKind::Inside,
    );
}

/// A row of the search list: the whole width is the target, "›" marks the row Enter
/// runs, the kind of result is a muted tag on the right.
pub fn search_row(ui: &mut Ui, p: &Palette, selected: bool, title: &str, tag: &str) -> Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::click());
    let name = format!("{title}, {tag}");
    resp.widget_info(move || {
        WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, &name)
    });
    let radius = CornerRadius::same(8);
    if selected {
        ui.painter()
            .rect_filled(rect, radius, ui.visuals().selection.bg_fill);
        ui.painter().text(
            egui::pos2(rect.left() + 12.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "›",
            FontId::new(16.0, theme::semibold()),
            p.text,
        );
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, radius, p.surface_hover);
    }
    let tag_left = ui
        .painter()
        .text(
            egui::pos2(rect.right() - 12.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            tag,
            FontId::new(12.5, egui::FontFamily::Proportional),
            p.text_muted,
        )
        .left();
    let mut job = egui::text::LayoutJob::simple_singleline(
        title.to_owned(),
        FontId::new(14.5, theme::semibold()),
        p.text,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(tag_left - rect.left() - 44.0);
    let galley = ui.painter().layout_job(job);
    let at = egui::pos2(rect.left() + 30.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(at, galley, p.text);
    focus_ring(ui, &resp, p, 10);
    resp
}

/// Soft radial glows on the onboarding background (triangle fans with a transparent rim).
pub fn glows(ui: &Ui, rect: Rect, p: &Palette, dark: bool) {
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, p.bg);
    let strength = theme::glow_strength(dark);
    for (cx, cy, r) in [(0.18, 0.30, 0.55), (0.88, 0.62, 0.50), (0.42, 1.02, 0.42)] {
        let centre = rect.min + Vec2::new(rect.width() * cx, rect.height() * cy);
        let radius = rect.width() * r;
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(centre, p.glow.gamma_multiply(strength));
        const N: u32 = 48;
        for i in 0..=N {
            let a = i as f32 / N as f32 * std::f32::consts::TAU;
            mesh.colored_vertex(
                centre + Vec2::new(a.cos(), a.sin()) * radius,
                Color32::TRANSPARENT,
            );
        }
        for i in 1..=N {
            mesh.add_triangle(0, i, i + 1);
        }
        painter.with_clip_rect(rect).add(egui::Shape::mesh(mesh));
    }
}

/// Draws `tex` so it covers `rect` (cropping the overflow), then fades its lower part into `bg`.
pub fn banner(ui: &Ui, rect: Rect, tex: &TextureHandle, bg: Color32) {
    let size = tex.size_vec2();
    let (rw, tw) = (rect.width() / rect.height(), size.x / size.y);
    let uv = if tw > rw {
        let keep = rw / tw;
        Rect::from_min_max(
            egui::pos2((1.0 - keep) / 2.0, 0.0),
            egui::pos2((1.0 + keep) / 2.0, 1.0),
        )
    } else {
        let keep = tw / rw;
        Rect::from_min_max(
            egui::pos2(0.0, (1.0 - keep) / 3.0),
            egui::pos2(1.0, (1.0 - keep) / 3.0 + keep),
        )
    };
    let painter = ui.painter().with_clip_rect(rect);
    painter.image(tex.id(), rect, uv, Color32::WHITE);
    fade_out(ui, rect, bg);
}

/// The banner when the game folder names no picture: a quiet glow with the palm mark.
pub fn empty_banner(ui: &Ui, rect: Rect, p: &Palette, art: &Art, dark: bool) {
    glows(ui, rect, p, dark);
    let side = rect.height() * 0.78;
    let mark = Rect::from_center_size(
        egui::pos2(rect.right() - side * 0.9, rect.center().y),
        Vec2::splat(side),
    );
    ui.painter().with_clip_rect(rect).image(
        art.mark.id(),
        mark,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        p.text.gamma_multiply(0.10),
    );
    fade_out(ui, rect, p.bg);
}

/// Fades the lower part of `rect` into `bg`.
fn fade_out(ui: &Ui, rect: Rect, bg: Color32) {
    let fade = Rect::from_min_max(
        egui::pos2(rect.left(), rect.bottom() - rect.height() * 0.45),
        rect.max,
    );
    let clear = Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), 0);
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(fade.left_top(), clear);
    mesh.colored_vertex(fade.right_top(), clear);
    mesh.colored_vertex(fade.right_bottom(), bg);
    mesh.colored_vertex(fade.left_bottom(), bg);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter()
        .with_clip_rect(rect)
        .add(egui::Shape::mesh(mesh));
}

/// The Light / Dark choice card with a miniature window drawn inside.
pub fn look_card(
    ui: &mut Ui,
    p: &Palette,
    art: &Art,
    dark_preview: bool,
    selected: bool,
    name: &str,
) -> Response {
    choice_card(ui, p, selected, name, |painter, rect| {
        look_picture(painter, rect, p, art, dark_preview);
    })
}

fn look_picture(painter: &egui::Painter, rect: Rect, p: &Palette, art: &Art, dark_preview: bool) {
    let win = Rect::from_center_size(rect.center(), Vec2::new(112.0, 76.0));
    let (win_bg, ink) = if dark_preview {
        (Color32::from_rgb(0x1C, 0x1A, 0x1D), Color32::WHITE)
    } else {
        (
            Color32::from_rgb(0xF6, 0xF4, 0xF5),
            Color32::from_rgb(0x1C, 0x1A, 0x1D),
        )
    };
    painter.rect_filled(win, CornerRadius::same(8), win_bg);
    painter.rect_stroke(
        win,
        CornerRadius::same(8),
        Stroke::new(1.0_f32, p.border),
        StrokeKind::Inside,
    );
    for i in 0..3 {
        painter.circle_filled(
            win.min + Vec2::new(10.0 + 6.0 * i as f32, 9.0),
            1.6,
            ink.gamma_multiply(0.6),
        );
    }
    let mark = Rect::from_min_size(win.min + Vec2::new(14.0, 30.0), Vec2::splat(28.0));
    painter.image(
        art.mark.id(),
        mark,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        ink,
    );
    let line = |y: f32, w: f32, c: Color32| {
        painter.rect_filled(
            Rect::from_min_size(win.min + Vec2::new(50.0, y), Vec2::new(w, 4.0)),
            CornerRadius::same(2),
            c,
        )
    };
    line(34.0, 46.0, ink);
    line(43.0, 34.0, ink.gamma_multiply(0.55));
    line(54.0, 24.0, super::theme::ACCENT);
}

/// One of two answers to how the game opens, with a small screen that shows it.
pub fn window_card(ui: &mut Ui, p: &Palette, full: bool, selected: bool, name: &str) -> Response {
    choice_card(ui, p, selected, name, |painter, rect| {
        let screen = Rect::from_center_size(rect.center() - Vec2::new(0.0, 5.0), Vec2::new(124.0, 74.0));
        let foot = screen.center_bottom();
        painter.rect_filled(
            Rect::from_center_size(foot + Vec2::new(0.0, 5.0), Vec2::new(10.0, 10.0)),
            CornerRadius::ZERO,
            p.text_muted,
        );
        painter.rect_filled(
            Rect::from_center_size(foot + Vec2::new(0.0, 11.0), Vec2::new(44.0, 4.0)),
            CornerRadius::same(2),
            p.text_muted,
        );
        painter.rect_filled(screen, CornerRadius::same(6), p.text_muted);
        let desktop = screen.shrink(4.0);
        painter.rect_filled(desktop, CornerRadius::same(3), p.bg);
        let game = if full {
            desktop
        } else {
            let window = Rect::from_center_size(desktop.center(), Vec2::new(70.0, 44.0));
            painter.rect_filled(window, CornerRadius::same(3), p.text);
            window.shrink(1.5).with_min_y(window.top() + 8.0)
        };
        painter.rect_filled(game, CornerRadius::same(2), super::theme::ACCENT);
        // A hill and a sun stand for the picture of the game.
        let at = |x: f32, y: f32| game.min + game.size() * Vec2::new(x, y);
        painter.circle_filled(at(0.72, 0.3), game.height() * 0.12, Color32::WHITE);
        painter.add(egui::Shape::convex_polygon(
            vec![at(0.06, 0.94), at(0.36, 0.38), at(0.66, 0.94)],
            Color32::WHITE.gamma_multiply(0.85),
            Stroke::NONE,
        ));
    })
}

/// A picture to choose, as one of several radio buttons.
fn choice_card(
    ui: &mut Ui,
    p: &Palette,
    selected: bool,
    name: &str,
    picture: impl FnOnce(&egui::Painter, Rect),
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(200.0, 124.0), Sense::click());
    let label = if selected {
        format!("{name}, selected")
    } else {
        name.to_owned()
    };
    resp.widget_info(move || WidgetInfo::selected(WidgetType::RadioButton, true, selected, &label));
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(14), p.surface_hover);
    let outline = if selected {
        Stroke::new(2.5_f32, p.accent_text)
    } else {
        Stroke::new(1.0_f32, p.border)
    };
    painter.rect_stroke(rect, CornerRadius::same(14), outline, StrokeKind::Inside);
    picture(painter, rect);
    if selected {
        // A check badge in the corner: the choice is a mark, not only a border colour.
        let c = rect.right_top() + Vec2::new(-16.0, 16.0);
        painter.circle_filled(c, 10.0, p.accent);
        painter.circle_stroke(c, 10.0, Stroke::new(1.0_f32, p.on_accent));
        painter.line(
            vec![
                c + Vec2::new(-4.5, 0.5),
                c + Vec2::new(-1.5, 3.5),
                c + Vec2::new(4.5, -3.0),
            ],
            Stroke::new(2.0_f32, p.on_accent),
        );
    }
    focus_ring(ui, &resp, p, 16);
    resp
}

/// The dots under the onboarding steps: a pill for the current step, as in the mockups.
/// The step is also written out beside it, so this is decoration.
pub fn pager(ui: &mut Ui, p: &Palette, current: usize, count: usize) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(22.0 + 14.0 * (count as f32 - 1.0), 10.0),
        Sense::hover(),
    );
    let mut x = rect.left();
    for i in 0..count {
        let width = if i == current { 22.0 } else { 8.0 };
        let dot = Rect::from_min_size(egui::pos2(x, rect.top() + 1.0), Vec2::new(width, 8.0));
        let colour = if i == current { p.text } else { p.text_muted };
        ui.painter().rect_filled(dot, CornerRadius::same(4), colour);
        x += width + 6.0;
    }
}

/// The corner of the frameless window that resizes it. Pointer only.
pub fn resize_grip(ui: &mut Ui, p: &Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::DRAG);
    for i in 1..=3 {
        let d = 4.0 * i as f32;
        ui.painter().line_segment(
            [
                egui::pos2(rect.right() - d, rect.bottom()),
                egui::pos2(rect.right(), rect.bottom() - d),
            ],
            Stroke::new(1.5_f32, p.text_muted),
        );
    }
    resp.on_hover_text("Drag to resize the window")
}

/// A vertical scroll area whose content is not itself a Tab stop: it scrolls by wheel,
/// by its bar, and by following keyboard focus. (Scrolling by dragging the content
/// would make the area an unnamed stop for keyboard and screen-reader users.) Call
/// `scroll_bar` with what `show` returns.
pub fn scroll() -> egui::ScrollArea {
    egui::ScrollArea::vertical().scroll_source(egui::scroll_area::ScrollSource {
        scroll_bar: true,
        drag: false,
        mouse_wheel: true,
    })
}

/// egui's scroll bar takes keyboard focus but has no name and no keys. This gives the
/// bar of a scroll area that was just shown a name and a role for screen readers, the
/// Up, Down, Home and End keys, and a focus ring.
pub fn scroll_bar<R>(
    ui: &Ui,
    p: &Palette,
    out: &egui::scroll_area::ScrollAreaOutput<R>,
    name: &str,
) {
    let ctx = ui.ctx();
    let bar = out.id.with(1_usize); // egui's id for the vertical bar
    let max = (out.content_size.y - out.inner_rect.height()).max(0.0);
    ctx.accesskit_node_builder(bar, |node| {
        node.set_role(egui::accesskit::Role::ScrollBar);
        node.set_label(name);
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(f64::from(max));
        node.set_numeric_value(f64::from(out.state.offset.y));
    });
    if !ctx.memory(|m| m.has_focus(bar)) {
        return;
    }
    ctx.memory_mut(|m| {
        m.set_focus_lock_filter(
            bar,
            egui::EventFilter {
                vertical_arrows: true,
                ..Default::default()
            },
        );
    });
    let target = ctx.input(|i| {
        let line = 48.0_f32;
        if i.key_pressed(egui::Key::Home) {
            Some(0.0)
        } else if i.key_pressed(egui::Key::End) {
            Some(max)
        } else if i.key_pressed(egui::Key::ArrowDown) {
            Some(out.state.offset.y + line)
        } else if i.key_pressed(egui::Key::ArrowUp) {
            Some(out.state.offset.y - line)
        } else {
            None
        }
    });
    if let Some(target) = target {
        let mut state = out.state;
        state.offset.y = target.clamp(0.0, max);
        state.store(ctx, out.id);
        ctx.request_repaint();
    }
    if !theme::focus_visible(ctx) {
        return;
    }
    let right = out.inner_rect.right() + ui.spacing().scroll.allocated_width();
    let ring = Rect::from_min_max(
        egui::pos2(right - 12.0, out.inner_rect.top() + 2.0),
        egui::pos2(right - 1.0, out.inner_rect.bottom() - 2.0),
    );
    ui.painter().rect_stroke(
        ring,
        CornerRadius::same(5),
        Stroke::new(2.0_f32, p.text),
        StrokeKind::Inside,
    );
}

/// Page Up and Page Down move the enclosing scroll area, so text without controls can be read.
pub fn page_keys(ui: &mut Ui) {
    let pages = ui.input(|i| {
        i.key_pressed(egui::Key::PageUp) as i32 - i.key_pressed(egui::Key::PageDown) as i32
    });
    if pages != 0 {
        let step = (ui.clip_rect().height() * 0.85).max(120.0);
        ui.scroll_with_delta(Vec2::new(0.0, pages as f32 * step));
    }
}
