// SPDX-License-Identifier: GPL-3.0-or-later
//! Settings, as one grid: a label column with the explanation under each label, and
//! the control to its right. Jump links at the top lead to the sections.

use super::{folder_rows, recommend};
use crate::core::Os;
use crate::core::config::{Theme, WhilePlaying};
use crate::core::larp::InputPreset;
use crate::core::settings_schema::{self, Kind, Setting};
use crate::core::shaderheap;
use crate::core::timefmt;
use crate::ui::app::sync::Dialog;
use crate::ui::app::{Action, App, Confirm, NoticeKind, Pick, SAVES_SECTION, SYNC_SECTION};
use crate::ui::theme::Palette;
use crate::ui::widgets::{self as w, CONTROL_WIDTH};
use eframe::egui::{self, Align, CornerRadius, Key, Stroke, StrokeKind, Ui};

const TEXT_SIZES: [u32; 8] = [80, 90, 100, 110, 125, 150, 175, 200];

/// How long Settings keeps scrolling to a setting found by search, and how long the
/// outline around it stays.
const FIND_SCROLL: std::time::Duration = std::time::Duration::from_millis(350);
const FIND_MARK: std::time::Duration = std::time::Duration::from_secs(4);
/// The longest a jump to a section takes to scroll.
const JUMP_TIME: std::time::Duration = std::time::Duration::from_millis(700);

const LOOK: &str = "Look and accessibility";
const GAME: &str = crate::ui::app::FOLDERS_SECTION;
const SAVES: &str = SAVES_SECTION;
const SYNC: &str = SYNC_SECTION;
const SOURCES: &str = "Release sources";
const DISCORD: &str = "Discord rich presence";
const LAUNCHER: &str = "Launcher updates";

/// Rich presence needs an application ID, and LarpCity has none to give. The section is
/// there only for a player who has set one.
fn shows_discord(app: &App) -> bool {
    app.cfg.discord_presence || !app.cfg.discord_client_id.is_empty()
}

