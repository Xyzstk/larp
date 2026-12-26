// SPDX-License-Identifier: GPL-3.0-or-later
//! The screens, after owsware's mockups: the steps of the first setup, then the main
//! window with Home, Mods, Achievements, Settings and Console, plus Versions
//! and About. Every control has a text name and is reachable with Tab, and no
//! state is shown by colour alone.
//!
//! This file holds the window's frame (bars, messages) and what the pages share;
//! the pages are in the modules below.

mod carry;
mod disk;
mod home;
mod onboarding;
mod overlays;
mod own_folder;
mod pages;
mod recommend;
mod settings;
mod verify;

use super::app::window::WindowForGame;
use super::app::{Action, App, NoticeKind, Page, Pick};
use super::theme::{self, Palette};
use super::widgets::{self as w, Art};
use crate::core::config::Theme;
use crate::core::larp::DataFolder;
use crate::core::timefmt;
use eframe::egui::{
    self, Align, Color32, CornerRadius, Key, Layout, Modifiers, RichText, Sense, Stroke, Ui, Vec2,
    ViewportCommand,
};
use std::path::PathBuf;
use std::time::Duration;

pub struct Shell {
    pub app: App,
    art: Option<Art>,
    attached: bool,
    /// The page drawn last frame: a page that is newly opened starts at its top.
    shown: Option<Page>,
}

/// Notes and confirmations leave after this long; problems stay until dismissed.
const TOAST_SECONDS: u64 = 8;
/// Below this width a row's right-hand group moves to a line of its own.
const WIDE: f32 = 780.0;

impl Shell {
    pub fn new(app: App) -> Self {
        Self {
            app,
            art: None,
            attached: false,
            shown: None,
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        if !theme::fonts_ready(ctx) {
            return;
        }
        if !self.attached {
            self.app.attach(ctx);
            self.attached = true;
        }
        // Focus rings belong to the keyboard: Tab or an arrow key shows them, a mouse
        // press hides them again.
        let (keys, press, release) = ctx.input(|i| {
            let keys = i.events.iter().any(|e| match e {
                egui::Event::Key {
                    key, pressed: true, ..
                } => matches!(
                    key,
                    Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight
                ),
                egui::Event::AccessKitActionRequest(request) => {
                    request.action == egui::accesskit::Action::Focus
                }
                _ => false,
            });
            (keys, i.pointer.any_pressed(), i.pointer.any_released())
        });
        if keys {
            self.app.keyboard_focus = true;
        } else if press {
            self.app.keyboard_focus = false;
        }
        let cfg = &self.app.cfg;
        let key = (
            cfg.theme,
            cfg.reduced_motion,
            (cfg.text_scale * 100.0).round() as u32,
            self.app.keyboard_focus,
        );
        if self.app.theme_applied != Some(key) {
            theme::apply(ctx, cfg.theme, cfg.reduced_motion, self.app.keyboard_focus);
            ctx.set_zoom_factor(cfg.text_scale);
            self.app.theme_applied = Some(key);
        }
        if self.app.poll() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        let minimised = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if let Some(minimise) = self.app.window_command(minimised) {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(minimise));
        }
        if self.app.window != WindowForGame::Free {
            // Until the game is over, also when its start script has ended before it.
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) && self.app.cfg.onboarded {
            self.app.search_open = !self.app.search_open;
            self.app.search_query.clear();
            self.app.search_selected = 0;
            self.app.focus_search = true;
        }
        let scale = ctx.pixels_per_point();
        self.app.monitor = ctx
            .input(|i| i.viewport().monitor_size)
            .map(|s| ((s.x * scale).round() as u32, (s.y * scale).round() as u32));
        let p = theme::palette(self.app.cfg.theme);
        let art = self.art.get_or_insert_with(|| Art::load(ctx));
        let app = &mut self.app;
        if app.cfg.onboarded {
            if app.page == Page::Mods {
                let dropped: Vec<PathBuf> = ctx.input(|i| {
                    i.raw
                        .dropped_files
                        .iter()
                        .filter_map(|f| f.path.clone())
                        .collect()
                });
                if !dropped.is_empty() {
                    app.add_mods(&dropped);
                }
            }
            let opened = self.shown != Some(app.page);
            self.shown = Some(app.page);
            top_bar(ctx, app, art, &p);
            let footer_rect = footer_space(ctx, &p);
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(p.bg))
                .show(ctx, |ui| {
                    task_strip(ui, app, &p);
                    if app.page == Page::Settings {
                        settings::links(ui, app, &p);
                    }
                    let mut area = w::scroll().auto_shrink([false, false]);
                    if opened && app.scroll_to.is_none() {
                        area = area.vertical_scroll_offset(0.0);
                    }
                    let page = area.show(ui, |ui| {
                        w::page_keys(ui);
                        match app.page {
                            Page::Home => home::home(ui, app, art, &p),
                            Page::Mods => padded(ui, |ui| pages::mods(ui, app, &p)),
                            Page::Achievements => {
                                padded(ui, |ui| pages::achievements(ui, app, art, &p))
                            }
                            Page::Settings => padded(ui, |ui| settings::page(ui, app, &p)),
                            Page::Console => padded(ui, |ui| pages::console(ui, app, &p)),
                            Page::Versions => padded(ui, |ui| pages::versions(ui, app, &p)),
                            Page::About => padded(ui, |ui| pages::about(ui, app, art, &p)),
                        }
                    });
                    w::scroll_bar(ui, &p, &page, "Page scroll bar");
                    footer(ui, footer_rect, app, &p);
                });
            toasts(ctx, app, &p, footer_rect.height() + 28.0);
            overlays::search(ctx, app, &p);
            overlays::confirm(ctx, app, &p);
            overlays::save_sync(ctx, app, &p);
            overlays::unfinished_saves(ctx, app, &p);
            recommend::review(ctx, app, &p);
        } else {
            self.shown = None;
            onboarding::show(ctx, app, art, &p);
            toasts(ctx, app, &p, 16.0);
        }
        // A mouse click leaves no focus behind on a button; a text field keeps it.
        if release && !self.app.keyboard_focus {
            if let Some(id) = ctx.memory(|m| m.focused()) {
                if egui::TextEdit::load_state(ctx, id).is_none() {
                    ctx.memory_mut(|m| m.surrender_focus(id));
                }
            }
        }
    }
}

