// SPDX-License-Identifier: GPL-3.0-or-later
//! The screens driven headless: keyboard-only onboarding and Home, the accessibility
//! tree of every page in both looks, text scaling, and the footer links.

mod common;

use common::scratch;
use eframe::egui::{self, Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use larpcity_launcher::core::config::{AppDirs, Config, ConsoleProfile, Theme};
use larpcity_launcher::core::gpu::{Adapter, GpuInfo, Vendor};
use larpcity_launcher::core::net::Net;
use larpcity_launcher::core::settings_schema::Target;
use larpcity_launcher::demo;
use larpcity_launcher::ui::Shell;
use larpcity_launcher::ui::app::{App, NoticeKind, Page};
use std::time::{Duration, Instant};

type H = Harness<'static, Shell>;

fn harness(app: App, size: [f32; 2]) -> H {
    let mut h = Harness::builder()
        .with_size(egui::vec2(size[0], size[1]))
        .build_state(|ctx, shell: &mut Shell| shell.ui(ctx), Shell::new(app));
    h.run_steps(3);
    h
}

/// A launcher over the made-up setup, already past onboarding.
fn demo_app(tag: &str) -> App {
    let d = demo::build(&scratch(tag).join("demo"));
    let mut cfg = Config::load(&d.dirs);
    cfg.onboarded = true;
    cfg.save(&d.dirs).unwrap();
    let mut app = App::new(d.dirs, Net::new(false), GpuInfo::default());
    app.dry_open = true;
    app.cfg.auto_save_copies = false; // PLAY starts at once.
    app
}

/// Role and spoken name of the control that has keyboard focus.
fn focused(h: &H) -> Option<(egui::accesskit::Role, String)> {
    h.root()
        .query_all_by(|n| n.is_focused() && n.role() != egui::accesskit::Role::Window)
        .next()
        .map(|n| {
            let node = n.accesskit_node();
            (
                node.role(),
                node.label().or_else(|| node.value()).unwrap_or_default(),
            )
        })
}

fn press(h: &mut H, key: Key) {
    h.key_press(key);
    h.run_steps(3);
}

/// Presses Tab until the focused control's name contains `name`; the names passed on the way.
fn tab_to(h: &mut H, name: &str) -> Vec<String> {
    let mut seen = Vec::new();
    for _ in 0..120 {
        press(h, Key::Tab);
        let label = focused(h).map(|f| f.1).unwrap_or_default();
        if label.contains(name) {
            return seen;
        }
        seen.push(label);
    }
    panic!("Tab never reached {name:?}; it passed {seen:?}");
}

fn has(h: &H, text: &str) -> bool {
    h.query_all_by_label_contains(text).next().is_some()
}

/// Whether "Start without any mods" does anything on this system: LARP's Linux start
/// script does not pass the switch on, and the launcher says so instead of writing it.
fn no_mods_is_used(h: &H) -> bool {
    let setting = larpcity_launcher::core::settings_schema::Setting::by_key("LARP_NO_MODS");
    h.state().app.setting_unused(setting.unwrap()).is_none()
}

/// Clicks the control named `name` after scrolling it into view: on a long page a
/// click only lands on what is on screen.
fn click_in_view(h: &mut H, name: &str) {
    h.get_by_label(name).scroll_to_me();
    h.run_steps(24);
    h.get_by_label(name).click();
    h.run_steps(3);
}

#[test]
fn onboarding_and_home_with_the_keyboard_only() {
    let home = scratch("ui-keys");
    let d = demo::build(&home.join("demo"));
    // A first start: nothing chosen yet, but a Larp folder is known (as when bundled in the zip).
    let dirs = AppDirs {
        root: home.join("first-start"),
    };
    Config {
        larp_root: d.larp_root.to_string_lossy().into_owned(),
        ..Config::default()
    }
    .save(&dirs)
    .unwrap();
    let mut app = App::new(dirs, Net::new(false), GpuInfo::default());
    app.dry_open = true;
    let mut h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, "Select Your Game Folder") && has(&h, "Step 1 of 3"));

    // Step 1: the folder can be typed; the dialog button is not the only way.
    let before = tab_to(&mut h, "Or type the folder path");
    assert!(before.iter().any(|l| l == "Choose Folder"), "{before:?}");
    assert!(
        before.iter().all(|l| !l.is_empty()),
        "every stop on the way has a name: {before:?}"
    );
    h.event(egui::Event::Text("Z:\\no such folder".into()));
    h.run_steps(2);
    press(&mut h, Key::Enter);
    assert_eq!(h.state().app.onboarding_step, 0);
    assert!(has(&h, "Problem:"), "a wrong folder is explained in words");
    h.state_mut().app.path_input.clear();
    tab_to(&mut h, "Or type the folder path");
    h.event(egui::Event::Text(d.game_dir.to_string_lossy().into_owned()));
    h.run_steps(2);
    press(&mut h, Key::Enter);
    assert_eq!(
        h.state().app.onboarding_step,
        1,
        "{:?}",
        h.state().app.onboarding_error
    );
    assert!(
        has(&h, demo::TITLE),
        "the title comes from the game's own manifest"
    );
    assert!(has(&h, "Step 2 of 3") && has(&h, "Default · data") && has(&h, "Default · cache"));

    // Step 2 and 3.
    tab_to(&mut h, "Continue");
    press(&mut h, Key::Enter);
    assert_eq!(h.state().app.onboarding_step, 2);
    assert!(has(&h, "Choose Your Look"));
    tab_to(&mut h, "Light");
    assert_eq!(focused(&h).unwrap().0, egui::accesskit::Role::RadioButton);
    press(&mut h, Key::Space);
    assert_eq!(h.state().app.cfg.theme, Theme::Light);
    assert!(
        has(&h, "Light, selected"),
        "the choice is in the card's name, not only in its outline"
    );
    tab_to(&mut h, "Dark");
    press(&mut h, Key::Space);
    assert_eq!(h.state().app.cfg.theme, Theme::Dark);
    tab_to(&mut h, "Get Started");
    press(&mut h, Key::Enter);
    assert!(h.state().app.cfg.onboarded);
    assert_eq!(h.state().app.page, Page::Home);
    assert!(
        Config::load(&h.state().app.dirs).onboarded,
        "saved for the next start"
    );

    // Home: tabs, then PLAY. The "game" is the demo's stand-in script.
    assert!(has(&h, "CURRENT GAME") && has(&h, demo::TITLE) && has(&h, "Sessions Played"));
    let before = tab_to(&mut h, "PLAY");
    assert!(
        before.iter().all(|l| !l.is_empty()),
        "every stop before PLAY has a name: {before:?}"
    );
    for tab in ["Home", "Mods", "Achievements", "Settings", "Console"] {
        assert!(
            before.iter().any(|l| l.ends_with(tab)),
            "{tab} is reachable: {before:?}"
        );
    }
    press(&mut h, Key::Enter);
    // As it comes, the saves are copied first.
    let app = &h.state().app;
    assert!(
        app.copies.starting() || app.running.is_some() || app.last_session.is_some(),
        "{:?}",
        app.notices
    );
    let start = Instant::now();
    while h.state().app.last_session.is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "the stand-in did not end"
        );
        std::thread::sleep(Duration::from_millis(30));
        h.run_steps(1);
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        h.state()
            .app
            .console
            .snapshot()
            .iter()
            .any(|l| l.contains("stand-in, no game is started"))
    );

    // Ctrl+K: search, arrow keys, Enter, Escape.
    let ctrl = Modifiers {
        ctrl: true,
        command: true,
        ..Default::default()
    };
    h.key_press_modifiers(ctrl, Key::K);
    h.run_steps(3);
    assert!(h.state().app.search_open);
    assert_eq!(
        focused(&h).map(|f| f.0),
        Some(egui::accesskit::Role::TextInput),
        "typing goes straight into the search field"
    );
    h.event(egui::Event::Text("console".into()));
    h.run_steps(2);
    press(&mut h, Key::Enter);
    assert!(!h.state().app.search_open);
    assert_eq!(h.state().app.page, Page::Console);
    h.key_press_modifiers(ctrl, Key::K);
    h.run_steps(3);
    h.event(egui::Event::Text("frame gen".into()));
    h.run_steps(2);
    press(&mut h, Key::Enter);
    assert_eq!(
        h.state().app.page,
        Page::Settings,
        "a setting found by search opens Settings at that row"
    );
    h.key_press_modifiers(ctrl, Key::K);
    h.run_steps(3);
    assert!(h.state().app.search_open);
    press(&mut h, Key::Escape);
    assert!(!h.state().app.search_open, "Escape closes the search");
}