/// The short name of a section on its jump link.
fn short(section: &'static str) -> &'static str {
    match section {
        LOOK => "Look",
        GAME => "Game & folders",
        settings_schema::GROUP_UPSCALING => "Upscaling",
        settings_schema::GROUP_MODS => "Mods & safety",
        settings_schema::GROUP_CONTROLS => "Controls",
        SAVES => "Saves",
        SYNC => "Save sync",
        SOURCES => "Sources",
        DISCORD => "Discord",
        LAUNCHER => "Launcher updates",
        other => other,
    }
}

/// A section title that a jump link can scroll to.
fn section(ui: &mut Ui, app: &mut App, p: &Palette, name: &'static str) {
    let resp = w::heading(ui, p, name);
    if app.jump_to == Some(name) {
        // A little air between the links and the title.
        ui.scroll_to_rect(resp.rect.expand2(egui::vec2(0.0, 12.0)), Some(Align::TOP));
    }
    // For the mark on the jump links: the section in view is the last one whose
    // title has passed the upper third of the page.
    let view = ui.clip_rect();
    if resp.rect.top() <= view.top() + view.height() * 0.35 {
        app.section_seen = Some(name);
    }
    // The short sections at the end never get that far up, so one chosen by its
    // link keeps the mark for as long as its title is on screen.
    if app.section_pick == Some(name)
        && !view.intersects(resp.rect)
        && app.jump_asked.elapsed() > JUMP_TIME
    {
        app.section_pick = None;
    }
}

/// An on/off row of the grid: the switch says "On" or "Off" beside it.
fn switch_row(ui: &mut Ui, p: &Palette, label: &str, help: &str, value: &mut bool) -> bool {
    w::field(ui, p, label, "", help, "", |ui, _| {
        let caption = if *value { "On" } else { "Off" };
        w::toggle(ui, p, value, label, caption).changed()
    })
    .1
}

/// A text row of the grid. `true` when the field was left, which is when it is saved.
fn text_row(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    help: &str,
    hint: &str,
    text: &mut String,
) -> bool {
    w::field(ui, p, label, "", help, "", |ui, id| {
        ui.add(w::edit(text, CONTROL_WIDTH).hint_text(w::hint(p, hint)))
            .labelled_by(id)
            .lost_focus()
    })
    .1
}

fn setting_row(ui: &mut Ui, app: &mut App, p: &Palette, setting: &'static Setting) {
    let current = app.setting_value(setting);
    // A switch LARP's Linux start script does not pass on is shown, switched off,
    // with the reason in place of its explanation.
    let unused = app.setting_unused(setting);
    let tag = match (unused, setting.experimental) {
        (Some(_), _) => "[Not on Linux]",
        (None, true) => "[Experimental]",
        (None, false) => "",
    };
    // The name of the line in the file is for those who edit by hand: it is in the tooltip.
    let tip = match app.in_game_file(setting) {
        Some(at) => format!(
            "{} in {}, where the F10 menu keeps it too; a line {} in {} would win over it (LARP's default: {})",
            at.key,
            at.store.file_name(),
            setting.key,
            app.variables_file(),
            setting.default
        ),
        None => format!("{} (LARP's default: {})", setting.key, setting.default),
    };
    let overruled = app.setting_overruled(setting);
    let (resp, ()) = w::field(
        ui,
        p,
        setting.label,
        tag,
        overruled
            .as_deref()
            .or_else(|| app.setting_held(setting))
            .or(unused)
            .unwrap_or(setting.help),
        &tip,
        |ui, label| {
            if unused.is_some() {
                ui.disable();
            }
            match setting.kind {
                Kind::Choice(options) => {
                    let mut pick: Option<Option<&str>> = None;
                    egui::ComboBox::from_id_salt(setting.key)
                        .width(CONTROL_WIDTH)
                        .selected_text(setting.describe(current.as_deref()))
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(
                                    current.is_none(),
                                    format!("Default ({})", setting.default),
                                )
                                .clicked()
                            {
                                pick = Some(None);
                            }
                            for (value, text) in options {
                                if ui
                                    .selectable_label(
                                        current.as_deref().map(|v| setting.full_name(v))
                                            == Some(*value),
                                        *text,
                                    )
                                    .clicked()
                                {
                                    pick = Some(Some(*value));
                                }
                            }
                        })
                        .response
                        .labelled_by(label);
                    if let Some(value) = pick {
                        app.set_setting(setting, value);
                    }
                }
                Kind::Text { hint, .. } => {
                    ui.horizontal(|ui| {
                        let text = app
                            .edits
                            .entry(setting.key)
                            .or_insert_with(|| current.clone().unwrap_or_default());
                        let edit = ui
                            .add(w::edit(text, CONTROL_WIDTH - 148.0).hint_text(w::hint(p, hint)))
                            .labelled_by(label);
                        let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let value = text.trim().to_owned();
                        if ui.button("Apply").clicked() || entered {
                            app.set_setting(setting, (!value.is_empty()).then_some(value.as_str()));
                        }
                        if current.is_some()
                            && w::text_button(ui, "Default")
                                .on_hover_text(format!(
                                    "Remove the line; LARP then uses {}",
                                    setting.default
                                ))
                                .clicked()
                        {
                            app.set_setting(setting, None);
                            app.edits.remove(setting.key);
                        }
                    });
                }
            }
        },
    );
    if app.scroll_to == Some(setting.key) {
        // The first frames of a page are still settling: scroll until they have.
        if app.scroll_asked.elapsed() < FIND_SCROLL {
            resp.scroll_to_me(Some(Align::Center));
        }
        ui.painter().rect_stroke(
            resp.rect.expand(4.0),
            CornerRadius::same(8),
            Stroke::new(2.0_f32, p.accent_text),
            StrokeKind::Outside,
        );
    }
}

