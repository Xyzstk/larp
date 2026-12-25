//! DLSS Frame Generation and Reflex through NVIDIA Streamline: the second
//! frame generation backend, ported from Darner (`darner-gpu::streamline`,
//! its Linux/NVIDIA fork "ultimate"), where it is the path that shows
//! generated frames under Proton.
//!
//! `LARP_FG_BACKEND` picks the backend of DLSS frame generation:
//!
//! - `streamline` (opt-in, never the default): Streamline's `sl.interposer.dll`
//!   and its plugins (`sl.dlss_g.dll`, `sl.reflex.dll`, `sl.pcl.dll`,
//!   `sl.common.dll`, `nvngx_dlssg.dll`) are loaded from a folder
//!   ([`dir`]) when the host device is made; the direct queue is made through
//!   Streamline's device proxy and the swap chain through its DXGI factory
//!   proxy, so the swap chain is Streamline's and DLSS-G generates and paces
//!   the frames itself at each of our presents. Every present is tagged with
//!   the copies of the frame's depth and motion vectors that
//!   [`crate::dlssfg`] takes at the title's upscaler dispatch, and with
//!   constants made from the same camera. Reflex's sleep and PCL markers
//!   ([`crate::reflex`]) go through Streamline (DLSS-G needs them).
//! - `ngx` (the default, on Windows and under Wine alike): larp's own path, NGX's frame generation
//!   evaluated by the layer and paced by its own thread ([`crate::dlssfg`]).
//!
//! `LARP_STREAMLINE_DIR` names the folder; without it the first of
//! `<exe>\streamline` and `<exe>\dlss` that
//! holds `sl.interposer.dll`. `LARP_STREAMLINE_VERIFY=0` skips the
//! signature check of the interposer. `LARP_STREAMLINE_LOG=<folder>`:
//! Streamline's own verbose log there. `LARP_SL_BUFFERS` (2..8, default 4):
//! back buffers of the swap chain while Streamline owns it.
//! `LARP_SL_PRESENT_QUEUE` (a switch word, off by default): the swap chain presents
//! on a direct queue of its own ([`present_queue`]), so the wait Streamline
//! puts on the presenting queue while frame generation runs holds that queue
//! and not the one the frames are drawn on.
//!
//! How many frames are generated follows the layer's frame generation
//! setting (its menu: 2x to 6x), within what DLSS-G says this card gives.
//! Anything missing leaves our plain present as it was, with a warning.
//!
//! With MFG Unlocker asked for (`LARP_MFG_UNLOCKER`), `LARP_FG_BACKEND` not
//! set and Streamline's files found ([`find_runtime`]), `larp run` picks
//! this backend itself ([`prefer`]): the unlocker lets DLSS frame generation
//! through only once Streamline has started (`slInit`, `slSetD3DDevice`),
//! and refuses every creation on the `ngx` path (`0xBAD00001`).
//!
//! Without `LARP_FG_BACKEND=streamline` (or that pick) nothing of this module runs:
//! [`init`] is not called, nothing is loaded, and every hook in
//! `crate::host`, `crate::dlssfg` and `crate::reflex` sees it as off.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub(crate) mod abi;

use std::any::Any;
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock, TryLockError};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

const INTERPOSER: &str = "sl.interposer.dll";
/// The project id NGX is given (engine "custom", no NVIDIA application id).
const PROJECT_ID: &CStr = c"4e1b7a3c-52d9-4f60-8c2e-91a7d3b5f04c";
const ENGINE_VERSION: &CStr = c"larp 0.1";
/// Frame generation wants viewport 0.
const VIEWPORT_FG: u32 = 0;
/// `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`: the state of rest of
/// the input copies of `crate::dlssfg`.
const INPUT_STATE: u32 = 0x40;

const QUARANTINED: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotAction {
    Reuse(usize),
    Grow,
    Unavailable,
}

fn max_ring_len(buffers: u32) -> usize {
    (buffers as usize).saturating_add(8).max(ring_len(buffers))
}

fn slot_is_busy(
    graphics_busy: u64,
    present_busy: u64,
    graphics_completed: u64,
    present_completed: Option<u64>,
) -> bool {
    if graphics_busy == QUARANTINED || present_busy == QUARANTINED {
        return true;
    }
    if graphics_busy > graphics_completed {
        return true;
    }
    present_busy > 0 && !present_completed.is_some_and(|p| fence_reached(p, present_busy))
}

#[cfg(test)]
fn select_or_grow_slot(
    busy_until: &[(u64, u64)],
    next: usize,
    graphics_completed: u64,
    present_completed: Option<u64>,
    max_len: usize,
) -> SlotAction {
    select_or_grow_slot_by(
        busy_until.len(),
        next,
        graphics_completed,
        present_completed,
        max_len,
        |idx| busy_until[idx],
    )
}

/// Selects a completed slot without copying the ring's fence values into a
/// temporary allocation. At capacity, a busy ring is unavailable: the
/// present path must skip capture rather than wait for GPU work.
fn select_or_grow_slot_by(
    len: usize,
    next: usize,
    graphics_completed: u64,
    present_completed: Option<u64>,
    max_len: usize,
    mut busy_at: impl FnMut(usize) -> (u64, u64),
) -> SlotAction {
    for offset in 0..len {
        let idx = (next + offset) % len;
        let (gfx, pres) = busy_at(idx);
        if !slot_is_busy(gfx, pres, graphics_completed, present_completed) {
            return SlotAction::Reuse(idx);
        }
    }
    if len < max_len {
        SlotAction::Grow
    } else {
        SlotAction::Unavailable
    }
}

struct RingSlot<T> {
    texture: T,
    busy_until: u64,
    present_busy_until: u64,
}

/// The frames without the interface, drawn as the window's picture is (the
/// same planes pass: exposure, letterboxing), in textures of ours at rest in
/// `NON_PIXEL_SHADER_RESOURCE` (`kBufferTypeHUDLessColor`).
struct HudlessState<T> {
    /// Textures used in turn, gated by GPU fence completion so none is
    /// redrawn while a queued present can still read it.
    ring: Vec<RingSlot<T>>,
    /// Their size and format (`DXGI_FORMAT`).
    size: [u32; 2],
    format: i32,
    /// The next of `ring` to probe.
    next: usize,
    /// Textures and capture sources of an earlier size/format or draw, kept
    /// until both `graphics_completed >= busy_until` and any `present_busy_until`
    /// is reached on the dedicated present queue.
    retired: Vec<(T, u64, u64)>,
    /// Capture sources used for the pending present, moved to `retired` once
    /// the present's fence signal succeeds (or `quarantined_sources` if it fails).
    pending_sources: Vec<T>,
    /// Capture sources whose fence signal failed; held until a recovery signal
    /// succeeds and completes.
    quarantined_sources: Vec<T>,
    /// Fence signalled on `GRAPHICS` after each present that consumes a slot.
    fence: Option<ID3D12Fence>,
    signalled: u64,
    pending_slot: Option<usize>,
    needs_recovery_signal: bool,
    device_removed: bool,
    /// Signalled fence generation; bumped whenever `ring` is rebuilt so an
    /// in-flight `after_present` never updates a newly rebuilt ring slot.
    generation: u64,
    /// The texture drawn for the present about to be made, with its size.
    drawn: Option<(T, [u32; 2])>,
    /// Where `drawn` came from (the frame without the interface only).
    kind: Option<Bare>,
    /// Last logged `Bare` source kind; persists across per-frame `kind` resets so
    /// steady-state frames do not spam `Streamline: HUD-less source kind`.
    logged_kind: Option<Bare>,
}

type Hudless = HudlessState<ID3D12Resource>;

impl<T: Clone> HudlessState<T> {
    const fn new() -> Self {
        HudlessState {
            ring: Vec::new(),
            size: [0, 0],
            format: 0,
            next: 0,
            retired: Vec::new(),
            pending_sources: Vec::new(),
            quarantined_sources: Vec::new(),
            fence: None,
            signalled: 0,
            pending_slot: None,
            needs_recovery_signal: false,
            device_removed: false,
            generation: 0,
            drawn: None,
            kind: None,
            logged_kind: None,
        }
    }

    /// Clears the current frame's drawable texture and kind while keeping
    /// `logged_kind` intact so steady-state frames do not re-log.
    fn clear_frame(&mut self) -> Option<(T, [u32; 2])> {
        self.kind = None;
        self.drawn.take()
    }

    /// Records a newly drawn HUD-less frame, returning whether `bare` changed
    /// since the last logged kind and any displaced texture to drop off-lock.
    fn record_drawn(&mut self, bare: Bare, target: T, size: [u32; 2]) -> (bool, Option<(T, [u32; 2])>) {
        let log = self.logged_kind != Some(bare);
        self.logged_kind = Some(bare);
        self.kind = Some(bare);
        (log, self.drawn.replace((target, size)))
    }

    fn check_completed_value(&mut self, val: u64) -> Option<u64> {
        if self.device_removed {
            return None;
        }
        if val == u64::MAX {
            self.device_removed = true;
            return None;
        }
        Some(val)
    }

    /// Removes retired textures whose GPU fences have completed (never on device
    /// removal) and returns them so callers can drop COM resources outside the lock.
    fn age_retired_at(&mut self, completed: u64, present_completed: Option<u64>) -> Vec<T> {
        if self.check_completed_value(completed).is_none() {
            return Vec::new();
        }
        if present_completed.is_some_and(fence_device_removed) {
            self.device_removed = true;
            return Vec::new();
        }
        // Retired resources are unordered; keep this Vec capacity while entries
        // wait on fences instead of rebuilding it on every present.
        let mut dropped = Vec::new();
        let mut at = 0;
        while at < self.retired.len() {
            let entry = &self.retired[at];
            if slot_is_busy(entry.1, entry.2, completed, present_completed) {
                at += 1;
            } else {
                dropped.push(self.retired.swap_remove(at).0);
            }
        }
        dropped
    }

    fn prepare_signal_state(&mut self, completed: u64) -> Option<(u64, Option<usize>, u64)> {
        self.check_completed_value(completed)?;
        if self.pending_slot.is_none() && !self.needs_recovery_signal {
            return None;
        }
        let idx = self.pending_slot.take();
        let val = self.signalled.saturating_add(1);
        self.signalled = val;
        // Mark the slot and pending sources quarantined immediately under the lock so
        // any concurrent Rebuild between prepare and finish keeps them alive in retired.
        if let Some(i) = idx
            && i < self.ring.len()
        {
            self.ring[i].busy_until = QUARANTINED;
            self.ring[i].present_busy_until = QUARANTINED;
        }
        self.quarantined_sources.extend(self.pending_sources.drain(..));
        Some((self.generation, idx, val))
    }

    fn finish_signal(
        &mut self,
        generation: u64,
        idx: Option<usize>,
        val: u64,
        present_val: u64,
        ok: bool,
    ) {
        if ok {
            self.needs_recovery_signal = false;
            if self.generation == generation
                && let Some(i) = idx
                && i < self.ring.len()
            {
                self.ring[i].busy_until = val;
                self.ring[i].present_busy_until = present_val;
            }
            for slot in &mut self.ring {
                if slot.busy_until == QUARANTINED || slot.present_busy_until == QUARANTINED {
                    slot.busy_until = val;
                    slot.present_busy_until = present_val;
                }
            }
            for (_, gfx_busy, pres_busy) in &mut self.retired {
                if *gfx_busy == QUARANTINED || *pres_busy == QUARANTINED {
                    *gfx_busy = val;
                    *pres_busy = present_val;
                }
            }
            self.retired.extend(self.quarantined_sources.drain(..).map(|r| (r, val, present_val)));
        } else {
            self.needs_recovery_signal = true;
            if self.generation == generation
                && let Some(i) = idx
                && i < self.ring.len()
            {
                self.ring[i].busy_until = QUARANTINED;
                self.ring[i].present_busy_until = if present_val > 0 { QUARANTINED } else { 0 };
            }
        }
    }

    /// Keep one UI slot and its provider-facing format; only surplus, idle
    /// textures enter the ordinary retirement path.
    fn retire_ui_spares_at(&mut self, completed: u64, present_completed: Option<u64>) -> bool {
        if self.check_completed_value(completed).is_none() {
            return false;
        }
        if present_completed.is_some_and(fence_device_removed) {
            self.device_removed = true;
            return false;
        }
        if self.ring.len() <= 1
            || self.drawn.is_some()
            || self.pending_slot.is_some()
            || !self.pending_sources.is_empty()
            || !self.quarantined_sources.is_empty()
            || self.needs_recovery_signal
            || self.ring.iter().any(|slot| {
                slot_is_busy(slot.busy_until, slot.present_busy_until, completed, present_completed)
            })
        {
            return false;
        }
        self.retired.extend(self.ring.drain(1..).map(|s| (s.texture, s.busy_until, s.present_busy_until)));
        self.next = 0;
        self.generation = self.generation.saturating_add(1);
        true
    }

    fn provider_format(&self) -> u32 {
        if self.ring.is_empty() { 0 } else { self.format as u32 }
    }

    fn claim_slot(&mut self, idx: usize) -> T {
        self.next = (idx + 1) % self.ring.len();
        self.pending_slot = Some(idx);
        self.ring[idx].texture.clone()
    }

    /// Moves all ring slots into `retired` when no draw/signal is in flight so
    /// idle Frame Generation rings can be freed once their GPU fences pass.
    fn retire_idle_ring(&mut self) -> Option<(Option<(T, [u32; 2])>, Option<ID3D12Fence>)> {
        if self.device_removed
            || self.pending_slot.is_some()
            || !self.pending_sources.is_empty()
            || !self.quarantined_sources.is_empty()
        {
            return None;
        }
        let had_ring = !self.ring.is_empty();
        if had_ring {
            let old: Vec<_> = self
                .ring
                .drain(..)
                .map(|s| (s.texture, s.busy_until, s.present_busy_until))
                .collect();
            self.retired.extend(old);
            self.size = [0, 0];
            self.format = 0;
            self.next = 0;
            self.generation = self.generation.saturating_add(1);
        }
        let old_drawn = self.drawn.take();
        self.kind = None;
        if !had_ring && old_drawn.is_none() && self.retired.is_empty() {
            return None;
        }
        Some((old_drawn, self.fence.clone()))
    }
}

impl Hudless {
    fn create_ring_texture(
        host: &crate::host::Host,
        size: [u32; 2],
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        what: &str,
    ) -> Option<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain object creation.
        let ok = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut made,
            )
        };
        ok.ok()
            .and(made)
            .map(|tex| {
                crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &tex);
                tex
            })
            .or_else(|| {
                tracing::warn!("Streamline: no texture for {what}");
                None
            })
    }
}

fn query_fence_values(fence: Option<&ID3D12Fence>) -> (u64, Option<u64>) {
    // SAFETY: plain fence queries on live host / Streamline fence objects.
    let completed = fence.map_or(0, |f| unsafe { f.GetCompletedValue() });
    let present_completed = present_fence().map(|f| unsafe { f.GetCompletedValue() });
    (completed, present_completed)
}

fn clear_and_age_unlocked(mutex: &Mutex<Hudless>) {
    let (old_drawn, fence_snap) = {
        let mut held = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let old_drawn = held.clear_frame();
        let snap = (!held.device_removed && !held.retired.is_empty()).then(|| held.fence.clone());
        (old_drawn, snap)
    };
    drop(old_drawn);
    let Some(fence_opt) = fence_snap else { return };
    let (completed, present_completed) = query_fence_values(fence_opt.as_ref());
    let dropped = {
        let mut held = mutex.lock().unwrap_or_else(|e| e.into_inner());
        held.age_retired_at(completed, present_completed)
    };
    drop(dropped);
}

fn reclaim_ring_if_idle(mutex: &Mutex<Hudless>) {
    let Ok(mut held) = mutex.try_lock() else { return };
    let Some((old_drawn, fence_opt)) = held.retire_idle_ring() else { return };
    drop(held);
    drop(old_drawn);
    let (completed, present_completed) = query_fence_values(fence_opt.as_ref());
    let Ok(mut held) = mutex.try_lock() else { return };
    let dropped = held.age_retired_at(completed, present_completed);
    drop(held);
    drop(dropped);
}

/// Retires and reclaims idle Streamline HUDLESS/UI ring textures once Frame
/// Generation is disabled and their graphics/present fences have completed.
pub(crate) fn reclaim_idle_rings() {
    if crate::hudless::wanted() {
        return;
    }
    reclaim_ring_if_idle(&HUDLESS);
    reclaim_ring_if_idle(&UI);
}

/// Called on a sustained accepted null-UI tag run, under the presenter lock.
/// Driver queries and drops stay outside the UI ring mutex.
fn reclaim_ui_spares() {
    let (generation, fence) = {
        let Ok(held) = UI.try_lock() else { return };
        if held.ring.len() <= 1 || held.device_removed {
            return;
        }
        (held.generation, held.fence.clone())
    };
    if !crate::cardmem::last_figures().is_some_and(crate::cardmem::Figures::over_target) {
        return;
    }
    let Some(fence) = fence else { return };
    let (completed, present_completed) = query_fence_values(Some(&fence));
    let Ok(mut held) = UI.try_lock() else { return };
    let count = held.ring.len().saturating_sub(1);
    if held.generation != generation || !held.retire_ui_spares_at(completed, present_completed) {
        return;
    }
    // (With the spares go textures of an earlier size and sources that waited
    // for their fence: not counted, for they are not of this size.)
    let dropped = held.age_retired_at(completed, present_completed);
    let [width, height] = held.size;
    drop(held);
    drop(dropped);
    // Four bytes a pixel ([`UI_FORMAT`]).
    let mib = (count as u64 * u64::from(width) * u64::from(height) * 4) >> 20;
    tracing::info!(count, width, height, mib, "Streamline: let go of interface textures no present needs, with the card over its target");
}

fn ensure_fence_unlocked(mutex: &Mutex<Hudless>, host: &crate::host::Host) -> Option<ID3D12Fence> {
    {
        let held = mutex.lock().unwrap_or_else(|e| e.into_inner());
        if held.device_removed {
            return None;
        }
        if let Some(f) = &held.fence {
            return Some(f.clone());
        }
    }
    // SAFETY: plain fence creation on live host device (outside ring lock).
    let created = match unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) } {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!("Streamline: could not create HUD-less ring fence ({e})");
            return None;
        }
    };
    let mut unused: Option<ID3D12Fence> = None;
    let chosen = {
        let mut held = mutex.lock().unwrap_or_else(|e| e.into_inner());
        if held.device_removed {
            unused = Some(created);
            None
        } else if let Some(existing) = &held.fence {
            unused = Some(created);
            Some(existing.clone())
        } else {
            held.fence = Some(created.clone());
            Some(created)
        }
    };
    drop(unused);
    chosen
}

/// Acquires the next completed (or newly grown) texture from `mutex` of `size`
/// and `format`, keeping all D3D12 host calls, fence queries, and COM drops
/// outside `mutex`.
fn acquire_ring_texture(
    mutex: &Mutex<Hudless>,
    host: &crate::host::Host,
    size: [u32; 2],
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    what: &str,
) -> Option<ID3D12Resource> {
    enum RingPlan {
        Reuse(ID3D12Resource),
        Rebuild(usize),
        Grow,
        Unavailable,
    }

    let fence = ensure_fence_unlocked(mutex, host)?;
    let (completed, present_completed) = query_fence_values(Some(&fence));
    let (plan, old_drawn, dropped) = {
        let mut held = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let old_drawn = held.clear_frame();
        let dropped = held.age_retired_at(completed, present_completed);
        let plan = if held.check_completed_value(completed).is_none() {
            RingPlan::Unavailable
        } else if present_completed.is_some_and(fence_device_removed) {
            held.device_removed = true;
            RingPlan::Unavailable
        } else {
            let bufs = buffers();
            if held.size != size || held.format != format.0 || held.ring.is_empty() {
                RingPlan::Rebuild(ring_len(bufs))
            } else {
                let action = select_or_grow_slot_by(
                    held.ring.len(),
                    held.next,
                    completed,
                    present_completed,
                    max_ring_len(bufs),
                    |idx| {
                        let slot = &held.ring[idx];
                        (slot.busy_until, slot.present_busy_until)
                    },
                );
                match action {
                    SlotAction::Reuse(i) => RingPlan::Reuse(held.claim_slot(i)),
                    SlotAction::Grow => RingPlan::Grow,
                    SlotAction::Unavailable => RingPlan::Unavailable,
                }
            }
        };
        (plan, old_drawn, dropped)
    };
    drop(old_drawn);
    drop(dropped);

    match plan {
        RingPlan::Reuse(tex) => return Some(tex),
        RingPlan::Unavailable => return None,
        RingPlan::Rebuild(count) => {
            let mut created = Vec::with_capacity(count);
            for _ in 0..count {
                let Some(t) = Hudless::create_ring_texture(host, size, format, what) else {
                    drop(created);
                    return None;
                };
                created.push(t);
            }
            let (tex, discarded) = {
                let mut held = mutex.lock().unwrap_or_else(|e| e.into_inner());
                if held.device_removed {
                    (None, created)
                } else if held.size != size || held.format != format.0 || held.ring.is_empty() {
                    let old: Vec<_> = held
                        .ring
                        .drain(..)
                        .map(|s| (s.texture, s.busy_until, s.present_busy_until))
                        .collect();
                    held.retired.extend(old);
                    held.pending_slot = None;
                    held.generation = held.generation.saturating_add(1);
                    for t in created {
                        held.ring.push(RingSlot {
                            texture: t,
                            busy_until: 0,
                            present_busy_until: 0,
                        });
                    }
                    held.size = size;
                    held.format = format.0;
                    held.next = 0;
                    let tex = if held.ring.is_empty() { None } else { Some(held.claim_slot(0)) };
                    (tex, Vec::new())
                } else {
                    // Another thread already rebuilt to matching size/format; try reusing its free slot.
                    let action = select_or_grow_slot_by(
                        held.ring.len(),
                        held.next,
                        completed,
                        present_completed,
                        max_ring_len(buffers()),
                        |idx| {
                            let slot = &held.ring[idx];
                            (slot.busy_until, slot.present_busy_until)
                        },
                    );
                    let tex = match action {
                        SlotAction::Reuse(i) if held.pending_slot != Some(i) => {
                            Some(held.claim_slot(i))
                        }
                        _ => None,
                    };
                    (tex, created)
                }
            };
            drop(discarded);
            return tex;
        }
        RingPlan::Grow => {
            let t = Hudless::create_ring_texture(host, size, format, what)?;
            let mut discarded = None;
            let tex = {
                let mut held = mutex.lock().unwrap_or_else(|e| e.into_inner());
                let max_len = max_ring_len(buffers());
                if !held.device_removed
                    && held.size == size
                    && held.format == format.0
                    && held.ring.len() < max_len
                {
                    held.ring.push(RingSlot {
                        texture: t,
                        busy_until: 0,
                        present_busy_until: 0,
                    });
                    let i = held.ring.len() - 1;
                    Some(held.claim_slot(i))
                } else {
                    discarded = Some(t);
                    None
                }
            };
            drop(discarded);
            return tex;
        }
    }
}

static HUDLESS: Mutex<Hudless> = Mutex::new(Hudless::new());

/// The interface alone, premultiplied by its alpha (0 where
/// there is none), drawn as the window's picture draws it over the frame
/// without it, for DLSS-G's `kBufferTypeUIColorAndAlpha`: with both tagged,
/// DLSS-G generates the frame without the interface and lays the interface
/// over it again (user interface recomposition), so the interface is not
/// warped along the scene's motion in the generated frames.
static UI: Mutex<Hudless> = Mutex::new(Hudless::new());

/// Where the title's picture stands for [`draw_hudless`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scene {
    /// The interface is drawn into it (one plane): no use without a capture.
    WithInterface,
    /// The interface is a plane of its own and the picture is readable by
    /// pixel shaders: drawn through the planes pass.
    Readable,
    /// The interface is a plane of its own and the picture is copied whole
    /// to the window (its size and format, no exposure or letterboxing),
    /// at rest as a copy's source: copied as it is.
    Whole,
}

/// Records on `list` the frame without the interface into our texture of
/// the window's `size` and format `out`, drawn as the window's picture is:
/// from `copy` (the title's picture before its interface composite,
/// `crate::hudless`, a copy's destination at rest) through the planes pass,
/// else from `scene` (the title's picture, `scene_format`) as [`Scene`] says.
/// Nothing without either. Streamline compares it with the back buffer to
/// tell the interface, so both must be drawn alike.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_hudless(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    size: [u32; 2],
    out: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    scene: &ID3D12Resource,
    scene_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    scene_kind: Scene,
    copy: Option<ID3D12Resource>,
) {
    clear_and_age_unlocked(&HUDLESS);
    // `LARP_FG_HUDLESS=0` leaves it out, as for larp's own frame generation.
    if !crate::hudless::wanted() {
        return;
    }
    record_hudless(host, list, size, out, scene, scene_format, scene_kind, copy);
}

