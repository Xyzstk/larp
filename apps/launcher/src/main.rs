// SPDX-License-Identifier: GPL-3.0-or-later
// No console window on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

use eframe::egui;
use larpcity_launcher::core::config::{AppDirs, Theme};
use larpcity_launcher::core::links;
use larpcity_launcher::core::startup::{PATIENCE, Startup, Step};
use larpcity_launcher::core::{gpu, net::Net, sysinfo};
use larpcity_launcher::core::savesync::{Last, Question, Side, decide::Why, places::Place};
use larpcity_launcher::ui::app::sync::{Dialog, Status};
use larpcity_launcher::ui::app::{Action, ModsTab, Page, SYNC_SECTION};
use larpcity_launcher::ui::{App, Shell, widgets};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// Walks every screen in both looks and saves a PNG of each (`--screenshots <dir>`).
struct Tour {
    out: PathBuf,
    index: usize,
    frames: u32,
    waiting: bool,
    /// When the current screen was set up: a picture waits for scrolling and other
    /// motion to end, however fast the frames come.
    since: Instant,
    /// The window's size in points, to resize only when a picture asks for another.
    size: [f32; 2],
    /// The game's banner picture, put aside for the picture of Home without one.
    banner: Option<PathBuf>,
    /// The mods list, put aside for the picture of the empty Mods page.
    mods: Vec<larpcity_launcher::core::mods::Mod>,
}

const SCREENS: [&str; 28] = [
    "onboarding-1-folder",
    "onboarding-2-game",
    "onboarding-3-window",
    "onboarding-4-look",
    "home",
    "mods",
    "mods-browse",
    "achievements",
    "settings",
    "settings-larp",
    "console",
    "versions",
    "about",
    "search",
    "home-keyboard-focus",
    "onboarding-keyboard-focus",
    "home-no-banner",
    "messages",
    "mods-empty",
    "save-sync-off",
    "save-sync",
    "save-sync-choice",
    // Smaller windows and larger text. The two at 150 % come last: the size is set
    // while the text is still at 100 %.
    "home-1280x720",
    "settings-1280x720",
    "home-1024x640",
    "settings-1024x640",
    "home-150pct",
    "settings-150pct",
];

/// Made-up states of the save sync for its pictures. No sync runs in them.
fn sample_sync(app: &mut App, screen: &str) {
    const SENT: u64 = 1_797_960_300;
    app.sync = Default::default();
    app.cfg.sync_folder.clear();
    if !screen.starts_with("save-sync") {
        return;
    }
    app.find_sync_places();
    app.sync.places = vec![Place {
        name: "OneDrive",
        dir: "C:\\Users\\Alex\\OneDrive".into(),
    }];
    if screen == "save-sync-off" {
        return;
    }
    app.cfg.sync_folder = "C:\\Users\\Alex\\OneDrive".into();
    app.sync.last = Some(Last {
        unix: SENT,
        pc_name: "LAPTOP".into(),
        this_pc: false,
    });
    app.sync.status = Status {
        text: "This PC has the newest saves.".into(),
        problem: false,
    };
    if screen == "save-sync-choice" {
        let side = |id: Option<&str>, pc_name: &str, unix, bytes| Side {
            id: id.map(str::to_owned),
            pc_name: pc_name.into(),
            unix,
            files: 41,
            bytes,
        };
        app.sync.status = Status {
            text: "There are new saves on both sides. Choose which ones to go on with.".into(),
            problem: true,
        };
        app.sync.question = Some(Question::sample(
            Why::Both,
            vec![
                side(None, "DESK", SENT - 5_400, 3_460_000),
                side(Some("sample"), "LAPTOP", SENT, 3_512_000),
            ],
        ));
        app.sync.dialog = Some(Dialog::Choose { starting: true });
    }
}

