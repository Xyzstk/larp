// SPDX-License-Identifier: GPL-3.0-or-later
//! Mods, Achievements, Console, Versions and About.

use crate::core::mods::Place;
use crate::core::releases::Kind as AssetKind;
use crate::core::settings_schema::Setting;
use crate::core::{achievements as progress, catalog, install, timefmt};
use crate::ui::app::{Action, App, Confirm, ModsTab, NoticeKind, Pick};
use crate::ui::theme::{self, Palette};
use crate::ui::widgets::{self as w, Art};
use eframe::egui::{
    self, Align, CornerRadius, Layout, RichText, Stroke, StrokeKind, Ui, Vec2, WidgetInfo,
    WidgetType,
};

pub fn mods(ui: &mut Ui, app: &mut App, p: &Palette) {
    ui.heading("Mods");
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        for (tab, text, name) in [
            (ModsTab::Installed, "Installed", "Installed mods"),
            (ModsTab::Browse, "Browse mods", "Browse mods"),
        ] {
            if w::nav_tab(ui, p, app.mods_tab == tab, "", text, name).clicked() {
                app.mods_tab = tab;
            }
        }
    });
    ui.add_space(8.0);
    match app.mods_tab {
        ModsTab::Installed => installed_mods(ui, app, p),
        ModsTab::Browse => browse_mods(ui, app, p),
    }
}