// -------------------------------------------------------------------- shared by the pages

fn padded(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(24, 16))
        .show(ui, add);
}

fn window_buttons(ui: &mut Ui, app: &App, p: &Palette) {
    if app.cfg.system_title_bar {
        return;
    }
    if w::window_button(ui, p, w::WindowButton::Close).clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
    }
    if w::window_button(ui, p, w::WindowButton::Minimise).clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
    }
}

/// Makes the empty part of a bar move the window, as a title bar does.
fn drag_area(ui: &mut Ui, app: &App, id: &str) {
    if app.cfg.system_title_bar {
        return;
    }
    // Pointer only: not a Tab stop, so keyboard and screen-reader users never land on it.
    let resp = ui.interact(ui.max_rect(), ui.id().with(id), Sense::CLICK | Sense::DRAG);
    if resp.drag_started() {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    if resp.double_clicked() {
        let maximised = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximised));
    }
}

/// A button whose spoken name is longer than the text it has room to show.
fn named_button(ui: &mut Ui, text: &str, name: &str) -> egui::Response {
    let resp = ui.button(text);
    let (enabled, label) = (ui.is_enabled(), name.to_owned());
    resp.widget_info(move || egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, &label));
    resp
}

/// The Saves or Cache row: opens a folder dialog; "Use the default" appears once it was changed.
fn folder_row(ui: &mut Ui, app: &mut App, p: &Palette, label: &str, pick: Pick) {
    let (folder, default_name) = match pick {
        Pick::Saves => (DataFolder::Saves, "data"),
        Pick::Cache => (DataFolder::Cache, "cache"),
        _ => unreachable!("only the Saves and Cache rows"),
    };
    let custom = app.data_folder_value(folder);
    let value = match &custom {
        Ok(Some(path)) => path.clone(),
        Ok(None) => format!("Default · {default_name}"),
        Err(_) => "Unknown · settings unreadable".to_owned(),
    };
    let lower = label.to_lowercase();
    let action = format!("Choose another {lower} folder");
    if w::nav_row(ui, p, label, &value, &action).clicked() {
        app.pick_folder(pick);
    }
    if matches!(custom, Ok(Some(_)))
        && w::text_button(ui, &format!("Use the default {lower} folder")).clicked()
    {
        app.apply_data_dir(folder, "");
    }
}

/// Saves and Cache as two full-width rows in one card, as in the mockups.
fn folder_rows(ui: &mut Ui, app: &mut App, p: &Palette) {
    w::card(ui, p, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        folder_row(ui, app, p, "Saves", Pick::Saves);
        ui.separator();
        folder_row(ui, app, p, "Cache", Pick::Cache);
    });
}