#[test]
fn every_control_on_every_page_has_a_name() {
    use egui::accesskit::Role;
    let mut h = harness(demo_app("ui-names"), [1400.0, 800.0]);
    let interactive = [
        Role::Button,
        Role::CheckBox,
        Role::RadioButton,
        Role::ComboBox,
        Role::TextInput,
        Role::MultilineTextInput,
        Role::Link,
        Role::Slider,
        Role::SpinButton,
    ];
    let mut summary = String::new();
    let mut shown = std::collections::BTreeSet::new();
    // Collected and reported together, so one run shows everything there is to fix.
    let mut problems = std::collections::BTreeSet::new();
    for theme in [Theme::Dark, Theme::Light] {
        for page in [
            Page::Home,
            Page::Mods,
            Page::Achievements,
            Page::Settings,
            Page::Console,
            Page::Versions,
            Page::About,
        ] {
            {
                let app = &mut h.state_mut().app;
                app.cfg.theme = theme;
                app.page = page;
                app.notices.clear();
                app.notify(NoticeKind::Error, "Example problem");
            }
            h.run_steps(3);
            let (mut controls, mut nodes) = (0, 0);
            for node in h.root().query_all_by(|_| true) {
                nodes += 1;
                let n = node.accesskit_node();
                shown.extend(n.label().unwrap_or_default().chars());
                if interactive.contains(&n.role()) {
                    controls += 1;
                    let name = n.label().unwrap_or_default();
                    if name.trim().is_empty() {
                        problems.insert(format!("{page:?}: a {:?} without a name", n.role()));
                    }
                }
            }
            if controls < 8 {
                problems.insert(format!("{page:?} exposes only {controls} controls"));
            }
            if !has(&h, "Problem:") {
                problems.insert(format!(
                    "{page:?}: a message does not carry its kind as a word"
                ));
            }
            // The whole page by keyboard: one full round of Tab only ever lands on named controls.
            let mut stops = 0;
            let mut first = None;
            for _ in 0..400 {
                press(&mut h, Key::Tab);
                let Some((role, name)) = focused(&h) else {
                    continue;
                };
                if name.trim().is_empty() {
                    problems.insert(format!("{page:?}: Tab stops on a {role:?} without a name"));
                    continue;
                }
                if first.as_ref() == Some(&(role, name.clone())) && stops > 2 {
                    break;
                }
                first.get_or_insert((role, name));
                stops += 1;
            }
            summary.push_str(&format!(
                "{theme:?} {page:?}: {nodes} nodes, {controls} named controls, {stops} Tab stops\n"
            ));
        }
    }
    // Onboarding, each step.
    h.state_mut().app.cfg.onboarded = false;
    h.state_mut().app.first_window.asked = true;
    for step in 0..4 {
        h.state_mut().app.onboarding_step = step;
        h.run_steps(3);
        let mut controls = 0;
        for node in h.root().query_all_by(|_| true) {
            let n = node.accesskit_node();
            shown.extend(n.label().unwrap_or_default().chars());
            if interactive.contains(&n.role()) {
                controls += 1;
                if n.label().unwrap_or_default().trim().is_empty() {
                    problems.insert(format!(
                        "onboarding step {step}: a {:?} without a name",
                        n.role()
                    ));
                }
            }
        }
        summary.push_str(&format!(
            "Onboarding step {}: {controls} named controls\n",
            step + 1
        ));
    }
    // Every character on screen exists in the bundled fonts: no empty boxes for icons.
    let font = egui::FontId::proportional(14.0);
    let missing: String = shown
        .iter()
        .filter(|c| !c.is_control() && !h.ctx.fonts_mut(|f| f.has_glyph(&font, **c)))
        .collect();
    if !missing.is_empty() {
        problems.insert(format!("no glyph in the bundled fonts for: {missing:?}"));
    }
    assert!(shown.len() > 60);
    std::fs::write(
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("accessibility-summary.txt"),
        summary,
    )
    .unwrap();
    assert!(problems.is_empty(), "{problems:#?}");
}

/// A first start for a player who has nothing of LARP's yet but the program.
fn new_player(tag: &str) -> (demo::Demo, AppDirs, std::path::PathBuf) {
    let home = scratch(tag);
    let d = demo::build(&home.join("demo"));
    let data = App::new(d.dirs.clone(), Net::new(false), GpuInfo::default()).places().data;
    std::fs::remove_dir_all(&data).unwrap();
    let dirs = d.dirs.clone();
    Config {
        larp_root: d.larp_root.to_string_lossy().into_owned(),
        ..Config::default()
    }
    .save(&dirs)
    .unwrap();
    (d, dirs, data.join(demo::PROFILE).join("menu_style.ini"))
}

fn first_start(dirs: &AppDirs, d: &demo::Demo) -> H {
    let mut app = App::new(dirs.clone(), Net::new(false), GpuInfo::default());
    app.dry_open = true;
    app.path_input = d.game_dir.to_string_lossy().into_owned();
    harness(app, [1400.0, 800.0])
}

fn click(h: &mut H, name: &str) {
    h.get_by_label(name).click();
    h.run_steps(3);
}

const QUESTION: &str = "How Should the Game Open?";

#[test]
fn a_new_player_is_asked_once_how_the_game_opens() {
    for (answer, mode) in [(None, "borderless"), (Some("Window"), "windowed")] {
        let (d, dirs, file) = new_player("ui-first-window");
        let mut h = first_start(&dirs, &d);
        assert!(has(&h, "Step 1 of 4"));
        click(&mut h, "Use this folder");
        assert!(has(&h, "Step 2 of 4"));
        click(&mut h, "Continue");
        assert!(has(&h, QUESTION) && has(&h, "Step 3 of 4"));
        // The answer that Continue takes is marked, in words too.
        assert!(has(&h, "Full screen, selected") && !has(&h, "Window, selected"));
        assert!(has(&h, "in Settings under Window mode"));
        if let Some(name) = answer {
            // With the keyboard, there and back and there again.
            for name in [name, "Full screen", name] {
                tab_to(&mut h, name);
                assert_eq!(focused(&h).unwrap().0, egui::accesskit::Role::RadioButton);
                press(&mut h, Key::Space);
                assert!(has(&h, &format!("{name}, selected")));
            }
        }
        click(&mut h, "Continue");
        assert!(has(&h, "Choose Your Look") && has(&h, "Step 4 of 4"));
        click(&mut h, "Back");
        assert!(has(&h, QUESTION), "Back leads to the question");
        click(&mut h, "Continue");
        assert!(!file.exists(), "nothing is written before the end");
        click(&mut h, "Get Started");
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text, format!("display_mode = {mode}\n"));

        // Settings has it, it can be changed there, and it is not asked again.
        let app = &mut h.state_mut().app;
        let setting = larpcity_launcher::core::settings_schema::Setting::by_key("LARP_DISPLAY_MODE").unwrap();
        assert_eq!(app.setting_value(setting).as_deref(), Some(mode));
        app.set_setting(setting, Some("windowed"));
        drop(h);
        let h = first_start(&dirs, &d);
        assert!(!has(&h, "Step 1") && !has(&h, QUESTION));
        assert_eq!(h.state().app.cfg.first_full_screen, None);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "display_mode = windowed\n");
    }
}

#[test]
fn a_player_with_settings_is_not_asked_and_nothing_changes() {
    // What is there in the profile's folder, or the line in the file of variables.
    for (name, text) in [
        ("menu_style.ini", "style = new\n"),
        ("settings.ini", "[picture]\nhdr = on\n"),
        ("saves/0001/slot.bin", "a save"),
        ("", "LARP_DISPLAY_MODE=windowed\n"),
    ] {
        let (d, dirs, file) = new_player("ui-first-known");
        let env = App::new(dirs.clone(), Net::new(false), GpuInfo::default()).places().env_file;
        let there = match name {
            "" => env,
            name => file.with_file_name(name),
        };
        std::fs::create_dir_all(there.parent().unwrap()).unwrap();
        std::fs::write(&there, text).unwrap();

        let mut h = first_start(&dirs, &d);
        assert!(has(&h, "Step 1 of 3"), "{name}");
        click(&mut h, "Use this folder");
        click(&mut h, "Continue");
        assert!(has(&h, "Choose Your Look") && has(&h, "Step 3 of 3"), "{name}");
        click(&mut h, "Get Started");
        assert!(h.state().app.cfg.onboarded);
        assert_eq!(h.state().app.cfg.first_full_screen, None);
        assert_eq!(std::fs::read_to_string(&there).unwrap(), text);
        assert!(there == file || !file.exists(), "{name}");
    }
    // Nor is a player whose setup is over, whatever is in the folder.
    let (d, dirs, file) = new_player("ui-first-over");
    let mut cfg = Config::load(&dirs);
    cfg.onboarded = true;
    cfg.save(&dirs).unwrap();
    let h = first_start(&dirs, &d);
    assert!(!has(&h, QUESTION) && !has(&h, "Step 1"));
    assert!(!file.exists());
}

#[test]
fn a_setup_closed_half_way_has_written_nothing_and_asks_again() {
    let (d, dirs, file) = new_player("ui-first-closed");
    let mut h = first_start(&dirs, &d);
    click(&mut h, "Use this folder");
    click(&mut h, "Continue");
    h.get_by_role_and_label(egui::accesskit::Role::RadioButton, "Window").click();
    h.run_steps(3);
    assert!(has(&h, "Window, selected"));
    click(&mut h, "Continue");
    drop(h);
    assert!(!file.exists());
    let cfg = Config::load(&dirs);
    assert!(!cfg.onboarded && cfg.first_full_screen.is_none());

    let mut h = first_start(&dirs, &d);
    assert!(has(&h, "Step 1 of 4"));
    click(&mut h, "Use this folder");
    click(&mut h, "Continue");
    assert!(has(&h, QUESTION) && has(&h, "Full screen, selected"));
}

#[test]
fn first_window_choice_is_kept_when_settings_cannot_be_written() {
    let (d, dirs, file) = new_player("ui-first-write-blocked");
    let mut h = first_start(&dirs, &d);
    click(&mut h, "Use this folder");
    click(&mut h, "Continue");
    assert!(has(&h, QUESTION));

    h.state_mut()
        .app
        .unreadable
        .push((Target::Env, "simulated read failure".to_owned()));
    click(&mut h, "Continue");
    click(&mut h, "Get Started");

    assert_eq!(h.state().app.cfg.first_full_screen, Some(true));
    assert_eq!(Config::load(&dirs).first_full_screen, Some(true));
    assert!(!file.exists());
}

/// The setup can be over before there is a LARP: it is downloaded afterwards.
#[test]
fn the_answer_waits_for_a_larp_without_settings() {
    for played in [false, true] {
        let (d, dirs, file) = new_player("ui-first-later");
        let away = d.home.join("not here yet");
        std::fs::rename(&d.larp_root, &away).unwrap();
        let mut h = first_start(&dirs, &d);
        click(&mut h, "Use this folder");
        click(&mut h, "Continue");
        assert!(has(&h, QUESTION));
        click(&mut h, "Continue");
        click(&mut h, "Get Started");
        drop(h);
        assert!(!file.exists());
        assert_eq!(Config::load(&dirs).first_full_screen, Some(true));

        std::fs::rename(&away, &d.larp_root).unwrap();
        if played {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "style = new\n").unwrap();
        }
        let app = App::new(dirs.clone(), Net::new(false), GpuInfo::default());
        assert_eq!(app.cfg.first_full_screen, None);
        assert_eq!(Config::load(&dirs).first_full_screen, None);
        let expected = if played { "style = new\n" } else { "display_mode = borderless\n" };
        assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
    }
}

