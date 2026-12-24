// SPDX-License-Identifier: GPL-3.0-or-later
//! The "Check game files" row in Settings and its result, file by file.

use crate::core::timefmt;
use crate::ui::app::App;
use crate::ui::theme::{self, Palette};
use crate::ui::widgets as w;
use eframe::egui::{self, RichText, Ui};
use larp_archives::{LIMITS, Mode, QUICK_LIMITS};

pub fn settings_row(ui: &mut Ui, app: &mut App, p: &Palette) {
    w::field(
        ui,
        p,
        "Game files",
        "",
        "Looks for .rpf files that are missing, cut off or partly empty after an interrupted copy; the game crashes on those. The files are only read.",
        "",
        |ui, _| {
            let mut mode = None;
            ui.add_enabled_ui(app.task.is_none() && app.running.is_none(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button("Check game files")
                        .on_hover_text("Reads samples of each file; takes seconds on an SSD")
                        .clicked()
                    {
                        mode = Some(Mode::Quick);
                    }
                    if ui
                        .button("Check every byte (slow)")
                        .on_hover_text("Reads the files completely, which takes minutes; you can cancel it")
                        .clicked()
                    {
                        mode = Some(Mode::Full);
                    }
                });
            });
            if let Some(mode) = mode {
                app.check_files(mode);
            }
        },
    );
    result(ui, app, p);
}

fn result(ui: &mut Ui, app: &App, p: &Palette) {
    // The result of another folder says nothing about this one.
    let Some(checked) = app
        .checked
        .as_ref()
        .filter(|c| app.game.as_ref().is_some_and(|g| g.dir == c.folder))
    else {
        return;
    };
    let files = &checked.report.files;
    let problems = checked.report.problems().count();
    ui.label(theme::strong(if problems == 0 {
        format!("Done: {} files checked, no damage found.", files.len())
    } else {
        format!("Problem: {problems} of {} files.", files.len())
    }));
    for file in checked.report.problems() {
        ui.label(
            RichText::new(format!("Problem: {}: {}", file.name, file.verdict.text()))
                .color(p.danger),
        );
        ui.label(file.verdict.advice());
    }
    egui::CollapsingHeader::new("Every file checked")
        .id_salt("files-checked")
        .show(ui, |ui| {
            for file in files {
                ui.label(format!(
                    "{} ({}): {}",
                    file.name,
                    timefmt::size(file.size),
                    file.verdict.text()
                ));
            }
        });
    w::muted(ui, p, LIMITS);
    if checked.report.mode == Mode::Quick {
        w::muted(ui, p, QUICK_LIMITS);
    }
    ui.add_space(8.0);
}