/// The page's title and the links to its sections. They stay in place above the
/// scrolling part, and the link of the section in view is marked.
pub fn links(ui: &mut Ui, app: &mut App, p: &Palette) {
    let strip = egui::Frame::new()
        .inner_margin(egui::Margin {
            left: 24,
            right: 24,
            top: 16,
            bottom: 8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // A low window keeps the links only; the tab above already says "Settings".
            if ui.ctx().content_rect().height() >= 520.0 {
                ui.heading("Settings");
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                let mut sections = vec![LOOK, GAME];
                sections.extend(settings_schema::groups().iter().copied());
                sections.extend([SAVES, SYNC, SOURCES]);
                sections.extend(shows_discord(app).then_some(DISCORD));
                sections.extend(app.own_update_address.then_some(LAUNCHER));
                let current = app.section_in_view.unwrap_or(LOOK);
                for name in sections {
                    if w::nav_tab(ui, p, current == name, "", short(name), short(name))
                        .on_hover_text(format!("Go to {name}"))
                        .clicked()
                    {
                        app.jump_to = Some(name);
                        app.jump_asked = std::time::Instant::now();
                        app.section_pick = Some(name);
                    }
                }
            });
        });
    let edge = strip.response.rect;
    ui.painter().hline(
        edge.x_range(),
        edge.bottom(),
        Stroke::new(1.0_f32, p.border.gamma_multiply(0.35)),
    );
    if app.scroll_to.is_some() {
        app.section_pick = None;
    }
}