#[allow(clippy::too_many_arguments)]
fn record_hudless(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    size: [u32; 2],
    out: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    scene: &ID3D12Resource,
    scene_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    scene_kind: Scene,
    copy: Option<ID3D12Resource>,
) {
    let Some(bare) = bare_from(copy.is_some(), scene_kind) else { return };
    let Some(target) = acquire_ring_texture(&HUDLESS, host, size, out, "the frame without the interface") else { return };
    let t = crate::host::transition;
    let copy_source = if bare == Bare::Copy { copy.clone() } else { None };
    // SAFETY: an open list of ours; our texture at rest; the copy at rest as
    // a copy's destination, or the scene in the state `scene_kind` says.
    let drawn = unsafe {
        match bare {
            Bare::Copy | Bare::Scene => {
                let source = match bare {
                    Bare::Copy => copy_source.clone().expect("a copy"),
                    _ => scene.clone(),
                };
                // On the stack: the source's barrier is used only for the
                // copy (`transition` borrows, so an unused one costs nothing).
                let n = if bare == Bare::Copy { 2 } else { 1 };
                let before = [
                    t(&target, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET),
                    t(&source, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE),
                ];
                list.ResourceBarrier(&before[..n]);
                let drawn = crate::planes::record(host, list, &target, size, out, &source, scene_format, false);
                let after = [
                    t(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    t(&source, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
                ];
                list.ResourceBarrier(&after[..n]);
                drawn
            }
            Bare::Whole => {
                // As the window's picture is made: the same copy, which
                // needs the window's size and a format of its family
                // ("copied whole" in `crate::host` means both). A copy that
                // does not fit does nothing, and the texture would hold an
                // earlier frame: then none is tagged.
                let d = scene.GetDesc();
                let fits = d.Width == u64::from(size[0]) && d.Height == size[1] && crate::host::swap_format(d.Format) == Some(out);
                debug_assert!(fits, "a whole-copied picture of {}x{} format {} for a window of {size:?} format {}", d.Width, d.Height, d.Format.0, out.0);
                if fits {
                    list.ResourceBarrier(&[t(&target, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(&target, scene);
                    list.ResourceBarrier(&[t(&target, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
                } else {
                    static SAID: AtomicBool = AtomicBool::new(false);
                    if !SAID.swap(true, Relaxed) {
                        tracing::warn!(picture = ?(d.Width, d.Height, d.Format.0), window = ?(size, out.0), "Streamline: the whole-copied picture does not fit the window; no frame without the interface tagged (said once)");
                    }
                }
                fits
            }
        }
    };
    #[cfg(feature = "diagnostics")]
    if drawn {
        tracing::trace!(?bare, ?size, format = out.0, "Streamline HUD-less input recorded");
    }
    let prev_drawn = {
        let mut held = HUDLESS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(source) = copy_source {
            held.pending_sources.push(source);
        }
        if drawn {
            let (log, prev) = held.record_drawn(bare, target, size);
            if log {
                tracing::info!(?bare, ?size, format = out.0, "Streamline: HUD-less source kind");
            }
            prev
        } else {
            None
        }
    };
    drop(prev_drawn);
}

/// The format of the interface's texture for DLSS-G
/// ([`UI`]). Its alpha needs more than R10G10B10A2's 2 bits and DLSS-G takes
/// no FP16, so 8 bits a channel, holding the colours the window's picture is
/// made of (HDR10's PQ codes under HDR), as #1971 found.
pub(crate) const UI_FORMAT: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT =
    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

/// Draws the interface alone for DLSS-G ([`UI`]) after
/// [`draw_hudless`], with `draw` (the interface planes drawn as over the
/// window's picture, into the target and format it is given; false if
/// none was drawn). Only where the frame without the interface was drawn
/// from the title's picture with the interface in planes of its own (not
/// a capture, whose interface the title drew into the picture), and not
/// while a panel of the layer's own cannot be drawn into the UI target
/// (`overlay_blocks_ui`: drawn into the back buffer alone, it would be in
/// neither texture and missing from the generated frames). `LARP_SL_UI=0`
/// leaves it out.
pub(crate) fn draw_ui(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    size: [u32; 2],
    overlay_blocks_ui: bool,
    draw: impl FnOnce(&ID3D12Resource, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> bool,
) {
    clear_and_age_unlocked(&UI);
    if overlay_blocks_ui || !ui_wanted() {
        return;
    }
    let bare = {
        let hudless = HUDLESS.lock().unwrap_or_else(|e| e.into_inner());
        hudless.drawn.as_ref().filter(|(_, s)| *s == size).and(hudless.kind)
    };
    if !matches!(bare, Some(Bare::Scene | Bare::Whole)) {
        return;
    }
    let Some(target) = acquire_ring_texture(&UI, host, size, UI_FORMAT, "the interface alone") else { return };
    let t = crate::host::transition;
    let rtv = host.rtv(0, Some(&target), None);
    // SAFETY: an open list of ours; our texture at rest.
    unsafe {
        list.ResourceBarrier(&[t(&target, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
        list.ClearRenderTargetView(rtv, &[0.0; 4], None);
    }
    let drawn = draw(&target, UI_FORMAT);
    // SAFETY: as above.
    unsafe {
        list.ResourceBarrier(&[t(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
    }
    if drawn {
        let prev_drawn = UI.lock().unwrap_or_else(|e| e.into_inner()).drawn.replace((target, size));
        drop(prev_drawn);
    }
}

/// After [`draw_hudless`] and [`draw_ui`]: where the present has no interface
/// alone to give and DLSS-G lays one over its frames all the same
/// ([`State::needs_stand_in`]), the finished picture (`back`, in the state
/// `at`) stands in for the frame without the interface, with an empty
/// interface. The two still make up the back buffer, as NVIDIA's guide asks
/// (`Final = UI + (1 - alpha) x Hudless`, alpha 0 where there is no interface),
/// and the option need not change: each change makes DLSS-G build its
/// resources anew, two presents of about 300 ms each on an RTX 5070.
///
/// `one_picture`: the title presented no interface of its own. `panel`: one of
/// the layer's shows that cannot be drawn into the interface.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_stand_in(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    size: [u32; 2],
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    back: &ID3D12Resource,
    at: D3D12_RESOURCE_STATES,
    one_picture: bool,
    panel: bool,
) {
    if !crate::hudless::wanted() || !ui_wanted() {
        return;
    }
    let (apart, apart_before) = {
        let ui = UI.lock().unwrap_or_else(|e| e.into_inner());
        (ui.drawn.is_some(), ui.provider_format() != 0)
    };
    let captured = HUDLESS.lock().unwrap_or_else(|e| e.into_inner()).kind == Some(Bare::Copy);
    let needed = STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .is_some_and(|state| state.needs_stand_in(apart, captured, apart_before));
    if !needed {
        return;
    }
    let Some(ui) = acquire_ring_texture(&UI, host, size, UI_FORMAT, "the interface alone") else { return };
    let Some(bare) = acquire_ring_texture(&HUDLESS, host, size, format, "the frame without the interface") else { return };
    record_stand_in(host, list, &bare, &ui, back, at);
    for (ring, texture) in [(&HUDLESS, bare), (&UI, ui)] {
        let displaced = ring.lock().unwrap_or_else(|e| e.into_inner()).drawn.replace((texture, size));
        drop(displaced);
    }
    // Once for each of the reasons a run can have.
    static SAID: AtomicU32 = AtomicU32::new(0);
    let reason = 1 << (u32::from(one_picture) | u32::from(panel) << 1 | u32::from(captured) << 2);
    if SAID.fetch_or(reason, Relaxed) & reason == 0 {
        tracing::info!(
            one_picture,
            panel,
            captured,
            "Streamline: a frame without an interface of its own: the finished picture and an empty interface tagged, DLSS Frame Generation goes on as it is (said once for each reason)"
        );
    }
}

/// Records on `list` a copy of `back` (in the state `at`, and left in it) into
/// `bare`, and `ui` emptied; both of ours, at rest, and of `back`'s size.
fn record_stand_in(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    bare: &ID3D12Resource,
    ui: &ID3D12Resource,
    back: &ID3D12Resource,
    at: D3D12_RESOURCE_STATES,
) {
    const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let t = crate::host::transition;
    // The back buffer's barrier stands last: left out where it is a copy's
    // source already (the frame was read back for a screenshot).
    let n = if at == D3D12_RESOURCE_STATE_COPY_SOURCE { 2 } else { 3 };
    let before = [
        t(bare, REST, D3D12_RESOURCE_STATE_COPY_DEST),
        t(ui, REST, D3D12_RESOURCE_STATE_RENDER_TARGET),
        t(back, at, D3D12_RESOURCE_STATE_COPY_SOURCE),
    ];
    let after = [
        t(bare, D3D12_RESOURCE_STATE_COPY_DEST, REST),
        t(ui, D3D12_RESOURCE_STATE_RENDER_TARGET, REST),
        t(back, D3D12_RESOURCE_STATE_COPY_SOURCE, at),
    ];
    // SAFETY: an open list of ours; live textures in the states named, `bare`
    // of the back buffer's size and format.
    unsafe {
        list.ResourceBarrier(&before[..n]);
        list.CopyResource(bare, back);
        list.ClearRenderTargetView(host.rtv(0, Some(ui), None), &[0.0; 4], None);
        list.ResourceBarrier(&after[..n]);
    }
}

/// An off word in `LARP_SL_UI` leaves the interface alone out ([`draw_ui`]);
/// unset or empty, it is drawn. Read once, not at each present.
fn ui_wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| larp_core::switch::asked("LARP_SL_UI").unwrap_or(true))
}

/// The interface alone drawn for the present about to be made, once.
fn take_ui() -> Option<(ID3D12Resource, [u32; 2])> {
    UI.lock().unwrap_or_else(|e| e.into_inner()).drawn.take()
}

/// Initial HUD-less ring capacity for a swap chain with the given back-buffer count.
/// Reuse is governed by the graphics and (when enabled) present fences, not
/// by a fixed number of presents. The ring may grow while slots are busy; at
/// its cap, capture is skipped instead of blocking the present thread.
fn ring_len(buffers: u32) -> usize {
    buffers as usize + 1
}

#[cfg(test)]
#[test]
fn hudless_ring_starts_with_one_spare_slot() {
    for buffers in 2..=8u32 {
        assert_eq!(ring_len(buffers), buffers as usize + 1);
    }
}

/// Where the frame without the interface comes from ([`draw_hudless`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bare {
    /// The capture of the title's picture before its interface composite.
    Copy,
    /// The title's picture itself, through the planes pass.
    Scene,
    /// The title's picture itself, copied whole.
    Whole,
}

/// The capture when there is one (`copy`), else the scene when it has no
/// interface drawn in, else nothing.
fn bare_from(copy: bool, scene: Scene) -> Option<Bare> {
    match (copy, scene) {
        (true, _) => Some(Bare::Copy),
        (false, Scene::Readable) => Some(Bare::Scene),
        (false, Scene::Whole) => Some(Bare::Whole),
        (false, Scene::WithInterface) => None,
    }
}

#[cfg(test)]
#[test]
fn the_frame_without_the_interface_is_the_capture_then_the_scene() {
    assert_eq!(bare_from(true, Scene::WithInterface), Some(Bare::Copy));
    assert_eq!(bare_from(true, Scene::Readable), Some(Bare::Copy));
    assert_eq!(bare_from(true, Scene::Whole), Some(Bare::Copy));
    assert_eq!(bare_from(false, Scene::Readable), Some(Bare::Scene));
    // Several planes copied whole (a native ultrawide): the scene, copied.
    assert_eq!(bare_from(false, Scene::Whole), Some(Bare::Whole));
    // The interface drawn into the scene and no capture: no tag, not the scene.
    assert_eq!(bare_from(false, Scene::WithInterface), None);
}

#[cfg(test)]
#[test]
fn hudless_ring_grows_or_skips_until_both_fences_complete() {
    let busy = [(10, 20), (11, 0), (12, 0), (13, 0)];

    assert_eq!(select_or_grow_slot(&busy, 0, 9, None, 8), SlotAction::Grow);
    assert_eq!(
        select_or_grow_slot(&busy, 0, 10, Some(19), 4),
        SlotAction::Unavailable
    );
    assert_eq!(
        select_or_grow_slot(&busy, 0, 9, Some(20), 4),
        SlotAction::Unavailable
    );
    assert_eq!(
        select_or_grow_slot(&busy, 0, 10, Some(20), 4),
        SlotAction::Reuse(0)
    );

    let quarantined = [(QUARANTINED, 0), (10, 0), (QUARANTINED, 0)];
    assert_eq!(
        select_or_grow_slot(&quarantined, 0, 9, None, 3),
        SlotAction::Unavailable
    );
}

#[cfg(test)]
#[test]
fn hudless_capture_source_stays_alive_across_pool_replacement_until_fence_completes() {
    use std::sync::Arc;
    let mut state: HudlessState<Arc<&'static str>> = HudlessState::new();
    let pool_tex = Arc::new("pool_v1");
    let src = Arc::new("capture_src_v1");
    state.ring.push(RingSlot {
        texture: Arc::clone(&pool_tex),
        busy_until: 0,
        present_busy_until: 0,
    });
    state.size = [1920, 1080];
    state.format = 28;
    let _ = state.claim_slot(0);
    state.pending_sources.push(Arc::clone(&src));

    // Signal succeeds before completion; source moves to retired under fence 1.
    let (ring_gen, idx, val) = state.prepare_signal_state(0).expect("pending signal");
    state.finish_signal(ring_gen, idx, val, 0, true);
    assert_eq!(val, 1);

    // Simulate capture pool replacement dropping the original producer reference.
    drop(pool_tex);
    let weak_src = Arc::downgrade(&src);
    drop(src);
    assert!(weak_src.upgrade().is_some(), "source must stay alive while fence 1 is pending");

    // Still pending at completed=0 (even without a new frame token).
    state.age_retired_at(0, None);
    assert!(weak_src.upgrade().is_some());

    // Fence completes -> source is returned to caller for unlocked drop.
    let dropped = state.age_retired_at(1, None);
    assert_eq!(dropped.len(), 1);
    drop(dropped);
    assert!(weak_src.upgrade().is_none(), "source must drop once fence 1 completes");
}

#[cfg(test)]
#[test]
fn hudless_quarantines_failed_signals_and_recovers_all_slots_when_queue_recovers() {
    use std::sync::Arc;
    let mut state: HudlessState<Arc<u32>> = HudlessState::new();
    for i in 0..12u32 {
        state.ring.push(RingSlot { texture: Arc::new(i), busy_until: 0, present_busy_until: 0 });
    }
    let src = Arc::new(99);
    let weak_src = Arc::downgrade(&src);

    // Fill all 12 slots with failed signals.
    for slot in 0..12 {
        let busy: Vec<(u64, u64)> =
            state.ring.iter().map(|s| (s.busy_until, s.present_busy_until)).collect();
        assert_eq!(
            select_or_grow_slot(&busy, state.next, 0, None, 12),
            SlotAction::Reuse(slot)
        );
        let _ = state.claim_slot(slot);
        if slot == 0 {
            state.pending_sources.push(Arc::clone(&src));
        }
        let (ring_gen, idx, val) = state.prepare_signal_state(0).expect("pending");
        state.finish_signal(ring_gen, idx, val, 0, false);
        assert_eq!(state.ring[slot].busy_until, QUARANTINED);
    }
    drop(src);
    assert!(weak_src.upgrade().is_some(), "quarantined source must stay alive");

    // Next draw sees Unavailable (no 5s stall) and no new pending_slot.
    let busy: Vec<(u64, u64)> =
        state.ring.iter().map(|s| (s.busy_until, s.present_busy_until)).collect();
    assert_eq!(select_or_grow_slot(&busy, state.next, 0, None, 12), SlotAction::Unavailable);

    // after_present still schedules a recovery signal when needs_recovery_signal is set.
    let (ring_gen, idx, val) = state.prepare_signal_state(0).expect("recovery signal");
    assert_eq!(idx, None);
    assert_eq!(val, 13);
    state.finish_signal(ring_gen, idx, val, 0, true);
    assert!(!state.needs_recovery_signal);
    assert!(state.ring.iter().all(|s| s.busy_until == 13));

    // Once recovery fence 13 completes, all 12 slots and quarantined source are returned.
    let dropped = state.age_retired_at(13, None);
    assert_eq!(dropped.len(), 1);
    drop(dropped);
    assert!(weak_src.upgrade().is_none());
    let busy: Vec<(u64, u64)> =
        state.ring.iter().map(|s| (s.busy_until, s.present_busy_until)).collect();
    assert_eq!(select_or_grow_slot(&busy, state.next, 13, None, 12), SlotAction::Reuse(0));
}

#[cfg(test)]
#[test]
fn hudless_device_removal_stops_reuse_and_retains_retired_resources() {
    use std::sync::Arc;
    let mut state: HudlessState<Arc<u32>> = HudlessState::new();
    let tex = Arc::new(7);
    let weak_tex = Arc::downgrade(&tex);
    state.retired.push((tex, 1, 0));

    // u64::MAX indicates D3D12 device removal: must NOT drop retired resources.
    assert!(state.age_retired_at(u64::MAX, None).is_empty());
    assert!(state.device_removed);
    assert!(weak_tex.upgrade().is_some());
    assert!(state.prepare_signal_state(u64::MAX).is_none());
    assert!(state.prepare_signal_state(1).is_none());
}

#[cfg(test)]
#[test]
fn dedicated_present_queue_holds_slot_and_sources_until_present_fence_completes() {
    use std::sync::Arc;
    let mut state: HudlessState<Arc<&'static str>> = HudlessState::new();
    let ring_tex = Arc::new("ring_tex");
    let src = Arc::new("capture_src");
    let weak_tex = Arc::downgrade(&ring_tex);
    let weak_src = Arc::downgrade(&src);
    state.ring.push(RingSlot { texture: ring_tex, busy_until: 0, present_busy_until: 0 });
    let _ = state.claim_slot(0);
    state.pending_sources.push(src);

    let (ring_gen, idx, gfx_val) = state.prepare_signal_state(0).expect("pending");
    let pres_val = 42u64;
    state.finish_signal(ring_gen, idx, gfx_val, pres_val, true);
    assert_eq!(state.ring[0].busy_until, gfx_val);
    assert_eq!(state.ring[0].present_busy_until, pres_val);

    // Retire the ring slot (simulating resize) so both texture and capture source live in retired.
    let old: Vec<_> =
        state.ring.drain(..).map(|s| (s.texture, s.busy_until, s.present_busy_until)).collect();
    state.retired.extend(old);

    // Graphics fence completes (`gfx_val`), but present fence is still pending (`pres_val - 1`):
    // slot and capture source must stay retained.
    let busy = [(gfx_val, pres_val)];
    assert_eq!(
        select_or_grow_slot(&busy, 0, gfx_val, Some(pres_val - 1), 1),
        SlotAction::Unavailable
    );
    let pending_drop = state.age_retired_at(gfx_val, Some(pres_val - 1));
    assert!(pending_drop.is_empty());
    assert!(weak_tex.upgrade().is_some());
    assert!(weak_src.upgrade().is_some());

    // Device removal on present fence (`u64::MAX`) must retain everything and refuse reuse.
    assert_eq!(
        select_or_grow_slot(&busy, 0, gfx_val, Some(u64::MAX), 1),
        SlotAction::Unavailable
    );
    let mut removed_state: HudlessState<Arc<&'static str>> = HudlessState::new();
    let kept = Arc::new("kept_on_removal");
    let weak_kept = Arc::downgrade(&kept);
    removed_state.retired.push((kept, gfx_val, pres_val));
    assert!(removed_state.age_retired_at(gfx_val, Some(u64::MAX)).is_empty());
    assert!(removed_state.device_removed);
    assert!(weak_kept.upgrade().is_some());

    // Present fence completes (`pres_val`): slot is reusable and retired texture + source are returned for unlocked drop.
    assert_eq!(
        select_or_grow_slot(&busy, 0, gfx_val, Some(pres_val), 1),
        SlotAction::Reuse(0)
    );
    let released = state.age_retired_at(gfx_val, Some(pres_val));
    assert_eq!(released.len(), 2);
    assert!(weak_tex.upgrade().is_some(), "COM/resource drop must happen outside age_retired_at");
    drop(released);
    assert!(weak_tex.upgrade().is_none());
    assert!(weak_src.upgrade().is_none());
}

#[cfg(test)]
#[test]
fn prepare_signal_state_monotonically_advances_and_survives_rebuild_before_finish() {
    use std::sync::Arc;
    let mut state: HudlessState<Arc<&'static str>> = HudlessState::new();
    let old_tex = Arc::new("old_ring_tex");
    let weak_old = Arc::downgrade(&old_tex);
    state.ring.push(RingSlot { texture: old_tex, busy_until: 0, present_busy_until: 0 });
    let _ = state.claim_slot(0);

    // Simulate `after_present` preparing signal 1 before a concurrent Rebuild occurs.
    let (gen1, idx1, val1) = state.prepare_signal_state(0).expect("first signal");
    assert_eq!((gen1, idx1, val1), (0, Some(0), 1));
    assert_eq!(state.ring[0].busy_until, QUARANTINED);

    // Concurrent Rebuild moves old ring to retired, bumps generation, installs new ring.
    let old: Vec<_> =
        state.ring.drain(..).map(|s| (s.texture, s.busy_until, s.present_busy_until)).collect();
    state.retired.extend(old);
    state.generation += 1;
    let new_tex = Arc::new("new_ring_tex");
    state.ring.push(RingSlot { texture: new_tex, busy_until: 0, present_busy_until: 0 });

    // Even if `age_retired_at(100, None)` runs before `finish_signal`, old_tex stays alive.
    assert!(state.age_retired_at(100, None).is_empty());
    assert!(weak_old.upgrade().is_some());

    // `finish_signal` for old generation updates retired entry to `val1` without touching new ring[0].
    state.finish_signal(gen1, idx1, val1, 0, true);
    assert_eq!(state.ring[0].busy_until, 0);
    assert_eq!(state.retired[0].1, val1);

    // Once `val1` completes, old_tex is returned for unlocked drop.
    let dropped = state.age_retired_at(val1, None);
    assert_eq!(dropped.len(), 1);
    drop(dropped);
    assert!(weak_old.upgrade().is_none());

    // Concurrent recovery calls get strictly increasing fence values.
    state.needs_recovery_signal = true;
    let (_, _, val2) = state.prepare_signal_state(val1).expect("recovery 2");
    state.needs_recovery_signal = true;
    let (_, _, val3) = state.prepare_signal_state(val1).expect("recovery 3");
    assert_eq!((val2, val3), (2, 3));
}

#[cfg(test)]
#[test]
fn retire_idle_ring_defers_drop_until_fences_complete_and_skips_active_draws() {
    use std::sync::Arc;
    let mut state: HudlessState<Arc<&'static str>> = HudlessState::new();
    let tex = Arc::new("hudless_ring_tex");
    let weak = Arc::downgrade(&tex);
    state.ring.push(RingSlot { texture: tex, busy_until: 5, present_busy_until: 9 });
    state.size = [3840, 2160];
    state.format = 10;

    // While a draw is pending, retiring must be skipped.
    state.pending_slot = Some(0);
    assert!(state.retire_idle_ring().is_none());
    assert_eq!(state.ring.len(), 1);
    state.pending_slot = None;

    // Once idle, slots move to retired, metadata resets, and generation advances.
    let before_gen = state.generation;
    assert!(state.retire_idle_ring().is_some());
    assert!(state.ring.is_empty());
    assert_eq!(state.size, [0, 0]);
    assert_eq!(state.format, 0);
    assert_eq!(state.generation, before_gen.wrapping_add(1));
    assert!(weak.upgrade().is_some(), "resource must stay alive while fences are pending");

    // Still busy on present fence -> kept.
    assert!(state.age_retired_at(5, Some(8)).is_empty());
    assert!(weak.upgrade().is_some());

    // Both fences completed -> returned for unlocked drop.
    let dropped = state.age_retired_at(5, Some(9));
    assert_eq!(dropped.len(), 1);
    drop(dropped);
    assert!(weak.upgrade().is_none());
}

#[cfg(test)]
#[test]
fn age_retired_at_reuses_capacity_and_visits_swapped_entries() {
    use std::sync::Arc;

    let mut state: HudlessState<Arc<usize>> = HudlessState::new();
    state.retired.reserve_exact(64);
    let retired_capacity = state.retired.capacity();
    state.retired.push((Arc::new(0), 100, 100));
    state.retired.push((Arc::new(1), 1, 1));
    state.retired.push((Arc::new(2), 100, 100));

    let dropped = state.age_retired_at(1, Some(1));
    assert_eq!(dropped.len(), 1);
    assert_eq!(*dropped[0], 1);
    assert_eq!(state.retired.len(), 2);
    assert_eq!(state.retired.capacity(), retired_capacity);

    let dropped = state.age_retired_at(100, Some(100));
    assert_eq!(dropped.len(), 2);
    assert!(state.retired.is_empty());
    assert_eq!(state.retired.capacity(), retired_capacity);
}

/// The frame without the interface drawn for the present about to be made,
/// once, with its size.
fn take_hudless() -> Option<(ID3D12Resource, [u32; 2])> {
    HUDLESS.lock().unwrap_or_else(|e| e.into_inner()).drawn.take()
}

/// The format of the interface alone (`DXGI_FORMAT`), 0
/// before the first is drawn: `ui_buffer_format` for `slDLSSGSetOptions`.
fn ui_format() -> u32 {
    UI.lock().unwrap_or_else(|e| e.into_inner()).provider_format()
}

/// Presents in a row with the interface tagged before DLSS-G, generating
/// already, is asked to lay it over the generated frames again.
const RECOMPOSE_AFTER: u32 = 8;

/// So many presents in a row whose interface the title drew into its picture,
/// with the picture before it captured: DLSS-G then goes over to those
/// captures, which keep the interface in place better than the finished
/// picture ([`State::needs_stand_in`]), at the price of building anew once.
const CAPTURES_IN_A_ROW: u32 = 600;

/// Whether user interface recomposition is to be on, given the presents in
/// a row the interface was tagged at (`run`, this one counted) and whether
/// it is on: on after [`RECOMPOSE_AFTER`], kept while the run goes on, off
/// at once when it breaks.
fn wants_recomposition(run: u32, on: bool) -> bool {
    run > 0 && (on || run >= RECOMPOSE_AFTER)
}

#[cfg(test)]
#[test]
fn recomposition_waits_for_a_run_of_interfaces_and_stops_at_once() {
    assert!(!wants_recomposition(0, false));
    assert!(!wants_recomposition(0, true));
    assert!(!wants_recomposition(RECOMPOSE_AFTER - 1, false));
    assert!(wants_recomposition(RECOMPOSE_AFTER, false));
    assert!(wants_recomposition(1, true));
}

/// The format of the frames without the interface (`DXGI_FORMAT`), 0 before
/// the first is drawn: `hud_less_buffer_format` for `slDLSSGSetOptions`.
fn hudless_format() -> u32 {
    let held = HUDLESS.lock().unwrap_or_else(|e| e.into_inner());
    if held.ring.is_empty() { 0 } else { held.format as u32 }
}

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// Whether DLSS frame generation goes through Streamline: only with
/// `LARP_FG_BACKEND=streamline` (or `sl`), or when `larp run` picked it for
/// MFG Unlocker ([`prefer`]). Else larp's own NGX path, on Windows and
/// under Wine alike.
pub fn backend_streamline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = asks_streamline(std::env::var_os("LARP_FG_BACKEND").as_deref());
        if on {
            tracing::info!("frame generation: Streamline backend asked for (LARP_FG_BACKEND=streamline)");
        }
        on || PREFERRED.load(Acquire)
    })
}

/// `LARP_FG_BACKEND` names Streamline (`streamline` or `sl`), as
/// [`larp_core::switch::word`] reads it.
fn asks_streamline(value: Option<&std::ffi::OsStr>) -> bool {
    let backends = ["ngx", "streamline", "sl"];
    let backend = larp_core::switch::word_in("LARP_FG_BACKEND", value, &backends);
    matches!(backend, Some("streamline" | "sl"))
}

/// [`prefer`] was called.
static PREFERRED: AtomicBool = AtomicBool::new(false);

/// Picks the Streamline backend without `LARP_FG_BACKEND`: `larp run` does
/// when MFG Unlocker is asked for, the variable is not set and
/// [`find_runtime`] found Streamline (the unlocker lets DLSS frame
/// generation through only after Streamline's start). Call before the host
/// device is made; later it changes nothing.
pub fn prefer() {
    PREFERRED.store(true, Release);
}

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference LoadLibraryExW took.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

// SAFETY: a module handle.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

struct Sl {
    _library: Library,
    init: abi::SlInit,
    is_feature_supported: abi::SlIsFeatureSupported,
    set_tag_for_frame: abi::SlSetTagForFrame,
    get_feature_requirements: abi::SlGetFeatureRequirements,
    get_feature_version: abi::SlGetFeatureVersion,
    upgrade_interface: abi::SlUpgradeInterface,
    set_constants: abi::SlSetConstants,
    get_native_interface: abi::SlGetNativeInterface,
    get_feature_function: abi::SlGetFeatureFunction,
    get_new_frame_token: abi::SlGetNewFrameToken,
    set_d3d_device: abi::SlSetD3DDevice,
}

static SL: OnceLock<Sl> = OnceLock::new();

#[derive(Default)]
struct Functions {
    dlssg_set_options: Option<abi::SlDlssgSetOptions>,
    dlssg_get_state: Option<abi::SlDlssgGetState>,
    reflex_set_options: Option<abi::SlReflexSetOptions>,
    reflex_get_state: Option<abi::SlReflexGetState>,
    reflex_sleep: Option<abi::SlReflexSleep>,
    pcl_set_marker: Option<abi::SlPclSetMarker>,
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
/// slInit said DLSS-G and Reflex are supported on this adapter.
static SUPPORTED: AtomicBool = AtomicBool::new(false);
/// The device was handed over and the functions found.
static FG_READY: AtomicBool = AtomicBool::new(false);
static REFLEX_READY: AtomicBool = AtomicBool::new(false);
/// Our swap chain is Streamline's proxy.
static SWAP_CHAIN_PROXIED: AtomicBool = AtomicBool::new(false);
/// Why Streamline is not in, for the menu's status.
static WHY_NOT: OnceLock<String> = OnceLock::new();
/// The card Streamline's support was checked on ([`default_adapter`]).
static CHECKED_ON: OnceLock<windows::Win32::Foundation::LUID> = OnceLock::new();

struct Proxies {
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
    /// With `LARP_SL_PRESENT_QUEUE`: the queue the swap chain presents on
    /// ([`present_queue`]); `None`: the frames' own queue presents.
    present: Option<PresentQueue>,
}

/// [`Proxies::present`]: a second direct queue of Streamline's device proxy.
struct PresentQueue {
    /// The proxy the swap chain is made on ([`swap_chain_factory`]).
    proxy: ID3D12CommandQueue,
    /// The native queue behind it: the present, its waits and its signal go
    /// there.
    native: ID3D12CommandQueue,
    /// A fence of the host device, signalled on `native` behind each present
    /// ([`signal_present_queue`]): reached, frame generation's work for that
    /// present has run, since Streamline holds the presenting queue until it
    /// has.
    fence: ID3D12Fence,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Proxies {}
// SAFETY: as above.
unsafe impl Sync for Proxies {}

static PROXIES: OnceLock<Proxies> = OnceLock::new();

/// `LARP_SL_PRESENT_QUEUE`: the swap chain presents on a direct queue of its
/// own. On D3D12 Streamline holds the queue that presents until frame
/// generation's work is done (`sl_dlss_g.h`: the mode that holds no queue of
/// the client is Vulkan's alone), so presenting on the frames' own queue
/// holds the next frame's lists behind frame generation. Off unless a switch
/// word turns it on, until the queue of its own has run on Windows NVIDIA
/// (MFG Unlocker included), Windows AMD and Linux; then it is the default and
/// the switch goes, with the single-queue path.
fn own_present_queue() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on("LARP_SL_PRESENT_QUEUE"))
}

/// The swap chain in use was made on the present queue ([`swap_chain_made`]).
/// Apart from [`SWAP_CHAIN_PROXIED`], so that one, and [`live`], are as
/// without the present queue when `LARP_SL_PRESENT_QUEUE` is off.
static OWN_PRESENT_ACTIVE: AtomicBool = AtomicBool::new(false);

/// The present queue, where the swap chain in use presents on it.
fn own_present() -> Option<&'static PresentQueue> {
    // Acquire: pairs with the Release store in `swap_chain_made`, made once
    // the swap chain on that queue is.
    if !OWN_PRESENT_ACTIVE.load(Acquire) {
        return None;
    }
    PROXIES.get()?.present.as_ref()
}

/// The native queue the swap chain presents on, where it is not the host's
/// graphics queue ([`own_present_queue`]); `None` otherwise, and then
/// nothing of the present queue's runs.
pub(crate) fn present_queue() -> Option<&'static ID3D12CommandQueue> {
    own_present().map(|present| &present.native)
}

// What a present gives frame generation (its back buffer, the copies of
// depth and motion vectors) is free again once the present queue's fence
// (`PresentQueue::fence`) reaches the value signalled right behind that
// present. On D3D12 Streamline holds the presenting queue until DLSS-G's
// work for a present has run (`eBlockPresentingClientQueue`, its only D3D12
// mode), so that signal runs after all of it, its reading of the inputs
// included. That is later than DLSS-G's own inputs fence
// (`inputsProcessingCompletionFence`), but it is our own fence, whose
// values name one present each, where a value read from Streamline's may
// still name an earlier present while its present thread runs behind. A
// value is kept only once its signal went to the queue
// ([`signal_present_queue`]), so nothing waits for a value never signalled;
// 0 waits for nothing. With two sets of copies taken in turn, a frame writes
// the set of the present two before it, whose signal was reached a frame
// ago: in practice no wait.

/// The present queue's fence, whether or not the swap chain in use is on
/// that queue: a value taken while it was (a back buffer's, a set of
/// copies', a host list's wait) is still waited for afterwards.
pub(crate) fn present_fence() -> Option<&'static ID3D12Fence> {
    PROXIES.get()?.present.as_ref().map(|present| &present.fence)
}

/// A fence's completed value is all bits set once its device was removed:
/// never a value reached.
pub(crate) fn fence_device_removed(completed: u64) -> bool {
    completed == u64::MAX
}

/// The fence whose completed value is `completed` reached `target`; a
/// removed device's fence reaches nothing ([`fence_device_removed`]).
pub(crate) fn fence_reached(completed: u64, target: u64) -> bool {
    !fence_device_removed(completed) && completed >= target
}

/// For a diagnostic line: where a fence whose completed value is
/// `completed` stands against `target` (`0`: no signal to reach;
/// [`fence_reached`]).
pub(crate) fn fence_progress(completed: u64, target: u64) -> &'static str {
    if fence_device_removed(completed) {
        "device removed"
    } else if target == 0 {
        "none"
    } else if fence_reached(completed, target) {
        "reached"
    } else {
        "not reached"
    }
}

/// Whether the present queue's fence has reached a value (0: nothing to
/// wait for), as of now: one query of the fence, so it can be made before a
/// lock is taken and asked under it. Never waits.
pub(crate) fn present_reached_by_now() -> impl Fn(u64) -> bool {
    // SAFETY: a plain query of a live fence.
    let completed = present_fence().map(|fence| unsafe { fence.GetCompletedValue() });
    move |value| value == 0 || completed.is_some_and(|completed| fence_reached(completed, value))
}

/// The most back buffers of a swap chain Streamline owns (`LARP_SL_BUFFERS`).
const MOST_BUFFERS: u32 = 8;

/// The present queue's signals and what waits for them, as values of its
/// fence (0: none).
struct PresentSync<T> {
    /// The last value signalled.
    signalled: u64,
    /// By back buffer index: the value signalled behind its last present.
    back_buffers: [u64; MOST_BUFFERS as usize],
    /// Objects frame generation may still read, each with its value.
    retired: Vec<(u64, T)>,
    /// Set when a drain timed out or failed without reaching its target:
    /// `(target, completed)` observed when it stopped waiting. While the fence
    /// stays at `completed` on a live device, later drains return immediately
    /// without waiting another [`DRAIN_SLICES`] or keeping another event handle.
    stuck_drain: Option<(u64, u64)>,
}

impl<T> PresentSync<T> {
    const fn new() -> Self {
        PresentSync {
            signalled: 0,
            back_buffers: [0; MOST_BUFFERS as usize],
            retired: Vec::new(),
            stuck_drain: None,
        }
    }

    /// `value` was signalled behind a present to back buffer `back_buffer`.
    fn signalled(&mut self, back_buffer: usize, value: u64) {
        self.signalled = self.signalled.max(value);
        if let Some(buffer) = self.back_buffers.get_mut(back_buffer) {
            *buffer = value;
        }
    }

    /// Takes the retired objects whose value the fence, at `completed`,
    /// reached.
    fn take_reached(&mut self, completed: u64) -> Vec<T> {
        let mut done = Vec::new();
        let mut at = 0;
        while at < self.retired.len() {
            if fence_reached(completed, self.retired[at].0) {
                done.push(self.retired.swap_remove(at).1);
            } else {
                at += 1;
            }
        }
        done
    }

    /// Before waiting for `target` with the fence at `completed` and
    /// `device_removed` queried from the host device:
    /// - `Some(Drained::DeviceRemoved)` if the fence or device reports removal;
    /// - `Some(Drained::Reached)` if the fence reached `target` (clears latch);
    /// - `Some(Drained::TimedOut)` if an earlier drain latched at
    ///   `(target, completed)` with no progress since (skip waiting and handle
    ///   allocation);
    /// - `None` if a bounded wait should run (clears any stale latch because
    ///   `completed` advanced or `target` changed).
    fn drain_preflight(&mut self, target: u64, completed: u64, device_removed: bool) -> Option<Drained> {
        if device_removed || fence_device_removed(completed) {
            return Some(Drained::DeviceRemoved);
        }
        if fence_reached(completed, target) {
            self.stuck_drain = None;
            return Some(Drained::Reached);
        }
        if self.stuck_drain == Some((target, completed)) {
            return Some(Drained::TimedOut);
        }
        self.stuck_drain = None;
        None
    }
}

/// How a bounded wait for frame generation's queue fence ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub(crate) enum Drained {
    Reached,
    TimedOut,
    DeviceRemoved,
    /// The wait could not be set up or failed.
    Failed,
}

/// After a drain to `target` that ended `outcome` with the fence at
/// `completed`: the objects to let go (those due by `target` when reached,
/// none otherwise so they stay alive while they may still be read), plus
/// latching `stuck_drain` on a timeout or wait failure so later frames do not
/// block for another [`DRAIN_SLICES`] or keep another event handle while
/// nothing has changed.
fn after_drain<T>(sync: &mut PresentSync<T>, outcome: Drained, target: u64, completed: u64) -> Vec<T> {
    match outcome {
        Drained::Reached => {
            sync.stuck_drain = None;
            sync.take_reached(target)
        }
        Drained::TimedOut | Drained::Failed => {
            sync.stuck_drain = Some((target, completed));
            Vec::new()
        }
        Drained::DeviceRemoved => Vec::new(),
    }
}

/// The 1 s slices a drain waits at most.
const DRAIN_SLICES: u32 = 30;

/// Lock order: [`STATE`] before this; nothing is taken while it is held,
/// and no wait, signal or present is made under it.
static PRESENT_SYNC: Mutex<PresentSync<Box<dyn Any + Send>>> = Mutex::new(PresentSync::new());

fn present_sync() -> MutexGuard<'static, PresentSync<Box<dyn Any + Send>>> {
    PRESENT_SYNC.lock().unwrap_or_else(|e| e.into_inner())
}

/// Right after the present to back buffer `back_buffer`: the present
/// queue's fence is signalled behind it, and the value comes back (0 where
/// the swap chain does not present on a queue of its own). Only the
/// presenting thread calls this, under the presenter's lock.
pub(crate) fn signal_present_queue(back_buffer: u32) -> windows::core::Result<u64> {
    let Some(present) = own_present() else { return Ok(0) };
    let value = present_sync().signalled + 1;
    // SAFETY: our queue and our fence.
    unsafe { present.native.Signal(&present.fence, value) }?;
    // Kept only now that the signal went to the queue.
    present_sync().signalled(back_buffer as usize, value);
    Ok(value)
}

/// The value the present's copy into back buffer `index` waits for: the
/// one signalled behind that buffer's last present (0: none).
pub(crate) fn back_buffer_release(index: u32) -> u64 {
    present_sync().back_buffers.get(index as usize).copied().unwrap_or(0)
}

/// Lets `object` go once the present queue's fence reaches `value` (frame
/// generation is done with what a present gave it), and then once the
/// host's submissions running at that point have run (`crate::host::retire`).
pub(crate) fn retire_after_present(value: u64, object: Box<dyn Any + Send>) {
    if present_reached_by_now()(value) {
        crate::host::retire(object);
    } else {
        present_sync().retired.push((value, object));
    }
}

/// [`retire_after_present`] for copies tagged at a present before the one
/// being made: behind the last signal.
fn retire_kept(object: Box<dyn Any + Send>) {
    let value = present_sync().signalled;
    retire_after_present(value, object);
}

/// A Win32 event of our own, closed when dropped.
struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: an event handle this owns.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Waits, in 1 s slices up to [`DRAIN_SLICES`], for `fence` to reach
/// `target`; says so when it takes long, and stops when the host device is
/// removed.
fn wait_fence(device: &ID3D12Device, fence: &ID3D12Fence, target: u64, why: &str) -> Drained {
    // SAFETY: a plain query of a live fence.
    let completed = unsafe { fence.GetCompletedValue() };
    if fence_device_removed(completed) {
        tracing::warn!(why, "Streamline: the present queue was not drained: the device was removed");
        return Drained::DeviceRemoved;
    }
    if fence_reached(completed, target) {
        return Drained::Reached;
    }
    // SAFETY: a new unnamed auto-reset event.
    let event = match unsafe { CreateEventW(None, false, false, None) } {
        Ok(handle) => Event(handle),
        Err(e) => {
            tracing::warn!(error = %e, why, "Streamline: the present queue was not drained: no event to wait on");
            return Drained::Failed;
        }
    };
    // SAFETY: a live fence and our event; the event is not closed while the
    // fence may still set it (see below).
    if let Err(e) = unsafe { fence.SetEventOnCompletion(target, event.0) } {
        tracing::warn!(error = %e, why, "Streamline: the present queue was not drained: its fence takes no event");
        return Drained::Failed;
    }
    let started = std::time::Instant::now();
    let outcome = crate::host::wait_card_bounded(
        DRAIN_SLICES,
        |slice| {
            // SAFETY: our event.
            let waited = crate::host::WaitSlice::from_win32(unsafe { WaitForSingleObject(event.0, 1_000) });
            if waited == crate::host::WaitSlice::TimedOut && slice == 4 {
                // SAFETY: a plain query of a live fence.
                let completed = unsafe { fence.GetCompletedValue() };
                tracing::warn!(why, target, completed, "Streamline: the present queue's drain still waits after 5 s");
            }
            waited
        },
        // SAFETY: a plain query.
        || unsafe { device.GetDeviceRemovedReason() }.is_err(),
    );
    let ms = started.elapsed().as_millis() as u64;
    let ended = match outcome {
        crate::host::CardWaitOutcome::Signaled => {
            // SAFETY: a plain query of a live fence.
            let completed = unsafe { fence.GetCompletedValue() };
            // A removed device sets the event with every value reached.
            return if fence_reached(completed, target) { Drained::Reached } else { Drained::DeviceRemoved };
        }
        crate::host::CardWaitOutcome::DeviceRemoved => Drained::DeviceRemoved,
        crate::host::CardWaitOutcome::LongWait => Drained::TimedOut,
        crate::host::CardWaitOutcome::WaitFailed(_) => Drained::Failed,
    };
    tracing::warn!(
        why,
        target,
        ms,
        outcome = ?ended,
        "Streamline: the present queue was not drained; what frame generation may still read is kept"
    );
    // The fence may still set the event: a closed handle could by then
    // name another object, so it stays open.
    std::mem::forget(event);
    ended
}

/// Waits until the present queue has run every present signalled so far,
/// then lets go of what waited for them. Bounded ([`DRAIN_SLICES`] seconds)
/// and hands device removal to [`crate::host::fail`] so a lost device ends
/// with a report rather than spinning silently; `why` names the caller in the
/// log. Latches after a timed-out or failed drain on a live device so later
/// frames return `false` immediately without re-waiting or allocating another
/// event handle until the fence advances or the device is removed.
/// `true` when there is no present queue or it got there; `false` otherwise,
/// keeping every retained object alive.
#[must_use]
pub(crate) fn drain_present_queue(device: &ID3D12Device, why: &str) -> bool {
    let Some(fence) = present_fence() else { return true };
    let target = present_sync().signalled;
    if target == 0 {
        // Nothing was presented on it yet.
        return true;
    }
    // SAFETY: plain queries of the live fence and host device.
    let completed = unsafe { fence.GetCompletedValue() };
    let device_removed = unsafe { device.GetDeviceRemovedReason() }.is_err();
    let outcome = match present_sync().drain_preflight(target, completed, device_removed) {
        Some(Drained::DeviceRemoved) => {
            crate::host::fail(format_args!(
                "host GPU device removed while Streamline's present queue drained {why}"
            ));
        }
        Some(Drained::Reached) => Drained::Reached,
        Some(Drained::TimedOut) => return false,
        Some(Drained::Failed) => unreachable!("drain_preflight never returns Failed"),
        None => wait_fence(device, fence, target, why),
    };
    if outcome == Drained::DeviceRemoved {
        crate::host::fail(format_args!(
            "host GPU device removed while Streamline's present queue drained {why}"
        ));
    }
    // SAFETY: plain query of the live fence; records where it stood after the
    // wait so `stuck_drain` latches against the post-wait progress.
    let after_completed = if outcome == Drained::Reached {
        target
    } else {
        unsafe { fence.GetCompletedValue() }
    };
    if fence_device_removed(after_completed) {
        crate::host::fail(format_args!(
            "host GPU device removed while Streamline's present queue drained {why}"
        ));
    }
    let objects = after_drain(&mut *present_sync(), outcome, target, after_completed);
    for object in objects {
        crate::host::retire(object);
    }
    outcome == Drained::Reached
}

/// After a present behind which the present queue signalled `signalled` (0:
/// not on a queue of its own): the copies it gave frame generation wait for
/// that value ([`crate::dlssfg::finish_streamline_present`]), and what
/// waited for an earlier one is let go.
fn stamp_present(signalled: u64) {
    crate::dlssfg::finish_streamline_present(signalled);
    let Some(fence) = present_fence() else { return };
    // SAFETY: a plain query of a live fence.
    let completed = unsafe { fence.GetCompletedValue() };
    let done = present_sync().take_reached(completed);
    for object in done {
        crate::host::retire(object);
    }
}

/// Frame generation through Streamline can run: device and swap chain are
/// its proxies.
pub(crate) fn live() -> bool {
    FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire)
}

/// The device was handed to Streamline for frame generation (its swap chain
/// is made through it when the presenter is made).
pub(crate) fn ready() -> bool {
    FG_READY.load(Acquire)
}

/// Reflex goes through Streamline ([`crate::reflex`]).
pub(crate) fn reflex_ready() -> bool {
    REFLEX_READY.load(Acquire)
}

/// The back buffers of a swap chain Streamline owns.
pub(crate) fn buffers() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("LARP_SL_BUFFERS").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|n| (2..=MOST_BUFFERS).contains(n)).unwrap_or(4)
    })
}

