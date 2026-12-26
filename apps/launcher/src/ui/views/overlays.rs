// SPDX-License-Identifier: GPL-3.0-or-later
//! The Ctrl+K search, the "are you sure" dialog and the questions of the save sync.

use crate::core::saves::Before;
use crate::core::savesync::Choice;
use crate::core::search;
use crate::core::timefmt;
use crate::ui::app::sync::Dialog;
use crate::ui::app::{App, Confirm};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets as w;
use eframe::egui::{self, Key, WidgetInfo, WidgetType};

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
        Confirm::ClearLeftovers(found) => (
            "Clear the leftovers?",
            crate::ui::app::disk::question(found),
            "Clear them",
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

/// What the save sync cannot settle by itself: which of two versions to go on with,
/// and whether to start before the newest saves have arrived.
pub fn save_sync(ctx: &egui::Context, app: &mut App, p: &Palette) {
    match app.sync.dialog.clone() {
        Some(Dialog::Choose { starting }) => choose_saves(ctx, app, p, starting),
        Some(Dialog::Arriving(why)) => saves_arriving(ctx, app, p, &why),
        None => {}
    }
}

/// The content of a dialog, scrolled where the window is too small for it: with large
/// text every answer must still be in reach.
fn in_window(ctx: &egui::Context, ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let room = (ctx.content_rect().height() - 96.0).max(80.0);
    // Without the lower limit the area stays as small as the dialog's first frame.
    egui::ScrollArea::vertical()
        .min_scrolled_height(room)
        .max_height(room)
        .show(ui, add);
}

/// Whether an answer was chosen. One that Tab reaches is scrolled into view.
fn in_reach(answer: egui::Response) -> bool {
    if answer.gained_focus() {
        answer.scroll_to_me(None);
    }
    answer.clicked()
}

fn choose_saves(ctx: &egui::Context, app: &mut App, p: &Palette, starting: bool) {
    let Some(question) = app.sync.question.clone() else {
        app.sync.dialog = None;
        return;
    };
    let mut choice = None;
    let mut later = false;
    let modal = egui::Modal::new(egui::Id::new("choose-saves")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 64.0).min(520.0));
        in_window(ctx, ui, |ui| {
            ui.label(theme::heavy("Which saves do you want to go on with?").size(20.0));
            ui.label(app.sync.status.text.as_str());
            for side in &question.sides {
                w::card(ui, p, |ui| {
                    let row = egui::vec2(ui.available_width(), 44.0);
                    let sides = egui::Layout::right_to_left(egui::Align::Center);
                    ui.allocate_ui_with_layout(row, sides, |ui| {
                        let resp = ui.button("Use these");
                        let (name, when) = match &side.id {
                            None => (format!("This PC ({})", side.pc_name), "last saved"),
                            Some(_) => (side.pc_name.clone(), "sent"),
                        };
                        let spoken = format!("Use the saves of {name}");
                        resp.widget_info(move || {
                            WidgetInfo::labeled(WidgetType::Button, true, &spoken)
                        });
                        if in_reach(resp) {
                            choice = Some(match &side.id {
                                None => Choice::Here,
                                Some(id) => Choice::There(id.clone()),
                            });
                        }
                        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.label(theme::strong(name));
                            w::muted(
                                ui,
                                p,
                                format!(
                                    "{when} {} · {} · {} files",
                                    timefmt::date_time(side.unix),
                                    timefmt::size(side.bytes),
                                    side.files
                                ),
                            );
                        });
                    });
                });
            }
            w::muted(
                ui,
                p,
                "The ones you do not choose are kept as a backup, under Save backups in Settings.",
            );
            ui.add_space(8.0);
            later = in_reach(ui.button(if starting {
                "Decide later and start with this PC's saves"
            } else {
                "Decide later"
            }));
        });
    });
    if let Some(choice) = choice {
        app.sync_answer(choice);
    } else if later {
        app.sync_later();
    } else if modal.should_close() {
        // Esc: nothing is chosen and nothing starts.
        app.sync.dialog = None;
    }
}

/// PLAY, and the saves were only half replaced.
pub fn unfinished_saves(ctx: &egui::Context, app: &mut App, p: &Palette) {
    let Some(before) = app.unfinished.clone() else {
        return;
    };
    let (rest, back) = match &before {
        Before::Backup(path) => (
            format!(
                "The saves from before are in the backup {}. What is there now is backed up as well before they are restored.",
                path.file_name().unwrap_or_default().to_string_lossy()
            ),
            Some("Restore the backup and play"),
        ),
        Before::Nothing => (
            "There were no saves before that. Set the unfinished ones aside, then bring your saves in again.".to_owned(),
            Some("Set them aside"),
        ),
        Before::Lost => (
            "The backup of the saves from before was not found. Look under Save backups in Settings for another one.".to_owned(),
            None,
        ),
    };
    let (mut restore, mut start, mut cancel) = (false, false, false);
    let modal = egui::Modal::new(egui::Id::new("unfinished-saves")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 64.0).min(480.0));
        in_window(ctx, ui, |ui| {
            ui.label(theme::heavy("Your saves were only half replaced").size(20.0));
            ui.label(format!(
                "The launcher did not get to the end the last time it replaced your saves, for example because it was closed. Some may be missing or of another day, and the game could start anew.\n{rest}"
            ));
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                cancel = in_reach(ui.button("Cancel"));
                start = in_reach(ui.button("Play with what is there"));
                if let Some(back) = back {
                    restore = in_reach(w::primary(ui, p, back));
                }
            });
        });
    });
    if restore {
        app.go_back_to_saves();
    } else if start {
        app.play_with_these_saves();
    } else if cancel || modal.should_close() {
        // Nothing is chosen and nothing starts; the next PLAY asks again.
        app.unfinished = None;
    }
}

fn saves_arriving(ctx: &egui::Context, app: &mut App, p: &Palette, why: &str) {
    let (mut again, mut start, mut cancel) = (false, false, false);
    let modal = egui::Modal::new(egui::Id::new("saves-arriving")).show(ctx, |ui| {
        ui.set_width((ctx.content_rect().width() - 64.0).min(480.0));
        in_window(ctx, ui, |ui| {
            ui.label(theme::heavy("The newest saves have not fully arrived").size(20.0));
            ui.label(format!(
                "Not here yet: {why}.\nWait until your cloud program is done, then look again. If you start now, you play with this PC's saves and will be asked later which ones to keep."
            ));
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                cancel = in_reach(ui.button("Cancel"));
                start = in_reach(ui.button("Start with this PC's saves"));
                again = in_reach(w::primary(ui, p, "Look again"));
            });
        });
    });
    if again {
        app.sync.dialog = None;
        app.play();
    } else if start {
        app.sync_later();
    } else if cancel || modal.should_close() {
        app.sync.dialog = None;
    }
}