pub fn page(ui: &mut Ui, app: &mut App, p: &Palette) {
    let groups = settings_schema::groups();

    recommend::row(ui, app, p);
    section(ui, app, p, LOOK);
    w::field(ui, p, "Look", "", "", "", |ui, _| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            for (look, name) in [(Theme::Dark, "Dark"), (Theme::Light, "Light")] {
                if ui.radio_value(&mut app.cfg.theme, look, name).changed() {
                    app.save_cfg();
                }
            }
        });
    });
    w::field(
        ui,
        p,
        "Text size",
        "",
        "Scales the whole window.",
        "",
        |ui, label| {
            let now = (app.cfg.text_scale * 100.0).round() as u32;
            egui::ComboBox::from_id_salt("text-size")
                .width(CONTROL_WIDTH)
                .selected_text(format!("{now} %"))
                .show_ui(ui, |ui| {
                    for size in TEXT_SIZES {
                        if ui
                            .selectable_label(now == size, format!("{size} %"))
                            .clicked()
                        {
                            app.cfg.text_scale = size as f32 / 100.0;
                            app.save_cfg();
                        }
                    }
                })
                .response
                .labelled_by(label);
        },
    );
    if switch_row(
        ui,
        p,
        "Reduce motion",
        "No animations.",
        &mut app.cfg.reduced_motion,
    ) {
        app.save_cfg();
    }
    if switch_row(
        ui,
        p,
        "Use the system title bar",
        "Takes effect at the next start.",
        &mut app.cfg.system_title_bar,
    ) {
        app.save_cfg();
    }
    w::field(
        ui,
        p,
        "Banner picture",
        "",
        "The picture at the top of Home. Only its path is remembered; nothing is copied.",
        "",
        |ui, _| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Change banner…").clicked() {
                    app.pick_folder(Pick::Banner);
                }
                if app.cfg.banner.is_empty() {
                    w::muted(ui, p, "The game's own picture");
                } else {
                    if w::text_button(ui, "Use the game's own picture").clicked() {
                        app.cfg.banner.clear();
                        app.save_cfg();
                    }
                    w::muted(ui, p, app.cfg.banner.clone());
                }
            });
        },
    );

    section(ui, app, p, GAME);
    w::field(
        ui,
        p,
        "Game folder",
        "",
        "The folder with appxmanifest.xml and the game's executable.",
        "",
        |ui, label| {
            ui.horizontal_wrapped(|ui| {
                // The end of a path is the telling part: the field takes the room
                // there is, and the whole path is in its tooltip.
                let width = (ui.available_width() - 184.0).clamp(CONTROL_WIDTH, 640.0);
                let edit = ui
                    .add(
                        w::edit(&mut app.path_input, width)
                            .hint_text(w::hint(p, "D:\\Games\\MyGame")),
                    )
                    .labelled_by(label);
                if !app.path_input.is_empty() {
                    edit.on_hover_text(app.path_input.clone());
                }
                if ui.button("Apply").clicked() {
                    let dir = app.path_input.clone();
                    if app.choose_game_dir(&dir) {
                        app.notify(NoticeKind::Success, "Game folder set.");
                    } else if let Some(e) = app.onboarding_error.take() {
                        app.notify(NoticeKind::Error, e);
                    }
                }
                if ui.button("Browse…").clicked() {
                    app.pick_folder(Pick::Game);
                }
            });
        },
    );
    super::verify::settings_row(ui, app, p);
    folder_rows(ui, app, p);
    ui.add_space(8.0);
    super::carry::settings_row(ui, app, p);
    super::disk::settings_row(ui, app, p);
    w::field(
        ui,
        p,
        "Larp folder",
        "",
        "Where LARP itself is installed.",
        "",
        |ui, _| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Open").clicked() {
                    app.run_action(Action::OpenLarp);
                }
                if ui.button("Use another Larp folder…").clicked() {
                    app.pick_folder(Pick::LarpRoot);
                }
                w::muted(ui, p, app.larp_root().display().to_string());
            });
        },
    );
    let own = app.variables_file();
    let help = match app.os {
        Os::Windows => {
            "For LARP_ lines of your own that have no row here. The game reads user.env and not user.example.env, which only shows examples. What you write counts at the next start."
        }
        Os::Linux => {
            "For LARP_ lines of your own that have no row here. What you write counts at the next start."
        }
    };
    w::field(ui, p, "Your own settings file", "", help, "", |ui, _| {
        if ui
            .button(format!("Open {own}"))
            .on_hover_text("Opens it in a text editor, and makes the file first if there is none")
            .clicked()
        {
            app.run_action(Action::OpenVariables);
        }
    });
    if switch_row(
        ui,
        p,
        "Keep the game's intro video",
        "Off skips it at every start.",
        &mut app.cfg.keep_intro,
    ) {
        app.save_cfg();
    }
    w::field(
        ui,
        p,
        "While the game runs",
        "",
        "A minimised launcher comes back when the game ends. It is not closed, because it records the session and tells you when the game crashed.",
        "",
        |ui, _| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                for (choice, name) in [
                    (WhilePlaying::KeepOpen, "Keep the launcher open"),
                    (WhilePlaying::Minimise, "Minimise the launcher"),
                ] {
                    if ui
                        .radio_value(&mut app.cfg.while_playing, choice, name)
                        .changed()
                    {
                        app.save_cfg();
                    }
                }
            });
        },
    );
    if let Some(line) = app.shader_heap_line() {
        w::field(
            ui,
            p,
            "NVIDIA shader heap",
            "",
            "Memory the graphics driver keeps for compiled shaders. It is a setting of the driver for larp.exe, set once and only by an administrator.",
            "",
            |ui, _| {
                ui.label(line);
                let size = app.shader_heap_to_set();
                ui.horizontal_wrapped(|ui| {
                    if let Some(mb) = size {
                        if ui.button("Copy the command").clicked() {
                            ui.ctx()
                                .copy_text(shaderheap::command(&app.larp_exe(), mb));
                            app.notify(NoticeKind::Success, "Command copied.");
                        }
                    }
                    if ui.add_enabled(!app.shader_heap_pending(), egui::Button::new("Look again")).clicked() {
                        app.read_shader_heap();
                    }
                });
                if let Some(mb) = size {
                    // Without the folder: it can have the player's name in it.
                    w::muted(ui, p, format!("…\\larp.exe nv-profile --mb {mb}"));
                    w::muted(ui, p, "Right-click Start, choose Terminal (Admin) or PowerShell (Admin), paste the command and press Enter. It counts from the next start of the game.");
                }
            },
        );
    }
    w::field(
        ui,
        p,
        "Input preset",
        if app.input_presets_used() {
            ""
        } else {
            "[Not on Linux]"
        },
        if app.input_presets_used() {
            "Sets the same switches as LARP's own keyboard and gamepad launchers."
        } else {
            settings_schema::NOT_ON_LINUX
        },
        "",
        |ui, label| {
            if !app.input_presets_used() {
                ui.disable();
            }
            let now = InputPreset::detect(&app.env);
            egui::ComboBox::from_id_salt("input-preset")
                .width(CONTROL_WIDTH)
                .selected_text(now.map_or("Custom (set by hand)", InputPreset::label))
                .show_ui(ui, |ui| {
                    for preset in InputPreset::ALL {
                        if ui
                            .selectable_label(now == Some(preset), preset.label())
                            .clicked()
                        {
                            app.apply_input_preset(preset);
                        }
                    }
                })
                .response
                .labelled_by(label);
        },
    );

    let unreadable = app.unreadable.iter().map(|(_, why)| why.clone());
    let game_files = app.game_settings.iter().flat_map(|g| g.problems());
    for why in unreadable.chain(game_files).collect::<Vec<_>>() {
        ui.label(egui::RichText::new(format!("Problem: {why}")).color(p.danger));
    }
    // Lines from before the launcher wrote to F10's own files, or written by hand:
    // they are moved only when the player says so.
    let fixed = app.fixed_by_variables();
    if !fixed.is_empty() {
        let names: Vec<&str> = fixed.iter().map(|(s, _)| s.label).collect();
        ui.add_space(8.0);
        ui.label(format!(
            "Note: the F10 menu cannot change {}, because {} sets it.",
            names.join(", "),
            app.variables_file()
        ));
        if ui
            .button("Let the F10 menu change them too")
            .on_hover_text(format!(
                "Keeps the values and moves them from {} to the file the F10 menu writes",
                app.variables_file()
            ))
            .clicked()
        {
            app.free_for_f10();
        }
    }
    for group in groups {
        section(ui, app, p, group);
        let settings: Vec<&'static Setting> = settings_schema::SETTINGS
            .iter()
            .filter(|s| s.group == group)
            .collect();
        // A file the launcher must not write (controls.ini before the game made one)
        // shows why, with its rows disabled.
        let blocked = app.write_blocked(settings[0].target);
        if let Some(why) = &blocked {
            w::muted(ui, p, format!("Note: {why}"));
            ui.add_space(8.0);
        }
        ui.add_enabled_ui(blocked.is_none(), |ui| {
            for setting in settings {
                setting_row(ui, app, p, setting);
            }
        });
    }
    // The mark around a setting found by search goes away by itself.
    if app.scroll_to.is_some() {
        if app.scroll_asked.elapsed() > FIND_MARK {
            app.scroll_to = None;
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    ui.horizontal_wrapped(|ui| {
        if ui.button("Reset LARP settings to defaults").clicked() {
            app.confirm = Some(Confirm::ResetSettings);
        }
        w::muted(
            ui,
            p,
            "Resets only what this page manages, in the F10 menu's file too; anything else in these files stays, key bindings included.",
        );
    });

    section(ui, app, p, SAVES);
    w::field(
        ui,
        p,
        "Back up saves",
        "",
        "A zip of every profile's saves and storage folders. The name is optional.",
        "",
        |ui, _| {
            ui.horizontal_wrapped(|ui| {
                w::labelled_edit(ui, p, "Name", &mut app.backup_label, "before-update", 160.0);
                if ui.button("Back up saves now").clicked() {
                    app.backup_saves();
                }
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button("Open saves folder").clicked() {
                    app.run_action(Action::OpenSaves);
                }
                if ui.button("Open backups folder").clicked() {
                    let dir = app.dirs.save_backups();
                    app.open_folder(&dir);
                }
            });
        },
    );
    if switch_row(
        ui,
        p,
        "Copy saves by itself",
        "Before the game starts and after it has closed, if the saves have changed. The newest 10 of these copies are kept. Backups you made are never deleted.",
        &mut app.cfg.auto_save_copies,
    ) {
        app.save_cfg();
    }
    if !app.copies.status.text.is_empty() {
        w::muted(ui, p, app.copies.status.text.clone());
    }
    w::field(
        ui,
        p,
        "Bring in existing saves",
        "",
        "Copies the saves of another Larp folder, or of another program that keeps them the same way, into this one. You see what was found first, your current saves are backed up, and the other folder is not changed.",
        "",
        |ui, label| {
            ui.horizontal_wrapped(|ui| {
                let edit = ui
                    .add(
                        w::edit(&mut app.old_saves_input, CONTROL_WIDTH)
                            .hint_text(w::hint(p, "the old Larp folder, or its data folder")),
                    )
                    .labelled_by(label);
                let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if (ui.button("Look for saves").clicked() || entered)
                    && !app.old_saves_input.trim().is_empty()
                {
                    let dir = app.old_saves_input.clone();
                    app.look_for_old_saves(&dir);
                }
                if ui.button("Choose the folder…").clicked() {
                    app.pick_folder(Pick::OldSaves);
                }
            });
            w::muted(
                ui,
                p,
                format!("LARP keeps the saves in {}", app.saves_folder().display()),
            );
        },
    );
    if app.backups.is_empty() {
        w::muted(ui, p, "No backups yet.");
    }
    let mut restore = None;
    let mut keep = None;
    // The launcher's own copies must not push the player's out of the list.
    let (own, mine): (Vec<_>, Vec<_>) =
        app.backups.iter().partition(|b| app.copies.names.contains(&b.name));
    let mine = mine.into_iter().take(12).map(|b| (b, false));
    for (b, automatic) in mine.chain(own.into_iter().map(|b| (b, true))) {
        ui.horizontal_wrapped(|ui| {
            ui.label(&b.name);
            w::muted(
                ui,
                p,
                format!(
                    "{} · {}",
                    timefmt::date_time(b.modified_unix),
                    timefmt::size(b.size)
                ),
            );
            if ui
                .button("Restore")
                .on_hover_text(format!("Restore {}", b.name))
                .clicked()
            {
                restore = Some(b.path.clone());
            }
            if automatic
                && ui
                    .button("Keep")
                    .on_hover_text(format!("Never delete {} to make room for a newer copy", b.name))
                    .clicked()
            {
                keep = Some(b.name.clone());
            }
        });
    }
    if let Some(name) = keep {
        app.keep_copy(&name);
    }
    if let Some(path) = restore {
        app.confirm = Some(Confirm::RestoreSaves(path));
    }

    section(ui, app, p, SYNC);
    save_sync(ui, app, p);

    section(ui, app, p, SOURCES);
    w::muted(
        ui,
        p,
        "Where LARP versions are looked up, tried in order. Only https:// addresses are used and every download must match its published SHA-256.",
    );
    ui.add_space(8.0);
    let mut remove = None;
    for (i, s) in app.cfg.sources.iter().enumerate() {
        ui.horizontal_wrapped(|ui| {
            ui.label(s);
            if app.cfg.sources.len() > 1
                && w::text_button(ui, "Remove")
                    .on_hover_text(format!("Remove {s}"))
                    .clicked()
            {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        app.cfg.sources.remove(i);
        app.save_cfg();
    }
    w::field(ui, p, "Add a source", "", "", "", |ui, label| {
        ui.horizontal_wrapped(|ui| {
            ui.add(
                w::edit(&mut app.source_input, CONTROL_WIDTH)
                    .hint_text(w::hint(p, "https://host/owner/repository")),
            )
            .labelled_by(label);
            if ui.button("Add").clicked() {
                match crate::core::releases::Source::parse(&app.source_input, &app.net) {
                    Ok(src) => {
                        app.cfg.sources.push(src.url);
                        app.source_input.clear();
                        app.save_cfg();
                    }
                    Err(e) => app.notify(NoticeKind::Error, e),
                }
            }
        });
    });
    if switch_row(
        ui,
        p,
        "Show pre-release versions",
        "Release candidates appear in Versions.",
        &mut app.cfg.show_prereleases,
    ) {
        app.save_cfg();
    }

    if shows_discord(app) {
        discord(ui, app, p);
    }
    if app.own_update_address {
        section(ui, app, p, LAUNCHER);
        if text_row(
            ui,
            p,
            "Update check address",
            "The launcher only tells you when a newer version exists; it never downloads or replaces itself. Empty: nothing is checked.",
            "https://… (empty: off)",
            &mut app.cfg.update_url,
        ) {
            app.save_cfg();
        }
    }
    app.jump_to = None;
    let seen = app.section_seen.take();
    let now = app.section_pick.or(seen).or(Some(LOOK));
    if now != app.section_in_view {
        app.section_in_view = now;
        ui.ctx().request_repaint();
    }
}

fn discord(ui: &mut Ui, app: &mut App, p: &Palette) {
    section(ui, app, p, DISCORD);
    let mut save = switch_row(
        ui,
        p,
        "Show that I am playing in Discord",
        "Off unless you turn it on.",
        &mut app.cfg.discord_presence,
    );
    ui.add_enabled_ui(app.cfg.discord_presence, |ui| {
        save |= text_row(
            ui,
            p,
            "Discord application ID",
            "The application the activity is shown under.",
            "digits",
            &mut app.cfg.discord_client_id,
        );
        save |= switch_row(
            ui,
            p,
            "Include the game's title",
            "Read from your game folder.",
            &mut app.cfg.discord_show_title,
        );
    });
    if save {
        app.save_cfg();
    }
}

/// The sync folder, what the last sync did, and what it needs from the player.
fn save_sync(ui: &mut Ui, app: &mut App, p: &Palette) {
    app.find_sync_places();
    w::muted(
        ui,
        p,
        "Go on playing on another PC. Choose a folder both PCs see: one of OneDrive, Google Drive, Dropbox or Syncthing, a network share or a USB stick. Newer saves are brought in when you press PLAY and sent when the game has closed. The launcher has no server or account for this. Settings, keys and game files are not sent.",
    );
    ui.add_space(8.0);
    let on = app.sync_on();
    w::field(
        ui,
        p,
        "Sync folder",
        "",
        "The snapshots go to a folder \"LarpCity saves\" in it. Choose the same folder on the other PC.",
        "",
        |ui, label| {
            if on {
                ui.label(app.cfg.sync_folder.as_str());
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open the sync folder").clicked() {
                        let dir = std::path::PathBuf::from(&app.cfg.sync_folder);
                        app.open_sync_folder(&dir);
                    }
                    if ui.button("Use another sync folder…").clicked() {
                        app.pick_folder(Pick::SyncFolder);
                    }
                    if ui.button("Turn save sync off").clicked() {
                        app.sync_off();
                    }
                });
                return;
            }
            w::muted(ui, p, "Off");
            let places = app.sync.places.clone();
            for place in &places {
                let text = format!("Use {}: {}", place.name, place.dir.display());
                if ui.button(text).clicked() {
                    app.choose_sync_folder(&place.dir.to_string_lossy());
                }
            }
            ui.horizontal_wrapped(|ui| {
                let edit = ui
                    .add(
                        w::edit(&mut app.sync.folder_input, CONTROL_WIDTH)
                            .hint_text(w::hint(p, "a folder both PCs see")),
                    )
                    .labelled_by(label);
                let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if (ui.button("Use this folder").clicked() || entered)
                    && !app.sync.folder_input.trim().is_empty()
                {
                    let dir = app.sync.folder_input.clone();
                    app.choose_sync_folder(&dir);
                }
                if ui.button("Choose the sync folder…").clicked() {
                    app.pick_folder(Pick::SyncFolder);
                }
            });
        },
    );
    if on {
        w::field(ui, p, "Status", "", "", "", |ui, _| {
            match &app.sync.last {
                Some(last) => {
                    let from = if last.this_pc {
                        "this PC".to_owned()
                    } else {
                        last.pc_name.clone()
                    };
                    ui.label(format!(
                        "Last synced {}, with the saves from {from}.",
                        timefmt::date_time(last.unix)
                    ));
                }
                None => {
                    ui.label("Not synced yet.");
                }
            }
            let status = app.sync.status.clone();
            if app.sync.busy() {
                w::muted(ui, p, "Syncing…");
            } else if status.problem {
                ui.label(egui::RichText::new(format!("Note: {}", status.text)).color(p.danger));
            } else if !status.text.is_empty() {
                w::muted(ui, p, status.text);
            }
            ui.horizontal_wrapped(|ui| {
                let idle = !app.sync.busy() && app.running.is_none();
                if ui
                    .add_enabled(idle, egui::Button::new("Sync now"))
                    .on_disabled_hover_text("The saves are synced when the game has closed")
                    .clicked()
                {
                    app.sync_now();
                }
                if app.sync.question.is_some() && idle {
                    let choose = ui.button("Choose the saves…");
                    if choose.clicked() {
                        app.sync.dialog = Some(Dialog::Choose { starting: false });
                    }
                }
            });
        });
    }
    let hint = app.sync_pc_name();
    w::field(
        ui,
        p,
        "Name of this PC",
        "",
        "Shown on the other PC beside these saves.",
        "",
        |ui, label| {
            let edit = ui
                .add(
                    w::edit(&mut app.cfg.sync_pc_name, CONTROL_WIDTH)
                        .char_limit(crate::core::savesync::store::MAX_NAME)
                        .hint_text(w::hint(p, &hint)),
                )
                .labelled_by(label);
            if edit.lost_focus() {
                app.save_cfg();
            }
        },
    );
}
