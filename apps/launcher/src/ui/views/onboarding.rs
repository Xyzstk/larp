// SPDX-License-Identifier: GPL-3.0-or-later
//! The first-start steps: game folder, save and cache folders, look, and for a player
//! without settings also how the game opens.

use super::{drag_area, folder_rows, game_icon, game_title, window_buttons};
use crate::core::config::Theme;
use crate::ui::app::first_window::SetupStep;
use crate::ui::app::{App, Pick};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets::{self as w, Art};
use eframe::egui::{self, Align, Key, Layout, RichText, Ui, Vec2};

pub fn show(ctx: &egui::Context, app: &mut App, art: &mut Art, p: &Palette) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new())
        .show(ctx, |ui| {
            let full = ui.max_rect();
            w::glows(ui, full, p, app.cfg.theme == Theme::Dark);
            drag_area(ui, app, "onboarding-drag");
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 32.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.add_space(8.0);
                    ui.spacing_mut().item_spacing.x = 0.0;
                    window_buttons(ui, app, p);
                },
            );
            let page = w::scroll().auto_shrink([false, false]).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space((full.height() * 0.14).max(8.0));
                    let steps = app.setup_steps();
                    let at = app.onboarding_step.min(steps.len() - 1);
                    match steps[at] {
                        SetupStep::Folder => step_folder(ui, app, art, p),
                        SetupStep::Game => step_game(ui, app, art, p),
                        SetupStep::Window => step_window(ui, app, p),
                        SetupStep::Look => step_look(ui, app, art, p),
                    }
                    ui.add_space(32.0);
                    // The pager says where you are in words as well as dots.
                    let of = app.setup_steps().len();
                    let at = app.onboarding_step.min(of - 1);
                    w::pager(ui, p, at, of);
                    w::muted(ui, p, format!("Step {} of {of}", at + 1));
                    ui.add_space(16.0);
                });
            });
            w::scroll_bar(ui, p, &page, "Page scroll bar");
        });
}

fn title(ui: &mut Ui, text: &str) {
    ui.add_space(8.0);
    ui.label(theme::heavy(text).size(34.0));
    ui.add_space(4.0);
}

/// A centred row of the given width, or a centred column when the window is too narrow for it.
fn centred_row(ui: &mut Ui, width: f32, height: f32, add: impl FnOnce(&mut Ui)) {
    if ui.available_width() >= width {
        ui.allocate_ui_with_layout(
            Vec2::new(width, height),
            Layout::left_to_right(Align::Center),
            add,
        );
    } else {
        ui.vertical_centered(add);
    }
}

fn step_folder(ui: &mut Ui, app: &mut App, art: &Art, p: &Palette) {
    ui.add(
        egui::Image::new(&art.mark)
            .tint(p.text)
            .fit_to_exact_size(Vec2::splat(72.0))
            .alt_text("LarpCity"),
    );
    title(ui, "Select Your Game Folder");
    ui.label(
        RichText::new("Choose the folder containing appxmanifest.xml and your game executable.")
            .color(p.text_muted),
    );
    ui.add_space(16.0);
    centred_row(ui, 350.0, 46.0, |ui| {
        if w::primary_pill(ui, p, "Choose Folder", 190.0).clicked() {
            app.pick_folder(Pick::Game);
        }
        if w::secondary_pill(ui, "Find it for me")
            .on_hover_text("Looks in the XboxGames folder of each drive")
            .clicked()
        {
            app.find_game();
        }
    });
    ui.add_space(16.0);
    let found = app.manifest_found();
    let mut go = false;
    centred_row(ui, 740.0, 36.0, |ui| {
        let width = (ui.available_width() - 320.0).clamp(220.0, 420.0);
        let edit = w::labelled_edit(
            ui,
            p,
            "Or type the folder path:",
            &mut app.path_input,
            "D:\\Games\\MyGame",
            width,
        );
        go = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        // The filled button is the one that will work.
        go |= if found == Some(true) {
            w::primary(ui, p, "Use this folder").clicked()
        } else {
            ui.button("Use this folder").clicked()
        };
    });
    // Said in words under the field while typing, before anything is pressed.
    match found {
        Some(true) => {
            status(ui, p, "✔", p.success, "appxmanifest.xml found");
        }
        Some(false) => {
            w::muted(ui, p, "appxmanifest.xml not found here");
        }
        None => {}
    }
    if go && !app.path_input.trim().is_empty() {
        let dir = app.path_input.clone();
        if app.choose_game_dir(&dir) {
            app.onboarding_step = 1;
        }
    }
    if app.found_games.len() > 1 {
        ui.add_space(8.0);
        w::muted(ui, p, "More than one game was found. Choose one:");
        let mut chosen = None;
        for g in &app.found_games {
            let text = format!("{}  ·  {}", g.title, g.dir.display());
            if ui.button(text).clicked() {
                chosen = Some(g.dir.to_string_lossy().into_owned());
            }
        }
        if let Some(dir) = chosen {
            app.path_input = dir.clone();
            if app.choose_game_dir(&dir) {
                app.found_games.clear();
                app.onboarding_step = 1;
            }
        }
    }
    if let Some(e) = &app.onboarding_error {
        ui.add_space(8.0);
        status(ui, p, "⚠", p.danger, &format!("Problem: {e}"));
    }
}