fn installed_mods(ui: &mut Ui, app: &mut App, p: &Palette) {
    let no_mods = Setting::by_key("LARP_NO_MODS").expect("setting");
    // On Linux LARP's start script does not pass the switch on: it is shown, switched off.
    let no_mods_unused = app.setting_unused(no_mods);
    w::muted(
        ui,
        p,
        format!(
            "LARP loads the .dll and .asi files in three folders: {}, {} and {}. Switching one off renames it to .off so it is skipped; nothing is deleted.{}",
            Place::Larp.label(),
            Place::Bin.label(),
            Place::Profile.label(),
            if no_mods_unused.is_none() {
                " \"Start without any mods\" makes LARP skip all three."
            } else {
                ""
            }
        ),
    );
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if ui.button("Open mods folder").clicked() {
            app.run_action(Action::OpenMods);
        }
        if ui.button("Refresh").clicked() {
            app.reload_files();
        }
        ui.add_space(8.0);
        let mut off = app.setting_value(no_mods).as_deref() == Some("1");
        let name = "Start without any mods";
        let about = no_mods_unused.unwrap_or(
            "Writes LARP_NO_MODS=1: LARP then loads nothing from any of the three folders. Your mods stay as they are.",
        );
        let changed = ui
            .add_enabled_ui(no_mods_unused.is_none(), |ui| {
                w::toggle(ui, p, &mut off, name, name)
                    .on_hover_text(about)
                    .on_disabled_hover_text(about)
                    .changed()
            })
            .inner;
        if changed {
            app.set_setting(no_mods, off.then_some("1"));
        }
    });
    if let Some(why) = no_mods_unused {
        w::muted(ui, p, format!("Start without any mods: {why}"));
    }
    ui.add_space(4.0);
    // Where a file dropped on the page goes.
    ui.horizontal_wrapped(|ui| {
        w::muted(ui, p, "Dropped files go to");
        let target = app.drop_target();
        for place in Place::ALL {
            if app.mod_folders.get(place).is_none() {
                continue;
            }
            let selected = target == place;
            let resp = ui
                .radio(selected, place.label())
                .on_hover_text(place.about());
            let name = format!("Add dropped files to {}", place.label());
            resp.widget_info(move || {
                WidgetInfo::selected(WidgetType::RadioButton, true, selected, &name)
            });
            if resp.clicked() && !selected {
                app.cfg.mods_drop = place;
                app.save_cfg();
            }
        }
    });
    if let Some(hook) = &app.bin_hook {
        ui.add_space(8.0);
        w::card(ui, p, |ui| {
            ui.set_width(ui.available_width());
            ui.label(theme::strong("Script hook installed in bin\\"));
            w::muted(ui, p, hook.note());
        });
    }
    ui.add_space(8.0);
    let mut toggle = None;
    let mut open = None;
    if app.mods.is_empty() {
        w::card(ui, p, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(24.0);
                ui.label(theme::strong("No mods yet"));
                w::muted(
                    ui,
                    p,
                    "Drop .dll or .asi files here, or put them in the mods folder.",
                );
                ui.add_space(8.0);
                if ui.button("Open the mods folder").clicked() {
                    app.run_action(Action::OpenMods);
                }
                ui.add_space(24.0);
            });
        });
    } else {
        // Folder by folder, in the order LARP reads them. A folder without mods is
        // named above and in the choice of where dropped files go; it gets no list.
        for place in Place::ALL {
            let Some(dir) = app.mod_folders.get(place) else {
                continue;
            };
            let rows: Vec<usize> = (0..app.mods.len())
                .filter(|i| app.mods[*i].place == place)
                .collect();
            if rows.is_empty() {
                continue;
            }
            ui.horizontal(|ui| {
                ui.label(theme::strong(place.label()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let resp = w::text_button(ui, "Open folder");
                    let name = format!("Open folder {}", place.label());
                    resp.widget_info(move || WidgetInfo::labeled(WidgetType::Button, true, &name));
                    if resp.clicked() {
                        open = Some(dir.to_owned());
                    }
                });
            });
            w::muted(ui, p, place.about());
            // One compact row a mod: the switch with its name, the size on the right.
            w::card(ui, p, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 4.0;
                for (n, i) in rows.iter().enumerate() {
                    let m = &app.mods[*i];
                    if n > 0 {
                        ui.separator();
                    }
                    // Said with its folder where the same name could be in another.
                    let name = if place == Place::Larp {
                        m.name.clone()
                    } else {
                        format!("{} in {}", m.name, place.label())
                    };
                    ui.horizontal(|ui| {
                        let mut on = m.enabled;
                        if w::toggle(ui, p, &mut on, &name, &m.name).changed() {
                            toggle = Some((*i, on));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            w::muted(ui, p, timefmt::size(m.size));
                        });
                    });
                    if let Some(first) = m.shadowed_by {
                        w::muted(
                            ui,
                            p,
                            format!(
                                "Not loaded: {} has a file of the same name, and LARP takes that one.",
                                first.label()
                            ),
                        );
                    }
                }
            });
            ui.add_space(8.0);
        }
        w::muted(ui, p, "Drop .dll or .asi files on this page to add them.");
    }
    if let Some((i, on)) = toggle {
        if app.running.is_some() {
            app.notify(NoticeKind::Error, "Close the game before changing mods.");
        } else if let Err(e) = crate::core::mods::set_enabled(&app.mods[i], on) {
            app.notify(NoticeKind::Error, e);
        }
        app.reload_files();
    }
    if let Some(dir) = open {
        app.open_folder(&dir);
    }
    // Files held over the window: say what letting go will do.
    if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
        let area = ui.clip_rect().shrink(12.0);
        ui.painter()
            .rect_filled(area, CornerRadius::same(10), p.surface.gamma_multiply(0.92));
        ui.painter().rect_stroke(
            area,
            CornerRadius::same(10),
            Stroke::new(2.0_f32, p.accent_text),
            StrokeKind::Inside,
        );
        ui.painter().text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            format!("Drop to add to {}", app.drop_target().label()),
            egui::FontId::new(20.0, theme::bold()),
            p.text,
        );
    }
}