#[test]
fn the_achievements_page_says_why_there_are_no_names() {
    let pack = scratch("ui-pack").join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    let file = pack.join("achievements.json");
    let mut h = harness(demo_app("ui-ach"), [1400.0, 800.0]);
    h.state_mut().app.page = Page::Achievements;
    h.run_steps(3);
    assert!(has(&h, "Names not installed"));

    // The pack chosen, with the file missing, damaged and good in turn.
    h.state_mut().app.cfg.achievements_pack = pack.to_string_lossy().into_owned();
    h.state_mut().app.reload_files();
    let why = |h: &Harness<'_, Shell>| h.state().app.achievement_names.clone();
    assert!(why(&h).unwrap().contains("has no achievements.json"));
    std::fs::write(&file, "[1,").unwrap();
    // Drawing alone does not read the pack again.
    h.run_steps(3);
    assert!(why(&h).unwrap().contains("has no achievements.json"));
    h.state_mut().app.reload_files();
    assert!(why(&h).unwrap().contains("cannot be used"));
    std::fs::write(&file, r#"{"achievements":[{"id":1,"name":"First Steps"}]}"#).unwrap();
    h.state_mut().app.reload_files();
    h.run_steps(3);
    assert_eq!(why(&h), None);
    assert!(!has(&h, "Names not installed") && has(&h, "First Steps"));

    // Without the pack the note is back.
    h.state_mut().app.cfg.achievements_pack.clear();
    h.state_mut().app.reload_files();
    assert!(why(&h).unwrap().contains("choose a folder"));
}

#[test]
fn pages_survive_large_text_and_a_small_window() {
    let mut h = harness(demo_app("ui-scale"), [860.0, 560.0]);
    for scale in [0.8, 1.0, 2.0] {
        h.state_mut().app.cfg.text_scale = scale;
        h.state_mut().app.cfg.reduced_motion = scale > 1.5;
        for page in [
            Page::Home,
            Page::Mods,
            Page::Achievements,
            Page::Settings,
            Page::Console,
            Page::Versions,
            Page::About,
        ] {
            h.state_mut().app.page = page;
            h.run_steps(3);
            assert!(
                has(&h, "Support on Ko-fi"),
                "{page:?} at {scale}: the footer stays"
            );
        }
        for step in 0..4 {
            h.state_mut().app.cfg.onboarded = false;
            h.state_mut().app.first_window.asked = true;
            h.state_mut().app.onboarding_step = step;
            h.run_steps(3);
            assert!(has(&h, &format!("Step {} of 4", step + 1)));
        }
        h.state_mut().app.cfg.onboarded = true;
    }
    assert_eq!(
        h.ctx.zoom_factor(),
        2.0,
        "the text size setting scales the whole interface"
    );
}

/// A line in user.env that keeps F10 from changing a setting is named on the page,
/// and the button beside it moves the choice to F10's own file.
#[test]
fn a_setting_that_f10_cannot_change_is_named_with_a_way_out() {
    use larpcity_launcher::core::Os;
    let mut app = demo_app("ui-f10");
    app.os = Os::Windows;
    let env = app.larp_root().join("user.env");
    std::fs::write(&env, "LARP_FRAME_GENERATION=2x\r\nLARP_NO_MODS=1\r\n").unwrap();
    app.reload_files();
    app.page = Page::Settings;
    let mut h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, "the F10 menu cannot change Frame generation, because user.env"));
    click_in_view(&mut h, "Let the F10 menu change them too");
    assert_eq!(std::fs::read_to_string(&env).unwrap(), "LARP_NO_MODS=1\r\n");
    let own = h.state().app.saves_folder().join("settings.ini");
    assert!(
        std::fs::read_to_string(own)
            .unwrap()
            .contains("frame_generation = 2x\n")
    );
    assert!(!has(&h, "the F10 menu cannot change Frame generation"));
}

#[test]
fn home_advises_series_s_on_a_small_card() {
    const ADVICE: &str = "Series S is recommended for this graphics card";
    let card = |gb: u64| {
        GpuInfo::from_adapters(vec![Adapter {
            name: "Test card".into(),
            vendor: Vendor::Nvidia,
            vram: gb << 30,
            driver: String::new(),
        }])
    };
    let mut app = demo_app("ui-console-advice");
    app.gpu = card(8);
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX, "the default");
    // The narrow window puts the choice on a line of its own.
    let mut h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, ADVICE) && has(&h, "(8 GB)"));
    h.set_size(egui::vec2(760.0, 560.0));
    h.run_steps(3);
    assert!(has(&h, ADVICE));
    assert_eq!(
        h.state().app.cfg.profile,
        ConsoleProfile::SeriesX,
        "it only advises"
    );

    h.state_mut().app.cfg.profile = ConsoleProfile::SeriesS;
    h.run_steps(3);
    assert!(!has(&h, ADVICE), "gone once Series S is chosen");

    h.state_mut().app.cfg.profile = ConsoleProfile::SeriesX;
    h.state_mut().app.gpu = card(16);
    h.run_steps(3);
    assert!(!has(&h, ADVICE), "nothing to say about a larger card");
}

/// A demo with a card of `mib` MiB and LARP `version`.
fn app_with_card(tag: &str, mib: u64, version: &str) -> App {
    let mut app = demo_app(tag);
    app.gpu = GpuInfo::from_adapters(vec![Adapter {
        name: "Test card".into(),
        vendor: Vendor::Nvidia,
        vram: mib << 20,
        driver: String::new(),
    }]);
    std::fs::write(
        app.larp_root().join("BUILD.txt"),
        format!("LarpCity {version} - Windows\r\n"),
    )
    .unwrap();
    app.reload_files();
    app
}

const PROFILE_OFFER: &str = "The small graphics card profile helps";

#[test]
fn a_card_with_6_gb_is_offered_the_small_card_profile_and_one_click_uses_it() {
    let app = app_with_card("ui-small-card-use", 5_994, "v1.4-rc.4");
    let own = app.saves_folder().join("settings.ini");
    let before = std::fs::read_to_string(&own).unwrap_or_default();
    let mut h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, PROFILE_OFFER) && has(&h, "has 6 GB of memory"));
    h.set_size(egui::vec2(760.0, 560.0));
    h.run_steps(3);
    assert!(has(&h, PROFILE_OFFER));
    assert_eq!(
        std::fs::read_to_string(&own).unwrap_or_default(),
        before,
        "an offer changes nothing"
    );
    assert_eq!(h.state().app.console_profile(), ConsoleProfile::SeriesX);

    click_in_view(&mut h, "Use the profile");
    h.run_steps(3);
    assert!(std::fs::read_to_string(&own).unwrap().contains("small_card = on"));
    assert!(!has(&h, PROFILE_OFFER));
    let app = &h.state().app;
    assert_eq!(app.console_profile(), ConsoleProfile::SeriesS);
    assert_eq!(app.cfg.profile, ConsoleProfile::SeriesX, "the player's own choice stays");

    // Off again: the console is the player's, and the offer does not come back.
    let small_card =
        larpcity_launcher::core::settings_schema::Setting::by_key("LARP_SMALL_CARD").unwrap();
    h.state_mut().app.set_setting(small_card, Some("0"));
    h.run_steps(3);
    assert_eq!(h.state().app.console_profile(), ConsoleProfile::SeriesX);
    assert!(!has(&h, PROFILE_OFFER));
}

#[test]
fn no_thanks_puts_the_small_card_profile_away_for_good() {
    let app = app_with_card("ui-small-card-no", 4_096, "v1.4");
    let own = app.saves_folder().join("settings.ini");
    let dirs = app.dirs.clone();
    let before = std::fs::read_to_string(&own).unwrap_or_default();
    let mut h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, PROFILE_OFFER) && has(&h, "has 4 GB of memory"));
    click_in_view(&mut h, "No thanks");
    h.run_steps(3);
    assert!(!has(&h, PROFILE_OFFER));
    assert!(Config::load(&dirs).small_card_declined, "remembered");
    assert_eq!(std::fs::read_to_string(&own).unwrap_or_default(), before);
    assert!(has(&h, "Series S is recommended"), "the plain advice is back");
}

#[test]
fn the_small_card_profile_is_offered_only_where_it_helps_and_exists() {
    for (tag, mib, version, offered) in [
        ("ui-small-card-8", 7_956, "v1.4", false),
        ("ui-small-card-unknown", 0, "v1.4", false),
        ("ui-small-card-old", 5_994, "v1.4-rc.3", false),
        ("ui-small-card-new", 5_994, "v1.4-rc.5", true),
    ] {
        let mut app = app_with_card(tag, mib, version);
        assert_eq!(app.small_card_offer().is_some(), offered, "{tag}");
        app.gpu = GpuInfo::default();
        assert_eq!(app.small_card_offer(), None, "{tag}: no card known");
    }
}