/// The folder Streamline is loaded from: `LARP_STREAMLINE_DIR`, else the
/// first of the usual places that holds the interposer.
pub fn dir() -> Option<PathBuf> {
    if let Some(v) = larp_core::config::env_path("LARP_STREAMLINE_DIR") {
        return Some(v);
    }
    usual_dirs().into_iter().find(|d| d.join(INTERPOSER).is_file())
}

/// The usual places of Streamline's folder, in the order they are tried.
fn usual_dirs() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        candidates.push(exe_dir.join("streamline"));
        candidates.push(exe_dir.join("dlss"));
    }
    if let Some(dlss) = larp_core::config::env_path("LARP_DLSS_PATH") {
        candidates.push(dlss);
    }
    candidates
}

/// What Streamline loads from its folder for frame generation, besides the
/// interposer: the plugins of the features [`init`] asks for.
const PLUGINS: [&str; 4] = ["sl.common.dll", "sl.dlss_g.dll", "sl.reflex.dll", "sl.pcl.dll"];

/// A file of Streamline's that is not there, and the folders it was looked
/// for in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingFile {
    pub file: &'static str,
    pub searched: Vec<PathBuf>,
}

/// The folder [`dir`] gives if the interposer and every plugin of frame
/// generation are in it, else the first file missing. Nothing is loaded or
/// verified here: [`init`] does both.
pub fn find_runtime() -> Result<PathBuf, MissingFile> {
    let Some(dir) = dir().filter(|d| d.join(INTERPOSER).is_file()) else {
        let searched = match larp_core::config::env_path("LARP_STREAMLINE_DIR") {
            Some(v) => vec![v],
            None => usual_dirs(),
        };
        return Err(MissingFile { file: INTERPOSER, searched });
    };
    match PLUGINS.iter().find(|file| !dir.join(file).is_file()) {
        Some(&file) => Err(MissingFile { file, searched: vec![dir] }),
        None => Ok(dir),
    }
}

/// Loads Streamline and asks for DLSS-G, Reflex and PCL; call once, before
/// the host device is made, and only with [`backend_streamline`] (the
/// caller checks; this checks again). Fails soft: logged, and the plain
/// present stays.
pub(crate) fn init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if !backend_streamline() {
            return;
        }
        match load_and_init() {
            Ok(()) => {}
            Err(why) => {
                tracing::warn!("Streamline frame generation (LARP_FG_BACKEND=streamline): {why}; larp's own present stays");
                let _ = WHY_NOT.set(why);
            }
        }
    });
}

/// The folder `LARP_STREAMLINE_LOG` names, or `None` when it is unset,
/// empty or `0`. Only the `0` compare trims: `cmd` keeps the space of
/// `set LARP_STREAMLINE_LOG=0 && ...` in the value, and that must still
/// switch the log off instead of naming a folder called `0 `. Any other
/// value is the folder as written, surrounding spaces included.
fn log_folder(value: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    value
        .filter(|v| {
            !v.is_empty()
                && larp_core::switch::match_word(&v.to_string_lossy(), &["0"]).is_none()
        })
        .map(PathBuf::from)
}