fn game_icon(ui: &mut Ui, app: &App, art: &mut Art, p: &Palette, size: f32) {
    let tex = app
        .game
        .as_ref()
        .and_then(|g| g.icon.clone())
        .and_then(|path| art.game_image(ui.ctx(), &path));
    match tex {
        Some(t) => {
            ui.add(
                egui::Image::new(&t)
                    .fit_to_exact_size(Vec2::splat(size))
                    .corner_radius(CornerRadius::same(8))
                    .alt_text("Game icon"),
            );
        }
        None => {
            ui.add(
                egui::Image::new(&art.mark)
                    .tint(p.text)
                    .fit_to_exact_size(Vec2::splat(size))
                    .alt_text("LarpCity"),
            );
        }
    }
}

fn game_title(app: &App) -> String {
    app.game
        .as_ref()
        .map_or_else(|| "No game selected".to_owned(), |g| g.title.clone())
}

// -------------------------------------------------------------------- frame of the main window

fn top_bar(ctx: &egui::Context, app: &mut App, art: &Art, p: &Palette) {
    egui::TopBottomPanel::top("top-bar")
        .frame(
            egui::Frame::new()
                .fill(p.surface)
                .inner_margin(egui::Margin::symmetric(16, 8)),
        )
        .show(ctx, |ui| {
            drag_area(ui, app, "bar-drag");
            let bar = ui.max_rect();
            // Narrow windows and large text: the tabs keep their glyphs, the search its icon.
            let (compact_tabs, compact_search) = (bar.width() < 760.0, bar.width() < 960.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (page, glyph) in Page::TABS.into_iter().zip(["🏠", "🔌", "☆", "⚙", "🖵"])
                {
                    let selected = app.page == page;
                    let resp = if compact_tabs {
                        w::nav_tab(ui, p, selected, glyph, "", page.label())
                            .on_hover_text(page.label())
                    } else {
                        w::nav_tab(ui, p, selected, glyph, page.label(), page.label())
                    };
                    if resp.clicked() {
                        app.run_action(Action::Go(page));
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    window_buttons(ui, app, p);
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if !app.cfg.system_title_bar {
                        ui.separator();
                    }
                    let search = if compact_search {
                        w::icon_button(ui, "🔍", "Search Launcher (Ctrl+K)")
                    } else {
                        ui.button("🔍 Search Launcher   Ctrl+K")
                    };
                    if search.clicked() {
                        app.search_open = true;
                        app.search_query.clear();
                        app.focus_search = true;
                    }
                });
            });
            // The wordmark sits in the middle of the bar when there is room for it.
            if bar.width() > 1040.0 {
                let (tex, tint) = if app.cfg.theme == Theme::Dark {
                    (&art.wordmark_mono, p.text)
                } else {
                    (&art.wordmark_pink, Color32::WHITE)
                };
                let rect = egui::Rect::from_center_size(bar.center(), Vec2::new(120.0, 36.0));
                ui.put(
                    rect,
                    egui::Image::new(tex)
                        .tint(tint)
                        .fit_to_exact_size(rect.size())
                        .alt_text("larpcity"),
                );
            }
        });
}

/// Reserves the footer bar. Its buttons are added by `footer` after the page, so that
/// Tab goes top bar, page, footer.
fn footer_space(ctx: &egui::Context, p: &Palette) -> egui::Rect {
    egui::TopBottomPanel::bottom("footer")
        .frame(
            egui::Frame::new()
                .fill(p.surface)
                .inner_margin(egui::Margin::symmetric(16, 8)),
        )
        .show(ctx, |ui| {
            ui.set_height(ui.spacing().interact_size.y);
            ui.max_rect()
        })
        .inner
}

fn footer(ui: &mut Ui, rect: egui::Rect, app: &mut App, p: &Palette) {
    let mut ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    ui.set_clip_rect(rect.expand2(Vec2::new(16.0, 8.0)));
    let ui = &mut ui;
    let compact = rect.width() < 760.0;
    let short = |long: &'static str, short: &'static str| if compact { short } else { long };
    if named_button(
        ui,
        short("☕ Support on Ko-fi", "☕ Ko-fi"),
        "Support on Ko-fi",
    )
    .on_hover_text(crate::KOFI_URL)
    .clicked()
    {
        app.open_url(crate::KOFI_URL);
    }
    if named_button(ui, short("🌐 Website", "🌐"), "Website")
        .on_hover_text(crate::WEBSITE_URL)
        .clicked()
    {
        app.open_url(crate::WEBSITE_URL);
    }
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if !app.cfg.system_title_bar {
            let grip = w::resize_grip(ui, p);
            if grip.drag_started() {
                ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(
                    egui::ResizeDirection::SouthEast,
                ));
            }
        }
        let check = named_button(ui, short("⟳ Check for Updates", "⟳"), "Check for Updates")
            .on_hover_text("Looks for a newer LARP version");
        if check.clicked() {
            app.run_action(Action::RefreshReleases);
            if !app.cfg.update_url.trim().is_empty() {
                app.check_update();
            }
        }
        ui.spacing_mut().item_spacing.x = 4.0;
        // Page links, words only.
        for page in [Page::About, Page::Versions] {
            if w::nav_tab(ui, p, app.page == page, "", page.label(), page.label()).clicked() {
                app.run_action(Action::Go(page));
            }
        }
    });
}