#[test]
fn only_a_new_player_with_a_small_card_starts_as_series_s() {
    let finish = |tag: &str, gb: u64, there: &[&str]| {
        let mut app = demo_app(tag);
        app.gpu = GpuInfo::from_adapters(vec![Adapter {
            name: "Test card".into(),
            vendor: Vendor::Nvidia,
            vram: gb << 30,
            driver: String::new(),
        }]);
        app.cfg.onboarded = false;
        let data = app.places().data;
        let _ = std::fs::remove_dir_all(&data);
        for path in there {
            std::fs::create_dir_all(data.join(path)).unwrap();
        }
        app.finish_onboarding();
        let told = app.notices.iter().any(|n| n.text.contains("Series S was chosen"));
        assert_eq!(told, app.cfg.profile == ConsoleProfile::SeriesS);
        assert_eq!(Config::load(&app.dirs).profile, app.cfg.profile, "saved");
        app.cfg.profile
    };
    let new: &[&[&str]] = &[
        &[],
        &["not a profile"],
        &["0A1B2C3D"],
        &["0A1B2C3D/saves", "0A1B2C3D/storage", "not a profile"],
    ];
    for there in new {
        assert_eq!(finish("ui-new-small", 8, there), ConsoleProfile::SeriesS, "{there:?}");
    }
    for there in [["0A1B2C3D/saves/a save"], ["0A1B2C3D/storage/a file"]] {
        assert_eq!(finish("ui-old-small", 8, &there), ConsoleProfile::SeriesX, "{there:?}");
    }
    assert_eq!(finish("ui-new-large", 16, &[]), ConsoleProfile::SeriesX);
    assert_eq!(finish("ui-new-unknown", 0, &[]), ConsoleProfile::SeriesX);
}

#[test]
fn footer_links_settings_and_mods() {
    let mut h = harness(demo_app("ui-links"), [1400.0, 800.0]);
    h.get_by_label_contains("Support on Ko-fi").click();
    h.run_steps(3);
    h.get_by_label_contains("Website").click();
    h.run_steps(3);
    assert_eq!(
        h.state().app.opened,
        ["https://ko-fi.com/gamingwithhomie", "https://larpcity.xyz/"]
    );

    // About repeats both links and credits the people whose work this builds on.
    h.get_by_label("About").click();
    h.run_steps(3);
    assert_eq!(h.state().app.page, Page::About);
    assert_eq!(h.query_all_by_label_contains("Support on Ko-fi").count(), 2);
    assert!(has(&h, "https://ko-fi.com/gamingwithhomie") && has(&h, "https://larpcity.xyz/"));
    assert!(has(&h, "Hi_Voltag3") && has(&h, "owsware") && has(&h, "No telemetry"));

    // Mods: a switch per mod; screen readers get its state with its name.
    h.state_mut().app.page = Page::Mods;
    h.run_steps(3);
    let switched_on = |h: &H, name: &str| {
        h.get_by_label(name).accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
    };
    assert!(switched_on(&h, "PhotoMode.dll") && !switched_on(&h, "OldTweak.dll"));
    h.get_by_label("PhotoMode.dll").click();
    h.run_steps(3);
    assert!(
        !h.state()
            .app
            .mods
            .iter()
            .find(|m| m.name == "PhotoMode.dll")
            .unwrap()
            .enabled
    );
    if no_mods_is_used(&h) {
        h.get_by_label("Start without any mods").click();
        h.run_steps(3);
        assert_eq!(h.state().app.env.get("LARP_NO_MODS").as_deref(), Some("1"));
    } else {
        assert!(has(&h, "Not used by the Linux build"));
    }

    // Settings: accessibility switches, Discord off, no update address.
    h.state_mut().app.page = Page::Settings;
    h.run_steps(3);
    assert!(!h.state().app.cfg.discord_presence && h.state().app.cfg.update_url.is_empty());
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Reduce motion")
        .click();
    h.run_steps(3);
    assert!(h.state().app.cfg.reduced_motion);
    h.get_by_label("Light").click();
    h.run_steps(3);
    assert_eq!(h.state().app.cfg.theme, Theme::Light);
    // On Linux the experimental switches are ones its start script does not pass
    // on, so they carry that tag instead.
    assert!(
        has(&h, "[Experimental]") || (cfg!(target_os = "linux") && has(&h, "[Not on Linux]")),
        "risky switches are marked in words"
    );
    assert!(
        Config::load(&h.state().app.dirs).reduced_motion,
        "choices are saved at once"
    );
    // What the window does while the game runs: open unless asked otherwise.
    use larpcity_launcher::core::config::WhilePlaying;
    assert_eq!(h.state().app.cfg.while_playing, WhilePlaying::KeepOpen);
    h.get_by_label("Minimise the launcher").click_accesskit();
    h.run_steps(3);
    assert_eq!(
        Config::load(&h.state().app.dirs).while_playing,
        WhilePlaying::Minimise
    );
}

#[test]
fn settings_opens_the_players_own_file() {
    let mut h = harness(demo_app("ui-own-file"), [1400.0, 800.0]);
    h.state_mut().app.page = Page::Settings;
    h.run_steps(3);
    let name = h.state().app.variables_file();
    click_in_view(&mut h, &format!("Open {name}"));
    let opened = h.state().app.opened.clone();
    assert!(opened.len() == 1 && opened[0].ends_with(name), "{opened:?}");
}

/// What LARP's Linux start script does not read is shown switched off, with the
/// reason. The system is a field of the app, so this is checked on any system.
#[test]
fn linux_shows_what_its_start_script_does_not_read() {
    use larpcity_launcher::core::Os;
    use larpcity_launcher::core::settings_schema::Setting;
    let mut app = demo_app("ui-linux");
    app.os = Os::Linux;
    app.reload_files();
    app.page = Page::Mods;
    let mut h = harness(app, [1400.0, 800.0]);
    let disabled = |h: &H, name: &str| {
        let mut named = h.query_all_by_label(name).peekable();
        assert!(named.peek().is_some(), "nothing is named {name:?}");
        named.any(|n| n.accesskit_node().is_disabled())
    };

    // Mods: the switch is there, cannot be used, and says why.
    assert!(has(&h, "Not used by the Linux build of LARP."));
    assert!(disabled(&h, "Start without any mods"));
    assert!(!has(&h, "makes LARP skip all three"));
    h.get_by_label("Start without any mods").click();
    h.run_steps(3);
    assert_eq!(h.state().app.env.get("LARP_NO_MODS"), None);
    assert!(!disabled(&h, "Refresh"));

    // Settings: a switch it does not pass on is marked in words and cannot be
    // changed; one it does pass on is as on Windows.
    h.state_mut().app.page = Page::Settings;
    h.run_steps(3);
    assert!(has(&h, "[Not on Linux]"));
    assert!(disabled(
        &h,
        Setting::by_key("LARP_SAFE_MODE").unwrap().label
    ));
    assert!(!disabled(
        &h,
        Setting::by_key("LARP_UPSCALER").unwrap().label
    ));
    assert!(disabled(&h, "Input preset"));
}

#[test]
fn the_scroll_bar_is_a_named_keyboard_control() {
    use egui::accesskit::Role;
    // A small window with large text: Home has to scroll even with its banner at
    // the lowest.
    let mut app = demo_app("ui-scroll");
    app.cfg.text_scale = 1.5;
    let mut h = harness(app, [1000.0, 600.0]);
    let before = tab_to(&mut h, "Page scroll bar");
    assert!(
        before.iter().any(|n| n.contains("PLAY")),
        "the page comes before its scroll bar: {before:?}"
    );
    assert_eq!(focused(&h).unwrap().0, Role::ScrollBar);
    let value = |h: &H| {
        let node = h
            .root()
            .query_all_by(|n| n.is_focused() && n.role() == Role::ScrollBar)
            .next()
            .expect("the scroll bar keeps keyboard focus");
        let n = node.accesskit_node();
        (n.numeric_value().unwrap(), n.max_numeric_value().unwrap())
    };
    press(&mut h, Key::Home);
    assert_eq!(value(&h).0, 0.0);
    press(&mut h, Key::End);
    let (at, max) = value(&h);
    assert!(
        max > 0.0 && at == max,
        "End goes to the bottom: {at} of {max}"
    );
    press(&mut h, Key::ArrowUp);
    let (at, max) = value(&h);
    assert!(
        at < max,
        "Up scrolls back and focus stays on the bar: {at} of {max}"
    );
    press(&mut h, Key::ArrowDown);
    assert_eq!(value(&h).0, max);
    // The footer follows the page in Tab order.
    press(&mut h, Key::Tab);
    assert!(focused(&h).unwrap().1.contains("Support on Ko-fi"));
}

#[test]
fn focus_rings_are_for_the_keyboard() {
    use larpcity_launcher::ui::theme;
    let mut h = harness(demo_app("ui-focus"), [1400.0, 800.0]);
    assert!(
        !theme::focus_visible(&h.ctx) && focused(&h).is_none(),
        "nothing is ringed at start-up"
    );
    press(&mut h, Key::Tab);
    assert!(theme::focus_visible(&h.ctx) && focused(&h).is_some());
    // A real mouse click on a tab: it works, and it leaves no ring behind.
    // (The first "Mods" is the tab; Home has a shortcut of the same name.)
    let at = h.get_all_by_label("Mods").next().unwrap().rect().center();
    h.event(egui::Event::PointerMoved(at));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.run_steps(2);
    }
    assert_eq!(h.state().app.page, Page::Mods);
    assert!(!theme::focus_visible(&h.ctx));
    assert!(
        focused(&h).is_none(),
        "a clicked button does not keep the focus: {:?}",
        focused(&h)
    );
    // The keyboard brings the rings back.
    press(&mut h, Key::Tab);
    assert!(theme::focus_visible(&h.ctx) && focused(&h).is_some());
}

#[test]
fn messages_leave_by_themselves_but_problems_stay() {
    let mut h = harness(demo_app("ui-toasts"), [1400.0, 800.0]);
    {
        let app = &mut h.state_mut().app;
        app.notify(
            NoticeKind::Info,
            "The game closed after less than a minute.",
        );
        app.notify(NoticeKind::Success, "Saved.");
        app.notify(NoticeKind::Error, "Example problem");
    }
    h.run_steps(3);
    assert!(has(&h, "Note:") && has(&h, "Done:") && has(&h, "Problem:"));
    for n in &mut h.state_mut().app.notices {
        n.shown -= Duration::from_secs(30);
    }
    h.run_steps(3);
    assert!(!has(&h, "Note:") && !has(&h, "Done:"), "old notes are gone");
    assert!(has(&h, "Problem:"), "a problem waits for Dismiss");
    assert!(
        h.state()
            .app
            .console
            .snapshot()
            .iter()
            .any(|l| l.contains("less than a minute")),
        "what left is still in the Console"
    );
    h.get_by_label("Dismiss").click();
    h.run_steps(3);
    assert!(!has(&h, "Problem:"));
}