/// Links to mods made by other people. Nothing here downloads or installs anything:
/// a button opens the author's own page in the browser.
fn browse_mods(ui: &mut Ui, app: &mut App, p: &Palette) {
    w::muted(
        ui,
        p,
        "Mods made by other people. Each button opens the author's own page in your browser. The launcher does not download, install or check any of them, and none ships with it: read the page before you install anything, and back up your saves first.",
    );
    let mut open = None;
    for (category, entries) in catalog::built_in().by_category() {
        w::heading(ui, p, category);
        w::card(ui, p, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            for (n, m) in entries.iter().enumerate() {
                if n > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    // The button takes its place on the right first; the words wrap in what is left.
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        let resp = ui.button("Open page").on_hover_text(m.url.as_str());
                        let name = format!("Open page: {}", m.name);
                        resp.widget_info(move || {
                            WidgetInfo::labeled(WidgetType::Button, true, &name)
                        });
                        if resp.clicked() {
                            open = Some(m.url.clone());
                        }
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(theme::strong(m.name.as_str()));
                                w::muted(ui, p, format!("by {}", m.author));
                            });
                            ui.label(m.about.as_str());
                            let mut facts = format!("Licence: {}.", m.licence);
                            if !m.needs.is_empty() {
                                facts.push_str(&format!(" Needs {}.", m.needs));
                            }
                            w::muted(ui, p, facts);
                            if !m.note.is_empty() {
                                w::muted(ui, p, format!("Note: {}", m.note));
                            }
                        });
                    });
                });
            }
        });
    }
    if let Some(url) = open {
        app.open_url(&url);
    }
}

pub fn achievements(ui: &mut Ui, app: &mut App, art: &mut Art, p: &Palette) {
    ui.heading("Achievements");
    let (unlocked, total) = progress::summary(&app.achievements);
    w::muted(
        ui,
        p,
        "Local progress recorded by LARP on this PC. The launcher ships no names or pictures: they come from an achievement pack folder you supply (achievements.json and icons), otherwise only numbers are shown.",
    );
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(theme::strong(format!("{unlocked} of {total} unlocked")));
        ui.add_space(8.0);
        if ui.button("Choose pack folder").clicked() {
            app.pick_folder(Pick::AchievementPack);
        }
        if !app.cfg.achievements_pack.is_empty() {
            if w::text_button(ui, "Remove pack").clicked() {
                app.cfg.achievements_pack.clear();
                app.save_cfg();
                app.reload_files();
            }
            w::muted(ui, p, app.cfg.achievements_pack.clone());
        }
    });
    ui.add_space(8.0);
    if let Some(why) = &app.achievement_names {
        w::card(ui, p, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(theme::strong("Names not installed"));
            w::muted(ui, p, why.as_str());
        });
        ui.add_space(8.0);
    }
    for a in &app.achievements {
        w::card(ui, p, |ui| {
            // One row of fixed height: everything in it is centred on the same line.
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 44.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    if let Some(tex) = a
                        .icon
                        .as_ref()
                        .and_then(|path| art.game_image(ui.ctx(), path))
                    {
                        ui.add(
                            egui::Image::new(&tex)
                                .fit_to_exact_size(Vec2::splat(44.0))
                                .corner_radius(CornerRadius::same(8))
                                .alt_text(""),
                        );
                    }
                    match &a.description {
                        Some(d) => {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.add_space(4.0);
                                ui.label(theme::strong(a.title()));
                                w::muted(ui, p, d.clone());
                            });
                        }
                        None => {
                            ui.label(theme::strong(a.title()));
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // The number has a column of its own, to the right of the bar.
                        ui.allocate_ui_with_layout(
                            Vec2::new(96.0, 20.0),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                ui.set_width(96.0);
                                if a.unlocked() {
                                    ui.label(RichText::new("Unlocked ✔").color(p.success));
                                } else {
                                    ui.label(format!("{} %", a.percent));
                                }
                            },
                        );
                        w::progress(ui, p, f32::from(a.percent) / 100.0, 170.0);
                    });
                },
            );
        });
    }
}

