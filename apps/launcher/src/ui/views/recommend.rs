// SPDX-License-Identifier: GPL-3.0-or-later
//! The recommended settings: their row on the Settings page, and the review that
//! shows every change before it is made.

use crate::core::recommend::{label, shown, text};
use crate::ui::app::App;
use crate::ui::theme::{self, Palette};
use crate::ui::widgets as w;
use eframe::egui::{self, Ui};

/// The first row of the Settings page.
pub fn row(ui: &mut Ui, app: &mut App, p: &Palette) {
    w::field(
        ui,
        p,
        "Recommended settings",
        "",
        "What players with a card like yours report as working best. You see every change first, and can undo it.",
        "",
        |ui, _| {
            ui.horizontal_wrapped(|ui| {
                if w::primary(ui, p, "Use recommended settings").clicked() {
                    app.review_recommended();
                }
                if app.undo_offered()
                    && ui.button("Put my settings back").clicked()
                {
                    app.undo_recommended();
                }
            });
            w::muted(ui, p, format!("Your card: {}", app.gpu.summary()));
        },
    );
}

pub fn review(ctx: &egui::Context, app: &mut App, p: &Palette) {
    let Some(mut review) = app.recommended.clone() else {
        return;
    };
    let window = ctx.content_rect();
    let mut choice = None;
    let modal = egui::Modal::new(egui::Id::new("recommended")).show(ctx, |ui| {
        ui.set_width((window.width() - 64.0).min(560.0));
        ui.label(theme::heavy(text("recommend.title")).size(20.0));
        w::muted(ui, p, review.card.as_str());
        if let Some(why) = review.again {
            ui.label(theme::strong(format!(
                "{why} Nothing was set. This is the list as it is now."
            )));
        }
        ui.add_space(8.0);
        // The buttons stay in the window however long the list is.
        let list = w::scroll()
            .max_height((window.height() - 240.0).max(120.0))
            .show(ui, |ui| {
                w::page_keys(ui);
                for item in &mut review.items {
                    let key = item.change.line.key;
                    let name = label(key);
                    let now = shown(key, &item.change.from);
                    if let Some(why) = &item.left {
                        ui.label(theme::strong(format!("{name}: not changed")));
                        w::muted(ui, p, why.as_str());
                    } else {
                        let to = shown(key, item.change.line.value);
                        ui.checkbox(&mut item.on, theme::strong(format!("{name}: {to}")));
                        w::muted(ui, p, format!("Now: {now}. {}", text(item.change.line.why)));
                        if key == "console" {
                            w::muted(ui, p, "The launcher chooses the console at every start. F10 cannot change it.");
                        }
                        if let Some(note) = item.note {
                            w::muted(ui, p, note);
                        }
                    }
                    ui.add_space(8.0);
                }
            });
        w::scroll_bar(ui, p, &list, "Recommended settings scroll bar");
        ui.add_space(8.0);
        let any = review.items.iter().any(|i| i.on && i.left.is_none());
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                choice = Some(false);
            }
            ui.add_enabled_ui(any, |ui| {
                if w::primary(ui, p, "Set these").clicked() {
                    choice = Some(true);
                }
            });
        });
    });
    if choice == Some(true) {
        app.recommended = None;
        app.apply_recommended(&review);
    } else if choice == Some(false) || modal.should_close() {
        app.recommended = None;
    } else {
        app.recommended = Some(review);
    }
}
