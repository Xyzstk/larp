// SPDX-License-Identifier: GPL-3.0-or-later
//! The cache of an older version: the offer on Home and the row in Settings.

use crate::ui::app::{App, Pick};
use crate::ui::theme::Palette;
use crate::ui::widgets::{self as w, CONTROL_WIDTH};
use eframe::egui::{Key, Ui};

/// Shown while this Larp folder has no cache to speak of and an older one was found.
pub fn offer(ui: &mut Ui, app: &mut App) {
    if app.running.is_some() || app.task.is_some() {
        return;
    }
    let Some(found) = app.carry.offer.clone() else {
        return;
    };
    ui.label(format!(
        "Note: this version starts without the shaders you have already compiled, which causes stutters. There is a shader cache of {}.",
        found.name()
    ));
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Copy the old shader cache…")
            .on_hover_text("Shows its size first; nothing is copied before you agree")
            .clicked()
        {
            app.measure_cache(found);
        }
        if ui.button("Choose another folder…").clicked() {
            app.pick_folder(Pick::OldCache);
        }
        if w::text_button(ui, "No thanks")
            .on_hover_text("Settings, Game and folders, still has it")
            .clicked()
        {
            app.decline_cache();
        }
    });
}

pub fn settings_row(ui: &mut Ui, app: &mut App, p: &Palette) {
    w::field(
        ui,
        p,
        "Copy an old shader cache",
        "",
        "For a new version in a new folder: copies the compiled shaders of the older Larp folder, so the game does not have to compile them again. You see the size first, and the other folder is not changed.",
        "",
        |ui, label| {
            ui.horizontal_wrapped(|ui| {
                let edit = ui
                    .add(
                        w::edit(&mut app.carry.input, CONTROL_WIDTH)
                            .hint_text(w::hint(p, "the old Larp folder, or its cache folder")),
                    )
                    .labelled_by(label);
                let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if (ui.button("Look for a cache").clicked() || entered)
                    && !app.carry.input.trim().is_empty()
                {
                    let dir = app.carry.input.clone();
                    app.look_for_cache_in(&dir);
                }
                if ui.button("Choose the old folder…").clicked() {
                    app.pick_folder(Pick::OldCache);
                }
            });
        },
    );
}
