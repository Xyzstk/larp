// SPDX-License-Identifier: GPL-3.0-or-later
//! The egui front end. It only needs an `egui::Context`, so the same code runs
//! in the window (eframe) and headless in the tests.

pub mod app;
pub mod theme;
pub mod views;
pub mod widgets;

pub use app::App;
pub use views::Shell;
