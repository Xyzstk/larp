// SPDX-License-Identifier: GPL-3.0-or-later
//! NVIDIA's shader heap, as the screens show it: read in the background when Home or
//! Settings is there, and never set from here.

use super::{App, Msg, Page};
use crate::core::Os;
use crate::core::gpu::{Adapter, Vendor};
use crate::core::shaderheap::{self, ShaderHeap};
use std::path::PathBuf;

/// What the driver was last asked.
pub struct Look {
    /// The larp.exe it was asked about: another Larp folder is asked about anew.
    exe: PathBuf,
    /// Distinguishes repeated reads, including leaving and returning to a folder.
    request: u64,
    /// None yet while larp.exe is still reading.
    answer: Option<Result<ShaderHeap, String>>,
}

impl Look {
    /// An installed executable is being asked for its current shader heap.
    pub fn pending(exe: PathBuf, request: u64) -> Self {
        Self { exe, request, answer: None }
    }

    fn finish(&mut self, exe: &std::path::Path, request: u64, answer: Result<ShaderHeap, String>) {
        if self.exe == exe && self.request == request && self.answer.is_none() {
            self.answer = Some(answer);
        }
    }
}

impl App {
    pub fn larp_exe(&self) -> PathBuf {
        self.larp_root().join("bin").join("larp.exe")
    }

    /// The NVIDIA card on Windows, the only place with this setting. Of two cards it is the
    /// one with more memory, whichever the game runs on, so the line names it.
    fn shader_heap_card(&self) -> Option<&Adapter> {
        let card = self.gpu.primary()?;
        (self.os == Os::Windows && card.vendor == Vendor::Nvidia).then_some(card)
    }

    /// Asks once for each Larp folder. Never for a made-up player: the driver is that of
    /// the person at the keyboard.
    pub(super) fn look_at_shader_heap(&mut self) {
        if !matches!(self.page, Page::Home | Page::Settings)
            || !self.user.is_real()
            || self.shader_heap_card().is_none()
        {
            return;
        }
        if !self.larp_installed() {
            self.shader_heap = None;
            return;
        }
        if self.current_shader_heap().is_none() {
            self.read_shader_heap();
        }
    }

    fn current_shader_heap(&self) -> Option<&Look> {
        self.shader_heap.as_ref().filter(|look| look.exe == self.larp_exe())
    }

    /// No duplicate read is started while the current one is pending.
    pub fn shader_heap_pending(&self) -> bool {
        self.current_shader_heap().is_some_and(|look| look.answer.is_none())
    }

    pub fn read_shader_heap(&mut self) {
        if !self.user.is_real() || self.shader_heap_card().is_none()
            || !self.larp_installed() || self.shader_heap_pending()
        {
            return;
        }
        self.shader_heap_request = self.shader_heap_request.wrapping_add(1);
        let request = self.shader_heap_request;
        let exe = self.larp_exe();
        self.shader_heap = Some(Look::pending(exe.clone(), request));
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let answer = shaderheap::read(&exe);
            let _ = tx.send(Msg::ShaderHeap(exe, request, answer));
            wake();
        });
    }

    /// Takes the answer only for the current executable and outstanding read.
    pub fn shader_heap_read(&mut self, exe: PathBuf, request: u64, answer: Result<ShaderHeap, String>) {
        if exe == self.larp_exe()
            && let Some(look) = &mut self.shader_heap
        {
            look.finish(&exe, request, answer);
        }
    }

    /// The line in Settings, when there is one: how it is set, and the size for the card.
    pub fn shader_heap_line(&self) -> Option<String> {
        let card = self.shader_heap_card()?;
        Some(match &self.current_shader_heap()?.answer {
            None => "Asking the NVIDIA driver…".to_owned(),
            Some(Ok(heap)) => heap.describe(&card.name, card.vram >> 20),
            Some(Err(why)) => format!(
                "It could not be read. {why} {}",
                shaderheap::recommended(&card.name, card.vram >> 20)
            ),
        })
    }

    /// The size the player is to set, when the command does it.
    pub fn shader_heap_to_set(&self) -> Option<u32> {
        let card = self.shader_heap_card()?;
        match self.current_shader_heap()?.answer.as_ref()? {
            Ok(heap) => heap.to_set(card.vram >> 20),
            Err(_) => None,
        }
    }

    /// Whether Home says that the game can crash with the size it is.
    pub fn shader_heap_too_small(&self) -> bool {
        self.shader_heap_card().is_some()
            && self
                .current_shader_heap()
                .and_then(|look| look.answer.as_ref())
                .is_some_and(|answer| answer.as_ref().is_ok_and(ShaderHeap::too_small))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::shaderheap::Profile;

    #[test]
    fn only_the_current_pending_shader_heap_read_can_finish() {
        let exe = PathBuf::from("a/bin/larp.exe");
        let other = PathBuf::from("b/bin/larp.exe");
        let answer = |mb| Ok(ShaderHeap { mb, profile: Profile::Larp });
        let mut look = Look::pending(exe.clone(), 42);
        look.finish(&other, 42, answer(None));
        look.finish(&exe, 41, answer(None));
        assert!(look.answer.is_none());
        look.finish(&exe, 42, answer(Some(1024)));
        look.finish(&exe, 42, answer(Some(2048)));
        assert_eq!(look.answer.unwrap().unwrap().mb, Some(1024));
    }
}
