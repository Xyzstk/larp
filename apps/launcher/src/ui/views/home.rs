// SPDX-License-Identifier: GPL-3.0-or-later
//! Home: the banner, the current game, PLAY, statistics and the achievements strip.

use super::{WIDE, game_icon, game_title, padded};
use crate::core::config::{ConsoleProfile, Theme};
use crate::core::{achievements, timefmt};
use crate::ui::app::sync::Dialog;
use crate::ui::app::{Action, App, FOLDERS_SECTION, Page, Pick};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets::{self as w, Art};
use eframe::egui::{self, Align, Layout, RichText, Sense, Ui, Vec2};
use std::time::{Duration, Instant};

pub fn home(ui: &mut Ui, app: &mut App, art: &mut Art, p: &Palette) {
    banner(ui, app, art, p);
    let below = ui.cursor().top();
    padded(ui, |ui| {
        let wide = ui.available_width() >= WIDE;
        title_row(ui, app, art, p, wide);
        ui.add_space(8.0);
        super::own_folder::offer(ui, app);
        play_row(ui, app, p, wide);
        if let Some(gb) = app.small_card_offer() {
            small_card_offer(ui, app, p, gb);
        } else if let Some(advice) = app.gpu.console_advice(app.console_profile()) {
            ui.label(RichText::new(advice).color(p.text_muted));
        }
        if app.shader_heap_too_small() {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Note: the NVIDIA shader heap is too small for LARP, and the game can crash with it.")
                        .color(p.text_muted),
                );
                if w::text_button(ui, "Show how to set it").clicked() {
                    app.go_to_section(FOLDERS_SECTION);
                }
            });
        }
        if app.sys.preflight.power_saver_active == Some(true) {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(
                        "Warning: Windows Power Saver is active. It throttles CPU boost clocks and can increase frame-time stutter. Switch to Balanced or High Performance.",
                    )
                    .color(p.text),
                );
                if w::text_button(ui, "Open Windows Power Settings").clicked() {
                    app.open_power_settings();
                }
            });
        }

        if app.game.is_none() {
            ui.label(
                RichText::new(
                    "Note: no game folder is set. Choose it in Settings, under Game and folders.",
                )
                .color(p.text_muted),
            );
        }
        super::carry::offer(ui, app);
        if let Some(tag) = app.newer_version().map(|r| r.tag.clone()) {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("Note: LARP {tag} is available.")).color(p.text_muted),
                );
                if w::text_button(ui, "See the new version")
                    .on_hover_text("Opens Versions. Nothing is installed until you choose it there.")
                    .clicked()
                {
                    app.run_action(Action::Go(Page::Versions));
                }
            });
        }
        // The message about it leaves while the game covers this window; this stays.
        if let Some(mode) = app.safe_mode {
            ui.label(RichText::new(format!("Note: {}", mode.message())).color(p.text_muted));
        }
        if app.sync.question.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Note: the save sync needs you to choose between two versions.")
                        .color(p.text_muted),
                );
                if w::text_button(ui, "Choose the saves").clicked() {
                    app.sync.dialog = Some(Dialog::Choose { starting: false });
                }
            });
        }
        statistics(ui, app, p);
        achievement_strip(ui, app, p);
    });
    // What the rest of the page needed, for the banner's height in the next frame.
    let needed = ui.cursor().top() - below;
    let id = egui::Id::new(BELOW_BANNER);
    let before: Option<f32> = ui.ctx().data(|d| d.get_temp(id));
    if before.is_none_or(|b| (b - needed).abs() > 0.5) {
        ui.ctx().data_mut(|d| d.insert_temp(id, needed));
        ui.ctx().request_repaint();
    }
}

/// Where the height of everything under the banner is remembered between frames.
const BELOW_BANNER: &str = "home-below-banner";
const PLAYTIME_CACHE: &str = "home-playtime-seconds";
const PLAYTIME_CACHE_TTL: Duration = Duration::from_secs(1);

/// Home is immediate-mode: do not walk every profile directory on every frame.
fn cached_playtime(ctx: &egui::Context, now: Instant, read: impl FnOnce() -> u64) -> u64 {
    let id = egui::Id::new(PLAYTIME_CACHE);
    if let Some((at, seconds)) = ctx.data(|d| d.get_temp::<(Instant, u64)>(id)) {
        let age = now.saturating_duration_since(at);
        if age < PLAYTIME_CACHE_TTL {
            // Only here: a read that asked for the next one would never let Home rest.
            ctx.request_repaint_after(PLAYTIME_CACHE_TTL - age);
            return seconds;
        }
    }

    let seconds = read();
    ctx.data_mut(|d| d.insert_temp(id, (now, seconds)));
    seconds
}