fn step_game(ui: &mut Ui, app: &mut App, art: &mut Art, p: &Palette) {
    game_icon(ui, app, art, p, 88.0);
    title(ui, &game_title(app));
    ui.add_space(8.0);
    let width = ui.available_width().min(460.0);
    ui.allocate_ui(Vec2::new(width, 0.0), |ui| folder_rows(ui, app, p));
    ui.add_space(16.0);
    centred_row(ui, 282.0, 46.0, |ui| {
        if w::secondary_pill(ui, "Back").clicked() {
            app.onboarding_step = 0;
        }
        if w::primary_pill(ui, p, "Continue", 190.0).clicked() {
            app.onboarding_step = 2;
        }
    });
}

fn step_window(ui: &mut Ui, app: &mut App, p: &Palette) {
    title(ui, "How Should the Game Open?");
    ui.label(RichText::new("Continue uses the answer with the check mark.").color(p.text_muted));
    ui.add_space(16.0);
    centred_row(ui, 484.0, 200.0, |ui| {
        ui.spacing_mut().item_spacing.x = 24.0;
        for (full, name, what) in [
            (true, "Full screen", "The game fills the whole screen."),
            (false, "Window", "The game opens in a window, and you still see your desktop around it."),
        ] {
            ui.allocate_ui_with_layout(
                Vec2::new(230.0, 200.0),
                Layout::top_down(Align::Center),
                |ui| {
                    let selected = app.first_window.full_screen == full;
                    if w::window_card(ui, p, full, selected, name).clicked() {
                        app.first_window.full_screen = full;
                    }
                    ui.label(theme::strong(name));
                    ui.label(RichText::new(what).color(p.text_muted));
                },
            );
        }
    });
    ui.label("You can change this at any time: in Settings under Window mode, or with Alt+Enter while you play.");
    ui.add_space(16.0);
    centred_row(ui, 282.0, 46.0, |ui| {
        if w::secondary_pill(ui, "Back").clicked() {
            app.onboarding_step -= 1;
        }
        if w::primary_pill(ui, p, "Continue", 190.0).clicked() {
            app.onboarding_step += 1;
        }
    });
}

fn step_look(ui: &mut Ui, app: &mut App, art: &Art, p: &Palette) {
    let dark = app.cfg.theme == Theme::Dark;
    ui.label(RichText::new(if dark { "🌙" } else { "☀" }).size(64.0));
    title(ui, "Choose Your Look");
    ui.add_space(8.0);
    // The two cards are one centred pair, each with its name under it.
    centred_row(ui, 424.0, 156.0, |ui| {
        ui.spacing_mut().item_spacing.x = 24.0;
        for (look, name) in [(Theme::Light, "Light"), (Theme::Dark, "Dark")] {
            ui.allocate_ui_with_layout(
                Vec2::new(200.0, 156.0),
                Layout::top_down(Align::Center),
                |ui| {
                    let selected = app.cfg.theme == look;
                    if w::look_card(ui, p, art, look == Theme::Dark, selected, name).clicked() {
                        app.cfg.theme = look;
                    }
                    ui.label(theme::strong(name));
                },
            );
        }
    });
    ui.add_space(16.0);
    centred_row(ui, 282.0, 46.0, |ui| {
        if w::secondary_pill(ui, "Back").clicked() {
            app.onboarding_step = app.setup_steps().len() - 2;
        }
        if w::primary_pill(ui, p, "Get Started", 190.0).clicked() {
            app.finish_onboarding();
        }
    });
}

/// A line of status on the glowing background: the words in the text colour, which
/// keeps its contrast over the glows, and only the mark in colour.
fn status(ui: &mut Ui, p: &Palette, mark: &str, colour: egui::Color32, text: &str) {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::FontId::proportional(14.5);
    job.append(mark, 0.0, egui::TextFormat::simple(font.clone(), colour));
    job.append(text, 6.0, egui::TextFormat::simple(font, p.text));
    job.wrap.max_width = ui.available_width().min(560.0);
    job.halign = Align::Center;
    ui.label(job);
}