#[test]
fn an_automatic_save_copy_can_be_kept_for_good() {
    use larpcity_launcher::core::savecopies::{self, Job, When};
    use larpcity_launcher::ui::app::SAVES_SECTION;
    let mut app = demo_app("ui-copies");
    app.backup_saves();
    let own = app.backups[0].name.clone();
    let job = Job {
        home: app.dirs.root.clone(),
        data: app.data_dir(),
        profile: larpcity_launcher::demo::PROFILE.into(),
        backups: app.dirs.save_backups(),
        larp_exe: app.larp_root().join("bin/larp.exe"),
        when: When::BeforePlay,
        now: 1_766_700_000,
    };
    savecopies::run(&job, &Default::default()).unwrap();
    app.reload_files();
    let copy = app.copies.names[0].clone();
    app.go_to_section(SAVES_SECTION);
    let mut h = harness(app, [1400.0, 800.0]);
    h.run_steps(3);
    assert!(has(&h, "Copy saves by itself") && has(&h, &own) && has(&h, &copy));
    // One button: the player's own backup needs none.
    click_in_view(&mut h, "Keep");
    h.run_steps(2);
    let app = &h.state().app;
    assert!(app.copies.names.is_empty() && app.backups.iter().any(|b| b.name == copy));
}

/// A run that fails says why, by the log of that run, and leads to the zip for a report.
#[test]
fn a_failed_run_says_why_and_offers_the_logs() {
    use larpcity_launcher::core::Os;
    let mut app = demo_app("ui-failed-run");
    let root = app.larp_root();
    // The wait keeps the time of the log clear of the start's, whatever the file
    // system's clock.
    let error = "Error: no replacement shaders: none of these folders exists:";
    let (script, text) = match Os::current() {
        Os::Windows => (
            root.join("series-x.cmd"),
            format!(
                "@echo off\r\nping -n 2 127.0.0.1 >nul\r\necho {error} %~dp0bin\\shader-replace> \"%~dp0logs\\play.log\"\r\nexit /b 1\r\n"
            ),
        ),
        Os::Linux => (
            root.join("linux/run.sh"),
            format!(
                "#!/usr/bin/env bash\nsleep 1\necho '{error} /opt/shader-replace' > '{}'\nexit 1\n",
                app.places().play_log.display()
            ),
        ),
    };
    std::fs::create_dir_all(app.places().play_log.parent().unwrap()).unwrap();
    std::fs::write(script, text).unwrap();
    app.play();
    let mut h = harness(app, [1400.0, 800.0]);
    let wait = |h: &mut H, text: &str| {
        let start = Instant::now();
        while !has(h, text) {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "no {text:?}: {:?}",
                h.state().app.notices
            );
            std::thread::sleep(Duration::from_millis(20));
            h.run_steps(1);
        }
    };
    wait(&mut h, "The game ended with code 1.");
    assert!(has(&h, "shader-replace is missing") && has(&h, "UPDATE zip"));
    let console = h.state().app.console.snapshot();
    assert!(
        console.iter().any(|l| l.contains("shader-replace is missing")),
        "the reason is in the Console too: {console:?}"
    );
    // A new message is measured in its first frame and moved to the corner in the next.
    h.run_steps(3);
    h.get_by_label("Collect logs").click();
    wait(&mut h, "Report written");
}

#[test]
fn find_it_for_me_and_dropped_mods() {
    let home = scratch("ui-find");
    let d = demo::build(&home.join("demo"));
    let dirs = AppDirs {
        root: home.join("first-start"),
    };
    Config {
        larp_root: d.larp_root.to_string_lossy().into_owned(),
        ..Config::default()
    }
    .save(&dirs)
    .unwrap();
    let mut app = App::new(dirs, Net::new(false), GpuInfo::default());
    app.dry_open = true;
    // An empty place first, then the demo's folder, which holds one game.
    app.search_roots = Some(vec![home.join("nothing-here")]);
    let mut h = harness(app, [1400.0, 800.0]);
    h.get_by_label("Find it for me").click();
    h.run_steps(3);
    assert_eq!(h.state().app.onboarding_step, 0);
    assert!(has(&h, "Problem: No game was found"));
    h.state_mut().app.search_roots = Some(vec![d.home.clone()]);
    h.get_by_label("Find it for me").click();
    h.run_steps(3);
    assert_eq!(h.state().app.onboarding_step, 1);
    assert_eq!(
        h.state().app.cfg.game_dir,
        d.game_dir.to_string_lossy().into_owned()
    );
    assert!(has(&h, demo::TITLE));

    // Typing a path says at once whether the manifest is there.
    h.state_mut().app.onboarding_step = 0;
    h.run_steps(3);
    assert!(has(&h, "appxmanifest.xml found"));
    h.state_mut().app.path_input = home.to_string_lossy().into_owned();
    h.run_steps(3);
    assert!(has(&h, "appxmanifest.xml not found here"));

    // Mods page: a file dropped on the window is copied in; another kind is refused.
    {
        let app = &mut h.state_mut().app;
        app.cfg.onboarded = true;
        app.page = Page::Mods;
    }
    h.run_steps(3);
    let dropped = home.join("NewMod.asi");
    std::fs::write(&dropped, b"mod").unwrap();
    std::fs::write(home.join("notes.txt"), b"text").unwrap();
    for file in ["NewMod.asi", "notes.txt"] {
        h.input_mut().dropped_files.push(egui::DroppedFile {
            path: Some(home.join(file)),
            ..Default::default()
        });
    }
    h.run_steps(3);
    assert!(d.larp_root.join("mods").join("NewMod.asi").is_file());
    assert!(!d.larp_root.join("mods").join("notes.txt").exists());
    assert!(has(&h, "NewMod.asi") && has(&h, "Problem:") && has(&h, "Done:"));
    // With no mods the page says so, and says how to add one.
    h.state_mut().app.mods.clear();
    h.run_steps(2);
    assert!(has(&h, "No mods yet") && has(&h, "Drop .dll or .asi files here"));
}

#[test]
fn mods_of_all_three_folders_and_the_script_hook() {
    use egui::accesskit::{Role, Toggled};
    use larpcity_launcher::core::mods::Place;
    let home = scratch("ui-three");
    let d = demo::build(&home.join("demo"));
    let mut cfg = Config::load(&d.dirs);
    cfg.onboarded = true;
    cfg.save(&d.dirs).unwrap();
    let mut app = App::new(d.dirs.clone(), Net::new(false), GpuInfo::default());
    app.dry_open = true;
    // The demo has a stand-in for the mods folder in the player's profile; a mod
    // beside larp.exe is added here.
    std::fs::create_dir_all(d.larp_root.join("bin/mods")).unwrap();
    std::fs::write(d.larp_root.join("bin/mods/BesideExe.asi"), b"mod").unwrap();
    app.reload_files();
    app.page = Page::Mods;
    let mut h = harness(app, [1400.0, 800.0]);

    // Every folder LARP reads is listed, each mod under its own, in LARP's order.
    let listed: Vec<String> = h
        .state()
        .app
        .mods
        .iter()
        .map(|m| format!("{:?} {}", m.place, m.name))
        .collect();
    assert_eq!(
        listed,
        [
            "Larp ExampleTrainer.asi",
            "Larp OldTweak.dll",
            "Larp PhotoMode.dll",
            "Bin BesideExe.asi",
            "Profile MyOwnMod.asi",
            "Profile PhotoMode.dll",
        ]
    );
    let switched_on =
        |h: &H, name: &str| h.get_by_label(name).accesskit_node().toggled() == Some(Toggled::True);
    // Each folder is named as this system writes it.
    let (in_larp, in_bin, in_profile) = (
        Place::Larp.label(),
        Place::Bin.label(),
        Place::Profile.label(),
    );
    let beside_exe = format!("BesideExe.asi in {in_bin}");
    let my_own = format!("MyOwnMod.asi in {in_profile}");
    assert!(switched_on(&h, "PhotoMode.dll"));
    assert!(switched_on(&h, &beside_exe));
    assert!(switched_on(&h, &my_own));
    assert!(switched_on(&h, &format!("PhotoMode.dll in {in_profile}")));
    for place in Place::ALL {
        assert!(
            has(&h, &format!("Open folder {}", place.label())),
            "{place:?} has its heading and its button"
        );
    }
    assert!(
        has(
            &h,
            &format!("Not loaded: {in_larp} has a file of the same name")
        ),
        "a namesake in an earlier folder is said to win"
    );

    // Off works where the file is, in each folder.
    click_in_view(&mut h, &my_own);
    assert!(d.profile_mods.join("MyOwnMod.asi.off").is_file());
    click_in_view(&mut h, &beside_exe);
    assert!(d.larp_root.join("bin/mods/BesideExe.asi.off").is_file());
    click_in_view(&mut h, "PhotoMode.dll");
    assert!(d.larp_root.join("mods/PhotoMode.dll.off").is_file());
    assert!(
        !has(&h, "Not loaded:"),
        "with the first copy off, the profile's copy is the one LARP loads"
    );

    // A dropped file goes to the folder chosen, and never beside a namesake elsewhere.
    assert_eq!(h.state().app.drop_target(), Place::Larp);
    let radio = format!("Add dropped files to {in_profile}");
    h.get_by_role_and_label(Role::RadioButton, &radio)
        .scroll_to_me();
    h.run_steps(24);
    h.get_by_role_and_label(Role::RadioButton, &radio).click();
    h.run_steps(3);
    assert_eq!(h.state().app.cfg.mods_drop, Place::Profile);
    assert_eq!(Config::load(&d.dirs).mods_drop, Place::Profile);
    for file in ["Dropped.asi", "ExampleTrainer.asi"] {
        std::fs::write(home.join(file), b"mod").unwrap();
        h.input_mut().dropped_files.push(egui::DroppedFile {
            path: Some(home.join(file)),
            ..Default::default()
        });
    }
    h.run_steps(3);
    assert!(d.profile_mods.join("Dropped.asi").is_file());
    assert!(!d.larp_root.join("mods/Dropped.asi").exists());
    assert!(!d.profile_mods.join("ExampleTrainer.asi").exists());
    assert!(has(&h, &format!("already in {in_larp}")));
    assert!(has(&h, &format!("Dropped.asi to {in_profile}")));

    // The script hook beside larp.exe has a row of its own and an honest note.
    assert!(has(&h, "Script hook installed in bin\\"));
    assert!(has(&h, "xinput1_4.dll is beside larp.exe") && has(&h, "does not switch it off"));
    // "Start without any mods" is one switch for all three folders: nothing is
    // renamed for it, and the hook is exactly as it was.
    // (LARP's Linux start script does not pass the switch on: there it is shown
    // switched off, with the reason.)
    if no_mods_is_used(&h) {
        click_in_view(&mut h, "Start without any mods");
        assert_eq!(h.state().app.env.get("LARP_NO_MODS").as_deref(), Some("1"));
    } else {
        assert!(has(&h, "Not used by the Linux build"));
    }
    assert!(d.profile_mods.join("Dropped.asi").is_file());
    assert!(d.profile_mods.join("PhotoMode.dll").is_file());
    assert!(d.larp_root.join("mods/ExampleTrainer.asi").is_file());
    assert_eq!(
        std::fs::read(d.larp_root.join("bin/xinput1_4.dll"))
            .unwrap()
            .len(),
        9_000
    );
    assert!(d.larp_root.join("bin/plugins/ExamplePlugin.asi").is_file());
    assert!(d.larp_root.join("bin/scripts/example.luau").is_file());
    assert!(has(&h, "Script hook installed in bin\\"));
}