fn load_and_init() -> Result<(), String> {
    let dir = dir().ok_or_else(|| {
        format!("no {INTERPOSER} found (LARP_STREAMLINE_DIR, <exe>\\streamline, <exe>\\dlss)")
    })?;
    let path = std::path::absolute(dir.join(INTERPOSER)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {INTERPOSER} in {}", dir.display()));
    }
    if std::env::var("LARP_STREAMLINE_VERIFY").is_ok_and(|v| {
        larp_core::switch::match_word(&v, &["0"]).is_some()
    }) {
        tracing::warn!("Streamline: the interposer's signature is not checked (LARP_STREAMLINE_VERIFY=0)");
    } else {
        verify_signature(&path)?;
    }
    let loaded = load(&path)?;
    let _ = SL.set(loaded);
    let sl = SL.get().ok_or("Streamline was loaded twice")?;
    let dlss_dir = crate::dlss::model_folder().map(PathBuf::from).filter(|d| d.is_dir());
    let search_dirs = plugin_search_paths(&dir, dlss_dir.as_deref());
    let wide_dirs: Vec<Vec<u16>> = search_dirs.iter().map(|p| wide(p)).collect();
    let paths: Vec<*const u16> = wide_dirs.iter().map(|w| w.as_ptr()).collect();
    let log_dir = log_folder(std::env::var_os("LARP_STREAMLINE_LOG").as_deref());
    let log_wide = log_dir.as_deref().map(wide);
    let features = [abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL];
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: if log_dir.is_some() { abi::LOG_VERBOSE } else { abi::LOG_DEFAULT },
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: paths.len() as u32,
        path_to_logs_and_data: log_wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No downloads (OTA): only what is in the folder runs.
        flags: abi::DISABLE_CL_STATE_TRACKING
            | abi::DISABLE_DEBUG_TEXT
            | abi::USE_MANUAL_HOOKING
            | abi::USE_DXGI_FACTORY_PROXY
            | abi::USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: ENGINE_VERSION.as_ptr(),
        project_id: PROJECT_ID.as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    // SAFETY: a filled preferences structure; the library copies what it keeps.
    let code = unsafe { (sl.init)(&preferences, abi::SDK_VERSION) };
    if code != 0 {
        return Err(format!("slInit failed: {} ({code})", abi::result_name(code)));
    }
    let adapter = default_adapter();
    let luid = adapter.as_ref().map(|a| a.1);
    if let Some(luid) = luid {
        let _ = CHECKED_ON.set(luid);
    }
    let supported = |feature: u32, name: &str| -> bool {
        let Some(luid) = luid else { return false };
        let info = abi::AdapterInfo {
            base: abi::BaseStructure::new(abi::ADAPTER_INFO, 1),
            device_luid: std::ptr::from_ref(&luid).cast(),
            device_luid_size: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: an adapter description that lives through the call.
        let code = unsafe { (sl.is_feature_supported)(feature, &info) };
        let needs = requirements(sl, feature);
        if code == abi::RESULT_OK {
            tracing::info!(requirements = needs, "Streamline: {name} is supported on this GPU");
            true
        } else {
            tracing::warn!(requirements = needs, "Streamline: {name} is not supported here: {} ({code})", abi::result_name(code));
            false
        }
    };
    let framegen = supported(abi::FEATURE_DLSS_G, "DLSS Frame Generation");
    let reflex = supported(abi::FEATURE_REFLEX, "Reflex");
    tracing::info!(
        library = %path.display(),
        adapter = adapter.as_ref().map_or("?", |a| a.0.as_str()),
        framegen,
        reflex,
        "Streamline loaded (manual hooking, no downloads)"
    );
    if !(framegen && reflex) {
        return Err("DLSS Frame Generation or Reflex is not supported on this adapter (see above)".into());
    }
    SUPPORTED.store(true, Release);
    Ok(())
}

fn requirements(sl: &Sl, feature: u32) -> String {
    // SAFETY: plain data; pointers null, counts zero.
    let mut r: abi::FeatureRequirements = unsafe { std::mem::zeroed() };
    r.base = abi::BaseStructure::new(abi::FEATURE_REQUIREMENTS, 2);
    // SAFETY: a structure to fill.
    if unsafe { (sl.get_feature_requirements)(feature, &mut r) } != 0 {
        return "?".into();
    }
    format!(
        "OS {} (needs {}), driver {} (needs {}){}{}",
        r.os_version_detected,
        r.os_version_required,
        r.driver_version_detected,
        r.driver_version_required,
        if r.flags & abi::REQUIRES_HARDWARE_SCHEDULING != 0 { ", hardware GPU scheduling" } else { "" },
        if r.flags & abi::REQUIRES_VSYNC_OFF != 0 { ", v-sync off" } else { "" },
    )
}

/// The card the host device is made on first (`host::create_host_device`,
/// #852): the first hardware card of DXGI's high-performance order, else
/// DXGI's first card. On a hybrid laptop DXGI's first card is often the
/// integrated GPU, which Streamline was asked about before (#617).
fn default_adapter() -> Option<(String, windows::Win32::Foundation::LUID)> {
    // SAFETY: plain factory and adapter queries.
    unsafe {
        let mut listed = Vec::new();
        if let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) {
            // As in create_host_device: the order ends at the first error.
            while let Ok(adapter) = factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                listed.len() as u32,
                DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            ) {
                listed.push(adapter.GetDesc1().ok());
            }
        }
        let desc = match first_tried(&listed) {
            // A card without a description is tried there too; it has no
            // LUID to check here.
            Some(at) => listed[at]?,
            None => CreateDXGIFactory1::<IDXGIFactory1>()
                .ok()?
                .EnumAdapters1(0)
                .ok()?
                .GetDesc1()
                .ok()?,
        };
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        Some((String::from_utf16_lossy(&desc.Description[..len]), desc.AdapterLuid))
    }
}

/// The place of the first card of `listed` that `create_host_device` tries:
/// not a software adapter (a card without a description is tried too).
fn first_tried(listed: &[Option<DXGI_ADAPTER_DESC1>]) -> Option<usize> {
    listed.iter().position(|desc| {
        desc.is_none_or(|desc| desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0)
    })
}

/// Matches Streamline's per-present `setDynamicMFGParams failed` log line on
/// Wine/dxvk-nvapi, which lacks `NvAPI_D3D_SetReflexSync`.
fn is_wine_rsync_mfg_noise(text: &str) -> bool {
    text.contains("setDynamicMFGParams failed")
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    // (Every plugin in the folder that was not asked for says so.)
    if text.contains("since it is was not requested by the host") {
        return;
    }
    if is_wine_rsync_mfg_noise(text) && crate::host::on_wine() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                target: "streamline",
                "{text} (suppressed on subsequent presents: Wine/dxvk-nvapi lacks NvAPI_D3D_SetReflexSync)"
            );
        });
        return;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    match kind {
        abi::LOG_ERROR | abi::LOG_WARN => {
            // A bound: Streamline repeats itself every frame when unhappy.
            let n = SAID.fetch_add(1, Relaxed);
            if n < 200 || n.is_multiple_of(1000) {
                if kind == abi::LOG_ERROR {
                    tracing::error!(target: "streamline", "{text}");
                } else {
                    tracing::warn!(target: "streamline", "{text}");
                }
            }
        }
        _ => tracing::debug!(target: "streamline", "{text}"),
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Plugin and NGX feature search folders passed to `slInit`: Streamline's own
/// folder always comes first (so Streamline loads its plugins from there),
/// followed by the DLSS model folder (`LARP_DLSS_PATH` / `<exe>\dlss`) when
/// distinct. Streamline's `sl.common` forwards all `paths_to_plugins` entries
/// to `NVSDK_NGX_FeatureCommonInfo::PathListInfo` on `slSetD3DDevice`, so
/// omitting the DLSS folder causes larp's subsequent NGX DLSS Super Resolution
/// init to fail with `0xBAD00004` (`FeatureNotFound`) unless `nvngx_dlss.dll`
/// is duplicated into `<exe>\streamline` (issue #1080).
fn plugin_search_paths(streamline_dir: &Path, dlss_dir: Option<&Path>) -> Vec<PathBuf> {
    let primary = std::path::absolute(streamline_dir).unwrap_or_else(|_| streamline_dir.to_path_buf());
    let mut dirs = vec![primary.clone()];
    if let Some(dlss) = dlss_dir {
        let secondary = std::path::absolute(dlss).unwrap_or_else(|_| dlss.to_path_buf());
        if !same_path(&primary, &secondary) {
            dirs.push(secondary);
        }
    }
    dirs
}

fn same_path(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    let norm = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

/// The interposer is NVIDIA's, by its Authenticode signature.
fn verify_signature(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Security::WinTrust::*;
    let file = wide(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: file.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: filled structures that live through both calls.
    let code = unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: as above; closes the state the first call opened.
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    if code == 0 {
        Ok(())
    } else {
        Err(format!(
            "{} is not validly signed ({:#x}; LARP_STREAMLINE_VERIFY=0 skips the check)",
            path.display(),
            code as u32
        ))
    }
}

fn load(path: &Path) -> Result<Sl, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let file = wide(path);
    // Its own folder and System32 only, never the current folder.
    // SAFETY: a NUL-terminated full path.
    let module =
        unsafe { LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("{INTERPOSER} did not load ({})", std::io::Error::last_os_error()));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{INTERPOSER} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    Ok(Sl {
        init: get!(c"slInit", abi::SlInit),
        is_feature_supported: get!(c"slIsFeatureSupported", abi::SlIsFeatureSupported),
        set_tag_for_frame: get!(c"slSetTagForFrame", abi::SlSetTagForFrame),
        get_feature_requirements: get!(c"slGetFeatureRequirements", abi::SlGetFeatureRequirements),
        get_feature_version: get!(c"slGetFeatureVersion", abi::SlGetFeatureVersion),
        upgrade_interface: get!(c"slUpgradeInterface", abi::SlUpgradeInterface),
        set_constants: get!(c"slSetConstants", abi::SlSetConstants),
        get_native_interface: get!(c"slGetNativeInterface", abi::SlGetNativeInterface),
        get_feature_function: get!(c"slGetFeatureFunction", abi::SlGetFeatureFunction),
        get_new_frame_token: get!(c"slGetNewFrameToken", abi::SlGetNewFrameToken),
        set_d3d_device: get!(c"slSetD3DDevice", abi::SlSetD3DDevice),
        _library: library,
    })
}

fn log_version(sl: &Sl, feature: u32, name: &str) {
    let mut version = abi::FeatureVersion {
        base: abi::BaseStructure::new(abi::FEATURE_VERSION, 1),
        version_sl: abi::Version::default(),
        version_ngx: abi::Version::default(),
    };
    // SAFETY: a structure to fill.
    let code = unsafe { (sl.get_feature_version)(feature, &mut version) };
    if code == 0 {
        tracing::info!(streamline = %version.version_sl, ngx = %version.version_ngx, "Streamline: {name} loaded");
    }
}

/// Why Streamline stays out: the host device was made on another card than
/// its support was checked on (that card could not make the device the
/// layer needs, and `create_host_device` went on to the next one).
fn another_card(
    checked: Option<windows::Win32::Foundation::LUID>,
    made: windows::Win32::Foundation::LUID,
) -> Option<String> {
    let checked = checked?;
    (checked != made)
        .then(|| "the device was made on a different card from the one checked".to_owned())
}

#[cfg(test)]
mod card_tests {
    use super::{another_card, first_tried};
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE};

    fn luid(low: u32) -> LUID {
        LUID {
            LowPart: low,
            HighPart: 0,
        }
    }

    fn card(low: u32, software: bool) -> DXGI_ADAPTER_DESC1 {
        DXGI_ADAPTER_DESC1 {
            AdapterLuid: luid(low),
            Flags: if software {
                DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32
            } else {
                0
            },
            ..Default::default()
        }
    }

    /// #617: checked on the integrated GPU, device made on the dedicated one.
    #[test]
    fn streamline_stays_out_when_the_device_is_on_another_card() {
        assert_eq!(another_card(Some(luid(1)), luid(1)), None);
        assert_eq!(another_card(None, luid(1)), None);
        assert!(
            another_card(Some(luid(2)), luid(1)).is_some_and(|why| why.contains("different card"))
        );
    }

    #[test]
    fn the_first_hardware_card_of_the_order_is_checked() {
        let order = [
            Some(card(9, true)),
            Some(card(1, false)),
            Some(card(2, false)),
        ];
        assert_eq!(first_tried(&order), Some(1));
        // A card without a description is tried, as create_host_device does.
        assert_eq!(first_tried(&[Some(card(9, true)), None]), Some(1));
        assert_eq!(first_tried(&[Some(card(9, true))]), None);
        assert_eq!(first_tried(&[]), None);
    }
}

/// The host device is made: it is handed to Streamline, and the direct
/// queue is made through Streamline's device proxy. The native queue behind
/// that proxy is returned for the host's own submissions (the swap chain is
/// made on the proxy, [`swap_chain_factory`]); `None`: the host makes its
/// queue as before.
pub(crate) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    if !SUPPORTED.load(Acquire) {
        return None;
    }
    // SAFETY: a plain query of the device.
    let made = unsafe { device.GetAdapterLuid() };
    if let Some(why) = another_card(CHECKED_ON.get().copied(), made) {
        SUPPORTED.store(false, Release);
        tracing::warn!("Streamline frame generation: {why}; larp's own present stays");
        let _ = WHY_NOT.set(why);
        return None;
    }
    let sl = SL.get()?;
    // SAFETY: the native device.
    let code = unsafe { (sl.set_d3d_device)(device.as_raw()) };
    if code != 0 {
        tracing::warn!("Streamline: slSetD3DDevice failed: {} ({code}); frame generation through it stays off", abi::result_name(code));
        return None;
    }
    const REFLEX_GET_STATE: &CStr = c"slReflexGetState";
    let function = |feature: u32, name: &CStr| -> Option<*mut c_void> {
        let mut f = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name and an out pointer.
        let code = unsafe { (sl.get_feature_function)(feature, name.as_ptr(), &mut f) };
        if code != 0 || f.is_null() {
            // Only the meter needs GetState. Its absence leaves Reflex and DLSS-G usable.
            if name != REFLEX_GET_STATE {
                tracing::warn!("Streamline: no {} ({}, {code})", name.to_string_lossy(), abi::result_name(code));
            }
            return None;
        }
        Some(f)
    };
    macro_rules! f {
        ($feature:expr, $name:expr, $t:ty) => {
            // SAFETY: the function of that name has the header's signature.
            function($feature, $name).map(|f| unsafe { std::mem::transmute::<*mut c_void, $t>(f) })
        };
    }
    let functions = Functions {
        dlssg_set_options: f!(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions", abi::SlDlssgSetOptions),
        dlssg_get_state: f!(abi::FEATURE_DLSS_G, c"slDLSSGGetState", abi::SlDlssgGetState),
        reflex_set_options: f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions),
        reflex_get_state: f!(abi::FEATURE_REFLEX, REFLEX_GET_STATE, abi::SlReflexGetState),
        reflex_sleep: f!(abi::FEATURE_REFLEX, c"slReflexSleep", abi::SlReflexSleep),
        pcl_set_marker: f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker),
    };
    log_version(sl, abi::FEATURE_DLSS_G, "DLSS Frame Generation");
    log_version(sl, abi::FEATURE_REFLEX, "Reflex");
    let reflex = functions.reflex_set_options.is_some() && functions.reflex_sleep.is_some() && functions.pcl_set_marker.is_some();
    let have = reflex && functions.dlssg_set_options.is_some() && functions.dlssg_get_state.is_some();
    let _ = FUNCTIONS.set(functions);
    REFLEX_READY.store(reflex, Release);
    let queue = if have { proxied_queue(sl, device) } else { None };
    FG_READY.store(queue.is_some(), Release);
    if queue.is_none() {
        tracing::warn!("Streamline: DLSS Frame Generation stays off: the device hand-over did not complete");
    }
    queue
}

fn proxied_queue(sl: &Sl, device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let mut raw = device.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the device.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == device.as_raw() {
        tracing::warn!("Streamline: the device was not upgraded: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the proxy's one reference, now ours.
    let proxy_device = unsafe { ID3D12Device::from_raw(raw) };
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
    // SAFETY: plain queue creation through the proxy.
    let proxy_queue: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(&desc) } {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!(error = %e, "Streamline: no queue from the device proxy");
            return None;
        }
    };
    let native = native_queue(sl, &proxy_queue)?;
    tracing::info!("Streamline: the direct queue was made through the device proxy (frame generation)");
    let present = if own_present_queue() { present_queue_made(sl, &proxy_device, device, &desc) } else { None };
    let _ = PROXIES.set(Proxies { _device: proxy_device, queue: proxy_queue, present });
    Some(native)
}

/// The native queue behind a proxy queue of Streamline's.
fn native_queue(sl: &Sl, proxy: &ID3D12CommandQueue) -> Option<ID3D12CommandQueue> {
    let mut native = std::ptr::null_mut();
    // SAFETY: a proxy queue; the native one comes back with a reference.
    let code = unsafe { (sl.get_native_interface)(proxy.as_raw(), &mut native) };
    if code != 0 || native.is_null() {
        tracing::warn!("Streamline: no native queue behind the proxy: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the reference slGetNativeInterface added.
    Some(unsafe { ID3D12CommandQueue::from_raw(native) })
}

/// [`Proxies::present`]: a second direct queue through `proxy_device`, the
/// native queue behind it and a fence on `device` (the native device). Any
/// of them missing: warned, and the frames' queue presents, as without
/// `LARP_SL_PRESENT_QUEUE`.
fn present_queue_made(
    sl: &Sl,
    proxy_device: &ID3D12Device,
    device: &ID3D12Device,
    desc: &D3D12_COMMAND_QUEUE_DESC,
) -> Option<PresentQueue> {
    const STAYS: &str = "the frames' queue presents (LARP_SL_PRESENT_QUEUE)";
    // SAFETY: plain queue creation through the proxy.
    let proxy: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(desc) } {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!(error = %e, "Streamline: no present queue from the device proxy; {STAYS}");
            return None;
        }
    };
    let Some(native) = native_queue(sl, &proxy) else {
        tracing::warn!("Streamline: no native present queue; {STAYS}");
        return None;
    };
    // SAFETY: plain fence creation on the native device.
    let fence = match unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) } {
        Ok(fence) => fence,
        Err(e) => {
            tracing::warn!(error = %e, "Streamline: no fence for the present queue; {STAYS}");
            return None;
        }
    };
    tracing::info!(
        "Streamline: the swap chain presents on a queue of its own, so frame generation does not hold the frames' queue (LARP_SL_PRESENT_QUEUE)"
    );
    Some(PresentQueue { proxy, native, fence })
}

/// Streamline's proxy of `factory` and its proxy of the queue the swap chain
/// presents on (the present queue's, [`own_present_queue`], else the direct
/// queue's); `None` where frame generation through it is not ready. A swap
/// chain is about to be made: until [`swap_chain_made`] says it is the
/// proxy's, none is.
pub(crate) fn swap_chain_factory(factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    OWN_PRESENT_ACTIVE.store(false, Release);
    if !FG_READY.load(Acquire) {
        return None;
    }
    let sl = SL.get()?;
    let proxies = PROXIES.get()?;
    let queue = proxies.present.as_ref().map_or(&proxies.queue, |present| &present.proxy).clone();
    let mut raw = factory.as_raw();
    // SAFETY: as for the device: a new proxy with its own reference.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!("Streamline: the DXGI factory was not upgraded: {} ({code})", abi::result_name(code));
        FG_READY.store(false, Release);
        return None;
    }
    // SAFETY: the proxy's reference, now ours.
    Some((unsafe { IDXGIFactory2::from_raw(raw) }, queue))
}

pub(crate) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    SWAP_CHAIN_PROXIED.store(proxied, Release);
    // Release: pairs with the Acquire load in `own_present`. Made through
    // `swap_chain_factory`, which hands out the present queue's proxy
    // wherever there is one.
    OWN_PRESENT_ACTIVE.store(proxied && PROXIES.get().is_some_and(|p| p.present.is_some()), Release);
    if proxied {
        tracing::info!(buffers = buffers(), "Streamline: our swap chain is Streamline's proxy; DLSS Frame Generation runs on its presents");
    } else {
        FG_READY.store(false, Release);
        tracing::warn!(
            error = error.map(|e| e.to_string()).unwrap_or_default(),
            "Streamline: the swap chain could not be made through the proxy; made as before, frame generation off"
        );
    }
}

/// The swap chain was let go: nothing presents on the present queue until
/// [`swap_chain_made`] says so of the next one.
pub(crate) fn swap_chain_retired() {
    if ui_idle_trim_on() {
        if let Some(state) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            state.ui_idle_run = 0;
        }
    }
    OWN_PRESENT_ACTIVE.store(false, Release);
    clear_token_cache();
    reclaim_ring_if_idle(&HUDLESS);
    reclaim_ring_if_idle(&UI);
}

// Streamline recycles its ring of tokens, reusing only the most recent
// index on a repeated lookup. Interleaved markers for adjacent frames
// would otherwise advance the ring several times per present.
// The eight cached slots assume Streamline's ring can hold all concurrently
// live indices (a tick ahead, submission and present). TOKENS serializes
// lookup and fetch only. Fewer repeat fetches narrow the window in which a
// shorter ring could recycle a token while a caller is still using it.
const TOKEN_SLOTS: usize = 8;

struct TokenCache {
    slots: [(u32, usize); TOKEN_SLOTS],
    next: usize,
}

impl TokenCache {
    const fn new() -> Self {
        Self { slots: [(0, 0); TOKEN_SLOTS], next: 0 }
    }

    fn clear(&mut self) {
        *self = Self::new();
    }

    fn get_or_fetch(
        &mut self,
        index: u32,
        fetch: impl FnOnce() -> Option<*mut abi::FrameToken>,
    ) -> Option<*mut abi::FrameToken> {
        if let Some(&(_, ptr)) = self.slots.iter().find(|&&(id, ptr)| id == index && ptr != 0) {
            return Some(ptr as *mut abi::FrameToken);
        }
        let token = fetch()?;
        let ptr = token as usize;
        // A recycled pointer now names this index alone.
        if let Some(slot) = self.slots.iter_mut().find(|(_, cached)| *cached == ptr) {
            *slot = (index, ptr);
        } else {
            self.slots[self.next] = (index, ptr);
            self.next = (self.next + 1) % TOKEN_SLOTS;
        }
        Some(token)
    }
}

// Serialize lookup and allocation together. This leaf lock covers only
// Streamline's token bookkeeping, never sleep, markers or GPU work.
static TOKENS: Mutex<TokenCache> = Mutex::new(TokenCache::new());

fn clear_token_cache() {
    TOKENS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn frame_token(sl: &Sl, index: u32) -> Option<*mut abi::FrameToken> {
    TOKENS.lock().unwrap_or_else(|e| e.into_inner()).get_or_fetch(index, || {
        let mut token = std::ptr::null_mut();
        // SAFETY: both the out pointer and the frame index live through the call.
        let code = unsafe { (sl.get_new_frame_token)(&mut token, &index) };
        (code == 0 && !token.is_null()).then_some(token)
    })
}

/// Frame numbers given to Streamline are 32-bit and never 0.
fn index(frame: u64) -> u32 {
    (frame as u32).max(1)
}

// Reflex through Streamline, for `crate::reflex` (same frame numbers, same
// marker kinds: SL's PCL markers are NVAPI's).

// GetState writes lowLatencyAvailable, which PCL markers read via Reflex.
// Sleep and SetOptions also share plugin state, but markers must not wait for Sleep.
// Order: reflex::GIVING (SetOptions and markers) -> REFLEX_STATE_GATE.read()
// -> REFLEX_DIRECT.lock() (SetOptions and Sleep). GetState takes only
// REFLEX_STATE_GATE.try_write() and skips a busy sample.
static REFLEX_STATE_GATE: RwLock<Option<ReflexBuffer>> = RwLock::new(None);
static REFLEX_DIRECT: Mutex<()> = Mutex::new(());

fn with_reflex_direct<R>(call: impl FnOnce() -> R) -> R {
    let _state = REFLEX_STATE_GATE.read().unwrap_or_else(|e| e.into_inner());
    let _direct = REFLEX_DIRECT.lock().unwrap_or_else(|e| e.into_inner());
    call()
}

fn with_pcl_marker<R>(call: impl FnOnce() -> R) -> R {
    let _state = REFLEX_STATE_GATE.read().unwrap_or_else(|e| e.into_inner());
    call()
}

/// `slReflexSetOptions`: 0 off, 1 low latency, 2 with boost. The SL result.
pub(crate) fn reflex_set(mode: u32) -> i32 {
    let Some(set) = FUNCTIONS.get().and_then(|f| f.reflex_set_options) else { return -1 };
    let options = abi::ReflexOptions {
        base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
        mode,
        frame_limit_us: 0,
        use_markers_to_optimize: false,
        virtual_key: 0,
        id_thread: 0,
    };
    with_reflex_direct(|| {
        // SAFETY: initialized options, serialized with Sleep and GetState.
        unsafe { set(&options) }
    })
}

// Keep Send and Sync local to this unchained output buffer. Other SL structures
// may point to a caller's extensions through BaseStructure::next.
struct ReflexBuffer(Box<abi::ReflexState>);

// SAFETY: all next pointers are initialized to null before each synchronous
// query, never followed by us, and the plugin retains no reference.
unsafe impl Send for ReflexBuffer {}

// SAFETY: readers never dereference the extension pointers. Only reports()
// passes the storage to the plugin, with exclusive access for the entire call.
unsafe impl Sync for ReflexBuffer {}

impl ReflexBuffer {
    fn new() -> Self {
        // SAFETY: integers, bools and raw pointers all admit zero. Construct
        // directly on the heap, including in unoptimized builds.
        Self(unsafe { Box::<abi::ReflexState>::new_zeroed().assume_init() })
    }

    fn reports(&mut self, query: impl FnOnce(&mut abi::ReflexState) -> i32) -> Option<Vec<crate::reflex::FrameTiming>> {
        let state = self.0.as_mut();
        state.base = abi::BaseStructure::new(abi::REFLEX_STATE, 2);
        state.low_latency_available = false;
        state.latency_report_available = false;
        state.stats_window_message = 0;
        state.flash_indicator_driver_controlled = false;
        state.frame_report.fill(abi::ReflexReport::default());
        state.frame_report2.fill(abi::ReflexReport2::default());
        if query(state) != abi::RESULT_OK || !state.latency_report_available {
            return None;
        }
        Some(state.frame_report.iter().map(crate::reflex::FrameTiming::from).collect())
    }
}

/// Latest driver reports for the periodic frame meter, if the plugin has them.
pub(crate) fn reflex_latency_reports() -> Option<Vec<crate::reflex::FrameTiming>> {
    let get = FUNCTIONS.get()?.reflex_get_state?;
    try_reflex_reports(|state| {
        // SAFETY: the live plugin gets exclusive, initialized v2 storage.
        unsafe { get(state) }
    })
}

fn try_reflex_reports(query: impl FnOnce(&mut abi::ReflexState) -> i32) -> Option<Vec<crate::reflex::FrameTiming>> {
    let mut buffer = match REFLEX_STATE_GATE.try_write() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => return None,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
    };
    let reports = buffer.get_or_insert_with(ReflexBuffer::new).reports(query);
    drop(buffer);
    reports
}

/// `slReflexSleep` for frame `frame`.
pub(crate) fn reflex_sleep(frame: u64) -> i32 {
    let (Some(sl), Some(sleep)) = (SL.get(), FUNCTIONS.get().and_then(|f| f.reflex_sleep)) else { return -1 };
    let Some(token) = frame_token(sl, index(frame)) else { return -1 };
    with_reflex_direct(|| {
        // SAFETY: a live frame token, serialized with SetOptions and GetState.
        unsafe { sleep(token) }
    })
}

/// `slPCLSetMarker` of `kind` (NVAPI's numbering) for frame `frame`.
pub(crate) fn pcl_marker(frame: u64, kind: u32) -> i32 {
    let (Some(sl), Some(marker)) = (SL.get(), FUNCTIONS.get().and_then(|f| f.pcl_set_marker)) else { return -1 };
    let Some(token) = frame_token(sl, index(frame)) else { return -1 };
    with_pcl_marker(|| {
        // SAFETY: a live frame token, serialized with GetState.
        unsafe { marker(kind, token) }
    })
}