impl Tour {
    fn setup(&mut self, ctx: &egui::Context, app: &mut App, theme: Theme, screen: &str) {
        app.cfg.theme = theme;
        app.search_open = false;
        app.notices.clear();
        app.cfg.onboarded = !screen.starts_with("onboarding");
        // The demo player has saves; force the question into onboarding screenshots.
        app.first_window.asked = !app.cfg.onboarded;
        app.cfg.text_scale = if screen.ends_with("150pct") { 1.5 } else { 1.0 };
        let size = if screen.ends_with("1280x720") {
            [1280.0, 720.0]
        } else if screen.ends_with("1024x640") {
            [1024.0, 640.0]
        } else {
            [1400.0, 800.0]
        };
        if size != self.size {
            self.size = size;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.into()));
        }
        if let Some(game) = &mut app.game {
            if screen == "home-no-banner" {
                self.banner = game.hero.take();
            } else if let Some(banner) = self.banner.take() {
                game.hero = Some(banner);
            }
        }
        // Each picture starts as a mouse user would see it: nothing focused, no rings.
        app.keyboard_focus = false;
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        if screen == "messages" {
            use larpcity_launcher::ui::app::NoticeKind;
            app.notify(NoticeKind::Info, "The game closed after 42 min.");
            app.notify(NoticeKind::Success, "Saves backed up.");
            app.notify(
                NoticeKind::Error,
                "The download does not match its published SHA-256 and was deleted.",
            );
        }
        if screen == "mods-empty" {
            self.mods = std::mem::take(&mut app.mods);
        } else if !self.mods.is_empty() {
            app.mods = std::mem::take(&mut self.mods);
        }
        sample_sync(app, screen);
        match screen {
            "onboarding-1-folder" | "onboarding-keyboard-focus" => app.onboarding_step = 0,
            "onboarding-2-game" => app.onboarding_step = 1,
            "onboarding-3-window" => app.onboarding_step = 2,
            "onboarding-4-look" => app.onboarding_step = 3,
            "settings-1280x720" | "settings-1024x640" | "settings-150pct" => {
                app.page = Page::Settings;
            }
            s if s.starts_with("home") || s == "messages" => app.page = Page::Home,
            "mods" | "mods-empty" => {
                app.page = Page::Mods;
                app.mods_tab = ModsTab::Installed;
            }
            "mods-browse" => {
                app.page = Page::Mods;
                app.mods_tab = ModsTab::Browse;
            }
            "achievements" => app.page = Page::Achievements,
            "settings" => app.page = Page::Settings,
            "settings-larp" => app.run_action(Action::Setting("LARP_FRAME_GENERATION")),
            s if s.starts_with("save-sync") => app.go_to_section(SYNC_SECTION),
            "console" => {
                app.page = Page::Console;
                if app.console.is_empty() {
                    app.play();
                }
            }
            "versions" => app.page = Page::Versions,
            "about" => app.page = Page::About,
            _ => {
                app.page = Page::Home;
                app.search_open = true;
                app.search_query = "frame".into();
                app.focus_search = true;
            }
        }
    }

    /// For the keyboard-focus pictures: how many times Tab is pressed before the shot.
    fn tabs(&self) -> u32 {
        match SCREENS[self.index % SCREENS.len()] {
            "home-keyboard-focus" => 11,
            "onboarding-keyboard-focus" => 3,
            _ => 0,
        }
    }

    fn step(&mut self, ctx: &egui::Context, app: &mut App) {
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        let themes = [("dark", Theme::Dark), ("light", Theme::Light)];
        if let Some(image) = shot {
            let (theme_name, _) = themes[self.index / SCREENS.len() % 2];
            let number = self.index % SCREENS.len();
            let file = self.out.join(format!(
                "{theme_name}-{:02}-{}.png",
                number + 1,
                SCREENS[number]
            ));
            let [w, h] = image.size;
            if let Some(png) =
                image::RgbaImage::from_raw(w as u32, h as u32, image.as_raw().to_vec())
            {
                let _ = png.save(file);
            }
            self.index += 1;
            self.frames = 0;
            self.waiting = false;
            if self.index == SCREENS.len() * 2 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }
        if self.frames == 0 && !self.waiting {
            let (_, theme) = themes[self.index / SCREENS.len() % 2];
            self.setup(ctx, app, theme, SCREENS[self.index % SCREENS.len()]);
            self.since = Instant::now();
        }
        // The stand-in "game" of the Console picture ends on its own time; its closing
        // note belongs in no other picture.
        if SCREENS[self.index % SCREENS.len()] != "messages" {
            app.notices.clear();
        }
        self.frames += 1;
        // A few frames for layout, textures and the stand-in's output to settle.
        let settled = self.since.elapsed() >= std::time::Duration::from_millis(900);
        if self.frames >= 25 && settled && !self.waiting {
            self.waiting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(30));
    }
}

struct Launcher {
    shell: Shell,
    tour: Option<Tour>,
    /// `--measure-start <file>`: write the time to the third frame and close.
    measure: Option<(PathBuf, Instant, u32)>,
    startup: Arc<Startup>,
    /// The number of the first picture. A picture can take more than one `update`.
    first: Option<u64>,
}