#[test]
fn browse_mods_links_each_have_a_name() {
    use egui::accesskit::Role;
    use larpcity_launcher::core::catalog;
    let mut h = harness(demo_app("ui-browse"), [1400.0, 800.0]);
    h.state_mut().app.page = Page::Mods;
    h.run_steps(3);
    assert!(
        !has(&h, "Open page"),
        "the links are on the tab of their own"
    );
    h.get_by_label("Browse mods").click();
    h.run_steps(3);

    let list = catalog::built_in();
    assert!(list.mods.len() >= 30 && list.problems().is_empty());
    let (mut links, mut unnamed) = (Vec::new(), Vec::new());
    for node in h.root().query_all_by(|_| true) {
        let n = node.accesskit_node();
        let name = n.label().unwrap_or_default().to_string();
        if n.role() == Role::Button {
            if name.trim().is_empty() {
                unnamed.push(format!("{:?}", n.role()));
            }
            if name.starts_with("Open page") {
                links.push(name);
            }
        }
    }
    assert!(unnamed.is_empty(), "{unnamed:?}");
    // One button an entry, and each says which mod's page it opens.
    let mut expected: Vec<String> = list
        .mods
        .iter()
        .map(|m| format!("Open page: {}", m.name))
        .collect();
    links.sort();
    expected.sort();
    assert_eq!(links, expected);

    // Every category and entry is on the page in its own words.
    for (category, entries) in list.by_category() {
        assert!(has(&h, &category.to_uppercase()), "{category}");
        for m in entries {
            assert!(has(&h, &m.about), "{}", m.name);
            assert!(has(&h, &format!("by {}", m.author)), "{}", m.name);
            assert!(has(&h, &format!("Licence: {}.", m.licence)), "{}", m.name);
        }
    }
    assert!(has(&h, "does not download, install or check"));
    assert!(has(&h, "-Menu None") && has(&h, "For single-player use."));

    // A button hands the author's page to the browser, and that is all it does.
    click_in_view(&mut h, "Open page: Kerosene");
    click_in_view(&mut h, "Open page: x3GPS");
    assert_eq!(
        h.state().app.opened,
        [
            "https://github.com/ACDevkit/Kerosene",
            "https://github.com/Alexr03/x3GPS"
        ]
    );
    // By keyboard as well.
    tab_to(&mut h, "Open page: ViceHook");
    press(&mut h, Key::Enter);
    assert_eq!(
        h.state().app.opened.last().map(String::as_str),
        Some("https://github.com/0x000NULL/vicehook")
    );
    assert_eq!(h.state().app.opened.len(), 3);

    // Back to what is installed; the search box reaches the list too.
    click_in_view(&mut h, "Installed mods");
    assert!(has(&h, "Open mods folder") && !has(&h, "Open page"));
    h.state_mut()
        .app
        .run_action(larpcity_launcher::ui::app::Action::BrowseMods);
    h.run_steps(3);
    assert!(has(&h, "Open page: Kerosene"));
}

#[test]
fn the_shader_heap_is_told_with_the_command_for_the_card() {
    use larpcity_launcher::core::Os;
    use larpcity_launcher::core::shaderheap::{Profile, ShaderHeap};
    use larpcity_launcher::ui::app::shader_heap::Look;
    let card = |vendor| {
        GpuInfo::from_adapters(vec![Adapter {
            name: "Example 8 GB".into(),
            vendor,
            vram: 8188 << 20,
            driver: "1.0".into(),
        }])
    };
    const NOTE: &str = "the NVIDIA shader heap is too small";
    let mut app = demo_app("ui-shader-heap");
    app.os = Os::Windows;
    app.gpu = card(Vendor::Nvidia);
    let exe = app.larp_exe();
    let is = |mb| {
        Ok(ShaderHeap {
            mb,
            profile: Profile::Larp,
        })
    };
    app.shader_heap_read(exe.with_file_name("another.exe"), 1, is(None));
    assert!(app.shader_heap_line().is_none(), "the answer for another folder");
    app.shader_heap = Some(Look::pending(exe.clone(), 1));
    app.shader_heap_read(exe.clone(), 0, is(Some(2048)));
    assert!(app.shader_heap_pending(), "old response cannot answer the current query");
    app.shader_heap_read(exe.clone(), 1, is(None));
    let old_root = app.cfg.larp_root.clone();
    app.cfg.larp_root = app.larp_root().join("uninstalled").to_string_lossy().into_owned();
    assert!(app.shader_heap_line().is_none() && app.shader_heap_to_set().is_none() && !app.shader_heap_too_small());
    app.cfg.larp_root = old_root;

    let mut h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, NOTE));
    h.get_by_label("Show how to set it").click();
    h.run_steps(30);
    assert_eq!(h.state().app.page, Page::Settings);
    assert!(has(&h, "Not set for larp.exe") && has(&h, "(8 GB): 1024 MiB"));
    assert!(has(&h, "larp.exe nv-profile --mb 1024"));
    click_in_view(&mut h, "Copy the command");
    assert!(has(&h, "Command copied."));

    // Set: said, with nothing left to copy, and Home is quiet.
    h.state_mut().app.shader_heap = Some(Look::pending(exe.clone(), 2));
    h.state_mut().app.shader_heap_read(exe.clone(), 2, is(Some(1024)));
    h.run_steps(3);
    assert!(has(&h, "Set to 1024 MiB for larp.exe."));
    assert!(!has(&h, "Copy the command") && !has(&h, "--mb"));
    h.state_mut().app.page = Page::Home;
    h.run_steps(3);
    assert!(!has(&h, NOTE));

    // Neither another maker's card nor Linux has this setting.
    let app = &mut h.state_mut().app;
    app.shader_heap = Some(Look::pending(exe.clone(), 3));
    app.shader_heap_read(exe, 3, is(None));
    app.gpu = card(Vendor::Amd);
    assert!(app.shader_heap_line().is_none() && !app.shader_heap_too_small());
    app.gpu = card(Vendor::Nvidia);
    assert!(app.shader_heap_line().is_some());
    app.os = Os::Linux;
    assert!(app.shader_heap_line().is_none() && !app.shader_heap_too_small());
}

/// With two cards the size is for the one with more memory, and the game may run on the
/// other: the line says which card it speaks of.
#[test]
fn the_shader_heap_names_its_card_where_there_are_two() {
    use larpcity_launcher::core::Os;
    use larpcity_launcher::core::shaderheap::{Profile, ShaderHeap};
    use larpcity_launcher::ui::app::shader_heap::Look;
    let card = |name: &str, mb: u64| Adapter {
        name: name.into(),
        vendor: Vendor::Nvidia,
        vram: mb << 20,
        driver: "1.0".into(),
    };
    let (small, large) = (card("Example Card A", 8188), card("Example Card B", 16_376));
    for cards in [vec![small.clone(), large.clone()], vec![large, small]] {
        let mut app = demo_app("ui-shader-heap-two");
        app.os = Os::Windows;
        app.gpu = GpuInfo::from_adapters(cards);
        let exe = app.larp_exe();
        for (request, answer) in [
            (1, Ok(ShaderHeap { mb: None, profile: Profile::Larp })),
            (2, Err("The driver did not answer.".to_owned())),
        ] {
            app.shader_heap = Some(Look::pending(exe.clone(), request));
            app.shader_heap_read(exe.clone(), request, answer);
            let line = app.shader_heap_line().unwrap();
            assert!(line.ends_with("Recommended for Example Card B (16 GB): 2048 MiB."), "{line}");
            assert!(!line.contains("Example Card A"), "{line}");
        }
    }
}