// Frame generation at the present.

#[derive(Default)]
struct State {
    /// Frame generation on, and the frames generated to each it was asked.
    on: bool,
    generated: u32,
    /// The most the card generates natively, as DLSS-G reported (0 not asked yet).
    native_most: u32,
    /// The most the card generates, within DLSS-G and MFG unlocker limits (0 not asked yet).
    most: u32,
    /// True after `slDLSSGSetOptions` stepped down from a rejected higher count.
    stepped_down: bool,
    /// The `hud_less_buffer_format` `slDLSSGSetOptions` was last given.
    hudless_format: u32,
    /// The `ui_buffer_format` and user interface recomposition
    /// `slDLSSGSetOptions` last accepted (`recompose`), whether consecutive UI
    /// tags currently qualify for recomposition (`recompose_eligible`), whether
    /// the provider refused recomposition (then the interface is tagged without
    /// it), and the presents in a row the interface alone was tagged at.
    ui_format: u32,
    recompose: bool,
    recompose_eligible: bool,
    recompose_refused: bool,
    ui_run: u32,
    /// Presents in a row whose interface the title drew into its picture,
    /// captured before it ([`Bare::Copy`]).
    captured_run: u32,
    last_rejected: Option<(bool, u32, bool, i32)>,
    /// Confirmed consecutive presents without a UI output in the Copy route.
    ui_idle_run: u32,
    /// The input copies tagged last: kept until a later present.
    kept: std::collections::VecDeque<Box<dyn std::any::Any + Send>>,
    /// Render, motion-vector and output sizes of the last usable present.
    previous_sizes: Option<[[u32; 2]; 3]>,
    /// When the last present was made.
    last_present: Option<std::time::Instant>,
    /// Presents in a row that [`State::watch`] counted as stalled.
    stalled: u32,
    /// Restarts since a generated frame was last shown.
    restarts: u32,
    /// A stall-recovery restart is pending until `off` (with resources released) is accepted.
    restart_pending: bool,
    /// Consecutive `off` rejections during the current pending restart.
    restart_rejects: u32,
}

/// So many presents in a row without a generated frame, with the game in front
/// and DLSS-G's status 0: the generator has stopped and is restarted.
const STALLED_PRESENTS: u32 = 90;
/// Restarts tried until a generated frame is shown again.
const MOST_RESTARTS: u32 = 3;
/// Consecutive `off` rejections allowed before cancelling a pending restart.
const MOST_RESTART_REJECTS: u32 = 3;
/// After a longer gap between presents the last frame's history is not used.
const HISTORY_GAP: std::time::Duration = std::time::Duration::from_millis(100);

impl State {
    /// The last usable present's sizes, for a present made at `now`: none after
    /// a gap, so that DLSS-G is told to start its history anew.
    fn take_previous(&mut self, now: std::time::Instant) -> Option<[[u32; 2]; 3]> {
        let last = self.last_present.replace(now);
        let late = last.is_some_and(|last| now.saturating_duration_since(last) > HISTORY_GAP);
        self.previous_sizes.take().filter(|_| !late)
    }

    /// One present at which DLSS-G said `status` and `shown` frames. `counts`:
    /// the game is in front (DLSS-G generates nothing behind other windows) and
    /// the count is DLSS-G's own. True when it asks for a restart.
    fn watch(&mut self, status: u32, shown: u32, counts: bool) -> bool {
        if shown > 1 {
            self.restarts = 0;
            self.restart_pending = false;
            self.restart_rejects = 0;
        }
        if shown > 1 || status != 0 || !counts || !self.on || self.restart_pending {
            self.stalled = 0;
            return false;
        }
        self.stalled = self.stalled.saturating_add(1);
        if self.stalled < STALLED_PRESENTS || self.restarts >= MOST_RESTARTS {
            return false;
        }
        self.stalled = 0;
        self.restarts += 1;
        self.restart_pending = true;
        self.restart_rejects = 0;
        true
    }

    /// Updates consecutive UI-tag eligibility independently of the last
    /// provider-accepted `recompose` state. If a disable after a UI gap is
    /// still pending (`self.recompose && !self.recompose_eligible`), eligibility
    /// remains `false` until the provider accepts a safe configuration.
    /// While nothing is generated a first interface is enough: DLSS-G makes
    /// its resources at the switch on in any case, and once then.
    fn note_ui_tag(&mut self, ui_tagged: bool) {
        if !ui_tagged {
            self.ui_run = 0;
            self.recompose_eligible = false;
            return;
        }
        self.ui_run = self.ui_run.saturating_add(1);
        if !self.recompose || self.recompose_eligible {
            self.recompose_eligible = !self.on || wants_recomposition(self.ui_run, self.recompose_eligible);
        }
    }

    /// Notes a present's interface ([`State::note_ui_tag`]), but not of one
    /// without inputs (`tagged`: a menu, a load): nothing is generated at it,
    /// so it says nothing about the frames that are generated from.
    fn note_present(&mut self, tagged: bool, ui_tagged: bool) {
        if tagged {
            self.note_ui_tag(ui_tagged);
        }
    }

    /// The recomposition to ask for. Off, the one accepted last: DLSS-G keeps
    /// its resources while it is off, and they are made for that one.
    fn desired_recompose(&self, on: bool) -> bool {
        if on { !self.recompose_refused && self.recompose_eligible } else { self.recompose }
    }

    /// Whether the present about to be made needs the finished picture and an
    /// empty interface ([`draw_stand_in`]). `apart`: its interface was drawn
    /// alone, nothing is missing. `captured`: the title drew the interface into
    /// its picture and the picture before that was captured. `apart_before`: an
    /// interface was drawn alone earlier, so the next switch on is with
    /// recomposition.
    fn needs_stand_in(&mut self, apart: bool, captured: bool, apart_before: bool) -> bool {
        self.captured_run = if captured { self.captured_run.saturating_add(1) } else { 0 };
        if apart || self.recompose_refused {
            return false;
        }
        if captured {
            return self.recompose && self.captured_run < CAPTURES_IN_A_ROW;
        }
        self.recompose || (!self.on && apart_before)
    }

    fn options_match(
        &self,
        on: bool,
        generated: u32,
        hudless_format: u32,
        ui_format: u32,
        recompose: bool,
    ) -> bool {
        on == self.on
            && generated == self.generated
            && hudless_format == self.hudless_format
            && ui_format == self.ui_format
            && recompose == self.recompose
    }

    /// Records the options accepted by `slDLSSGSetOptions` and reports whether
    /// `recompose` changed from the previous accepted state.
    fn accept_options(
        &mut self,
        on: bool,
        generated: u32,
        hudless_format: u32,
        ui_format: u32,
        recompose: bool,
    ) -> bool {
        let recompose_changed = recompose != self.recompose;
        self.on = on;
        self.generated = generated;
        self.hudless_format = hudless_format;
        self.ui_format = ui_format;
        self.recompose = recompose;
        self.last_rejected = None;
        recompose_changed
    }
}

/// Streamline did what was asked: its warning that memory runs low is no failure.
fn accepted(code: i32) -> bool {
    code == abi::RESULT_OK || code == abi::RESULT_WARN_OUT_OF_VRAM
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The presenter owns the state while tagging and switching. Restore even
/// on unwind so the kept textures still outlive work already submitted.
struct PresentState(State);

impl Drop for PresentState {
    fn drop(&mut self) {
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::mem::take(&mut self.0));
    }
}

static FG_PER: AtomicU32 = AtomicU32::new(1);
static FG_STATUS: AtomicU32 = AtomicU32::new(0);
static TAGGED: AtomicU64 = AtomicU64::new(0);
static UNTAGGED: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
static PRESENTS: AtomicU64 = AtomicU64::new(0);
/// Presents in a row with frame generation on and the game in front at which
/// DLSS-G said it showed no generated frame ([`quiet_step`]).
static QUIET: AtomicU32 = AtomicU32::new(0);
/// The same with another window in front ([`behind_step`]).
static BEHIND: AtomicU32 = AtomicU32::new(0);
/// Of the presents of [`QUIET`], those DLSS-G was told to start its history
/// anew at.
static QUIET_RESETS: AtomicU32 = AtomicU32::new(0);

/// So many presents in a row with frame generation on and no generated frame
/// shown: the generator did not start (about ten seconds of play; DLSS-G
/// shows generated frames from its first presents on).
const QUIET_PRESENTS: u32 = 600;

/// The count of presents in a row without a generated frame after one more
/// at which `shown` frames were shown for the title's one, and whether this
/// present is the one at which it is said ([`QUIET_PRESENTS`], once until a
/// generated frame is shown again). Only presents with the game in front
/// count: behind another window DLSS-G generates nothing, and says that all is
/// well (issue #109: 28 seconds of it were told as a generator that did not
/// start).
fn quiet_step(quiet: u32, shown: u32, in_front: bool) -> (u32, bool) {
    if shown > 1 || !in_front {
        return (0, false);
    }
    let quiet = quiet.saturating_add(1);
    (quiet, quiet == QUIET_PRESENTS)
}

/// The count of presents in a row without a generated frame and with another
/// window in front of the game, and whether it is said at this one.
fn behind_step(behind: u32, shown: u32, in_front: bool) -> (u32, bool) {
    if shown > 1 || in_front {
        return (0, false);
    }
    let behind = behind.saturating_add(1);
    (behind, behind == STALLED_PRESENTS)
}

/// What the bits of DLSS-G's status say (`sl::DLSSGStatus`).
fn status_words(status: u32) -> String {
    const WORDS: [&str; 5] = [
        "the picture is too small",
        "Reflex is not seen",
        "the HDR format is not supported",
        "the frame's constants are not valid",
        "the back buffer's index was not asked for",
    ];
    if status == 0 {
        return "all is well".to_owned();
    }
    let mut said: Vec<&str> = (0..WORDS.len()).filter(|bit| status >> bit & 1 != 0).map(|bit| WORDS[bit]).collect();
    if status >> WORDS.len() != 0 {
        said.push("something this version of Larp has no words for");
    }
    said.join(", ")
}

/// Why no generated frame was shown at `presents` presents in a row with the
/// game in front, as far as it can be told: DLSS-G's `status`, the presents
/// its history was started anew at (`resets`), and whether the frames depend
/// on an unlocker (`unlocker`: a card DLSS-G does not run on by itself, or one
/// loaded).
fn quiet_reason(status: u32, resets: u32, presents: u32, unlocker: bool) -> String {
    if status != 0 {
        format!("DLSS-G says: {}", status_words(status))
    } else if resets > presents / 2 {
        "its history was started anew at most of the frames, so it had no two frames to generate between".to_owned()
    } else if unlocker {
        format!("the generator did not start; {REFUSED_ADVICE}")
    } else {
        "DLSS-G says all is well and generates nothing".to_owned()
    }
}

/// [`quiet_reason`] of the run that goes on.
fn quiet_reason_now() -> String {
    use crate::mfg::Arch;
    let runs_by_itself = matches!(crate::mfg::arch(), Arch::Ada | Arch::Blackwell);
    quiet_reason(
        FG_STATUS.load(Relaxed),
        QUIET_RESETS.load(Relaxed),
        QUIET.load(Relaxed),
        !runs_by_itself || crate::mfg::external_loaded(),
    )
}

/// Frame generation is on through Streamline and the game in front, yet no
/// generated frame has been shown for [`QUIET_PRESENTS`] presents: whatever
/// answers for DLSS-G accepted the options and generates nothing. That is what MFG Unlocker
/// does on RTX 20/30 when its own start fails ("DLSS frame generation could
/// not start on this GPU", #4478): Streamline says supported, the options
/// are taken, and every present shows the title's frame alone. Never said
/// with OptiScaler beside `larp.exe`: the frames are then its generator's,
/// and DLSS-G's count of them is not its account.
fn refused(quiet: u32, optiscaler: bool) -> bool {
    quiet >= QUIET_PRESENTS && !optiscaler
}

/// What to do about [`refused`], for the log and the menu's status.
const REFUSED_ADVICE: &str = "with MFG Unlocker on an RTX 20/30 card add OptiScaler (FGInput=dlssg, FGOutput=xefg), or set the frame generator to FSR and remove the unlocker: docs/frame-generation.md";

/// Where the picture is in a back buffer of `size`: the part `bars` (the
/// window's aspect viewport) covers, or all of it where there are no bars.
fn picture_in(bars: Option<D3D12_VIEWPORT>, size: [u32; 2]) -> abi::Extent {
    bars.map_or(abi::Extent::sized(size), |v| picture_extent(&v))
}

/// The back buffer's pixels a viewport covers (the pixels whose centres
/// are inside it), as Streamline's extent.
fn picture_extent(v: &D3D12_VIEWPORT) -> abi::Extent {
    let edge = |x: f32| (x - 0.5).ceil().max(0.0) as u32;
    let (left, top) = (edge(v.TopLeftX), edge(v.TopLeftY));
    abi::Extent {
        top,
        left,
        width: edge(v.TopLeftX + v.Width).saturating_sub(left),
        height: edge(v.TopLeftY + v.Height).saturating_sub(top),
    }
}

/// Before the present of frame `frame` (its Reflex number) of a picture of
/// `size` (the back buffer's): the frame's constants and tags, and frame
/// generation switched as the layer's setting asks. Call only on a swap
/// chain that is Streamline's ([`live`]).
pub(crate) fn before_present(device: &ID3D12Device, frame: u64, size: [u32; 2]) -> bool {
    let copy_bare = ui_idle_trim_on() && HUDLESS.lock().unwrap_or_else(|e| e.into_inner()).kind == Some(Bare::Copy);
    // Consume pending resources before any early return. A missing Reflex
    // token or disabled Streamline path must not carry a stale tag forward.
    let hudless = std::cell::RefCell::new(take_hudless());
    let ui = std::cell::RefCell::new(take_ui().filter(|_| hudless.borrow().is_some()));
    if !live() {
        return false;
    }
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return false };
    PRESENTS.fetch_add(1, Relaxed);
    // The host's presenter lock serializes all writers, including resize
    // (same presenter -> submitted / present_sync order as prepare_swap_chain_change_for).
    // Keep the last mode visible to status() and leave STATE unlocked across
    // the settle and drain when a restart uses the dedicated present queue.
    let mut state = {
        let mut slot = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = slot.take().unwrap_or_default();
        *slot = Some(State { on: state.on, generated: state.generated, ..State::default() });
        PresentState(state)
    };
    let state = &mut state.0;
    let wanted = crate::dlssfg::asked_count();
    let apply = |state: &mut State, on| {
        switch(functions, state, on, wanted, size, own_present().is_some(), || {
            if !crate::host::try_settle_for_sync() {
                return SettleResult::Busy;
            }
            if drain_present_queue(device, "before releasing DLSS Frame Generation resources") {
                SettleResult::Drained
            } else {
                SettleResult::Failed
            }
        })
    };
    let inputs = crate::dlssfg::for_streamline(wanted != 0 && frame != 0);
    let previous_sizes = state.take_previous(std::time::Instant::now());
    if frame == 0 {
        // Reflex is not active: no frame number, no markers, no generation.
        if wanted != 0 {
            once!(warn, "Streamline: a present without a Reflex frame number (Reflex refused?): frame generation needs Reflex");
        }
        apply(state, false);
        return false;
    }
    let Some(token) = frame_token(sl, index(frame)) else {
        once!(warn, frame, "Streamline: no frame token");
        apply(state, false);
        return false;
    };
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    let sizes = inputs.as_ref().map(|f| [f.render, f.vectors_size, size]);

    let ui_tagged = std::cell::Cell::new(false);
    let copy_null_accepted = std::cell::Cell::new(false);
    let tag = |f: &crate::dlssfg::ForStreamline| {
        let constants = f.constants(previous_sizes != sizes);
        // SAFETY: constants for this frame and viewport.
        let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
        if code != 0 {
            once!(warn, "Streamline: slSetConstants: {} ({code})", abi::result_name(code));
            return false;
        }
        // A run of presents without a generated frame counts its own.
        let resets = if QUIET.load(Relaxed) == 0 { 0 } else { QUIET_RESETS.load(Relaxed) };
        QUIET_RESETS.store(resets + u32::from(constants.reset == abi::TRUE), Relaxed);
        let mut depth = abi::Resource::texture(f.depth.as_raw(), INPUT_STATE);
        let mut vectors = abi::Resource::texture(f.vectors.as_raw(), INPUT_STATE);
        // Where the picture is in the back buffer: all of it, or the middle
        // with bars where the window's aspect differs (`planes::aspect_viewport`).
        // Untold, DLSS-G lays the depth and vectors over the whole buffer, the
        // bars included, so they miss the picture and every edge that moves
        // gets a halo in the generated frames (a 2560x1440 swap chain on a
        // 3440x1440 monitor: each vector 1.34x too wide).
        let picture = picture_in(crate::planes::aspect_viewport(size), size);
        // Drawn as the back buffer is: where the window's size, the picture
        // lies in them where it lies in the back buffer.
        let extent_of = |texture: [u32; 2]| if texture == size { picture } else { abi::Extent::sized(texture) };
        // The frame without the interface (`draw_hudless`).
        let hudless_ref = hudless.borrow();
        let mut bare = hudless_ref.as_ref().map(|(texture, _)| abi::Resource::texture(texture.as_raw(), INPUT_STATE));
        let bare_tag = if let (Some(bare), Some((_, bare_size))) = (bare.as_mut(), hudless_ref.as_ref()) {
            once!(info, size = ?bare_size, "Streamline: the frame without the interface tagged (drawn as the window's picture)");
            abi::ResourceTag::new(bare, abi::BUFFER_HUDLESS_COLOR, abi::VALID_UNTIL_PRESENT, extent_of(*bare_size))
        } else {
            // None drawn for this present: a null tag, so Streamline does
            // not keep an earlier frame's (or a texture since let go).
            abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_HUDLESS_COLOR, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size))
        };
        // The interface alone, the window's size as the frame
        // without it; a null tag when there is none for this present.
        let ui_ref = ui.borrow();
        let mut ui_texture = ui_ref.as_ref().map(|(texture, _)| abi::Resource::texture(texture.as_raw(), INPUT_STATE));
        let ui_tag = if let (Some(texture), Some((_, ui_size))) = (ui_texture.as_mut(), ui_ref.as_ref()) {
            once!(info, size = ?ui_size, "Streamline: the interface alone tagged (UI colour and alpha)");
            abi::ResourceTag::new(texture, abi::BUFFER_UI_COLOR_AND_ALPHA, abi::VALID_UNTIL_PRESENT, extent_of(*ui_size))
        } else {
            abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_UI_COLOR_AND_ALPHA, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size))
        };
        // Always five: on the stack, not allocated each present.
        let tags = [
            abi::ResourceTag::new(&mut depth, abi::BUFFER_DEPTH, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(f.render)),
            abi::ResourceTag::new(&mut vectors, abi::BUFFER_MOTION_VECTORS, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(f.vectors_size)),
            bare_tag,
            ui_tag,
            abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_BACKBUFFER, abi::VALID_UNTIL_PRESENT, picture),
        ];
        // SAFETY: tags of live textures of ours in their state of rest;
        // the lists that wrote them were submitted before this present.
        let code = unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        if code != 0 {
            once!(warn, "Streamline: slSetTagForFrame: {} ({code})", abi::result_name(code));
            return false;
        }
        ui_tagged.set(ui_texture.is_some());
        copy_null_accepted.set(accepted_copy_null_tag(copy_bare, bare.is_some(), ui_texture.is_some(), code));
        once!(
            info,
            render = ?f.render,
            motion_vectors = ?f.vectors_size,
            back_buffer = ?size,
            camera = f.has_camera(),
            near = constants.camera_near,
            far = constants.camera_far,
            fov = constants.camera_fov,
            depth_inverted = constants.depth_inverted,
            jitter = ?constants.jitter_offset,
            mvec_scale = ?constants.mvec_scale,
            picture = ?picture,
            "Streamline: the first frame with depth and motion vectors tagged"
        );
        true
    };
    let clear_tags = || {
        let tags = [
            abi::BUFFER_DEPTH,
            abi::BUFFER_MOTION_VECTORS,
            abi::BUFFER_HUDLESS_COLOR,
            abi::BUFFER_UI_COLOR_AND_ALPHA,
            abi::BUFFER_BACKBUFFER,
        ]
            .map(|kind| abi::ResourceTag::new(std::ptr::null_mut(), kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size)));
        // SAFETY: null tags.
        unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
    };
    present_with_tags(
        state,
        inputs,
        sizes,
        tag,
        clear_tags,
        |mut f| {
            f.keep.set_outputs(
                hudless.borrow_mut().take().map(|(texture, _)| texture),
                ui.borrow_mut().take().map(|(texture, _)| texture),
            );
            f.keep
        },
        |state, on| {
            state.note_present(on, ui_tagged.get());
            apply(state, on);
        },
    );
    ui_idle_tag_eligible(copy_null_accepted.get(), state)
}

/// Only successfully tagged inputs can enable generation for this present.
fn present_with_tags<T>(
    state: &mut State,
    inputs: Option<T>,
    sizes: Option<[[u32; 2]; 3]>,
    tag: impl FnOnce(&T) -> bool,
    clear_tags: impl FnOnce(),
    keep: impl FnOnce(T) -> Box<dyn std::any::Any + Send>,
    switch: impl FnOnce(&mut State, bool),
) {
    let tagged = inputs.as_ref().is_some_and(tag);
    if !tagged && state.on {
        // A menu, load or rejected input invalidates the previous tags.
        clear_tags();
    }
    if tagged { &TAGGED } else { &UNTAGGED }.fetch_add(1, Relaxed);
    if let Some(f) = inputs {
        let keep_limit = kept_limit(buffers());
        // Push before retiring the oldest entry, so include the transient slot.
        let capacity = keep_limit.saturating_add(1);
        if state.kept.capacity() < capacity {
            state.kept.reserve(capacity - state.kept.len());
        }
        state.kept.push_back(keep(f));
        while state.kept.len() > keep_limit {
            if let Some(old) = state.kept.pop_front() {
                // On the present queue, frame generation may still read them.
                retire_kept(old);
            }
        }
    }
    switch(state, tagged);
    if tagged && state.on {
        state.previous_sizes = sizes;
    }
}

/// Keeps enough prior tagged input textures alive to cover the proxy
/// swapchain depth plus two frames in flight.
fn kept_limit(swapchain_buffers: u32) -> usize {
    (swapchain_buffers as usize).saturating_add(2)
}

#[derive(Debug, PartialEq, Eq)]
enum SwitchOutcome {
    Unchanged,
    Accepted {
        on: bool,
        generated: u32,
        code: i32,
        recompose: bool,
        recompose_changed: bool,
        stepped_down: bool,
    },
    Rejected {
        on: bool,
        generated: u32,
        recompose: bool,
        code: i32,
    },
}

