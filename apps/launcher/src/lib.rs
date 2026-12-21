// SPDX-License-Identifier: GPL-3.0-or-later
//! LarpCity Launcher: sets up, updates and starts LARP.
//!
//! `core` holds everything that is not UI and is covered by unit tests;
//! `ui` is the egui front end, kept free of eframe so it runs headless in tests.

pub mod core;
pub mod demo;
pub mod ui;

pub const APP_NAME: &str = "LarpCity Launcher";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Footer and About links.
pub const KOFI_URL: &str = "https://ko-fi.com/gamingwithhomie";
pub const WEBSITE_URL: &str = "https://larpcity.xyz/";
pub const SETUP_GUIDE_URL: &str = "https://larpcity.xyz/";
/// The public LarpCity invite, as posted in the community's links channel. Editable in Settings.
pub const FLUXER_INVITE: &str = "https://fluxer.gg/AIsq2bg7";