pub fn console(ui: &mut Ui, app: &mut App, p: &Palette) {
    ui.heading("Console");
    // Windows keeps the log in the Larp folder; on Linux it is where the start script puts it.
    let log = match app.os {
        crate::core::Os::Windows => "logs\\play.log in the Larp folder".to_owned(),
        crate::core::Os::Linux => app.places().play_log.display().to_string(),
    };
    w::muted(
        ui,
        p,
        format!(
            "What LARP's launcher prints while the game runs, plus the launcher's own messages. The full log is {log}."
        ),
    );
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Collect logs for a bug report")
            .on_hover_text(
                "Zips play.log, crash lists, settings and system information, with personal paths replaced",
            )
            .clicked()
        {
            app.collect_logs();
        }
        if ui.button("Open logs folder").clicked() {
            app.run_action(Action::OpenLogs);
        }
        if ui.button("Copy all").clicked() {
            ui.ctx().copy_text(app.console.snapshot().join("\n"));
        }
        if w::text_button(ui, "Clear").clicked() {
            app.console.clear();
        }
        ui.add_space(8.0);
        let name = "Include the newest crash dump";
        if w::toggle(ui, p, &mut app.cfg.include_dumps_in_reports, name, name)
            .on_hover_text("Large, and it holds the game's memory at the moment of the crash")
            .changed()
        {
            app.save_cfg();
        }
    });
    ui.add_space(8.0);
    let line_count = app.console.len();
    egui::Frame::new()
        .fill(ui.visuals().extreme_bg_color)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            let row = ui.text_style_height(&egui::TextStyle::Monospace);
            // The log takes the room that is left in the window.
            let height = (ui.clip_rect().bottom() - ui.cursor().top() - 40.0).max(200.0);
            let lines_area = w::scroll()
                .id_salt("console-lines")
                .auto_shrink([false, false])
                .max_height(height)
                .stick_to_bottom(true)
                .show_rows(ui, row, line_count.max(1), |ui, range| {
                    if line_count == 0 {
                        ui.monospace("(nothing yet)");
                        return;
                    }
                    // Release the console mutex before creating egui widgets.
                    for line in app.console.snapshot_range(range) {
                        ui.add(egui::Label::new(RichText::new(line).monospace()).selectable(true));
                    }
                });
            w::scroll_bar(ui, p, &lines_area, "Log lines scroll bar");
        });
}

pub fn versions(ui: &mut Ui, app: &mut App, p: &Palette) {
    ui.heading("Versions");
    ui.add_space(8.0);
    w::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(format!("Graphics card: {}", app.gpu.summary()));
        ui.horizontal(|ui| {
            let l = ui.label("Build for");
            let shown = if app.cfg.gpu_override.is_empty() {
                format!("Detected ({})", app.vendor().label())
            } else {
                app.vendor().label().to_owned()
            };
            egui::ComboBox::from_id_salt("gpu-override")
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    for (value, text) in [
                        ("", "Detect automatically"),
                        ("nvidia", "NVIDIA"),
                        ("amd", "AMD"),
                        ("arc", "Intel Arc"),
                    ] {
                        if ui
                            .selectable_label(app.cfg.gpu_override == value, text)
                            .clicked()
                        {
                            app.cfg.gpu_override = value.to_owned();
                            app.save_cfg();
                        }
                    }
                })
                .response
                .labelled_by(l.id);
        });
        let installed = app.larp_version();
        ui.label(match &installed {
            Some(v) => format!("Installed: {v} in {}", app.larp_root().display()),
            None => format!(
                "Not installed. A download goes to {}",
                app.larp_root().display()
            ),
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("⟳ Check for new versions").clicked() {
                app.refresh_releases(true);
            }
            if let Some(prev) = install::rollback_target(&app.larp_root()) {
                if ui
                    .button(format!("Go back to {prev}"))
                    .on_hover_text(
                        "Puts back the program files the last update replaced. Saves, cache and settings are not touched.",
                    )
                    .clicked()
                {
                    app.confirm = Some(Confirm::Rollback);
                }
            }
            if ui.button("Use an existing Larp folder…").clicked() {
                app.pick_folder(Pick::LarpRoot);
            }
        });
        if !app.releases_note.is_empty() {
            w::muted(ui, p, app.releases_note.clone());
        }
    });
    let offered = app.offered();
    if offered.is_empty() {
        w::muted(
            ui,
            p,
            if app.releases.is_some() {
                "No version has a build for this PC. Check \"Build for\" above."
            } else {
                "Press \"Check for new versions\" to load the list."
            },
        );
    }
    let installed = app.larp_version();
    let busy = app.task.is_some() || app.running.is_some();
    for (row, release) in offered.iter().take(15).enumerate() {
        w::card(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::strong(&release.name).size(16.0));
                if release.prerelease {
                    ui.label(RichText::new("[Pre-release]").color(p.text_muted));
                }
                if installed.as_deref() == Some(release.tag.as_str()) {
                    ui.label(RichText::new("[Installed] ✔").color(p.success));
                }
                w::muted(ui, p, release.published.get(..10).unwrap_or("").to_owned());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !release.page_url.is_empty()
                        && w::text_button(ui, "Notes ↗")
                            .on_hover_text(format!("Release notes of {}", release.tag))
                            .clicked()
                    {
                        app.open_url(&release.page_url);
                    }
                    for flavor in app.flavors().into_iter().rev() {
                        let Some(full) = release.asset(flavor, AssetKind::Full) else {
                            continue;
                        };
                        let is_installed = installed.as_deref() == Some(release.tag.as_str());
                        let verb = if is_installed {
                            "Repair"
                        } else if installed.is_some() {
                            "Switch to"
                        } else {
                            "Install"
                        };
                        let text = format!(
                            "{verb} {} ({}, {})",
                            release.tag,
                            flavor.label(),
                            timefmt::size(full.size)
                        );
                        // With nothing installed, the newest version is the thing to press.
                        let clicked = ui
                            .add_enabled_ui(!busy, |ui| {
                                if row == 0 && installed.is_none() {
                                    w::primary(ui, p, &text).clicked()
                                } else {
                                    ui.button(text).clicked()
                                }
                            })
                            .inner;
                        if clicked {
                            app.install(release.clone(), flavor, is_installed);
                        }
                    }
                });
            });
        });
    }
}