/// The running download or install, above the page.
fn task_strip(ui: &mut Ui, app: &mut App, p: &Palette) {
    let Some(task) = &app.task else {
        return;
    };
    use std::sync::atomic::Ordering;
    let (done, total) = (
        task.done.load(Ordering::Relaxed),
        task.total.load(Ordering::Relaxed).max(1),
    );
    let mut cancel = false;
    egui::Frame::new()
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(24, 8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(theme::strong(&task.label));
                let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
                w::progress(ui, p, frac, 240.0);
                ui.label(format!(
                    "{} of {} ({:.0} %)",
                    timefmt::size(done),
                    timefmt::size(total),
                    frac * 100.0
                ));
                cancel = ui.button("Cancel").clicked();
            });
        });
    if cancel {
        task.cancel.store(true, Ordering::Relaxed);
    }
}

/// Messages, as cards in the lower right corner. Each starts with a word for its kind
/// and carries a mark, so the colour of its edge is not what tells them apart. Notes and
/// confirmations leave after a few seconds (not while the pointer or the keyboard is on
/// them); problems stay. Every message is also in the Console.
fn toasts(ctx: &egui::Context, app: &mut App, p: &Palette, above: f32) {
    let hold_id = egui::Id::new("toasts-held");
    let held = ctx.data(|d| d.get_temp::<bool>(hold_id)).unwrap_or(false);
    if !held {
        app.notices
            .retain(|n| n.kind == NoticeKind::Error || n.shown.elapsed().as_secs() < TOAST_SECONDS);
    }
    if app.notices.is_empty() {
        ctx.data_mut(|d| d.insert_temp(hold_id, false));
        return;
    }
    if app.notices.iter().any(|n| n.kind != NoticeKind::Error) {
        ctx.request_repaint_after(Duration::from_millis(500));
    }
    let mut dismiss = None;
    let mut run = None;
    let mut focus_inside = false;
    let width = (ctx.content_rect().width() - 32.0).min(440.0);
    let area = egui::Area::new(egui::Id::new("toasts"))
        .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -above))
        .order(egui::Order::Foreground)
        // Takes clicks so they do not fall through, but is no Tab stop itself.
        .sense(egui::Sense::CLICK)
        .show(ctx, |ui| {
            ui.set_width(width);
            for (i, n) in app.notices.iter().enumerate() {
                let (word, glyph, colour) = match n.kind {
                    NoticeKind::Info => ("Note", "ℹ", p.accent_text),
                    NoticeKind::Success => ("Done", "✔", p.success),
                    NoticeKind::Error => ("Problem", "⚠", p.danger),
                };
                let card = egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin {
                        left: 20,
                        right: 8,
                        top: 8,
                        bottom: 8,
                    })
                    .show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.add_space(5.0);
                                ui.label(RichText::new(glyph).color(colour).size(16.0));
                            });
                            let text_width = (ui.available_width() - 88.0).max(80.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(text_width, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(text_width);
                                    // One line of text sits level with "Dismiss".
                                    ui.spacing_mut().interact_size.y = 20.0;
                                    ui.add_space(6.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(theme::strong(format!("{word}:")).color(colour));
                                        ui.label(&n.text);
                                    });
                                    if let Some(reason) = &n.reason {
                                        ui.label(reason);
                                    }
                                    if let Some((name, action)) = &n.offer {
                                        let offer = ui.button(*name).on_hover_text(
                                            "Makes one zip for a bug report, with personal paths replaced",
                                        );
                                        focus_inside |= offer.has_focus();
                                        if offer.clicked() {
                                            run = Some(action.clone());
                                        }
                                    }
                                    ui.add_space(4.0);
                                },
                            );
                            let close = w::text_button(ui, "Dismiss");
                            focus_inside |= close.has_focus();
                            if close.clicked() {
                                dismiss = Some(i);
                            }
                        });
                    });
                // The coloured edge on the left.
                let r = card.response.rect;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(
                        r.left_top() + Vec2::new(7.0, 8.0),
                        r.left_bottom() + Vec2::new(11.0, -8.0),
                    ),
                    CornerRadius::same(2),
                    colour,
                );
            }
        });
    let held = area.response.contains_pointer() || focus_inside;
    ctx.data_mut(|d| d.insert_temp(hold_id, held));
    if let Some(i) = dismiss {
        app.notices.remove(i);
    }
    if let Some(action) = run {
        app.run_action(action);
    }
}