/// The game's own picture, read from the player's folder (or one the player chose).
/// Without one the banner stays low: a glow and the palm mark.
fn banner(ui: &mut Ui, app: &mut App, art: &mut Art, p: &Palette) {
    let width = ui.available_width();
    let picture = app
        .banner()
        .and_then(|path| art.game_image(ui.ctx(), &path));
    // The banner takes what the rest of the page leaves, so the achievements row is
    // not cut off by the footer; in a small window it keeps a strip and the page scrolls.
    let below: f32 = ui
        .ctx()
        .data(|d| d.get_temp(egui::Id::new(BELOW_BANNER)))
        .unwrap_or(440.0);
    let room = ui.clip_rect().height() - below - 8.0;
    let height = if picture.is_some() {
        (width * 0.26).min(320.0).min(room).max(96.0)
    } else {
        (width * 0.2).min(160.0).min(room).max(72.0)
    };
    // Pointer only (a right-click menu); the same choices are in Settings for the keyboard.
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::CLICK);
    match &picture {
        Some(tex) => w::banner(ui, rect, tex, p.bg),
        None => w::empty_banner(ui, rect, p, art, app.cfg.theme == Theme::Dark),
    }
    resp.context_menu(|ui| {
        if ui.button("Change banner…").clicked() {
            app.pick_folder(Pick::Banner);
            ui.close();
        }
        if !app.cfg.banner.is_empty() && ui.button("Use the game's own picture").clicked() {
            app.cfg.banner.clear();
            app.save_cfg();
            ui.close();
        }
    });
}

fn setup_guide(ui: &mut Ui, app: &mut App) {
    if ui
        .button("Open Setup Guide ↗")
        .on_hover_text(crate::SETUP_GUIDE_URL)
        .clicked()
    {
        app.open_url(crate::SETUP_GUIDE_URL);
    }
}

fn version_chip(ui: &mut Ui, app: &mut App) {
    let chip = match (
        app.game
            .as_ref()
            .map(|g| g.version.clone())
            .filter(|v| !v.is_empty()),
        app.larp_version(),
    ) {
        (Some(game), Some(larp)) => format!("Version {game} · LARP {larp}"),
        (Some(game), None) => format!("Version {game} · LARP not installed"),
        (None, Some(larp)) => format!("LARP {larp}"),
        (None, None) => "LARP not installed".to_owned(),
    };
    if ui.button(chip).on_hover_text("Open Versions").clicked() {
        app.run_action(Action::Go(Page::Versions));
    }
}

fn title_row(ui: &mut Ui, app: &mut App, art: &mut Art, p: &Palette, wide: bool) {
    ui.horizontal(|ui| {
        game_icon(ui, app, art, p, 56.0);
        ui.add_space(4.0);
        // Plain words beside the icon: a frame here read like a field to type in.
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(
                theme::strong("CURRENT GAME")
                    .size(11.0)
                    .color(p.text_muted)
                    .extra_letter_spacing(0.8),
            );
            ui.label(theme::heavy(game_title(app)).size(26.0));
        });
        ui.add_space(8.0);
        if wide {
            version_chip(ui, app);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                setup_guide(ui, app)
            });
        }
    });
    if !wide {
        ui.horizontal_wrapped(|ui| {
            version_chip(ui, app);
            setup_guide(ui, app);
        });
    }
}

/// The small graphics card profile, for a card it is made for: nothing changes before the
/// player says so, and one click puts the offer away for good.
fn small_card_offer(ui: &mut Ui, app: &mut App, p: &Palette, gb: u64) {
    ui.add_space(8.0);
    w::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(theme::strong(format!(
            "This graphics card has {gb} GB of memory"
        )));
        ui.label(
            RichText::new(
                "The small graphics card profile helps the game fit into it: 1280x720, lower textures, a shorter draw distance and fewer cars. The game then runs as Series S; Series X and Series S do not share all they keep. Your own settings are kept and come back when you switch the profile off.",
            )
            .color(p.text_muted),
        );
        ui.horizontal(|ui| {
            if w::primary(ui, p, "Use the profile").clicked() {
                app.use_small_card();
            }
            if w::text_button(ui, "No thanks")
                .on_hover_text("The profile stays in Settings, under Performance")
                .clicked()
            {
                app.decline_small_card();
            }
        });
    });
}

