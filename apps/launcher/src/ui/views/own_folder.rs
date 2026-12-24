// SPDX-License-Identifier: GPL-3.0-or-later
//! The question on Home when the launcher sits in a Larp folder it does not use.

use crate::ui::app::{App, Pick};
use eframe::egui::Ui;

pub fn offer(ui: &mut Ui, app: &mut App) {
    if app.running.is_some() || app.task.is_some() {
        return;
    }
    let Some(offer) = app.own_folder.offer.clone() else {
        return;
    };
    let larp = |version: &Option<String>| match version {
        Some(version) => format!("LARP {version}"),
        None => "LARP".to_owned(),
    };
    let (own, used) = (offer.root.display(), offer.used.display());
    let own_larp = larp(&offer.version);
    ui.label(if offer.used_build.is_some() {
        format!(
            "Note: this launcher came with {own_larp} in {own}, but PLAY starts {} in {used}.",
            larp(&offer.used_version)
        )
    } else {
        format!("Note: there is no LARP in {used} any more. This launcher came with {own_larp} in {own}.")
    });
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Use the launcher's folder")
            .on_hover_text("Your settings come along, and you are asked about the saves")
            .clicked()
        {
            app.use_own_folder();
        }
        if offer.used_build.is_none() {
            if ui.button("Choose another Larp folder…").clicked() {
                app.pick_folder(Pick::LarpRoot);
            }
        } else if ui
            .button("Keep the folder in use")
            .on_hover_text("Settings, Game and folders, can change it later")
            .clicked()
        {
            app.keep_larp_root();
        }
    });
    ui.add_space(8.0);
}
