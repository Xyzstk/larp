// SPDX-License-Identifier: GPL-3.0-or-later
//! The Ctrl+K search and the "are you sure" dialog.

use crate::core::search;
use crate::core::timefmt;
use crate::ui::app::{App, Confirm};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets as w;
use eframe::egui::{self, Key};

pub fn search(ctx: &egui::Context, app: &mut App, p: &Palette) {
    if !app.search_open {
        return;
    }
    let entries = app.search_entries();
    let hits = search::search(&entries, &app.search_query, 9);
    let mut run = None;
    let modal = egui::Modal::new(egui::Id::new("search")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 64.0).min(560.0));
        ui.spacing_mut().item_spacing.y = 8.0;
        let l = ui.label(theme::strong("Search Launcher"));
        let edit = ui
            .add(
                w::edit(&mut app.search_query, f32::INFINITY)
                    .hint_text(w::hint(p, "Type a page, an action or a setting")),
            )
            .labelled_by(l.id);
        if app.focus_search {
            edit.request_focus();
            app.focus_search = false;
        }
        if edit.changed() {
            app.search_selected = 0;
        }
        let (down, up, enter) = ui.input(|i| {
            (
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::Enter),
            )
        });
        if down {
            app.search_selected = (app.search_selected + 1).min(hits.len().saturating_sub(1));
        }
        if up {
            app.search_selected = app.search_selected.saturating_sub(1);
        }
        ui.add_space(4.0);
        if hits.is_empty() {
            w::muted(ui, p, "Nothing matches.");
        }
        ui.spacing_mut().item_spacing.y = 2.0;
        for (i, hit) in hits.iter().enumerate() {
            let selected = i == app.search_selected;
            if w::search_row(ui, p, selected, &hit.title, &hit.hint).clicked()
                || (selected && enter)
            {
                run = Some(hit.action.clone());
            }
        }
        ui.add_space(4.0);
        w::muted(ui, p, "Up and Down to choose, Enter to open, Esc to close");
    });
    if let Some(action) = run {
        app.search_open = false;
        app.run_action(action);
    } else if modal.should_close() {
        app.search_open = false;
    }
}

pub fn confirm(ctx: &egui::Context, app: &mut App, p: &Palette) {
    let Some(what) = app.confirm.clone() else {
        return;
    };
    let (title, body, yes) = match &what {
        Confirm::RestoreSaves(path) => (
            "Restore this backup?",
            format!(
                "Your current saves are backed up first, then replaced by {}.",
                path.file_name().unwrap_or_default().to_string_lossy()
            ),
            "Restore",
        ),
        Confirm::CarryCache(plan) => (
            "Copy this shader cache?",
            crate::ui::app::carry::question(plan),
            "Copy it",
        ),
        Confirm::BringInSaves(found) => (
            "Bring in these saves?",
            format!(
                "Found in {}: {} files, {}, last saved {}.\nThey are copied to {}. If there are saves already, those are backed up first and then replaced. The folder they come from is not changed.",
                found.folder.display(),
                found.files,
                timefmt::size(found.bytes),
                timefmt::date_time(found.newest_unix),
                app.saves_folder().display()
            ),
            "Copy them",
        ),
        Confirm::Rollback => (
            "Go back to the previous version?",
            "The program files of the last update are put back. Saves, cache and your settings are not touched.".to_owned(),
            "Go back",
        ),
        Confirm::ResetSettings => (
            "Reset LARP settings?",
            "Every setting on this page returns to LARP's default. What is set in the F10 menu for these goes back too. Everything else in the files is kept.".to_owned(),
            "Reset",
        ),
        Confirm::PutSettingsBack => (
            "Go back to the other console too?",
            "The recommended settings changed the console, and you have saves. The two consoles do not share all they keep. If you go on, the console goes back with the other settings.".to_owned(),
            "Put all back",
        ),
    };
    let mut choice = None;
    let modal = egui::Modal::new(egui::Id::new("confirm")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 64.0).min(440.0));
        ui.label(theme::heavy(title).size(20.0));
        ui.label(body);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                choice = Some(false);
            }
            if w::primary(ui, p, yes).clicked() {
                choice = Some(true);
            }
        });
    });
    match choice {
        Some(true) => {
            app.confirm = None;
            app.confirmed(what);
        }
        Some(false) => app.confirm = None,
        None if modal.should_close() => app.confirm = None,
        None => {}
    }
}