fn apply_switch_options(
    state: &mut State,
    on: bool,
    generated: u32,
    format: u32,
    ui_format: u32,
    mut try_set: impl FnMut(bool, u32, bool) -> i32,
) -> SwitchOutcome {
    let desired_recompose = state.desired_recompose(on);
    if state.options_match(on, generated, format, ui_format, desired_recompose) {
        return SwitchOutcome::Unchanged;
    }
    let mut recompose = desired_recompose;
    let mut code = try_set(on, generated, recompose);
    if recompose && !accepted(code) {
        let retry_code = try_set(on, generated, false);
        if accepted(retry_code) {
            tracing::warn!(
                code,
                result = abi::result_name(code),
                "Streamline: DLSS Frame Generation refused user interface recomposition; the interface is tagged without it"
            );
            state.recompose_refused = true;
        }
        recompose = false;
        code = retry_code;
    }
    if accepted(code) {
        let recompose_changed = state.accept_options(on, generated, format, ui_format, recompose);
        return SwitchOutcome::Accepted {
            on,
            generated,
            code,
            recompose,
            recompose_changed,
            stepped_down: false,
        };
    }
    if on && generated > 1 {
        let mut fallbacks = Vec::with_capacity(2);
        let native = state.native_most.clamp(1, 5);
        if generated > native {
            fallbacks.push(native);
        }
        let last = fallbacks.last().copied().unwrap_or(generated);
        if last > 1 {
            fallbacks.push(1);
        }
        for fallback in fallbacks {
            let step_code = try_set(true, fallback, recompose);
            tracing::warn!(
                requested_times = generated + 1,
                fallback_times = fallback + 1,
                code = step_code,
                result = abi::result_name(step_code),
                "Streamline: slDLSSGSetOptions stepped down generated frames"
            );
            if accepted(step_code) {
                let recompose_changed = state.accept_options(true, fallback, format, ui_format, recompose);
                state.most = state.most.min(fallback);
                state.stepped_down = true;
                return SwitchOutcome::Accepted {
                    on: true,
                    generated: fallback,
                    code: step_code,
                    recompose,
                    recompose_changed,
                    stepped_down: true,
                };
            }
        }
    }
    SwitchOutcome::Rejected { on, generated, recompose, code }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettleResult {
    Busy,
    Drained,
    Failed,
}

fn switch(
    functions: &Functions,
    state: &mut State,
    on: bool,
    wanted: u32,
    size: [u32; 2],
    present_queue: bool,
    settle: impl FnOnce() -> SettleResult,
) {
    let Some(set_options) = functions.dlssg_set_options else { return };
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    if wanted == 0 {
        state.restart_pending = false;
        state.restart_rejects = 0;
        state.restarts = 0;
    }
    let orig_on = on;
    // A restart holds `restart_pending` until the `off` (flags = 0) request is
    // accepted (or retries are exhausted); the next present turns it on again.
    let restarting = state.restart_pending && state.on;
    let on = on && wanted != 0 && !restarting;
    if on && state.native_most == 0 {
        crate::mfg::try_unlock_loaded_providers();
        let mut options = abi::DlssgOptions::new(abi::DLSSG_ON);
        options.num_back_buffers = buffers();
        options.color_width = size[0];
        options.color_height = size[1];
        let mut s = abi::DlssgState::default();
        // SAFETY: a structure to fill, options informing the estimate.
        let code = functions.dlssg_get_state.map_or(-1, |get| unsafe { get(&viewport, &mut s, &options) });
        crate::mfg::try_unlock_loaded_providers();
        let native_most = if accepted(code) { s.num_frames_to_generate_max.clamp(1, 5) } else { 1 };
        state.native_most = native_most;
        state.most = crate::mfg::effective_max_generated(native_most).clamp(1, 5);
        tracing::info!(most = state.most, native_most, code, "Streamline: DLSS Frame Generation: most frames generated to each on this card");
    } else if on && state.native_most != 0 && !state.stepped_down {
        let refreshed = crate::mfg::effective_max_generated(state.native_most).clamp(1, 5);
        if refreshed != state.most {
            state.most = refreshed;
        }
    }
    let generated = if on { wanted.min(state.most.max(1)) } else { 0 };
    // The format of the frame without the interface, as drawn now: a change
    // (the first drawn, a new swap chain format) is given to DLSS-G too.
    let format = hudless_format();
    // The interface laid over the generated frames again (`draw_ui`): from
    // the switch on, or once it has been tagged a few presents in a row. A
    // present without one is given a stand-in (`draw_stand_in`), for a change
    // makes DLSS-G build anew; it goes off, before that present, only where
    // there is none to give.
    let ui_format = ui_format();
    let desired_recompose = state.desired_recompose(on);
    if state.options_match(on, generated, format, ui_format, desired_recompose) {
        return;
    }
    let was_on = state.on;
    if on {
        crate::mfg::try_unlock_loaded_providers();
    }
    let drained = if was_on && !on && restarting && present_queue {
        // Earlier presents on the separate queue may still use the resources.
        match settle() {
            SettleResult::Busy => {
                // A submitter can hold submitted while waiting for the
                // GraphicsTurn this present owns. Keep resources and retry.
                if orig_on && wanted != 0 {
                    state.restart_pending = true;
                }
                false
            }
            SettleResult::Drained => true,
            SettleResult::Failed => {
                state.restart_pending = false;
                false
            }
        }
    } else {
        true
    };
    if !drained && orig_on && wanted != 0 {
        // Inputs are still tagged and the present queue did not drain:
        // keep generation running rather than releasing resources in use.
        return;
    }
    let release = restarting && drained;
    let try_set = |enable: bool, gen_count: u32, recompose: bool| -> i32 {
        let mut options = abi::DlssgOptions::new(if enable { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        options.num_frames_to_generate = gen_count.max(1);
        options.flags = if release { 0 } else { abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF };
        options.num_back_buffers = buffers();
        options.color_width = size[0];
        options.color_height = size[1];
        options.hud_less_buffer_format = format;
        options.ui_buffer_format = ui_format;
        options.enable_user_interface_recomposition = abi::boolean(recompose);
        options.on_error_callback = Some(present_error);
        // SAFETY: filled options for viewport 0, on the presenting thread.
        unsafe { set_options(&viewport, &options) }
    };
    match apply_switch_options(state, on, generated, format, ui_format, try_set) {
        SwitchOutcome::Unchanged => {}
        SwitchOutcome::Accepted { on, generated, code, recompose, recompose_changed, stepped_down } => {
            if recompose_changed {
                tracing::info!(recompose, "Streamline: DLSS Frame Generation: the interface laid over the generated frames again");
            }
            if !stepped_down {
                tracing::info!(on, times = if on { generated + 1 } else { 1 }, code, result = abi::result_name(code), "Streamline: DLSS Frame Generation switched");
                if on && !was_on {
                    state.stalled = 0;
                    crate::mfg::try_unlock_loaded_providers();
                }
                if on && !crate::mfg::gate_patched() {
                    crate::mfg::try_unlock_loaded_providers();
                    let unlocked = crate::mfg::effective_max_generated(state.native_most.max(1)).clamp(1, 5);
                    if unlocked > state.most {
                        state.most = unlocked;
                        tracing::info!(most = state.most, "Streamline: DLSS Frame Generation: Ada MFG gate unlocked after provider load");
                    }
                }
                if !on {
                    if restarting {
                        state.restart_pending = false;
                        state.restart_rejects = 0;
                    }
                    FG_PER.store(1, Relaxed);
                    QUIET.store(0, Relaxed);
                }
            }
        }
        SwitchOutcome::Rejected { on, generated, recompose, code } => {
            if restarting {
                state.restart_rejects = state.restart_rejects.saturating_add(1);
                if state.restart_rejects >= MOST_RESTART_REJECTS {
                    state.restart_pending = false;
                    tracing::warn!(
                        rejects = state.restart_rejects,
                        code,
                        result = abi::result_name(code),
                        "Streamline: DLSS Frame Generation restart exhausted after repeated off rejections"
                    );
                }
            }
            let key = (on, generated, recompose, code);
            if state.last_rejected != Some(key) {
                state.last_rejected = Some(key);
                tracing::warn!(
                    on,
                    times = if on { generated + 1 } else { 1 },
                    recompose,
                    code,
                    result = abi::result_name(code),
                    "Streamline: slDLSSGSetOptions rejected; keeping last accepted state pending retry"
                );
            }
        }
    }
}

unsafe extern "C" fn present_error(error: *const i32) {
    // SAFETY: the error for the call.
    let code = unsafe { error.as_ref() }.copied().unwrap_or(0);
    once!(warn, hresult = format_args!("{:#x}", code as u32), "Streamline: DLSS Frame Generation: a present failed");
}

fn extra_generated(num_frames_actually_presented: u32) -> u32 {
    num_frames_actually_presented.saturating_sub(1)
}

fn apply_after_present_state(fg_per: &AtomicU32, presented: Option<u32>) -> u32 {
    let value = presented.map_or(1, |n| n.max(1));
    fg_per.store(value, Relaxed);
    extra_generated(value)
}

fn shown_per_frame_from(is_live: bool, fg_per: &AtomicU32) -> u32 {
    if is_live { fg_per.load(Relaxed).max(1) } else { 1 }
}

fn ui_idle_trim_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::asked("LARP_SL_UI_IDLE_SPARES").unwrap_or(false))
}

fn accepted_copy_null_tag(copy_bare: bool, has_bare: bool, has_ui: bool, code: i32) -> bool {
    copy_bare && has_bare && !has_ui && code == 0
}

fn ui_idle_tag_eligible(copy_null_accepted: bool, state: &State) -> bool {
    copy_null_accepted && state.on && !state.recompose && !state.recompose_eligible
        && state.last_rejected.is_none() && !state.restart_pending
}

fn ui_idle_present_qualifies(tag: bool, presented: bool, signals_ok: bool, hudless_signalled: bool, live: bool) -> bool {
    tag && presented && signals_ok && hudless_signalled && live
}

fn ui_idle_step(run: &mut u32, qualifying: bool) -> bool {
    if !qualifying {
        *run = 0;
        return false;
    }
    *run = run.saturating_add(1);
    // First opportunity at 120 successful presents, then at most every 60.
    if *run >= 120 {
        *run = 60;
        true
    } else {
        false
    }
}

/// After the present, behind which the present queue signalled `signalled`
/// ([`signal_present_queue`], 0: none): what it gave frame generation waits
/// for that value ([`stamp_present`]), and what DLSS-G says it showed is
/// counted.
pub(crate) fn after_present(host: &crate::host::Host, own_present: bool, signalled: u64, presented: bool, ui_idle: bool) {
    let mut signals_ok = !own_present || signalled != 0;
    let mut hudless_signalled = false;
    for (index, (mutex, label)) in [(&HUDLESS, "HUD-less"), (&UI, "UI")].into_iter().enumerate() {
        let fence = {
            let held = mutex.lock().unwrap_or_else(|e| e.into_inner());
            if held.device_removed || (held.pending_slot.is_none() && !held.needs_recovery_signal) {
                None
            } else {
                held.fence.clone()
            }
        };
        let Some(fence) = fence else { continue };
        // SAFETY: plain fence query outside the ring lock.
        let completed = unsafe { fence.GetCompletedValue() };
        let prepared = mutex.lock().unwrap_or_else(|e| e.into_inner()).prepare_signal_state(completed);
        let Some((generation, idx, val)) = prepared else { continue };
        let (present_val, ok) = if own_present && signalled == 0 {
            (QUARANTINED, false)
        } else {
            let res = host.signal_graphics_fence(&fence, val);
            if let Err(ref e) = res {
                tracing::warn!("Streamline: could not signal {label} ring fence ({e})");
            }
            (if own_present { signalled } else { 0 }, res.is_ok())
        };
        mutex
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finish_signal(generation, idx, val, present_val, ok);
        signals_ok &= ok;
        if index == 0 { hudless_signalled = ok; }
    }
    stamp_present(signalled);
    if ui_idle_trim_on() {
        let trim = {
            let mut held = STATE.lock().unwrap_or_else(|e| e.into_inner());
            held.as_mut().is_some_and(|state| {
                ui_idle_step(&mut state.ui_idle_run, ui_idle_present_qualifies(ui_idle, presented, signals_ok, hudless_signalled, live()))
            })
        };
        if trim {
            reclaim_ui_spares();
        }
    }
    if !live() {
        apply_after_present_state(&FG_PER, None);
        return;
    }
    let Some(get_state) = FUNCTIONS.get().and_then(|f| f.dlssg_get_state) else {
        apply_after_present_state(&FG_PER, None);
        return;
    };
    let generated = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|s| s.on).map(|s| s.generated);
    let Some(generated) = generated else {
        apply_after_present_state(&FG_PER, None);
        return;
    };
    let mut state = abi::DlssgState::default();
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    // SAFETY: a structure to fill, no options.
    let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
    if !accepted(code) {
        apply_after_present_state(&FG_PER, None);
        return;
    }
    let shown = state.num_frames_actually_presented;
    let extra = apply_after_present_state(&FG_PER, Some(shown));
    let before = FG_STATUS.swap(state.status, Relaxed);
    if state.status != before {
        tracing::warn!(
            status = format_args!("{:#x}", state.status),
            "Streamline: DLSS Frame Generation status changed: {}",
            status_words(state.status)
        );
    }
    let optiscaler = crate::mfg::optiscaler().is_some();
    // Windows is asked only where nothing was generated by DLSS-G itself.
    let in_front = shown > 1 || optiscaler || crate::overlay::perf::in_front();
    let (quiet, say) = quiet_step(QUIET.load(Relaxed), shown, in_front);
    let (behind, left) = behind_step(BEHIND.load(Relaxed), shown, in_front);
    let silent = QUIET.swap(quiet, Relaxed).max(BEHIND.swap(behind, Relaxed));
    if say && refused(quiet, optiscaler) {
        tracing::warn!(
            presents = quiet,
            times = generated + 1,
            status = format_args!("{:#x}", state.status),
            history_restarts = QUIET_RESETS.load(Relaxed),
            external_unlocker = crate::mfg::external_loaded(),
            "Streamline: DLSS Frame Generation is on and the game is in front, but no generated frame was shown: {}",
            quiet_reason_now()
        );
    }
    if left {
        tracing::info!(
            presents = behind,
            status = format_args!("{:#x}", state.status),
            "Streamline: no generated frame is shown while the game is not the window in front; DLSS Frame Generation goes on once it is"
        );
    }
    SHOWN.fetch_add(u64::from(shown), Relaxed);
    crate::overlay::perf::presented_more(u64::from(extra));
    let counts = shown <= 1 && !optiscaler && in_front;
    if let Some(s) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        if shown > 1 && !optiscaler && (silent >= STALLED_PRESENTS || s.restarts != 0) {
            tracing::info!(presents_without = silent, restarts = s.restarts, shown, "Streamline: generated frames are shown again");
        }
        if s.watch(state.status, shown, counts) {
            tracing::warn!(
                attempt = s.restarts,
                most = MOST_RESTARTS,
                history_restarts = QUIET_RESETS.load(Relaxed),
                "Streamline: no generated frame shown for {STALLED_PRESENTS} presents: DLSS Frame Generation is turned off for one present and on again"
            );
        }
    }
}

/// Switch off frame generation before replacing the back buffers. On failure
/// keep the current swap chain and retry at the next present.
#[must_use]
pub(crate) fn resizing() -> bool {
    // Lock order: the host holds the presenter lock before taking STATE.
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let ready = resizing_with(live(), state.as_mut(), &FG_PER, &QUIET, |options| {
        let set_options = FUNCTIONS.get()?.dlssg_set_options?;
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        // SAFETY: the presenting thread keeps the viewport and options alive for the call.
        Some(unsafe { set_options(&viewport, options) })
    });
    drop(state);
    if ready {
        clear_token_cache();
    }
    ready
}

fn resizing_with(
    live: bool,
    state: Option<&mut State>,
    fg_per: &AtomicU32,
    quiet: &AtomicU32,
    set_options: impl FnOnce(&abi::DlssgOptions) -> Option<i32>,
) -> bool {
    let Some(s) = state.filter(|s| s.on) else { return true };
    if !live {
        once!(warn, "Streamline: frame generation is still on but Streamline is unavailable, retrying the swap chain change at the next present (said once)");
        return false;
    }
    let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
    let Some(code) = set_options(&options) else {
        once!(warn, "Streamline: slDLSSGSetOptions unavailable, retrying the swap chain change at the next present (said once)");
        return false;
    };
    if code != abi::RESULT_OK {
        once!(warn, code, result = abi::result_name(code),
            "Streamline: slDLSSGSetOptions failed to disable frame generation, retrying the swap chain change at the next present (said once)");
        return false;
    }
    s.on = false;
    s.restart_pending = false;
    s.restart_rejects = 0;
    s.generated = 0;
    s.previous_sizes = None;
    fg_per.store(1, Relaxed);
    quiet.store(0, Relaxed);
    true
}

/// Frames shown for each of the title's, as DLSS-G last said (1: none
/// generated).
pub fn shown_per_frame() -> u32 {
    shown_per_frame_from(live(), &FG_PER)
}

/// For the layer's menu: what Streamline does, or why it does not.
pub(crate) fn status() -> Option<String> {
    if !backend_streamline() {
        return None;
    }
    if let Some(why) = WHY_NOT.get() {
        return Some(format!("Streamline: {why}."));
    }
    if !live() {
        return Some("Streamline: not in (see the log).".to_owned());
    }
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut said = match state.as_ref() {
        Some(s) if s.on && refused(QUIET.load(Relaxed), crate::mfg::optiscaler().is_some()) => format!(
            "DLSS-G through Streamline: {}x asked, but no generated frame is shown ({}).",
            s.generated + 1,
            quiet_reason_now()
        ),
        Some(s) if s.on => format!("DLSS-G through Streamline: {}x (shown {}x).", s.generated + 1, FG_PER.load(Relaxed)),
        _ => "DLSS-G through Streamline: off (on at the next frame with the upscaler's inputs).".to_owned(),
    };
    drop(state);
    if let Some(note) = crate::mfg::status_note() {
        said.push(' ');
        said.push_str(&note);
    }
    Some(said)
}