#[test]
fn home_offers_an_old_shader_cache_until_told_no() {
    let mut app = demo_app("ui-old-cache");
    let old = app.larp_root().with_file_name("Larp rc.1");
    for (rel, text) in [
        ("bin/larp.exe", "never run"),
        ("linux/run.sh", "never run"),
        ("BUILD.txt", "LarpCity v1.4-rc.1 - fixture\r\n"),
        ("cache/shaders/ab/cdef", "shader"),
        ("cache/pipelines/drawn-pipelines.txt", "0123456789abcdef0123456789abcdef\n"),
    ] {
        std::fs::create_dir_all(old.join(rel).parent().unwrap()).unwrap();
        std::fs::write(old.join(rel), text).unwrap();
    }
    let until = Instant::now() + Duration::from_secs(60);
    while app.carry.offer.is_none() {
        assert!(Instant::now() < until, "the old folder was not found");
        app.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    let dirs = app.dirs.clone();
    let mut h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, "shader cache of v1.4-rc.1 in"));
    tab_to(&mut h, "Copy the old shader cache");
    press(&mut h, Key::Enter);
    let until = Instant::now() + Duration::from_secs(60);
    while h.state().app.confirm.is_none() {
        assert!(Instant::now() < until, "the size was not counted");
        std::thread::sleep(Duration::from_millis(10));
        h.run_steps(1);
    }
    h.run_steps(3);
    assert!(has(&h, "Copy this shader cache?") && has(&h, "The old folder is only read"));
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(h.state().app.task.is_none());

    click_in_view(&mut h, "No thanks");
    assert!(!has(&h, "Copy the old shader cache"));
    let root = h.state().app.larp_root();
    assert_eq!(
        Config::load(&dirs).cache_offer_declined,
        root.to_string_lossy()
    );
    // Settings still has it.
    h.state_mut().app.page = Page::Settings;
    h.run_steps(3);
    assert!(has(&h, "Copy an old shader cache"));
}

#[test]
fn settings_says_what_the_folders_take_and_asks_before_clearing() {
    use larpcity_launcher::core::disk::{Leftovers, Line, Size, Usage};
    use larpcity_launcher::ui::app::{Confirm, FOLDERS_SECTION};
    let mut app = demo_app("ui-disk");
    app.go_to_section(FOLDERS_SECTION);
    let mut h = harness(app, [1400.0, 800.0]);
    let start = Instant::now();
    while h.state().app.disk.usage.is_none() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
        h.run_steps(1);
    }
    h.run_steps(2);
    assert!(has(&h, "Compiled shaders: ") && has(&h, "Nothing is left over"));
    assert!(!has(&h, "of leftovers…"), "nothing to clear, so no button for it");
    h.state_mut().app.disk.usage = Some(Usage {
        lines: vec![Line {
            name: "Compiled shaders",
            size: Size { bytes: 9 << 30, at_least: true },
        }],
        leftovers: Leftovers { folders: 2, bytes: 6 << 30 },
    });
    h.run_steps(3);
    assert!(has(&h, "Compiled shaders: at least 9.0 GB"));
    click_in_view(&mut h, "Clear 6.0 GB of leftovers…");
    assert!(matches!(h.state().app.confirm, Some(Confirm::ClearLeftovers(_))));
    assert!(has(&h, "its next start takes longer") && has(&h, "Saves, settings and the shaders in use stay"));
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(h.state().app.confirm.is_none() && h.state().app.task.is_none());
}

#[test]
fn home_fits_its_row_at_every_size() {
    for (size, scale) in [
        ([1400.0, 800.0], 1.0),
        ([1280.0, 720.0], 1.0),
        ([1024.0, 640.0], 1.0),
        ([1400.0, 800.0], 1.5),
        ([1024.0, 640.0], 1.5),
    ] {
        let mut app = demo_app(&format!("ui-fit-{}-{}", size[0], scale * 100.0));
        app.cfg.text_scale = scale;
        let mut h = harness(app, size);
        h.run_steps(3);
        // Nodes report physical pixels; the window is measured in points.
        let window = h.ctx.content_rect() * h.ctx.pixels_per_point();
        // Nothing interactive on Home or Settings hangs out of the window sideways.
        for page in [Page::Home, Page::Settings] {
            h.state_mut().app.page = page;
            h.run_steps(3);
            for node in h.root().query_all_by(|n| {
                matches!(
                    n.role(),
                    egui::accesskit::Role::Button
                        | egui::accesskit::Role::ComboBox
                        | egui::accesskit::Role::CheckBox
                        | egui::accesskit::Role::TextInput
                )
            }) {
                let r = node.rect();
                assert!(
                    r.left() >= window.left() - 1.0 && r.right() <= window.right() + 1.0,
                    "{page:?} at {size:?} x {scale}: {:?} spans {:.0}..{:.0} of {:.0}",
                    node.accesskit_node().label(),
                    r.left(),
                    r.right(),
                    window.right()
                );
            }
        }
        h.state_mut().app.page = Page::Home;
        h.run_steps(4);
        assert!(has(&h, "View all"), "the strip links to the full list");
        // At the usual text size the banner gives way, so the achievements row is whole
        // above the footer without scrolling.
        if scale == 1.0 {
            let footer = h
                .get_all_by_label_contains("Support on Ko-fi")
                .next()
                .unwrap()
                .rect()
                .top();
            let card = h
                .get_all_by_label_contains("Achievement 1")
                .map(|n| n.rect().bottom())
                .fold(0.0, f32::max);
            assert!(
                card > 0.0 && card < footer,
                "at {size:?} the achievements row ends at {card:.0}, the footer starts at {footer:.0}"
            );
        }
    }
}

#[test]
fn home_asks_about_the_larp_folder_the_launcher_sits_in() {
    let mut app = demo_app("ui-own-folder");
    let new = app.dirs.root.join("New").join("Larp");
    for marker in ["bin/larp.exe", "linux/run.sh"] {
        std::fs::create_dir_all(new.join(marker).parent().unwrap()).unwrap();
        std::fs::write(new.join(marker), "placeholder").unwrap();
    }
    std::fs::write(new.join("BUILD.txt"), "LarpCity v1.5 - Windows NVIDIA\r\n").unwrap();
    app.own_folder.root = Some(new.clone());
    app.reload_files();
    let used = app.larp_root();
    let mut h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, "this launcher came with LARP v1.5"));
    assert!(has(&h, "PLAY starts LARP v1.4-rc.2"));
    h.get_by_label("Keep the folder in use").click();
    h.run_steps(3);
    assert_eq!(h.state().app.larp_root(), used);
    assert!(!has(&h, "this launcher came with"));

    h.state_mut().app.cfg.own_folder_declined.clear();
    h.state_mut().app.reload_files();
    h.run_steps(3);
    h.get_by_label("Use the launcher's folder").click();
    h.run_steps(3);
    assert_eq!(h.state().app.larp_root(), new);
    assert!(!has(&h, "this launcher came with"));
}

#[test]
fn damaged_game_files_are_named_with_what_to_do() {
    let mut app = demo_app("ui-check-files");
    let game = app.game.as_ref().unwrap().dir.clone();
    // The open part of a header (see the larp-archives crate) and a filling.
    let mut good = vec![0x5a_u8; 0x2000];
    good[..4].copy_from_slice(b"9FPR");
    good[4..8].copy_from_slice(&0x1000_u32.to_le_bytes());
    good[8..12].copy_from_slice(&0x800_u32.to_le_bytes());
    good[0x24..0x28].copy_from_slice(&1_u32.to_le_bytes());
    good[0x2c] = 1;
    for name in larp_archives::REQUIRED {
        let path = game.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, &good).unwrap();
    }
    let cut_off = larp_archives::REQUIRED[1];
    std::fs::write(game.join(cut_off), &good[..0x1801]).unwrap();
    app.page = Page::Settings;
    let mut h = harness(app, [1400.0, 800.0]);

    let check = |h: &mut H| {
        click_in_view(h, "Check game files");
        let until = Instant::now() + Duration::from_secs(60);
        while h.state().app.checked.is_none() {
            assert!(Instant::now() < until, "the check did not end");
            std::thread::sleep(Duration::from_millis(10));
            h.run_steps(1);
        }
        h.run_steps(3);
        assert!(h.state().app.task.is_none());
    };
    check(&mut h);
    assert!(has(&h, &format!("Problem: {cut_off}: ")));
    assert!(has(&h, larp_archives::ADVICE));
    assert!(!has(&h, &format!("Problem: {}: ", larp_archives::REQUIRED[0])));
    let notice = h.state().app.notices.last().unwrap().clone();
    assert_eq!(notice.kind, NoticeKind::Error);

    // Copied again: the next check is clean, and says what it cannot see.
    std::fs::write(game.join(cut_off), &good).unwrap();
    check(&mut h);
    assert!(has(&h, "no damage found") && has(&h, larp_archives::LIMITS));
    assert!(!has(&h, larp_archives::ADVICE));

    // A result belongs to its folder.
    h.state_mut().app.game.as_mut().unwrap().dir = game.join("elsewhere");
    h.run_steps(3);
    assert!(!has(&h, larp_archives::LIMITS));
}

#[test]
fn settings_links_mark_the_section_in_view() {
    use egui::accesskit::{Role, Toggled};
    let mut h = harness(demo_app("ui-sections"), [1400.0, 800.0]);
    h.state_mut().app.page = Page::Settings;
    h.run_steps(3);
    let marked = |h: &H, name: &str| {
        h.get_by_role_and_label(Role::Button, name)
            .accesskit_node()
            .toggled()
            == Some(Toggled::True)
    };
    assert!(marked(&h, "Look") && !marked(&h, "Display"));
    // A link scrolls to its section and takes the mark.
    h.get_by_role_and_label(Role::Button, "Display").click();
    h.run_steps(40);
    assert!(marked(&h, "Display") && !marked(&h, "Look"));
    // Without the choice, the place on the page says the same.
    h.state_mut().app.section_pick = None;
    h.run_steps(3);
    assert_eq!(h.state().app.section_in_view, Some("Display"));
    // A short section at the end cannot reach the top; chosen by its link it is marked.
    h.get_by_role_and_label(Role::Button, "Sources").click();
    h.run_steps(40);
    assert!(marked(&h, "Sources") && !marked(&h, "Display"));
}

