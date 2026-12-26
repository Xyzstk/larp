// SPDX-License-Identifier: GPL-3.0-or-later
//! The "Disk space" row in Settings: what the folders that grow take, and a button for
//! what is left over in them.

use crate::core::timefmt;
use crate::ui::app::{App, Confirm};
use crate::ui::theme::Palette;
use crate::ui::widgets as w;
use eframe::egui::{self, Ui};

pub fn settings_row(ui: &mut Ui, app: &mut App, p: &Palette) {
    w::field(
        ui,
        p,
        "Disk space",
        "",
        "What LARP and the launcher keep on this PC. Leftovers are compiled shaders of older drivers and versions. If you clear more of the cache by hand, the next start takes as long as the very first one.",
        "",
        |ui, _| {
            match app.disk.usage.clone() {
                None => {
                    w::muted(ui, p, if app.running.is_some() || app.task.is_some() {
                        "Counted when the game or the current job has ended."
                    } else {
                        "Counting…"
                    });
                }
                Some(usage) => {
                    for line in &usage.lines {
                        let least = if line.size.at_least { "at least " } else { "" };
                        ui.label(format!("{}: {least}{}", line.name, timefmt::size(line.size.bytes)));
                    }
                    if app.disk.counting() {
                        w::muted(ui, p, "Counting again…");
                    }
                    let found = usage.leftovers;
                    if found.folders == 0 {
                        w::muted(ui, p, "Nothing is left over from older drivers or versions.");
                    } else {
                        let why = app.cannot_clear();
                        let button = egui::Button::new(format!(
                            "Clear {} of leftovers…",
                            timefmt::size(found.bytes)
                        ));
                        if ui
                            .add_enabled(why.is_none(), button)
                            .on_hover_text("Asks first")
                            .on_disabled_hover_text(why.unwrap_or_default())
                            .clicked()
                        {
                            app.confirm = Some(Confirm::ClearLeftovers(found));
                        }
                    }
                }
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!app.disk.counting(), egui::Button::new("Count again"))
                    .clicked()
                {
                    app.count_disk();
                }
                if ui.button("Open cache folder").clicked() {
                    let dir = app.places().cache;
                    app.open_folder(&dir);
                }
            });
        },
    );
}