/// The console the game is told it runs on. Its label is tied to it by the caller.
fn console_choice(ui: &mut Ui, app: &mut App) -> egui::Response {
    if app.small_card_on() {
        return ui
            .add_enabled_ui(false, |ui| {
                egui::ComboBox::from_id_salt("profile")
                    .width(128.0)
                    .selected_text(app.console_profile().label())
                    .show_ui(ui, |_| {})
                    .response
            })
            .inner
            .on_disabled_hover_text(
                "Set by the small graphics card profile. Switch it off in Settings, under Performance, to choose here.",
            );
    }
    egui::ComboBox::from_id_salt("profile")
        .width(128.0)
        .selected_text(app.cfg.profile.label())
        .show_ui(ui, |ui| {
            for profile in [ConsoleProfile::SeriesX, ConsoleProfile::SeriesS] {
                if ui
                    .selectable_value(&mut app.cfg.profile, profile, profile.label())
                    .changed()
                {
                    app.save_cfg();
                }
            }
        })
        .response
        .on_hover_text("The console profile the game is started with")
}

fn mods_shortcut(ui: &mut Ui, app: &mut App) {
    if w::icon_button(ui, "🔌", "Mods").clicked() {
        app.run_action(Action::Go(Page::Mods));
    }
}

fn settings_shortcut(ui: &mut Ui, app: &mut App) {
    if w::icon_button(ui, "⚙", "Settings").clicked() {
        app.run_action(Action::Go(Page::Settings));
    }
}

fn play_row(ui: &mut Ui, app: &mut App, p: &Palette, wide: bool) {
    ui.horizontal(|ui| {
        if app.running.is_some() {
            if w::primary_pill(ui, p, "■  STOP", 140.0).clicked() {
                app.stop();
            }
        } else if app.copies.starting() {
            ui.add_enabled_ui(false, |ui| w::primary_pill(ui, p, "Copying saves…", 140.0));
        } else if app.sync.starting() {
            ui.add_enabled_ui(false, |ui| {
                w::primary_pill(ui, p, "Checking saves…", 140.0)
            });
            if w::text_button(ui, "Start without waiting")
                .on_hover_text("Starts with the saves on this PC")
                .clicked()
            {
                app.start_without_sync();
            }
        } else if app.larp_installed() {
            let ready = app.can_play();
            let resp = ui
                .add_enabled_ui(ready.is_ok(), |ui| w::primary_pill(ui, p, "▶  PLAY", 140.0))
                .inner;
            if let Err(why) = &ready {
                resp.clone().on_disabled_hover_text(why);
            }
            if resp.clicked() {
                app.play();
            }
        } else if w::primary_pill(ui, p, "⬇  INSTALL LARP", 190.0).clicked() {
            app.run_action(Action::Go(Page::Versions));
        }
        ui.add_space(16.0);
        let now = timefmt::now_unix();
        let playtime = cached_playtime(ui.ctx(), Instant::now(), || {
            crate::core::stats::playtime_seconds(&app.data_dir(), &app.stats)
        });
        let (unlocked, total) = achievements::summary(&app.achievements);
        w::stat(ui, p, "Playtime", &timefmt::duration(playtime));
        ui.add_space(16.0);
        w::stat(
            ui,
            p,
            "Last Played",
            &if app.running.is_some() {
                "Now".to_owned()
            } else {
                timefmt::relative_day(app.stats.last_played(), now)
            },
        );
        ui.add_space(16.0);
        w::stat(
            ui,
            p,
            "Achievements",
            &if total == 0 {
                "—".to_owned()
            } else {
                format!("{unlocked} of {total}")
            },
        );
        if wide {
            // Right-to-left: what is added first sits furthest right.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                settings_shortcut(ui, app);
                mods_shortcut(ui, app);
                ui.add_space(8.0);
                let choice = console_choice(ui, app);
                let label = ui.label("Console");
                choice.labelled_by(label.id);
            });
        }
    });
    if !wide {
        ui.horizontal(|ui| {
            let label = ui.label("Console");
            console_choice(ui, app).labelled_by(label.id);
            mods_shortcut(ui, app);
            settings_shortcut(ui, app);
        });
    }
}

