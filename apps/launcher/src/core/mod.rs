// SPDX-License-Identifier: GPL-3.0-or-later
//! Backend. The install, launch and release-selection contracts follow
//! larp-launcher by Hi_Voltag3 (https://github.com/C650Server/larpcity-launcher);
//! see README for credits.

pub mod achievements;
pub mod carry;
pub mod catalog;
pub mod config;
pub mod discord;
pub mod disk;
pub mod download;
pub mod endreason;
pub(crate) mod failpoint;
pub mod game;
pub mod gamesettings;
pub mod gpu;
pub mod inifile;
pub mod install;
pub mod larp;
pub mod links;
pub mod logs;
pub mod own_folder;
pub(crate) mod preflight;
pub mod mods;
pub mod net;
pub mod recommend;
pub mod releases;
pub mod replaced;
pub mod safemode;
pub mod savecopies;
pub mod saves;
pub mod savesync;
pub mod search;
pub mod settings_schema;
pub mod shaderheap;
pub mod startup;
pub mod stats;
pub mod sysinfo;
pub mod timefmt;
pub mod update;
pub mod userenv;
pub mod ziputil;

/// Which operating system a build or code path is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Os {
    Windows,
    Linux,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Os::Windows => "Windows",
            Os::Linux => "Linux",
        }
    }
}