#[test]
fn the_website_is_the_only_community_link_and_no_field_waits_for_another() {
    // What the launcher does not know leaves no empty button, field or section.
    let mut h = harness(demo_app("ui-community"), [1400.0, 800.0]);
    for page in [Page::Home, Page::About, Page::Settings] {
        h.state_mut().app.page = page;
        h.run_steps(3);
        assert!(has(&h, "Website"), "{page:?}");
        for gone in ["Fluxer", "Discord", "Update check address", "launcher updates"] {
            assert!(!has(&h, gone), "{gone} on {page:?}");
        }
    }
    let links = |app: &App| {
        let found = app.search_entries().into_iter();
        found.filter(|e| e.hint == "Link").map(|e| e.title).collect::<Vec<_>>()
    };
    assert_eq!(links(&h.state().app), ["Support on Ko-fi", "Website"]);
    drop(h);

    // Whoever has set an ID or an address keeps the place to change it.
    let d = demo::build(&scratch("ui-community-own").join("demo"));
    let mut cfg = Config::load(&d.dirs);
    cfg.onboarded = true;
    cfg.discord_client_id = "123456789012345678".into();
    cfg.update_url = "https://example.org/launcher.json".into();
    cfg.save(&d.dirs).unwrap();
    let mut app = App::new(d.dirs, Net::new(false), GpuInfo::default());
    app.dry_open = true;
    app.page = Page::Settings;
    let h = harness(app, [1400.0, 800.0]);
    assert!(has(&h, "Discord application ID") && has(&h, "Update check address"));
}

#[test]
fn home_says_that_a_newer_version_is_there_and_leads_to_it() {
    let mut app = demo_app("ui-newer");
    // The demo has v1.4-rc.2 for NVIDIA, the newest of its list.
    app.cfg.gpu_override = "nvidia".into();
    if cfg!(target_os = "linux") {
        std::fs::write(app.larp_root().join("BUILD.txt"), "LarpCity v1.4-rc.2 - Linux/Proton (FULL)\n").unwrap();
    }
    let mut h = harness(app, [1400.0, 800.0]);
    assert!(!has(&h, "is available"));
    let mut next = h.state().app.releases.clone().unwrap().releases[0].clone();
    next.tag = "v1.4-rc.3".into();
    h.state_mut().app.releases.as_mut().unwrap().releases.insert(0, next);
    h.run_steps(3);
    assert!(has(&h, "Note: LARP v1.4-rc.3 is available."));
    // On a PC with another card the NVIDIA build has no successor to speak of.
    if cfg!(windows) {
        h.state_mut().app.cfg.gpu_override = "arc".into();
        h.run_steps(3);
        assert!(!has(&h, "is available"));
        h.state_mut().app.cfg.gpu_override = "nvidia".into();
        h.run_steps(3);
    }
    h.get_by_label("See the new version").click();
    h.run_steps(3);
    let app = &h.state().app;
    assert_eq!(app.page, Page::Versions);
    assert!(app.task.is_none(), "nothing is installed without a click there");
    assert!(app.opened.is_empty());
}

/// The save sync by keyboard and by its words: off, on, and the choice between two
/// versions, which names both PCs and keeps the one not chosen.
#[test]
fn the_save_sync_section_and_its_question() {
    use larpcity_launcher::core::savesync::{Question, Side, decide::Why};
    use larpcity_launcher::ui::app::SYNC_SECTION;
    use larpcity_launcher::ui::app::sync::Dialog;
    let app = demo_app("ui-sync");
    let shared = scratch("ui-sync-folder");
    let mut h = harness(app, [1400.0, 800.0]);
    h.state_mut().app.go_to_section(SYNC_SECTION);
    h.run_steps(24);
    assert!(!h.state().app.sync_on() && !has(&h, "Sync now"));
    // A path that is no whole path is refused in words.
    h.state_mut().app.sync.folder_input = "OneDrive".into();
    click_in_view(&mut h, "Use this folder");
    assert!(!h.state().app.sync_on() && has(&h, "Type the whole path"));
    h.state_mut().app.sync.folder_input = shared.to_string_lossy().into_owned();
    click_in_view(&mut h, "Use this folder");
    assert!(h.state().app.sync_on());
    let start = Instant::now();
    while h.state().app.sync.busy() {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
        h.run_steps(1);
    }
    h.run_steps(2);
    assert!(has(&h, "with the saves from this PC"), "{:?}", h.state().app.sync.status);
    assert!(has(&h, "Sync now"));

    let side = |id: Option<&str>, pc_name: &str| Side {
        id: id.map(str::to_owned),
        pc_name: pc_name.into(),
        unix: 1_797_960_300,
        files: 41,
        bytes: 3_460_000,
    };
    let ask = |h: &mut H, starting| {
        let sync = &mut h.state_mut().app.sync;
        sync.question = Some(Question::sample(
            Why::Both,
            vec![side(None, "DESK"), side(Some("x"), "LAPTOP")],
        ));
        sync.dialog = Some(Dialog::Choose { starting });
        h.run_steps(3);
    };
    ask(&mut h, true);
    for text in ["This PC (DESK)", "LAPTOP", "41 files", "kept as a backup"] {
        assert!(has(&h, text), "{text}");
    }
    tab_to(&mut h, "Use the saves of LAPTOP");
    let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 800.0));
    let last = h.get_by_label("Decide later and start with this PC's saves").rect();
    assert!(window.contains_rect(last), "{last:?}");
    // Esc chooses nothing and starts nothing; the question can be opened again.
    press(&mut h, Key::Escape);
    let app = &h.state().app;
    assert!(app.sync.dialog.is_none() && app.sync.question.is_some() && app.running.is_none());
    click_in_view(&mut h, "Choose the saves…");
    assert!(has(&h, "Which saves do you want to go on with?"));
    h.get_by_label("Decide later").click();
    h.run_steps(3);
    assert!(h.state().app.sync.dialog.is_none() && h.state().app.running.is_none());

    h.state_mut().app.sync.dialog = Some(Dialog::Arriving("the saves LAPTOP sent".into()));
    h.run_steps(3);
    assert!(has(&h, "have not fully arrived") && has(&h, "Start with this PC's saves"));
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(h.state().app.running.is_none());
    // The smallest window at the largest text has this much room: every answer can
    // still be reached, by keyboard and by pointer.
    let room = egui::vec2(430.0, 280.0);
    let window = egui::Rect::from_min_size(egui::Pos2::ZERO, room);
    let mut h = harness(demo_app("ui-sync-small"), [room.x, room.y]);
    ask(&mut h, false);
    for answer in ["Use the saves of This PC (DESK)", "Use the saves of LAPTOP", "Decide later"] {
        tab_to(&mut h, answer);
        h.run_steps(24);
        let at = h.get_by_label(answer).rect();
        assert!(window.contains_rect(at), "{answer}: {at:?}");
    }
    h.get_by_label("Decide later").click();
    h.run_steps(3);
    assert!(h.state().app.sync.dialog.is_none());
}

/// The question about half replaced saves, also in the smallest window at the largest text.
#[test]
fn half_replaced_saves_are_asked_about_in_words() {
    use larpcity_launcher::core::saves::Before;
    let room = egui::vec2(430.0, 280.0);
    let window = egui::Rect::from_min_size(egui::Pos2::ZERO, room);
    let mut h = harness(demo_app("ui-half-saves"), [room.x, room.y]);
    let backup = Before::Backup("saves-1-before-sync.zip".into());
    for (before, says, answer) in [
        (backup, "saves-1-before-sync.zip", Some("Restore the backup and play")),
        (Before::Nothing, "There were no saves before", Some("Set them aside")),
        (Before::Lost, "was not found", None),
    ] {
        h.state_mut().app.unfinished = Some(before);
        h.run_steps(3);
        assert!(has(&h, "only half replaced") && has(&h, says), "{says}");
        for button in ["Cancel", "Play with what is there"].into_iter().chain(answer) {
            tab_to(&mut h, button);
            h.run_steps(24);
            let at = h.get_by_label(button).rect();
            assert!(window.contains_rect(at), "{button}: {at:?}");
        }
        // Esc chooses nothing and starts nothing.
        press(&mut h, Key::Escape);
        assert!(h.state().app.unfinished.is_none() && h.state().app.running.is_none());
    }
}

/// The whole way by its controls, in a low window: the buttons of the review stay in
/// reach whatever the list needs.
#[test]
fn the_recommended_settings_are_reviewed_before_they_are_set() {
    let mut app = demo_app("ui-recommended");
    app.gpu = GpuInfo::from_adapters(vec![Adapter {
        name: "NVIDIA GeForce RTX 3070".into(),
        vendor: Vendor::Nvidia,
        vram: 8 << 30,
        driver: String::new(),
    }]);
    app.page = Page::Settings;
    let mut h = harness(app, [900.0, 520.0]);
    assert!(h.query_by_label("Put my settings back").is_none());
    click_in_view(&mut h, "Use recommended settings");
    assert!(has(&h, "Recommended settings for this PC") && has(&h, "Console: Series S"));
    assert!(has(&h, "Now: Series X."));
    let window = h.ctx.content_rect();
    for button in ["Cancel", "Set these"] {
        assert!(window.contains_rect(h.get_by_label(button).rect()), "{button}");
    }
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(h.state().app.recommended.is_none());
    assert_eq!(h.state().app.cfg.profile, ConsoleProfile::SeriesX);

    click_in_view(&mut h, "Use recommended settings");
    // Not ticked by itself, because the demo folder has saves.
    click_in_view(&mut h, "Console: Series S");
    h.get_by_label("Set these").click();
    h.run_steps(3);
    assert_eq!(h.state().app.cfg.profile, ConsoleProfile::SeriesS);
    click_in_view(&mut h, "Put my settings back");
    // The demo folder has saves, so the console does not go back unasked.
    assert_eq!(h.state().app.cfg.profile, ConsoleProfile::SeriesS);
    h.get_by_label("Put all back").click();
    h.run_steps(3);
    assert_eq!(h.state().app.cfg.profile, ConsoleProfile::SeriesX);
    assert!(h.query_by_label("Put my settings back").is_none());
}