fn statistics(ui: &mut Ui, app: &mut App, p: &Palette) {
    w::heading(ui, p, "Statistics");
    ui.columns(3, |cols| {
        let fps = app
            .stats
            .average_fps()
            .map_or("—".to_owned(), |f| format!("{f:.0}"));
        w::stat(&mut cols[0], p, "Average FPS", &fps);
        w::stat(
            &mut cols[1],
            p,
            "Longest Session",
            &app.stats
                .longest()
                .map_or("—".to_owned(), timefmt::duration),
        );
        w::stat(
            &mut cols[2],
            p,
            "Sessions Played",
            &app.stats.count().to_string(),
        );
    });
    if let Some(last) = app.last_session.clone() {
        ui.horizontal_wrapped(|ui| {
            w::muted(
                ui,
                p,
                format!(
                    "Last run: {}, average {} FPS in the 3D scene.",
                    timefmt::span(last.seconds),
                    last.average_fps
                        .map_or("not measured".to_owned(), |f| format!("{f:.1}"))
                ),
            );
            if w::text_button(ui, "Copy run summary")
                .on_hover_text("A plain-text result to compare with other setups")
                .clicked()
            {
                ui.ctx().copy_text(crate::core::stats::result_card(
                    &last,
                    &app.gpu.summary(),
                    &game_title(app),
                ));
            }
        });
    }
}

/// As many achievement cards as fit in one row; the rest is behind "View all".
fn achievement_strip(ui: &mut Ui, app: &mut App, p: &Palette) {
    ui.add_space(16.0);
    ui.horizontal(|ui| {
        ui.label(
            theme::strong("ACHIEVEMENTS")
                .size(12.0)
                .color(p.text_muted)
                .extra_letter_spacing(0.8),
        );
        if !app.achievements.is_empty() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::text_button(ui, "View all ›")
                    .on_hover_text("Open the Achievements page")
                    .clicked()
                {
                    app.run_action(Action::Go(Page::Achievements));
                }
            });
        }
    });
    ui.separator();
    if app.achievements.is_empty() {
        w::muted(
            ui,
            p,
            "Nothing recorded yet. Progress appears here once LARP writes it while you play.",
        );
        return;
    }
    let gap = ui.spacing().item_spacing.x;
    let avail = ui.available_width();
    let fit = (((avail + gap) / (220.0 + gap)).floor() as usize)
        .clamp(1, 6)
        .min(app.achievements.len());
    // 26: a card's own padding and outline.
    let inner = (avail - gap * (fit as f32 - 1.0)) / fit as f32 - 26.0;
    ui.horizontal(|ui| {
        for a in app.achievements.iter().take(fit) {
            w::card(ui, p, |ui| {
                ui.set_width(inner);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.add(egui::Label::new(theme::strong(a.title())).truncate());
                    // The same height whether it is a bar or a word, so the cards line up.
                    ui.allocate_ui_with_layout(
                        Vec2::new(inner, 18.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            if a.unlocked() {
                                w::muted(ui, p, "Unlocked ✔");
                            } else {
                                w::progress(
                                    ui,
                                    p,
                                    f32::from(a.percent) / 100.0,
                                    (inner - 56.0).max(40.0),
                                );
                                w::muted(ui, p, format!("{} %", a.percent));
                            }
                        },
                    );
                });
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn playtime_cache_avoids_repeated_profile_reads_for_one_second() {
        let ctx = egui::Context::default();
        let start = Instant::now();
        let reads = Cell::new(0u32);

        let first = cached_playtime(&ctx, start, || {
            reads.set(reads.get() + 1);
            120
        });
        let cached = cached_playtime(&ctx, start + Duration::from_millis(999), || {
            reads.set(reads.get() + 1);
            999
        });
        let refreshed = cached_playtime(&ctx, start + Duration::from_secs(1), || {
            reads.set(reads.get() + 1);
            180
        });

        assert_eq!(first, 120);
        assert_eq!(cached, 120);
        assert_eq!(refreshed, 180);
        assert_eq!(reads.get(), 2);
    }

    /// Else an idle launcher would wake up and read every file once a second.
    #[test]
    fn only_a_stored_playtime_asks_for_a_redraw() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let ctx = egui::Context::default();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        ctx.set_request_repaint_callback(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let start = Instant::now();

        cached_playtime(&ctx, start, || 120);
        assert_eq!(asked.load(Ordering::Relaxed), 0);
        cached_playtime(&ctx, start + Duration::from_millis(400), || unreachable!());
        assert_eq!(asked.load(Ordering::Relaxed), 1);
    }
}