pub fn about(ui: &mut Ui, app: &mut App, art: &Art, p: &Palette) {
    ui.horizontal(|ui| {
        ui.add(
            egui::Image::new(&art.badge)
                .fit_to_exact_size(Vec2::splat(80.0))
                .alt_text("LarpCity badge"),
        );
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.heading(crate::APP_NAME);
            ui.label(format!("Version {}", crate::APP_VERSION));
            w::muted(
                ui,
                p,
                "Sets up, updates and starts LARP. No telemetry, no background service, no account.",
            );
        });
    });
    if let Some(u) = app.update.clone() {
        w::card(ui, p, |ui| {
            ui.label(theme::strong(format!(
                "Note: launcher {} is available.",
                u.version
            )));
            if !u.notes.is_empty() {
                w::muted(ui, p, u.notes.clone());
            }
            if let Some(url) = &u.page_url {
                if ui.button("Open its page ↗").clicked() {
                    app.open_url(url);
                }
            }
        });
    }
    w::heading(ui, p, "Links");
    ui.horizontal_wrapped(|ui| {
        if ui.button("☕ Support on Ko-fi").clicked() {
            app.open_url(crate::KOFI_URL);
        }
        if ui.button("🌐 Website").clicked() {
            app.open_url(crate::WEBSITE_URL);
        }
        if !app.cfg.fluxer_invite.is_empty() && ui.button("💬 Join Fluxer").clicked() {
            let url = app.cfg.fluxer_invite.clone();
            app.open_url(&url);
        }
        if ui.button("Check for launcher updates").clicked() {
            app.check_update();
        }
    });
    w::muted(
        ui,
        p,
        format!("{}   ·   {}", crate::KOFI_URL, crate::WEBSITE_URL),
    );
    w::heading(ui, p, "Credits");
    ui.label("Backend design (card and system detection, release selection, install and launch contracts): Hi_Voltag3's larp-launcher, github.com/C650Server/larpcity-launcher.");
    ui.label("Interface design, the palm badge and the larpcity wordmark: owsware.");
    ui.label("LARP itself: the LarpCity contributors.");
    ui.label("Typeface: Inter, by The Inter Project Authors, under the SIL Open Font License 1.1.");
    w::heading(ui, p, "Licence");
    ui.label("GPL-3.0-or-later. The game's name, icon and pictures shown here are read from your own game folder and are not part of this program.");
    w::heading(ui, p, "This PC");
    w::muted(
        ui,
        p,
        format!(
            "{} · {} · {} MB · {}",
            app.sys.os,
            app.sys.cpu,
            app.sys.ram_mb,
            app.gpu.summary()
        ),
    );
}