/// A line for the frame-rate report.
#[allow(dead_code)]
pub(crate) fn line(frames: f64) {
    if !live() {
        return;
    }
    let presents = PRESENTS.swap(0, Relaxed);
    if presents == 0 {
        return;
    }
    tracing::debug!(
        "  Streamline frame generation: {presents} presents ({:.2} per title frame), {} tagged, {} without inputs, {} frames shown by DLSS-G, status {:#x}",
        presents as f64 / frames.max(1.0),
        TAGGED.swap(0, Relaxed),
        UNTAGGED.swap(0, Relaxed),
        SHOWN.swap(0, Relaxed),
        FG_STATUS.load(Relaxed),
    );
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn token_cache_fetches_once_per_interleaved_frame_and_evicts_recycled_pointers() {
        let mut cache = TokenCache::new();
        let mut ring = [0u32; 6];
        let mut calls = 0;
        for id in [1, 2, 1, 2, 1, 3, 4, 5, 6, 1, 7, 7, 1] {
            let token = cache.get_or_fetch(id, || {
                let slot = calls % ring.len();
                calls += 1;
                ring[slot] = id;
                Some(std::ptr::addr_of_mut!(ring[slot]).cast())
            });
            let slot = ring.iter().position(|&frame| frame == id).expect("frame still in the ring");
            assert_eq!(token, Some(std::ptr::addr_of_mut!(ring[slot]).cast()));
        }
        // Frame 7 reused frame 1's slot, so only frame 1 needed a second fetch.
        assert_eq!(calls, 8);
    }

    #[test]
    fn token_cache_keeps_eight_frames_and_forgets_them_on_clear() {
        let mut cache = TokenCache::new();
        let mut tokens = [0u8; 9];
        let mut token = |id: u32| Some(std::ptr::addr_of_mut!(tokens[id as usize - 1]).cast());
        assert_eq!(cache.get_or_fetch(1, || None), None);
        for id in 1..=8 {
            assert_eq!(cache.get_or_fetch(id, || token(id)), token(id));
        }
        for id in 1..=8 {
            assert_eq!(cache.get_or_fetch(id, || panic!("miss for frame {id}")), token(id));
        }
        assert_eq!(cache.get_or_fetch(9, || token(9)), token(9));
        assert_eq!(cache.get_or_fetch(1, || None), None);
        assert_eq!(cache.get_or_fetch(2, || None), token(2));
        cache.clear();
        for id in 2..=9 {
            assert_eq!(cache.get_or_fetch(id, || None), None);
        }
        assert_eq!(cache.get_or_fetch(2, || token(1)), token(1));
    }

    /// Exercise consecutive frame tokens with local input slots and a scripted driver.
    pub(crate) fn check_deferred_frame(
        off_error: i32,
        mut change: impl FnMut(bool, &dyn Fn(bool) -> Option<[u32; 2]>) -> bool,
    ) {
        let sizes = Some([[1280, 720], [960, 540], [1920, 1080]]);
        let mut state = State::default();
        let fg_per = AtomicU32::new(3);
        let quiet = AtomicU32::new(7);
        let submitted = Mutex::new(Some([1, 2]));
        let earlier = Mutex::new(None);
        let take = |enabled| crate::dlssfg::take_streamline_frame(enabled, &submitted, &earlier, |ids| {
            *earlier.lock().unwrap() = Some(ids);
            Some(ids)
        });
        let mut pending = vec![(2, [3, 4]), (4, [5, 6])];
        let mut tags = Vec::new();
        let mut enables = Vec::new();
        let mut present = |token, state: &mut State| {
            present_with_tags(state, take(true), sizes, |ids| {
                tags.push((token, *ids));
                true
            }, || panic!("unexpected null tags on token {token}"), |ids| Box::new(ids), |state, on| {
                if on && !state.on {
                    enables.push(token);
                }
                state.on = on;
                state.generated = if on { 2 } else { 0 };
            });
        };
        present(1, &mut state);
        assert!(state.on);
        *submitted.lock().unwrap() = crate::dlssfg::take_pending(&mut pending, 2);
        let released = resizing_with(true, Some(&mut state), &fg_per, &quiet, |options| {
            assert_eq!(options.mode, abi::DLSSG_OFF);
            Some(off_error)
        });
        assert!(!change(released, &take));
        let history_after_skip = *earlier.lock().unwrap();
        assert!(state.on);
        assert_eq!(state.generated, 2);
        assert_eq!(state.previous_sizes, sizes);
        assert_eq!((fg_per.load(Relaxed), quiet.load(Relaxed)), (3, 7));

        let released = resizing_with(true, Some(&mut state), &fg_per, &quiet, |_| Some(abi::RESULT_OK));
        assert!(change(released, &take));
        assert!(!state.on);
        present(3, &mut state); // No new dispatch after the skipped token 2.
        let enabled_without_dispatch = state.on;
        *submitted.lock().unwrap() = crate::dlssfg::take_pending(&mut pending, 4);
        assert!(change(true, &take));
        present(4, &mut state);
        assert_eq!(tags, [(1, [1, 2]), (4, [5, 6])]);
        assert_eq!(enables, [1, 4]);
        assert!(!enabled_without_dispatch);
        assert_eq!(history_after_skip, None);
    }

    #[test]
    fn resizing_without_streamline_defers_only_while_generation_is_on() {
        let sizes = Some([[1280, 720], [960, 540], [1920, 1080]]);
        let mut state = State { on: true, generated: 2, previous_sizes: sizes, ..State::default() };
        let fg_per = AtomicU32::new(3);
        let quiet = AtomicU32::new(7);
        let resize = |state: Option<&mut State>| {
            resizing_with(false, state, &fg_per, &quiet, |_| panic!("Streamline is not live"))
        };
        assert!(resize(None));
        assert!(resize(Some(&mut State::default())));
        assert!(!resize(Some(&mut state)));
        assert!(state.on);
        assert_eq!(state.generated, 2);
        assert_eq!(state.previous_sizes, sizes);
        assert_eq!(fg_per.load(Relaxed), 3);
        assert_eq!(quiet.load(Relaxed), 7);
    }

    #[test]
    fn resizing_retries_until_streamline_releases_the_old_buffers() {
        let sizes = Some([[1280, 720], [960, 540], [1920, 1080]]);
        let mut state = State { on: true, generated: 2, previous_sizes: sizes, ..State::default() };
        let fg_per = AtomicU32::new(3);
        let quiet = AtomicU32::new(7);
        for result in [Some(abi::RESULT_FEATURE_NOT_SUPPORTED), Some(abi::RESULT_WARN_OUT_OF_VRAM), None] {
            let ready = resizing_with(true, Some(&mut state), &fg_per, &quiet, |options| {
                assert_eq!(options.mode, abi::DLSSG_OFF);
                assert_eq!(options.flags & abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF, 0);
                result
            });
            assert!(!ready, "resize allowed after {result:?}");
            assert!(state.on);
            assert_eq!(state.generated, 2);
            assert_eq!(state.previous_sizes, sizes);
            assert_eq!(fg_per.load(Relaxed), 3);
            assert_eq!(quiet.load(Relaxed), 7);
        }
        assert!(resizing_with(true, Some(&mut state), &fg_per, &quiet, |_| Some(abi::RESULT_OK)));
        assert!(!state.on);
        assert_eq!(state.generated, 0);
        assert_eq!(state.previous_sizes, None);
        assert_eq!(fg_per.load(Relaxed), 1);
        assert_eq!(quiet.load(Relaxed), 0);
        assert!(resizing_with(true, Some(&mut state), &fg_per, &quiet, |_| panic!("already off")));
    }

    #[test]
    fn reflex_latency_skips_direct_calls_and_markers_without_delaying_markers() {
        std::thread::scope(|scope| {
            let probe = |also_mark: bool| {
                let (tx, rx) = std::sync::mpsc::channel();
                scope.spawn(move || {
                    if also_mark {
                        assert!(matches!(REFLEX_DIRECT.try_lock(), Err(TryLockError::WouldBlock)));
                    }
                    let mut called = false;
                    let reports = try_reflex_reports(|state| {
                        called = true;
                        state.latency_report_available = true;
                        abi::RESULT_OK
                    });
                    let marker = also_mark.then(|| with_pcl_marker(|| abi::RESULT_OK));
                    let _ = tx.send((called, reports.is_some(), marker));
                });
                // Release the outer gate before joining even if a call blocks.
                rx.recv_timeout(std::time::Duration::from_secs(5))
            };
            let direct = with_reflex_direct(|| probe(true));
            assert_eq!(direct, Ok((false, false, Some(abi::RESULT_OK))), "marker during Sleep");
            let marker = with_pcl_marker(|| probe(false));
            assert_eq!(marker, Ok((false, false, None)), "GetState during a PCL marker");
        });

        let mut reports = try_reflex_reports(|state| {
            state.latency_report_available = true;
            state.frame_report[63].frame_id = 79;
            state.frame_report[63].gpu_render_start_time = 1_000;
            state.frame_report[63].gpu_render_end_time = 2_250;
            abi::RESULT_OK
        }).expect("GetState after all readers release");
        assert_eq!(reports.len(), 64);
        let mut last = 78;
        let line = crate::reflex::latency_line_for_test(&mut reports, &mut last);
        assert_eq!(last, 79);
        assert_eq!(line.as_deref(), Some("frames=1, gpu n=1 avg=1.25 ms max=1.25 ms"));
        assert!(crate::reflex::latency_line_for_test(&mut reports, &mut last).is_none());
    }

    #[test]
    fn reflex_latency_requires_success_and_available_reports_on_each_query() {
        let mut buffer = ReflexBuffer::new();
        let failed = buffer.reports(|state| {
            assert_eq!(state.base.kind, abi::REFLEX_STATE);
            assert_eq!(state.base.version, 2);
            assert!(state.base.next.is_null());
            assert_eq!(state.frame_report[63].base.kind, abi::REFLEX_REPORT);
            assert_eq!(state.frame_report2[63].base.kind, abi::REFLEX_REPORT2);
            state.latency_report_available = true;
            state.frame_report[63].frame_id = 77;
            -1
        });
        assert!(failed.is_none());
        assert!(buffer.reports(|state| {
            assert_eq!(state.frame_report[63].frame_id, 0);
            state.frame_report[0].frame_id = 78;
            abi::RESULT_OK
        }).is_none());
        let reports = buffer.reports(|state| {
            assert_eq!(state.frame_report[0].frame_id, 0);
            state.latency_report_available = true;
            abi::RESULT_OK
        });
        assert!(reports.is_some());
    }

    #[test]
    fn a_barred_picture_is_its_part_of_the_back_buffer() {
        // 2560x1440 shown on 3440x1440: 1905.1 wide, centred.
        let w = 2560.0 * (2560.0 / 1440.0) / (3440.0 / 1440.0);
        let v = D3D12_VIEWPORT { TopLeftX: (2560.0 - w) / 2.0, TopLeftY: 0.0, Width: w, Height: 1440.0, MinDepth: 0.0, MaxDepth: 1.0 };
        let e = picture_extent(&v);
        assert_eq!((e.top, e.height), (0, 1440));
        assert!(e.width == 1905 || e.width == 1906, "{e:?}");
        assert!(e.left.abs_diff(2560 - e.left - e.width) <= 1, "{e:?}");
        // 2560x1440 shown on 1920x1200: 1296 high, 72 rows of bar above and below.
        let v = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 72.0, Width: 2560.0, Height: 1296.0, MinDepth: 0.0, MaxDepth: 1.0 };
        assert_eq!(picture_extent(&v), abi::Extent { top: 72, left: 0, width: 2560, height: 1296 });
        // No bars (a matching aspect, or LARP_STRETCH=1): the whole buffer, not an empty extent.
        assert_eq!(picture_in(None, [2560, 1440]), abi::Extent::sized([2560, 1440]));
        assert_eq!(picture_in(Some(v), [2560, 1440]), picture_extent(&v));
        // A viewport over all of it: the whole buffer too.
        let whole = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 2560.0, Height: 1440.0, MinDepth: 0.0, MaxDepth: 1.0 };
        assert_eq!(picture_extent(&whole), abi::Extent::sized([2560, 1440]));
    }

    #[test]
    fn backend_variable_asks_streamline_only_by_its_names() {
        let asks = |v: &str| asks_streamline(Some(std::ffi::OsStr::new(v)));
        assert!(asks("streamline"));
        assert!(asks("sl"));
        assert!(asks("SL"));
        assert!(asks(" Streamline\r"));
        assert!(!asks_streamline(None), "unset");
        for v in ["ngx", "NGX", "", "streamlin", "1"] {
            assert!(!asks(v), "{v:?}");
        }
    }

    #[test]
    fn streamline_log_zero_is_off_even_with_cmds_trailing_space() {
        let folder = |v: &str| log_folder(Some(std::ffi::OsStr::new(v)));
        assert_eq!(log_folder(None), None, "unset");
        for value in ["", "0", "0 ", " 0", "0\t", " 0\r\n"] {
            assert_eq!(folder(value), None, "{value:?} should switch the log off");
        }
        assert_eq!(folder(r"C:\logs"), Some(PathBuf::from(r"C:\logs")));
        // Only the sentinel compare trims: a folder value is used as written.
        assert_eq!(folder(r"C:\logs "), Some(PathBuf::from(r"C:\logs ")));
        assert_eq!(folder("0logs"), Some(PathBuf::from("0logs")));
    }

    /// #4478: MFG Unlocker's own start failed on an RTX 3070; Streamline
    /// took the options and every present showed the title's frame alone.
    #[test]
    fn a_generator_that_never_shows_a_frame_is_said_once_and_not_with_optiscaler() {
        let mut quiet = 0;
        let mut said = 0;
        for _ in 0..QUIET_PRESENTS * 3 {
            let (next, say) = quiet_step(quiet, 1, true);
            quiet = next;
            said += u32::from(say);
        }
        assert_eq!(said, 1, "said once");
        assert!(refused(quiet, false));
        assert!(!refused(quiet, true), "OptiScaler's frames are not in DLSS-G's count");
        assert!(!refused(QUIET_PRESENTS - 1, false));
        // DLSS-G says 0 before its first present: counted like 1.
        assert_eq!(quiet_step(5, 0, true), (6, false));
        // A generated frame shown starts the count anew, and it is said again later.
        assert_eq!(quiet_step(quiet, 3, true), (0, false));
        assert_eq!(quiet_step(QUIET_PRESENTS - 1, 1, true), (QUIET_PRESENTS, true));
        assert_eq!(quiet_step(u32::MAX, 1, true), (u32::MAX, false));
    }

    /// Issue #109's log: 600 presents without a generated frame, the status 0
    /// and no restart asked for, which only another window in front explains.
    #[test]
    fn a_game_behind_another_window_is_no_generator_that_did_not_start() {
        let mut quiet = 0;
        for _ in 0..QUIET_PRESENTS * 3 {
            let say;
            (quiet, say) = quiet_step(quiet, 1, false);
            assert!(!say);
        }
        assert!(!refused(quiet, false));
        // Back in front, the count starts there.
        assert_eq!(quiet_step(QUIET_PRESENTS - 1, 1, false), (0, false));
    }

    #[test]
    fn another_window_in_front_is_said_once_each_time_it_comes() {
        let said = |behind: &mut u32, presents: u32, shown, in_front| {
            (0..presents)
                .filter(|_| {
                    let say;
                    (*behind, say) = behind_step(*behind, shown, in_front);
                    say
                })
                .count()
        };
        let mut behind = 0;
        assert_eq!(said(&mut behind, STALLED_PRESENTS - 1, 1, false), 0, "a short look elsewhere");
        assert_eq!(said(&mut behind, 1, 1, true), 0);
        assert_eq!(said(&mut behind, STALLED_PRESENTS * 5, 1, false), 1);
        // DLSS-G generates behind it all the same: nothing to say.
        assert_eq!(said(&mut behind, 1, 4, false), 0);
        assert_eq!(behind, 0);
        assert_eq!(said(&mut behind, STALLED_PRESENTS * 5, 1, false), 1);
        assert_eq!(said(&mut behind, STALLED_PRESENTS * 5, 1, true), 0);
    }

    #[test]
    fn dlss_gs_status_is_said_in_words() {
        assert_eq!(status_words(0), "all is well");
        assert_eq!(status_words(1), "the picture is too small");
        assert_eq!(status_words(2), "Reflex is not seen");
        assert_eq!(status_words(4), "the HDR format is not supported");
        assert_eq!(status_words(8), "the frame's constants are not valid");
        assert_eq!(status_words(16), "the back buffer's index was not asked for");
        assert_eq!(status_words(2 | 8), "Reflex is not seen, the frame's constants are not valid");
        assert_eq!(status_words(2 | 32), "Reflex is not seen, something this version of Larp has no words for");
    }

    #[test]
    fn a_silent_generator_is_given_its_reason() {
        let of = |status, resets, unlocker| quiet_reason(status, resets, QUIET_PRESENTS, unlocker);
        // Its own word comes first.
        assert_eq!(of(2, QUIET_PRESENTS, true), "DLSS-G says: Reflex is not seen");
        assert!(of(0, QUIET_PRESENTS / 2 + 1, true).contains("history was started anew"));
        // The advice for the unlocker only where the frames hang on one.
        assert!(of(0, QUIET_PRESENTS / 2, true).contains(REFUSED_ADVICE));
        assert_eq!(of(0, 0, false), "DLSS-G says all is well and generates nothing");
    }

    #[test]
    fn a_stall_asks_for_a_restart_only_in_front_and_three_times_at_most() {
        let mut state = State { on: true, generated: 1, ..State::default() };
        let asked = |state: &mut State, presents: u32, status, shown, counts| {
            (0..presents)
                .filter(|_| {
                    let triggered = state.watch(status, shown, counts);
                    if triggered {
                        state.restart_pending = false;
                    }
                    triggered
                })
                .count()
        };
        // Behind other windows, with OptiScaler, or with a status of its own: no stall.
        assert_eq!(asked(&mut state, STALLED_PRESENTS * 5, 0, 1, false), 0);
        assert_eq!(asked(&mut state, STALLED_PRESENTS * 5, 2, 1, true), 0);
        // The presents must follow one another.
        assert_eq!(asked(&mut state, STALLED_PRESENTS - 1, 0, 1, true), 0);
        assert_eq!(asked(&mut state, 1, 0, 1, false), 0);
        assert_eq!(asked(&mut state, STALLED_PRESENTS - 1, 0, 1, true), 0);
        assert!(!state.restart_pending);
        assert_eq!(asked(&mut state, 1, 0, 1, true), 1);
        // While restart_pending is active, watch does not count another restart.
        state.restart_pending = true;
        assert_eq!((0..STALLED_PRESENTS * 2).filter(|_| state.watch(0, 1, true)).count(), 0);
        state.restart_pending = false;
        assert_eq!(asked(&mut state, STALLED_PRESENTS * 10, 0, 1, true), 2);
        // A generated frame gives the three back.
        assert_eq!(asked(&mut state, 1, 0, 2, false), 0);
        assert_eq!(asked(&mut state, STALLED_PRESENTS * 10, 0, 1, true), 3);
        state.on = false;
        state.restarts = 0;
        assert_eq!(asked(&mut state, STALLED_PRESENTS * 5, 0, 1, true), 0);
    }

    #[test]
    fn a_recovered_generator_cancels_a_pending_restart() {
        let mut state = State {
            on: true,
            restarts: 2,
            restart_pending: true,
            restart_rejects: 2,
            stalled: STALLED_PRESENTS - 1,
            ..State::default()
        };

        assert!(!state.watch(0, 2, true));
        assert_eq!(state.restarts, 0);
        assert!(!state.restart_pending);
        assert_eq!(state.restart_rejects, 0);
        assert_eq!(state.stalled, 0);
    }

    #[test]
    fn a_restart_is_one_present_with_the_resources_released() {
        use std::cell::{Cell, RefCell};
        thread_local! {
            static CALLS: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
            static ANSWER: Cell<i32> = const { Cell::new(abi::RESULT_OK) };
        }
        unsafe extern "C" fn set(_: *const abi::ViewportHandle, options: *const abi::DlssgOptions) -> i32 {
            // SAFETY: `switch` passes filled options.
            let options = unsafe { &*options };
            CALLS.with_borrow_mut(|calls| calls.push((options.mode, options.flags)));
            ANSWER.get()
        }
        const KEEP: u32 = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        let functions = Functions { dlssg_set_options: Some(set), ..Functions::default() };
        let present = |state: &mut State, tagged, wanted, answer| {
            ANSWER.set(answer);
            switch(&functions, state, tagged, wanted, [1920, 1080], false, || {
                panic!("single-queue restarts must not settle")
            });
            CALLS.take()
        };
        let mut state = State { native_most: 1, most: 1, ..State::default() };
        assert_eq!(present(&mut state, true, 1, abi::RESULT_OK), [(abi::DLSSG_ON, KEEP)]);

        // Off at one present, on at the next, then nothing more to say.
        state.restart_pending = true;
        assert_eq!(present(&mut state, true, 1, abi::RESULT_OK), [(abi::DLSSG_OFF, 0)]);
        assert!(!state.on);
        assert!(!state.restart_pending);
        assert_eq!(present(&mut state, true, 1, abi::RESULT_OK), [(abi::DLSSG_ON, KEEP)]);
        assert!(state.on);
        assert!(present(&mut state, true, 1, abi::RESULT_OK).is_empty());

        // Rejected off on the last allowed stall recovery keeps retrying with flags=0
        // until accepted, then re-enables on the next present.
        state.restarts = MOST_RESTARTS;
        assert!(state.watch(0, 1, true) == false);
        state.restart_pending = true;
        state.restart_rejects = 0;
        assert_eq!(present(&mut state, true, 1, -1), [(abi::DLSSG_OFF, 0)]);
        assert!(state.on);
        assert!(state.restart_pending);
        assert_eq!(state.restart_rejects, 1);
        assert_eq!(present(&mut state, true, 1, abi::RESULT_OK), [(abi::DLSSG_OFF, 0)]);
        assert!(!state.on);
        assert!(!state.restart_pending);
        assert_eq!(state.restart_rejects, 0);
        assert_eq!(present(&mut state, true, 1, abi::RESULT_OK), [(abi::DLSSG_ON, KEEP)]);
        assert!(state.on);

        // Repeated off rejections exhaust at MOST_RESTART_REJECTS and stop retrying.
        state.restart_pending = true;
        state.restart_rejects = 0;
        for i in 1..MOST_RESTART_REJECTS {
            assert_eq!(present(&mut state, true, 1, -1), [(abi::DLSSG_OFF, 0)]);
            assert!(state.restart_pending);
            assert_eq!(state.restart_rejects, i);
        }
        assert_eq!(present(&mut state, true, 1, -1), [(abi::DLSSG_OFF, 0)]);
        assert!(!state.restart_pending);
        assert_eq!(state.restart_rejects, MOST_RESTART_REJECTS);
        assert!(present(&mut state, true, 1, -1).is_empty());

        // Intentional shutdown cancels a pending restart and keeps resources.
        state.restart_pending = true;
        state.restart_rejects = 1;
        assert_eq!(present(&mut state, false, 0, abi::RESULT_OK), [(abi::DLSSG_OFF, KEEP)]);
        assert!(!state.restart_pending);
        assert_eq!(state.restart_rejects, 0);
        assert_eq!(state.restarts, 0);

        // A frame without inputs releases them too, and no second off follows.
        assert_eq!(present(&mut state, true, 1, abi::RESULT_OK), [(abi::DLSSG_ON, KEEP)]);
        state.restart_pending = true;
        assert_eq!(present(&mut state, false, 1, abi::RESULT_OK), [(abi::DLSSG_OFF, 0)]);
        assert!(present(&mut state, false, 1, abi::RESULT_OK).is_empty());
        assert_eq!(present(&mut state, true, 1, abi::RESULT_OK), [(abi::DLSSG_ON, KEEP)]);
    }

    #[test]
    fn only_restarts_on_the_present_queue_settle_before_set_options() {
        use std::cell::{Cell, RefCell};
        thread_local! {
            static CALLS: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
        }
        unsafe extern "C" fn set(_: *const abi::ViewportHandle, options: *const abi::DlssgOptions) -> i32 {
            // SAFETY: `switch` passes filled options.
            let options = unsafe { &*options };
            CALLS.with_borrow_mut(|calls| calls.push((options.mode, options.flags)));
            abi::RESULT_OK
        }
        const KEEP: u32 = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        let functions = Functions { dlssg_set_options: Some(set), ..Functions::default() };
        let run = |state: &mut State, tagged, wanted, drained: SettleResult| {
            let settles = Cell::new(0u32);
            switch(&functions, state, tagged, wanted, [1920, 1080], true, || {
                assert!(CALLS.with_borrow(Vec::is_empty), "settle must precede SetOptions");
                settles.set(settles.get() + 1);
                drained
            });
            (settles.get(), CALLS.take())
        };

        let mut state = State { native_most: 1, most: 1, ..State::default() };
        // Losing tags for one present keeps resources without waiting.
        assert_eq!(run(&mut state, true, 1, SettleResult::Failed), (0, vec![(abi::DLSSG_ON, KEEP)]));
        assert_eq!(run(&mut state, false, 1, SettleResult::Failed), (0, vec![(abi::DLSSG_OFF, KEEP)]));
        assert_eq!(run(&mut state, true, 1, SettleResult::Failed), (0, vec![(abi::DLSSG_ON, KEEP)]));

        // A drained restart can release resources.
        state.restart_pending = true;
        assert_eq!(run(&mut state, true, 1, SettleResult::Drained), (1, vec![(abi::DLSSG_OFF, 0)]));
        assert_eq!(run(&mut state, true, 1, SettleResult::Failed), (0, vec![(abi::DLSSG_ON, KEEP)]));

        // Tagged restart with undrained present queue keeps generation on.
        state.restart_pending = true;
        assert_eq!(run(&mut state, true, 1, SettleResult::Failed), (1, vec![]));
        assert!(state.on);
        assert!(!state.restart_pending);

        // Untagged restart with undrained present queue turns off while retaining resources.
        state.restart_pending = true;
        assert_eq!(run(&mut state, false, 1, SettleResult::Failed), (1, vec![(abi::DLSSG_OFF, KEEP)]));
        assert!(!state.on);

        // Turning the setting off retains resources without waiting.
        state.on = true;
        state.generated = 1;
        state.restarts = MOST_RESTARTS;
        state.restart_pending = false;
        assert_eq!(run(&mut state, true, 0, SettleResult::Failed), (0, vec![(abi::DLSSG_OFF, KEEP)]));
        assert!(!state.on);
        assert_eq!(state.restarts, 0);
    }

    #[test]
    fn busy_submission_lock_keeps_restart_pending_without_releasing_resources() {
        use std::cell::RefCell;
        thread_local! {
            static CALLS: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
        }
        unsafe extern "C" fn set(_: *const abi::ViewportHandle, options: *const abi::DlssgOptions) -> i32 {
            // SAFETY: switch passes filled options.
            let options = unsafe { &*options };
            CALLS.with_borrow_mut(|calls| calls.push((options.mode, options.flags)));
            abi::RESULT_OK
        }
        let functions = Functions { dlssg_set_options: Some(set), ..Functions::default() };
        let mut state = State {
            on: true,
            generated: 1,
            native_most: 1,
            most: 1,
            restart_pending: true,
            ..State::default()
        };

        switch(&functions, &mut state, true, 1, [1920, 1080], true, || SettleResult::Busy);

        assert!(state.on);
        assert!(state.restart_pending);
        assert!(CALLS.with_borrow(Vec::is_empty));
    }

    #[test]
    fn history_starts_anew_after_a_gap() {
        let sizes = Some([[1280, 720], [960, 540], [1920, 1080]]);
        let start = std::time::Instant::now();
        let mut state = State { previous_sizes: sizes, ..State::default() };
        assert_eq!(state.take_previous(start), sizes);
        assert_eq!(state.take_previous(start), None, "taken");
        state.previous_sizes = sizes;
        assert_eq!(state.take_previous(start + HISTORY_GAP), sizes);
        state.previous_sizes = sizes;
        assert_eq!(state.take_previous(start + HISTORY_GAP * 3), None);
    }

    #[test]
    fn plugin_search_paths_includes_distinct_dlss_folder_second() {
        let sl = Path::new(r"C:\Larp\bin\streamline");
        let dlss = Path::new(r"C:\Larp\bin\dlss");
        let paths = plugin_search_paths(sl, Some(dlss));
        assert_eq!(paths.len(), 2);
        assert!(same_path(&paths[0], sl));
        assert!(same_path(&paths[1], dlss));
    }

    #[test]
    fn plugin_search_paths_deduplicates_same_folder_and_omits_none() {
        let sl = Path::new(r"C:\Larp\bin\streamline");
        let sl_variant = Path::new(r"c:/larp/bin/streamline/");
        assert_eq!(plugin_search_paths(sl, Some(sl_variant)).len(), 1);
        assert_eq!(plugin_search_paths(sl, None).len(), 1);
    }

    #[test]
    fn extra_generated_counts_only_frames_beyond_title_present() {
        assert_eq!(extra_generated(0), 0);
        assert_eq!(extra_generated(1), 0);
        assert_eq!(extra_generated(2), 1);
        assert_eq!(extra_generated(3), 2);
        assert_eq!(extra_generated(4), 3);
        assert_eq!(shown_per_frame(), 1);
    }

    #[test]
    fn shown_per_frame_resets_after_failed_after_present_query() {
        let fg_per = AtomicU32::new(1);
        assert_eq!(shown_per_frame_from(true, &fg_per), 1);

        assert_eq!(apply_after_present_state(&fg_per, Some(3)), 2);
        assert_eq!(fg_per.load(Relaxed), 3);
        assert_eq!(shown_per_frame_from(true, &fg_per), 3);
        assert_eq!(shown_per_frame_from(false, &fg_per), 1);

        assert_eq!(apply_after_present_state(&fg_per, None), 0);
        assert_eq!(fg_per.load(Relaxed), 1);
        assert_eq!(shown_per_frame_from(true, &fg_per), 1);
    }

    #[test]
    fn kept_limit_scales_with_swapchain_buffers_and_saturates() {
        assert_eq!(kept_limit(0), 2);
        assert_eq!(kept_limit(2), 4);
        assert_eq!(kept_limit(4), 6);
        assert_eq!(kept_limit(u32::MAX), (u32::MAX as usize).saturating_add(2));
    }

    #[test]
    fn suppresses_only_wine_rsync_dynamic_mfg_noise() {
        assert!(is_wine_rsync_mfg_noise(
            "[20-14-47][streamline][error][tid:612][3s:687ms:391us]rsync.cpp:660[setDynamicMFGParams] RSYNC: setDynamicMFGParams failed with status 1"
        ));
        assert!(!is_wine_rsync_mfg_noise(
            "generic.cpp:1408[setReflexSyncFG] NvAPI_D3D_SetReflexSync(...) failed error -3"
        ));
        assert!(!is_wine_rsync_mfg_noise(
            "sl.dlss_g: DLSS Frame Generation present failed"
        ));
    }

    #[test]
    fn quarantined_retired_outputs_release_after_recovery_on_resize_and_format_change() {
        use std::sync::Arc;
        let mut hudless: HudlessState<Arc<u32>> = HudlessState::new();
        let mut ui: HudlessState<Arc<u32>> = HudlessState::new();

        for (ring_idx, state) in [&mut hudless, &mut ui].into_iter().enumerate() {
            let mut weak_retired = Vec::new();
            for cycle in 0..4u32 {
                let tex = Arc::new(cycle + (ring_idx as u32) * 100);
                weak_retired.push(Arc::downgrade(&tex));
                state.ring.push(RingSlot { texture: tex, busy_until: 0, present_busy_until: 0 });
                let _ = state.claim_slot(0);
                let (ring_gen, idx, val) = state.prepare_signal_state(0).expect("pending");
                state.finish_signal(ring_gen, idx, val, 0, false);
                assert_eq!(state.ring[0].busy_until, QUARANTINED);

                // Simulate resize (both rings) or format-only change (HUD-less): drain old ring into retired.
                let old: Vec<_> = state
                    .ring
                    .drain(..)
                    .map(|s| (s.texture, s.busy_until, s.present_busy_until))
                    .collect();
                state.retired.extend(old);
                state.pending_slot = None;
            }
            // Recovery signal succeeds: quarantined retired outputs must receive recovery fence `val`.
            let (ring_gen, idx, val) = state.prepare_signal_state(0).expect("recovery");
            assert_eq!(idx, None);
            state.finish_signal(ring_gen, idx, val, 0, true);
            assert!(state.retired.iter().all(|&(_, busy, _)| busy == val));

            // Before `val` completes, retired outputs remain alive; once `val` completes, all release.
            assert!(state.age_retired_at(val - 1, None).is_empty());
            assert!(weak_retired.iter().all(|w| w.upgrade().is_some()));
            let dropped = state.age_retired_at(val, None);
            assert_eq!(dropped.len(), 4);
            drop(dropped);
            assert!(weak_retired.iter().all(|w| w.upgrade().is_none()));
        }
    }

    /// A removed device's fence reads all bits set: that is no value reached,
    /// or a wait for it would let go of what the card may still read.
    #[test]
    fn a_removed_devices_fence_reaches_nothing() {
        assert!(fence_device_removed(u64::MAX));
        assert!(!fence_device_removed(u64::MAX - 1));
        for target in [0, 1, 7, u64::MAX - 1, u64::MAX] {
            assert!(!fence_reached(u64::MAX, target), "target {target}");
        }
        // Positive controls: a live fence reaches what it passed.
        assert!(fence_reached(7, 7));
        assert!(fence_reached(8, 7));
        assert!(!fence_reached(6, 7));
        assert!(fence_reached(u64::MAX - 1, u64::MAX - 1));
        assert!(fence_reached(0, 0));
    }

    /// A removed device's fence is named as such, never "reached", whatever
    /// the target; a target of 0 means no signal was queued; a live fence is
    /// reached at or past a positive target.
    #[test]
    fn fence_progress_tells_removed_reached_and_behind_apart() {
        for target in [0, 7, u64::MAX] {
            assert_eq!(fence_progress(u64::MAX, target), "device removed", "target {target}");
        }
        assert_eq!(fence_progress(0, 0), "none");
        assert_eq!(fence_progress(7, 0), "none");
        assert_eq!(fence_progress(7, 7), "reached");
        assert_eq!(fence_progress(8, 7), "reached");
        assert_eq!(fence_progress(6, 7), "not reached");
        assert_eq!(fence_progress(u64::MAX - 1, u64::MAX), "not reached");
    }

    #[test]
    fn retired_objects_go_once_the_fence_passes_their_present() {
        let mut sync: PresentSync<&str> = PresentSync::new();
        sync.signalled(0, 1);
        sync.signalled(1, 2);
        assert_eq!((sync.signalled, sync.back_buffers[0], sync.back_buffers[1], sync.back_buffers[2]), (2, 1, 2, 0));
        sync.retired.push((2, "second present's copies"));
        sync.retired.push((1, "first present's copies"));
        assert!(sync.take_reached(0).is_empty(), "nothing reached yet");
        assert_eq!(sync.take_reached(1), vec!["first present's copies"]);
        assert!(sync.take_reached(u64::MAX).is_empty(), "a removed device reaches nothing");
        assert_eq!(sync.take_reached(2), vec!["second present's copies"]);
        assert!(sync.retired.is_empty());
        // A back buffer index past the most is not tracked (and no panic).
        sync.signalled(MOST_BUFFERS as usize, 3);
        assert_eq!(sync.signalled, 3);
    }

    #[test]
    fn a_drain_that_did_not_reach_everything_lets_nothing_go() {
        for outcome in [Drained::TimedOut, Drained::DeviceRemoved, Drained::Failed] {
            let mut sync: PresentSync<&str> = PresentSync::new();
            sync.signalled(2, 1);
            sync.retired.push((1, "due"));
            assert!(after_drain(&mut sync, outcome, 1, 0).is_empty(), "{outcome:?}");
            assert_eq!(sync.retired.len(), 1, "{outcome:?}: kept");
        }
        // Positive control: a drain that reached its target lets go of what
        // was due by then, and only that.
        let mut sync: PresentSync<&str> = PresentSync::new();
        sync.signalled(2, 1);
        sync.retired.push((1, "due"));
        sync.retired.push((2, "signalled after the drain began"));
        assert_eq!(after_drain(&mut sync, Drained::Reached, 1, 1), vec!["due"]);
        assert_eq!(sync.retired.len(), 1);
    }

    /// A timed-out or failed drain latches at `(target, completed)` so later
    /// frames return immediately without waiting another 30 s or keeping
    /// another event handle until the fence advances, reaches target, or the
    /// device is removed.
    #[test]
    fn a_stuck_drain_latches_until_the_fence_or_device_state_changes() {
        let mut sync: PresentSync<&str> = PresentSync::new();
        sync.signalled(0, 5);
        sync.retired.push((5, "in flight"));

        // First call needs a real wait.
        assert_eq!(sync.drain_preflight(5, 3, false), None);
        // Timeout at completed=3 latches and keeps retained objects.
        assert!(after_drain(&mut sync, Drained::TimedOut, 5, 3).is_empty());
        assert_eq!(sync.retired.len(), 1);

        // Unchanged fence on a live device returns TimedOut immediately (no re-wait).
        assert_eq!(sync.drain_preflight(5, 3, false), Some(Drained::TimedOut));
        assert_eq!(sync.retired.len(), 1);

        // Device removal still takes precedence even while latched.
        assert_eq!(sync.drain_preflight(5, 3, true), Some(Drained::DeviceRemoved));
        assert_eq!(sync.drain_preflight(5, u64::MAX, false), Some(Drained::DeviceRemoved));

        // Fence progress clears the latch so the wait can retry cleanly.
        assert_eq!(sync.drain_preflight(5, 4, false), None);
        assert_eq!(sync.stuck_drain, None);

        // Re-latch on a WaitFailed and verify reaching target clears it and releases objects.
        assert!(after_drain(&mut sync, Drained::Failed, 5, 4).is_empty());
        assert_eq!(sync.drain_preflight(5, 4, false), Some(Drained::TimedOut));
        assert_eq!(sync.drain_preflight(5, 5, false), Some(Drained::Reached));
        assert_eq!(after_drain(&mut sync, Drained::Reached, 5, 5), vec!["in flight"]);
        assert!(sync.retired.is_empty());
        assert_eq!(sync.stuck_drain, None);
    }

    #[test]
    fn rejected_recompose_disable_retries_and_enforces_warmup() {
        // Generating already, with nothing accepted about the interface yet.
        let mut state = State { on: true, ..State::default() };
        let mut calls = Vec::new();
        let step = |state: &mut State, calls: &mut Vec<(bool, u32, bool)>, tagged: bool, reply: i32| {
            state.note_ui_tag(tagged);
            apply_switch_options(state, true, 1, 28, 28, |on, gen_count, recompose| {
                calls.push((on, gen_count, recompose));
                reply
            })
        };

        // Frame 1: the options are taken with recompose=false; frames 2..7 are Unchanged.
        let out1 = step(&mut state, &mut calls, true, abi::RESULT_OK);
        assert_eq!(
            out1,
            SwitchOutcome::Accepted {
                on: true,
                generated: 1,
                code: abi::RESULT_OK,
                recompose: false,
                recompose_changed: false,
                stepped_down: false,
            }
        );
        for _ in 2..RECOMPOSE_AFTER {
            assert_eq!(step(&mut state, &mut calls, true, abi::RESULT_OK), SwitchOutcome::Unchanged);
        }
        assert_eq!(calls.len(), 1);
        assert!(!state.recompose);
        assert!(!state.recompose_eligible);

        // Frame 8: recomposition turns on.
        let out8 = step(&mut state, &mut calls, true, abi::RESULT_OK);
        assert_eq!(
            out8,
            SwitchOutcome::Accepted {
                on: true,
                generated: 1,
                code: abi::RESULT_OK,
                recompose: true,
                recompose_changed: true,
                stepped_down: false,
            }
        );
        assert!(state.recompose);
        assert!(state.recompose_eligible);

        // Null UI tag with rejected disable: eligibility invalidates immediately,
        // accepted state stays true, and outcome is Rejected (no success reported).
        let gap = step(&mut state, &mut calls, false, -1);
        assert_eq!(
            gap,
            SwitchOutcome::Rejected {
                on: true,
                generated: 1,
                recompose: false,
                code: -1,
            }
        );
        assert_eq!(state.ui_run, 0);
        assert!(!state.recompose_eligible);
        assert!(state.recompose);

        // Tagged frame 1 after gap: must retry recompose=false and accept it.
        let post1 = step(&mut state, &mut calls, true, abi::RESULT_OK);
        assert_eq!(
            post1,
            SwitchOutcome::Accepted {
                on: true,
                generated: 1,
                code: abi::RESULT_OK,
                recompose: false,
                recompose_changed: true,
                stepped_down: false,
            }
        );
        assert!(!state.recompose);
        assert!(!state.recompose_eligible);

        // Tagged frames 2..7: no early re-enable and no redundant options calls.
        let before_warmup = calls.len();
        for _ in 2..RECOMPOSE_AFTER {
            assert_eq!(step(&mut state, &mut calls, true, abi::RESULT_OK), SwitchOutcome::Unchanged);
            assert!(!state.recompose);
        }
        assert_eq!(calls.len(), before_warmup);

        // Tagged frame 8: full warmup completed, recomposition re-enables cleanly.
        let post8 = step(&mut state, &mut calls, true, abi::RESULT_OK);
        assert_eq!(
            post8,
            SwitchOutcome::Accepted {
                on: true,
                generated: 1,
                code: abi::RESULT_OK,
                recompose: true,
                recompose_changed: true,
                stepped_down: false,
            }
        );
        assert!(state.recompose);
        assert!(state.recompose_eligible);
    }

    #[test]
    fn persistent_rejected_disable_never_skips_retry_at_warmup_boundary() {
        let mut state = State::default();
        for _ in 0..RECOMPOSE_AFTER {
            state.note_ui_tag(true);
            let _ = apply_switch_options(&mut state, true, 1, 28, 28, |_, _, _| abi::RESULT_OK);
        }
        assert!(state.recompose);
        assert!(state.recompose_eligible);

        // Null UI tag rejected.
        state.note_ui_tag(false);
        assert!(matches!(
            apply_switch_options(&mut state, true, 1, 28, 28, |_, _, _| -1),
            SwitchOutcome::Rejected { recompose: false, .. }
        ));

        // Tagged frames 1..7 all rejected on disable: must keep retrying false.
        for _ in 1..RECOMPOSE_AFTER {
            state.note_ui_tag(true);
            let out = apply_switch_options(&mut state, true, 1, 28, 28, |_, _, recompose| {
                assert!(!recompose);
                -1
            });
            assert_eq!(
                out,
                SwitchOutcome::Rejected {
                    on: true,
                    generated: 1,
                    recompose: false,
                    code: -1,
                }
            );
            assert!(state.recompose);
            assert!(!state.recompose_eligible);
        }

        // Tagged frame 8: still must retry recompose=false (NOT Unchanged!) until accepted.
        state.note_ui_tag(true);
        let out8 = apply_switch_options(&mut state, true, 1, 28, 28, |_, _, recompose| {
            assert!(!recompose, "must disable recomposition before re-enabling");
            abi::RESULT_OK
        });
        assert_eq!(
            out8,
            SwitchOutcome::Accepted {
                on: true,
                generated: 1,
                code: abi::RESULT_OK,
                recompose: false,
                recompose_changed: true,
                stepped_down: false,
            }
        );
        assert!(!state.recompose);
        assert!(!state.recompose_eligible);
    }

    #[test]
    fn options_match_short_circuits_steady_state_before_provider_unlock() {
        let mut state = State::default();
        for _ in 0..RECOMPOSE_AFTER {
            state.note_ui_tag(true);
            let _ = apply_switch_options(&mut state, true, 1, 28, 28, |_, _, _| abi::RESULT_OK);
        }
        let desired = state.desired_recompose(true);
        assert!(desired);
        assert!(state.options_match(true, 1, 28, 28, desired));
        assert!(!state.options_match(true, 2, 28, 28, desired));
        assert!(!state.options_match(true, 1, 24, 28, desired));
        assert!(!state.options_match(true, 1, 28, 0, desired));
        assert!(!state.options_match(false, 0, 28, 28, false));
    }

    #[test]
    fn recompose_refused_is_set_only_when_disabling_recompose_makes_options_accepted() {
        // Case 1: both recompose=true and recompose=false fail (e.g. count step-down).
        let mut step_state = State { native_most: 1, most: 3, ..State::default() };
        for _ in 0..RECOMPOSE_AFTER {
            step_state.note_ui_tag(true);
        }
        let out = apply_switch_options(&mut step_state, true, 2, 28, 28, |_, gen_count, _| {
            if gen_count > 1 { -1 } else { abi::RESULT_OK }
        });
        assert!(matches!(out, SwitchOutcome::Accepted { generated: 1, stepped_down: true, .. }));
        assert!(!step_state.recompose_refused, "count rejection must not permanently disable recomposition");

        // Case 2: recompose=true fails, recompose=false with same count succeeds.
        let mut refused_state = State::default();
        for _ in 0..RECOMPOSE_AFTER {
            refused_state.note_ui_tag(true);
        }
        let out = apply_switch_options(&mut refused_state, true, 1, 28, 28, |_, _, recompose| {
            if recompose { -1 } else { abi::RESULT_OK }
        });
        assert!(matches!(out, SwitchOutcome::Accepted { recompose: false, .. }));
        assert!(refused_state.recompose_refused);
    }

    thread_local! {
        /// The mode and the recomposition of each `slDLSSGSetOptions` call.
        static RECOMPOSE_CALLS: std::cell::RefCell<Vec<(u32, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// One present as `before_present` makes it: `apart` an interface drawn
    /// alone, `inputs` the upscaler's there (none in a menu). What DLSS-G was
    /// told at it.
    fn interface_present(state: &mut State, inputs: bool, apart: bool, captured: bool) -> Vec<(u32, bool)> {
        unsafe extern "C" fn set(_: *const abi::ViewportHandle, options: *const abi::DlssgOptions) -> i32 {
            // SAFETY: `switch` passes filled options.
            let options = unsafe { &*options };
            let recompose = options.enable_user_interface_recomposition == abi::TRUE;
            RECOMPOSE_CALLS.with_borrow_mut(|calls| calls.push((options.mode, recompose)));
            abi::RESULT_OK
        }
        let functions = Functions { dlssg_set_options: Some(set), ..Functions::default() };
        let tagged = state.needs_stand_in(apart, captured, true) || apart;
        state.note_present(inputs, inputs && tagged);
        switch(&functions, state, inputs, 3, [2560, 1440], false, || panic!("no restart here"));
        RECOMPOSE_CALLS.take()
    }

    /// A card that generates three, as DLSS-G said, and nothing asked yet.
    fn three_generated() -> State {
        State { native_most: 3, most: 3, ..State::default() }
    }

    /// The same, generating with recomposition on.
    fn recomposing() -> State {
        let formats = (hudless_format(), ui_format());
        State {
            on: true,
            generated: 3,
            hudless_format: formats.0,
            ui_format: formats.1,
            recompose: true,
            recompose_eligible: true,
            ui_run: 100,
            ..three_generated()
        }
    }

    #[test]
    fn the_switch_on_asks_for_recomposition_in_one_step() {
        let mut state = three_generated();
        assert_eq!(interface_present(&mut state, true, true, false), [(abi::DLSSG_ON, true)]);
        for _ in 0..RECOMPOSE_AFTER * 2 {
            assert!(interface_present(&mut state, true, true, false).is_empty());
        }
    }

    #[test]
    fn frames_without_an_interface_change_no_option() {
        let mut state = recomposing();
        for frame in 0..200 {
            // It comes and goes, as in a scene of the story.
            let calls = interface_present(&mut state, true, frame % 40 > 20, false);
            assert!(calls.is_empty(), "frame {frame}: {calls:?}");
        }
        assert!(state.recompose);
    }

    #[test]
    fn a_menu_is_one_off_with_the_recomposition_kept() {
        let mut state = recomposing();
        assert_eq!(interface_present(&mut state, false, true, false), [(abi::DLSSG_OFF, true)]);
        assert!(interface_present(&mut state, false, true, false).is_empty());
    }

    #[test]
    fn a_present_without_inputs_says_nothing_about_the_interface() {
        let mut state = recomposing();
        state.note_present(false, false);
        assert!(state.recompose_eligible);
        assert_eq!(state.ui_run, 100);
        state.note_present(true, false);
        assert!(!state.recompose_eligible);
    }

    /// The first half minute of issue #109's log: a scene whose interface
    /// comes and goes, the pause menu, the world again. Seven changes of
    /// recomposition then, each some 600 ms of standstill.
    #[test]
    fn an_interface_that_comes_and_goes_and_a_menu_never_change_recomposition() {
        let mut state = three_generated();
        let mut calls = Vec::new();
        let mut play = |presents: u32, inputs: bool, apart: bool| {
            for _ in 0..presents {
                calls.extend(interface_present(&mut state, inputs, apart, false));
            }
        };
        play(40, true, true);
        play(1, true, false);
        play(8, true, true);
        play(2, true, false);
        play(60, true, true);
        play(100, false, true);
        play(9, true, false);
        play(300, true, true);
        assert_eq!(calls, [(abi::DLSSG_ON, true), (abi::DLSSG_OFF, true), (abi::DLSSG_ON, true)]);
    }

    #[test]
    fn a_stand_in_is_given_only_where_recomposition_is_on_or_about_to_be() {
        let on = || recomposing();
        let off = || State { on: false, recompose: false, ..recomposing() };
        let plain = || State { recompose: false, ..recomposing() };
        // Its own interface is there: nothing to stand in for.
        assert!(!on().needs_stand_in(true, false, true));
        assert!(on().needs_stand_in(false, false, true));
        // Generating without recomposition: null tags, as before.
        assert!(!plain().needs_stand_in(false, false, true));
        // Before the switch on: only if an interface was alone earlier.
        assert!(off().needs_stand_in(false, false, true));
        assert!(!off().needs_stand_in(false, false, false));
        assert!(!off().needs_stand_in(false, true, true), "a capture does better");
        let mut refused = State { recompose_refused: true, ..off() };
        assert!(!refused.needs_stand_in(false, false, true));
    }

    #[test]
    fn a_long_run_of_captures_ends_recomposition_and_a_short_one_does_not() {
        let mut state = recomposing();
        let run = |state: &mut State, presents: u32| {
            (0..presents).map(|_| interface_present(state, true, false, true)).filter(|calls| !calls.is_empty()).collect::<Vec<_>>()
        };
        assert!(run(&mut state, CAPTURES_IN_A_ROW - 1).is_empty());
        // An interface alone between them starts the count anew.
        assert!(interface_present(&mut state, true, true, false).is_empty());
        assert!(run(&mut state, CAPTURES_IN_A_ROW - 1).is_empty());
        assert_eq!(run(&mut state, 200), [vec![(abi::DLSSG_ON, false)]]);
        assert!(!state.recompose);
    }

    /// What is tagged for a frame without an interface, on the card: the back
    /// buffer's pixels, an interface with nothing in it, and the back buffer in
    /// the state it had.
    #[test]
    fn the_stand_in_is_the_finished_picture_and_an_empty_interface() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        let Some(host) = crate::host::host() else { return };
        const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        const DRAWN: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_RENDER_TARGET;
        const SOURCE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let t = crate::host::transition;
        let size = [64u32, 32];
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        assert_eq!(format, UI_FORMAT);
        let texture = || Hudless::create_ring_texture(host, size, format, "a test").expect("a texture");
        let (back, bare, ui) = (texture(), texture(), texture());
        let read = host.read_back_buffer(crate::hostmem::Pool::ReadBack, 3 * 8192).expect("a read-back buffer");
        // SAFETY: a list, a queue and a fence of this test's own; live textures
        // in the states named; three 64x32 footprints of 256-byte rows.
        let pixels = unsafe {
            let direct = D3D12_COMMAND_LIST_TYPE_DIRECT;
            let device = &host.device;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(direct).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, direct, &allocator, None).unwrap();
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: direct, ..Default::default() }).unwrap();
            // An earlier frame's pixels in both of ours.
            for (texture, colour) in [(&back, [1.0, 0.0, 1.0, 1.0]), (&bare, [0.0, 1.0, 0.0, 1.0]), (&ui, [1.0; 4])] {
                list.ResourceBarrier(&[t(texture, REST, DRAWN)]);
                list.ClearRenderTargetView(host.rtv(0, Some(texture), None), &colour, None);
            }
            list.ResourceBarrier(&[t(&bare, DRAWN, REST), t(&ui, DRAWN, REST)]);
            record_stand_in(host, &list, &bare, &ui, &back, DRAWN);
            for (i, (texture, state)) in [(&back, DRAWN), (&bare, REST), (&ui, REST)].into_iter().enumerate() {
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&read),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: i as u64 * 8192,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: size[0], Height: size[1], Depth: 1, RowPitch: 256 },
                        },
                    },
                };
                list.ResourceBarrier(&[t(texture, state, SOURCE)]);
                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            }
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            // A null event: back at the value.
            fence.SetEventOnCompletion(1, HANDLE::default()).unwrap();
            let mut data = std::ptr::null_mut();
            read.Map(0, None, Some(&mut data)).unwrap();
            let pixels = std::slice::from_raw_parts(data.cast::<[u8; 4]>(), 3 * 2048).to_vec();
            read.Unmap(0, None);
            pixels
        };
        for (what, at, colour) in [("the back buffer", 0, [255, 0, 255, 255]), ("the picture", 1, [255, 0, 255, 255]), ("the interface", 2, [0; 4])] {
            assert!(pixels[at * 2048..(at + 1) * 2048].iter().all(|p| *p == colour), "{what}: {:?}", pixels[at * 2048]);
        }
    }

    #[test]
    fn hudless_logged_kind_persists_across_frame_clears() {
        let mut state: HudlessState<u32> = HudlessState::new();
        let size = [2560, 1440];
        let mut logged = Vec::new();
        for (i, bare) in [Bare::Scene, Bare::Scene, Bare::Whole, Bare::Whole, Bare::Scene]
            .into_iter()
            .enumerate()
        {
            // Both production frame resets clear `drawn` and `kind` before recording.
            let _ = state.clear_frame();
            assert!(state.drawn.is_none());
            assert_eq!(state.kind, None);
            let _ = state.clear_frame();
            let (should_log, displaced) = state.record_drawn(bare, i as u32 + 1, size);
            assert!(displaced.is_none());
            assert_eq!(state.kind, Some(bare));
            logged.push(should_log);
        }
        assert_eq!(logged, vec![true, false, true, false, true]);

        // A skipped frame clears drawable state and preserves the previous logged kind.
        let displaced = state.clear_frame();
        assert_eq!(displaced, Some((5, size)));
        assert!(state.drawn.is_none());
        assert_eq!(state.kind, None);
        let (should_log, _) = state.record_drawn(Bare::Scene, 6, size);
        assert!(!should_log);
    }
}