impl eframe::App for Launcher {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        // The tour presses Tab itself, one press a frame, so the focus ring can be pictured.
        if let Some(tour) = &self.tour {
            // Wherever the mouse happens to rest must not show up as a hovered control.
            raw.events.retain(|e| {
                !matches!(
                    e,
                    egui::Event::PointerMoved(_)
                        | egui::Event::MouseMoved(_)
                        | egui::Event::PointerButton { .. }
                )
            });
            if (3..3 + tour.tabs()).contains(&tour.frames) {
                for pressed in [true, false] {
                    raw.events.push(egui::Event::Key {
                        key: egui::Key::Tab,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
            }
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let picture = ctx.cumulative_frame_nr();
        if *self.first.get_or_insert(picture) == picture {
            self.startup.reach(Step::Picture);
            ctx.request_repaint();
        } else {
            // The window is shown when the first picture is painted.
            self.startup.reach(Step::Shown);
        }
        if let Some(tour) = &mut self.tour {
            tour.step(ctx, &mut self.shell.app);
        }
        self.shell.ui(ctx);
        if let Some((file, started, frames)) = &mut self.measure {
            *frames += 1;
            if *frames == 3 {
                let _ = std::fs::write(file, format!("{}\n", started.elapsed().as_millis()));
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        }
    }
}

fn main() -> eframe::Result {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from)
    };
    // `--demo <dir>` builds a stand-in game and Larp folder there and uses it: no real install is touched.
    let (dirs, demo) = match value("--demo") {
        Some(dir) => match larpcity_launcher::demo::existing(&dir)
            .map(Ok)
            .unwrap_or_else(|| larpcity_launcher::demo::try_build(&dir))
        {
            Ok(demo) => (demo.dirs, true),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        },
        None => (AppDirs::discover(), false),
    };
    // From here on whatever holds the start up, or ends it, is said and logged.
    let startup = Startup::begin(&dirs.root);
    startup.watch(PATIENCE, links::show_error);
    let crash = startup.clone();
    std::panic::set_hook(Box::new(move |info| {
        let text = crash.crashed(&info.to_string());
        eprintln!("{text}");
        // On another thread: this one may be in the middle of drawing the window.
        let _ = std::thread::spawn(move || links::show_error(&text)).join();
    }));
    // The tour only draws: no browser, file manager or dialog is opened from it, and
    // the pictures show a made-up PC rather than this one.
    let touring = args.iter().any(|a| a == "--screenshots");
    let card = if touring {
        gpu::GpuInfo::from_adapters(vec![gpu::Adapter {
            name: "Example graphics card".into(),
            vendor: gpu::Vendor::Nvidia,
            vram: 12 << 30,
            driver: "1.0".into(),
        }])
    } else {
        gpu::detect().clone()
    };
    // LARP keeps some of a player's files outside the Larp folder (on Linux nearly
    // all of them). A demo runs as a made-up player with a home inside the demo
    // folder, so it never shows or changes the real ones.
    let mut app = if demo {
        App::new(dirs, Net::new(false), card)
    } else {
        App::for_player(dirs, Net::new(false), card)
    };
    app.dry_open = touring;
    for card in &app.gpu.adapters {
        startup.note(&format!("{}, driver {}", card.name, card.driver));
    }
    if touring {
        app.sys.os = "Example system".into();
        app.sys.cpu = "Example processor".into();
        app.sys.ram_mb = 32 * 1024;
    }
    let tour = value("--screenshots").map(|out| {
        let _ = std::fs::create_dir_all(&out);
        Tour {
            out,
            index: 0,
            frames: 0,
            waiting: false,
            since: Instant::now(),
            size: [1400.0, 800.0],
            banner: None,
            mods: Vec::new(),
        }
    });
    let decorations = app.cfg.system_title_bar;
    let viewport = egui::ViewportBuilder::default()
        .with_title(larpcity_launcher::APP_NAME)
        .with_app_id("larpcity-launcher")
        .with_inner_size([1400.0, 800.0])
        .with_min_inner_size([860.0, 560.0])
        .with_decorations(decorations)
        .with_icon(widgets::window_icon());
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let measure = value("--measure-start").map(|f| (f, started, 0));
    // On X11 the window library ends the program without a word when this library
    // is missing: say what to install, in the terminal and in a dialog if there is one.
    #[cfg(unix)]
    {
        let wayland = ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()));
        if let Some(problem) =
            sysinfo::missing_window_library(wayland, &library_loads)
        {
            let text = startup.failed(&problem);
            eprintln!("{text}");
            links::show_error(&text);
            std::process::exit(1);
        }
    }
    startup.reach(Step::Window);
    let opening = startup.clone();
    let shown = eframe::run_native(
        larpcity_launcher::APP_NAME,
        options,
        Box::new(move |cc| {
            // Before the first frame, so that frame already has them.
            larpcity_launcher::ui::theme::install_fonts(&cc.egui_ctx, true);
            Ok(Box::new(Launcher {
                shell: Shell::new(app),
                tour,
                measure,
                startup: opening,
                first: None,
            }))
        }),
    );
    // Without a window there is nowhere else to say why.
    let problem = match &shown {
        Err(eframe::Error::NoGlutinConfigs(..)) => Some(sysinfo::NO_OPENGL.to_string()),
        Err(error @ (eframe::Error::Glutin(_) | eframe::Error::OpenGL(_))) => {
            Some(sysinfo::opengl_failed(&error.to_string()))
        }
        Err(error) => Some(format!("The launcher cannot open its window ({error}).")),
        Ok(()) => None,
    };
    if let Some(problem) = problem {
        let text = startup.failed(&problem);
        eprintln!("{text}");
        links::show_error(&text);
    }
    shown
}

/// Whether the system can load the library of this file name.
#[cfg(unix)]
fn library_loads(name: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(name) else {
        return false;
    };
    // SAFETY: `name` is a NUL-terminated string that outlives the call; a handle
    // that was opened is closed again at once and not used.
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY);
        if handle.is_null() {
            false
        } else {
            libc::dlclose(handle);
            true
        }
    }
}