#[cfg(all(test, windows))]
mod driver_test;


/// Compare the previous rebuild algorithm with in-place aging for a fully
/// fence-busy queue (the case that used to allocate on every pass).
///
/// Run with:
/// `cargo test --release --locked -p larp-gpu --lib age_retired_at_rebuild_vs_in_place_throughput -- --ignored --nocapture`.
#[cfg(test)]
#[test]
#[ignore = "benchmark"]
fn age_retired_at_rebuild_vs_in_place_throughput() {
    use std::sync::Arc;

    const ENTRIES: usize = 1024;
    const ROUNDS: usize = 2_000;

    fn make_state() -> HudlessState<Arc<usize>> {
        let mut state = HudlessState::new();
        state.retired.reserve_exact(ENTRIES);
        for value in 0..ENTRIES {
            state.retired.push((Arc::new(value), 100, 100));
        }
        state
    }

    fn rebuild(state: &mut HudlessState<Arc<usize>>) -> Vec<Arc<usize>> {
        let completed = 1;
        let present_completed = Some(1);
        if state.check_completed_value(completed).is_none() {
            return Vec::new();
        }
        if present_completed.is_some_and(fence_device_removed) {
            state.device_removed = true;
            return Vec::new();
        }

        let retired = std::mem::take(&mut state.retired);
        let mut dropped = Vec::new();
        for (resource, graphics_busy_until, present_busy_until) in retired {
            if slot_is_busy(
                graphics_busy_until,
                present_busy_until,
                completed,
                present_completed,
            ) {
                state
                    .retired
                    .push((resource, graphics_busy_until, present_busy_until));
            } else {
                dropped.push(resource);
            }
        }
        dropped
    }

    fn in_place(state: &mut HudlessState<Arc<usize>>) -> Vec<Arc<usize>> {
        state.age_retired_at(1, Some(1))
    }

    fn measure(
        state: &mut HudlessState<Arc<usize>>,
        age: fn(&mut HudlessState<Arc<usize>>) -> Vec<Arc<usize>>,
    ) -> f64 {
        let started = std::time::Instant::now();
        for _ in 0..ROUNDS {
            std::hint::black_box(age(state));
            std::hint::black_box(state.retired.len());
        }
        started.elapsed().as_secs_f64() * 1e9 / ROUNDS as f64
    }

    let mut rebuild_state = make_state();
    let mut in_place_state = make_state();
    let mut rebuild_best = f64::MAX;
    let mut in_place_best = f64::MAX;
    for _ in 0..5 {
        rebuild_best = rebuild_best.min(measure(&mut rebuild_state, rebuild));
        in_place_best = in_place_best.min(measure(&mut in_place_state, in_place));
    }

    println!(
        "retired queue ({ENTRIES} busy entries): rebuild {rebuild_best:.0} ns/pass,          in-place {in_place_best:.0} ns/pass, {:.2}x",
        rebuild_best / in_place_best
    );
}

#[cfg(test)]
mod ui_idle_spares_tests {
    use super::*;
    use std::sync::Arc;

    fn ring() -> HudlessState<Arc<u32>> {
        let mut h = HudlessState::new();
        h.format = 28;
        h.size = [3840, 2160];
        h.generation = 7;
        h.next = 4;
        for i in 0..5 {
            h.ring.push(RingSlot { texture: Arc::new(i), busy_until: 5, present_busy_until: 9 });
        }
        h
    }

    #[test]
    fn retained_member_format_and_off_lock_drops() {
        let mut h = ring();
        let fmt = h.provider_format();
        let survivor = h.ring[0].texture.clone();
        let weak: Vec<_> = h.ring[1..].iter().map(|s| Arc::downgrade(&s.texture)).collect();
        assert!(h.retire_ui_spares_at(5, Some(9)));
        assert_eq!(h.ring.len(), 1);
        assert!(Arc::ptr_eq(&survivor, &h.ring[0].texture));
        assert_eq!(h.provider_format(), fmt);
        assert_eq!(fmt, 28);
        assert_eq!(h.size, [3840,2160]);
        assert_eq!((h.next, h.generation), (0, 8));
        assert!(weak.iter().all(|w| w.upgrade().is_some()));
        let dropped = h.age_retired_at(5, Some(9));
        assert_eq!(dropped.len(), 4);
        assert!(weak.iter().all(|w| w.upgrade().is_some()), "returned objects still kept for off-lock drop");
        drop(dropped);
        assert!(weak.iter().all(|w| w.upgrade().is_none()));
        assert!(!h.retire_ui_spares_at(5, Some(9)));
        assert_eq!(select_or_grow_slot(&[(5,9)], 0, 5, Some(9), max_ring_len(4)), SlotAction::Reuse(0));
        assert_eq!(select_or_grow_slot(&[(6,10)], 0, 5, Some(9), max_ring_len(4)), SlotAction::Grow);
    }

    #[test]
    fn no_trim_until_both_fences_and_no_quarantine_or_removal() {
        for (gfx, pres) in [(4,Some(9)), (5,Some(8)), (5,None), (QUARANTINED,Some(9)), (5,Some(QUARANTINED))] {
            let mut h = ring();
            assert!(!h.retire_ui_spares_at(gfx,pres));
            assert_eq!(h.ring.len(), 5);
            assert!(h.retired.is_empty());
        }
        let mut h = ring();
        h.ring[4].busy_until = QUARANTINED;
        assert!(!h.retire_ui_spares_at(5,Some(9)));
        let mut h = ring();
        h.ring[4].present_busy_until = QUARANTINED;
        assert!(!h.retire_ui_spares_at(5,Some(9)));
        let mut h = ring();
        for r in &mut h.ring { r.present_busy_until = 0; }
        assert!(h.retire_ui_spares_at(5,None));
    }

    #[test]
    fn no_trim_during_draw_or_unfenced_sources() {
        for blocker in 0..6 {
            let mut h = ring();
            match blocker {
                0 => { h.pending_slot = Some(2); }
                1 => { h.pending_sources.push(Arc::new(1)); }
                2 => { h.quarantined_sources.push(Arc::new(1)); }
                3 => h.needs_recovery_signal = true,
                4 => { h.drawn = Some((Arc::new(1), h.size)); }
                _ => h.device_removed = true,
            }
            assert!(!h.retire_ui_spares_at(5,Some(9)), "blocker {blocker}");
            assert_eq!(h.ring.len(), 5);
            assert!(h.retired.is_empty());
        }
    }

    #[test]
    fn only_accepted_copy_null_ui_tag_qualifies() {
        for mask in 0..16 {
            let code = if mask & 8 != 0 { 0 } else { -1 };
            assert_eq!(accepted_copy_null_tag(mask&1!=0,mask&2!=0,mask&4!=0,code),mask==11);
        }
    }

    #[test]
    fn eligibility_requires_tag_and_accepted_provider_disable() {
        for mask in 0..64 {
            let state = State {
                on: mask & 1 != 0,
                recompose: mask & 2 != 0,
                recompose_eligible: mask & 4 != 0,
                last_rejected: (mask & 8 != 0).then_some((true,1,false,-1)),
                restart_pending: mask & 16 != 0,
                ..State::default()
            };
            assert_eq!(ui_idle_tag_eligible(mask & 32 != 0, &state), mask == 33, "mask {mask}");
        }
    }

    #[test]
    fn only_successful_signalled_live_presents_age_and_retry() {
        for mask in 0..32 {
            let qualify = ui_idle_present_qualifies(mask&1!=0, mask&2!=0, mask&4!=0, mask&8!=0, mask&16!=0);
            assert_eq!(qualify, mask==31);
            if mask!=31 {
                let mut run=119;
                assert!(!ui_idle_step(&mut run,qualify));
                assert_eq!(run,0);
            }
        }
        let mut run=0;
        for _ in 0..119 { assert!(!ui_idle_step(&mut run,true)); }
        assert!(ui_idle_step(&mut run,true));
        for _ in 0..59 { assert!(!ui_idle_step(&mut run,true)); }
        assert!(ui_idle_step(&mut run,true));
        assert!(!ui_idle_step(&mut run,false));
        assert_eq!(run,0);
    }
}
