//! Retail call sites, split boundaries and the per-worker bindings skipped by a split.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

static WARNED_MISSING_DIL: AtomicBool = AtomicBool::new(false);
static FREE: AtomicUsize = AtomicUsize::new(0);

const PAGE_COUNT: usize = 0x075D_F1C8;
const UNRESERVED_BUDGET: usize = 0x09C3_D7EC;

const MARKER: usize = 0x0036_9A50;
const LIGHT_TRANSITIONS: usize = 0x0202_D630;
const LIGHT_GROUP_TRANSITIONS: usize = 0x054E_DD40;
const LIGHT_END: usize = 0x015B_6D84;
const DIL_CALL: usize = 0x04FD_8550;
const DEPTH: usize = 0x050C_CB70;
const LOCK_RT: usize = 0x052D_22E0;
const LOCK: usize = 0x04E9_B640;
const EVENT: usize = 0x5930;
const EXEC: usize = 0x043C_4370;
const HISTORY: usize = 0x0329_8510;
const MIRROR_SITE: usize = 0x025E_852E;
const MIRROR_UPLOAD: usize = 0x04E3_D460;
const NOTIFY: usize = 0x04DA_8E20;
const CBV_TABLE: usize = 0x5540;
const CBV_FLAGS: usize = 0x70C0;
const GRAPHICS_CONTEXT: usize = 0x12A8;
const MIRROR_BYTES: usize = 48;
const SET_VIEWPORT: usize = 0x0500_3EE0;
const VIEWPORT_BYTES: usize = 0x730;

// lea rcx,[rbx+780h]; mov [rsp+98h],rcx: the lighting's viewport, and the slot
// it is read from again after the call that sets it.
const VIEWPORT_CODE: (usize, &[u8]) = (
    0x015B_4B2B,
    &[0x48, 0x8D, 0x8B, 0x80, 0x07, 0x00, 0x00, 0x48, 0x89, 0x8C, 0x24, 0x98, 0x00, 0x00, 0x00],
);

// Check the stack source and length, upload call, notify and slot clear, plus
// both wrappers through their tail jumps. call_site rechecks the call at install.
const MIRROR_CODE: [(usize, &[u8]); 3] = [
    (
        0x025E_851B,
        &[
            0x4C, 0x8D, 0x44, 0x24, 0x20, 0x41, 0xB9, 0x30, 0x00, 0x00, 0x00, 0x89, 0xF2, 0xC1,
            0xEB, 0x02, 0x48, 0x89, 0xF9, 0xE8, 0x2D, 0x4F, 0x85, 0x02, 0x48, 0x89, 0xF9, 0x89,
            0xF2, 0x49, 0x89, 0xC0, 0xE8, 0xE0, 0x08, 0x7C, 0x02, 0x66, 0xC7, 0x84, 0x5F, 0xC0,
            0x70, 0x00, 0x00, 0x00, 0x00,
        ],
    ),
    (
        MIRROR_UPLOAD,
        &[
            0x48, 0x81, 0xC1, 0x80, 0x27, 0x01, 0x00, 0xE9, 0x54, 0xA4, 0x1F, 0xFB,
        ],
    ),
    (
        NOTIFY,
        &[
            0x0F, 0xB7, 0xD2, 0x41, 0xB1, 0x01, 0xC1, 0xEA, 0x02, 0xE9, 0xE2, 0xDC, 0x25, 0xFB,
        ],
    ),
];

/// Returns whether the mapped caller and both helpers match the retail ABI.
pub(super) fn mirror_matches<'a>(mut read: impl FnMut(usize, usize) -> &'a [u8]) -> bool {
    MIRROR_CODE
        .iter()
        .all(|&(rva, bytes)| read(rva, bytes.len()) == bytes)
}

/// Whether the lighting keeps its viewport where the hook looks for it.
pub(super) fn viewport_matches<'a>(read: impl FnOnce(usize, usize) -> &'a [u8]) -> bool {
    let (rva, bytes) = VIEWPORT_CODE;
    read(rva, bytes.len()) == bytes
}

unsafe extern "C" {
    fn larp_light_begin();
    fn larp_light_dil();
    fn larp_light_depth();
    fn larp_light_49();
    fn larp_light_lock();
    fn larp_water_begin();
    fn larp_water_6d();
}

/// Compare the complete direct call, including its original destination.
fn calls(
    mut patch: impl FnMut(usize, &[u8; 5], usize) -> Result<(), String>,
) -> Result<(), String> {
    for (site, target, hook) in [
        (0x043C_407A, EVENT, defer_wake as *const ()),
        (0x043C_3B41, LOCK, batch_lock as *const ()),
        (0x043C_42AC, LOCK, pop_lock as *const ()),
        (0x043C_430F, EXEC, execute as *const ()),
        (0x015B_4B3A, SET_VIEWPORT, larp_light_viewport as *const ()),
        (
            0x015B_4B3F,
            LIGHT_TRANSITIONS,
            light_transitions as *const (),
        ),
        (
            0x015B_4B44,
            LIGHT_GROUP_TRANSITIONS,
            light_group_transitions as *const (),
        ),
        (0x015B_4B71, MARKER, larp_light_begin as *const ()),
        (0x015B_4CE2, LOCK_RT, first_rt as *const ()),
        (0x015B_4E0F, DIL_CALL, larp_light_dil as *const ()),
        (0x015B_5120, DEPTH, larp_light_depth as *const ()),
        (MIRROR_SITE, MIRROR_UPLOAD, mirror_upload as *const ()),
        (0x015B_5787, LOCK_RT, first_rt as *const ()),
        (0x015B_58AE, MARKER, past_46 as *const ()),
        (0x015B_5C66, MARKER, larp_light_49 as *const ()),
        (0x015B_6207, HISTORY, history as *const ()),
        (0x015B_63B4, LOCK_RT, larp_light_lock as *const ()),
        (0x0125_8B62, MARKER, larp_water_begin as *const ()),
        (0x0125_90BA, MARKER, larp_water_6d as *const ()),
    ] {
        let rel = i32::try_from(target as i64 - site as i64 - 5)
            .map_err(|_| format!("call at title+{site:#x} out of range"))?;
        let mut bytes = [0xE8; 5];
        bytes[1..].copy_from_slice(&rel.to_le_bytes());
        patch(site, &bytes, hook as usize)?;
    }
    Ok(())
}

/// Place the entire scheduler before the thread count becomes visible.
pub(in crate::subrender) fn place(
    base: usize,
    detour: impl FnOnce(&str, usize, usize, &AtomicUsize) -> Result<(), String>,
) -> Result<(), String> {
    detour(
        "phase release",
        0x04EA_5B20,
        free_phase as *const () as usize,
        &FREE,
    )?;
    calls(|site, bytes, hook| {
        // SAFETY: the caller checked the retail hash and runner before startup.
        // Each replacement matches this call's ABI, and call_site verifies its bytes.
        unsafe { larp_loader::call_site(base + site, bytes, hook) }
            .map_err(|e| format!("phase call at title+{site:#x} not replaced: {e}"))
    })
}

/// The mapped title's static TLS block on a title thread.
///
/// # Safety
/// Only called on title threads after recording_threads checked the loader's TLS slot.
unsafe fn tls() -> usize {
    let Some(slot) = larp_loader::title_tls_index() else {
        return 0;
    };
    let table: *const usize;
    // SAFETY: the Windows loader installed this thread's array and the mapped image's slot.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) table, options(nostack, readonly, preserves_flags));
        *table.add(slot as usize)
    }
}

/// Keep the injected records out of the title's intrusive pool, retaining the
/// original function's clearing of the thread's current phase.
extern "system" fn free_phase(manager: usize, phase: usize) -> u64 {
    if is_extra(phase) {
        // SAFETY: this retail function runs on a title thread and clears this same TLS field.
        unsafe {
            let block = tls();
            if block != 0 {
                ((block + 0x10E8) as *mut usize).write(0);
            }
        }
        return 0;
    }
    // SAFETY: Acquire pairs with detour's Release of the displaced entry before startup.
    let original: extern "system" fn(usize, usize) -> u64 =
        unsafe { std::mem::transmute(FREE.load(Ordering::Acquire)) };
    original(manager, phase)
}

/// # Safety
/// The caller is in the split body's prologue with this worker's active
/// graphics context. The retail image supplies both the global ID and CBV.
unsafe fn bind_cbv(base: usize, ctx: usize, id_rva: usize, cbv_rva: usize) {
    // SAFETY: the two retail IDs index the same per-context tables as the title's setter.
    unsafe {
        let id = u32::from(*((base + id_rva) as *const u16));
        if id == 0 {
            return;
        }
        let slot = (id >> 2) as usize;
        let cbv = base + cbv_rva;
        let cell = (ctx + CBV_TABLE + slot * 8) as *mut usize;
        if cell.read() != cbv {
            cell.write(cbv);
            let dirty = (ctx + 0x20) as *mut u64;
            dirty.write(dirty.read() | (0x1000u64 << (id & 3)));
            notify_cbv(ctx, id, 0, std::mem::transmute(base + NOTIFY));
        }
    }
}

/// Recreate only the per-worker state skipped by the jump. The command
/// lists themselves stay adjacent in the title's submission order.
///
/// # Safety
/// Called at the retail lighting or water prologue on the worker executing
/// this part. For water, rdi is the phase object containing the viewports.
unsafe fn bind_part(base: usize, part: Part, object: usize) {
    // SAFETY: the title has initialized this worker's TLS and graphics context.
    // The viewport array is grown for the added index bytes before hooks go live.
    unsafe {
        let block = tls();
        let ctx = *((block + GRAPHICS_CONTEXT) as *const usize);
        if part != Part::WaterB {
            *((block + 0x973) as *mut u8) = 1;
            *((block + 0x974) as *mut u32) = 0;
            if part != Part::A2 {
                *((block + 0x9A0) as *mut u32) = 0;
                *((block + 0x9A4) as *mut u8) = 1;
                *((block + 0x9A5) as *mut u8) = 0;
            }
        }
        if ctx != 0 {
            let bind: extern "system" fn(usize) = std::mem::transmute(base + 0x050D_0D10);
            bind(ctx);
            bind_cbv(base, ctx, 0x0876_A790, 0x0876_A750);
            bind_cbv(base, ctx, 0x0876_F2E0, 0x0876_F2A0);
        }
        if part == Part::WaterB {
            let worker = *((block + 0x1294) as *const u8) as usize;
            let viewport: extern "system" fn(usize) = std::mem::transmute(base + 0x0500_3EE0);
            let global: extern "system" fn(u32) = std::mem::transmute(base + 0x050C_C3C0);
            viewport(object + 0x7C0 + worker * 0x730);
            global(0);
        }
        if part != Part::A2 {
            for rva in [DEPTH, 0x001D_9C50, 0x001D_9CF0, 0x0357_4440] {
                let bind: extern "system" fn() = std::mem::transmute(base + rva);
                bind();
            }
        }
    }
}

// A1 records both sweeps. Later parts transition resources on first use
// so a repeated sweep cannot bring unused aliases back into the list.
fn run_light_transitions(part: Part) -> bool {
    !matches!(part, Part::A2 | Part::B | Part::C)
}

extern "C" fn light_transitions() {
    if run_light_transitions(ACTIVE.get().part) {
        // SAFETY: place verifies the E8 rel32 call target in the supported retail build; binary analysis confirms a zero-argument, void routine.
        let original: extern "C" fn() = unsafe { std::mem::transmute(image() + LIGHT_TRANSITIONS) };
        original();
    }
}

extern "C" fn light_group_transitions() {
    if run_light_transitions(ACTIVE.get().part) {
        // SAFETY: place verifies the E8 rel32 call target in the supported retail build; binary analysis confirms a zero-argument, void routine.
        let original: extern "C" fn() =
            unsafe { std::mem::transmute(image() + LIGHT_GROUP_TRANSITIONS) };
        original();
    }
}

extern "system" fn first_rt(ctx: usize, index: u32) -> u64 {
    // SAFETY: both verified calls pass the context in rcx and index in edx.
    let original: extern "system" fn(usize, u32) -> u64 =
        unsafe { std::mem::transmute(image() + LOCK_RT) };
    let result = original(ctx, index);
    ACTIVE.get().rt_complete(index);
    result
}

/// The lighting phase has one viewport, whose matrices and jitter its passes
/// change as they go: each part of a split works on a copy of its own.
#[repr(align(64))]
struct Viewport(std::cell::UnsafeCell<[u8; VIEWPORT_BYTES]>);

// SAFETY: one worker runs a part, and the render thread joins the whole batch
// before the next frame's parts start.
unsafe impl Sync for Viewport {}

static VIEWPORTS: [Viewport; 4] =
    [const { Viewport(std::cell::UnsafeCell::new([0; VIEWPORT_BYTES])) }; 4];

/// The copy of the viewport at `source` for the part this worker runs, or
/// `source` itself where the lighting is not split.
extern "C" fn own_viewport(source: usize) -> usize {
    let copy = match ACTIVE.get().part {
        Part::A1 => 0,
        Part::A2 => 1,
        Part::B => 2,
        Part::C => 3,
        _ => return source,
    };
    let to = VIEWPORTS[copy].0.get().cast::<u8>();
    // SAFETY: the title passes its phase's whole viewport, which no split part
    // writes: each sets its copy here, before anything else uses the viewport.
    // The copy is this worker's ([`Viewport`]).
    unsafe { std::ptr::copy_nonoverlapping(source as *const u8, to, VIEWPORT_BYTES) };
    to as usize
}

/// In place of the call that sets the lighting's viewport (rcx). The caller
/// keeps the pointer at rsp + 98h and reads it from there later, so the copy
/// goes there too ([`VIEWPORT_CODE`]).
#[unsafe(naked)]
extern "system" fn larp_light_viewport(_viewport: usize) -> usize {
    core::arch::naked_asm!(
        "sub rsp, 0x28",
        "call {own}",
        "add rsp, 0x28",
        "mov rcx, rax",
        "mov [rsp + 0xa0], rax",
        "mov rax, [rip + {image}]",
        "add rax, {set}",
        "jmp rax",
        own = sym own_viewport,
        image = sym IMAGE,
        set = const SET_VIEWPORT,
    )
}

type Upload = extern "system" fn(usize, u32, *const u8, usize) -> usize;
type Notify = extern "system" fn(usize, u32, usize);

/// # Safety
/// The worker owns ctx, id indexes its global CBV tables and notify is the
/// retail setter. data is zero for a static CBV or this context's upload.
unsafe fn notify_cbv(ctx: usize, id: u32, data: usize, notify: Notify) {
    notify(ctx, id, data);
    let slot = (id >> 2) as usize;
    // SAFETY: the caller guarantees a live context and a valid slot.
    unsafe { ((ctx + CBV_FLAGS + slot * 2) as *mut u16).write(0) };
}

/// The setup at 0x015B_5532 and resolve at 0x015B_621B use different
/// contexts. Only the constants can cross workers, never the upload pointer.
#[derive(Debug)]
pub(super) struct MirrorWeights {
    id: u32,
    bytes: [u8; MIRROR_BYTES],
}

impl MirrorWeights {
    fn capture(active: Active, id: u32, src: &[u8]) {
        if !matches!(active.part, Part::A1 | Part::A2)
            || id == 0
            || (id >> 2) as usize >= (CBV_FLAGS - CBV_TABLE) / size_of::<usize>()
        {
            return;
        }
        let Ok(bytes) = src.try_into() else { return };
        let mut s = state();
        if active.generation == s.generation && !s.frame.past_46 {
            s.frame.mirror = Some(Self { id, bytes });
        }
    }

    fn take(active: Active) -> Option<Self> {
        if active.part != Part::B {
            return None;
        }
        let mut s = state();
        if active.generation == s.generation {
            s.frame.mirror.take()
        } else {
            None
        }
    }

    /// # Safety
    /// ctx is B's live graphics context. upload and notify implement the
    /// checked retail ABI and copy the constants before returning.
    unsafe fn bind(self, ctx: usize, upload: Upload, notify: Notify) {
        let data = upload(ctx, self.id, self.bytes.as_ptr(), self.bytes.len());
        // SAFETY: capture checked the slot and the allocation belongs to ctx.
        unsafe { notify_cbv(ctx, self.id, data, notify) };
    }
}

extern "system" fn mirror_upload(ctx: usize, id: u32, src: *const u8, len: usize) -> usize {
    let active = ACTIVE.get();
    if active.part != Part::Whole && len == MIRROR_BYTES && !src.is_null() {
        // SAFETY: the verified caller supplies the initialized block at rsp + 0x20.
        MirrorWeights::capture(active, id, unsafe { std::slice::from_raw_parts(src, len) });
    }
    // SAFETY: call_site verified this target and we forward the original arguments.
    let original: Upload = unsafe { std::mem::transmute(image() + MIRROR_UPLOAD) };
    original(ctx, id, src, len)
}

extern "system" fn past_46(ctx: usize, id: u32) -> u64 {
    if ACTIVE.get().part == Part::A2 {
        ACTIVE.get().publish(|f| f.past_46 = true);
    }
    // SAFETY: the verified marker call forwards its original arguments.
    let marker: extern "system" fn(usize, u32) -> u64 =
        unsafe { std::mem::transmute(image() + MARKER) };
    marker(ctx, id)
}

extern "system" fn history(a: usize, b: usize, c: usize, d: usize) -> u64 {
    if let Some(weights) = MirrorWeights::take(ACTIVE.get())
        && let Some(block) = larp_loader::title_tls_block()
    {
        // SAFETY: B runs with the same live worker TLS layout as bind_part.
        // Both retail wrappers were checked before the scheduler was installed.
        unsafe {
            let ctx = *((block + GRAPHICS_CONTEXT) as *const usize);
            if ctx != 0 {
                weights.bind(
                    ctx,
                    std::mem::transmute(image() + MIRROR_UPLOAD),
                    std::mem::transmute(image() + NOTIFY),
                );
            }
        }
    }
    // SAFETY: this is the original history call with all four register arguments.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(image() + HISTORY) };
    original(a, b, c, d)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Boundary {
    LightBegin,
    Depth,
    Marker49,
    LockRt,
    WaterBegin,
    Marker6d,
    Dil,
}

fn redirect(boundary: Boundary, part: Part) -> Option<usize> {
    use Boundary::*;
    match (boundary, part) {
        (LightBegin, Part::A2) => Some(0x015B_5120),
        (LightBegin, Part::B) => Some(0x015B_5C3C),
        (LightBegin, Part::C) => Some(0x015B_63AB),
        (Depth, Part::A1) | (Marker49, Part::A2) | (LockRt, Part::B) => Some(LIGHT_END),
        (WaterBegin, Part::WaterB) => Some(0x0125_90B2),
        (Marker6d, Part::WaterA) => Some(0x0125_9375),
        _ => None,
    }
}

fn light_rdi(active: Active, object: usize) -> Option<usize> {
    match active.part {
        Part::A2 => active.dil.map(|dil| (object & !0xff) | usize::from(dil)),
        _ => Some(object),
    }
}

extern "C" fn route(site: usize, object: usize, saved_rdi: &mut usize) -> usize {
    let boundary = match site {
        0 => Boundary::LightBegin,
        1 => Boundary::Depth,
        2 => Boundary::Marker49,
        3 => Boundary::LockRt,
        4 => Boundary::WaterBegin,
        5 => Boundary::Marker6d,
        6 => Boundary::Dil,
        _ => return 0,
    };
    let active = ACTIVE.get();
    let part = active.part;
    if boundary == Boundary::Dil {
        // A1 has finalized dil and still needs the original call's result.
        if part == Part::A1 {
            active.publish(|f| f.dil = Some(object as u8));
        }
        return 0;
    }
    let Some(target) = redirect(boundary, part) else {
        return 0;
    };
    let base = image();
    if boundary == Boundary::Depth {
        let mut s = state();
        if active.generation == s.generation && s.frame.dil.is_none() {
            s.frame.dil = Some(object as u8);
            READY.notify_all();
        }
    }
    if boundary == Boundary::LightBegin {
        // Without a valid A2 predicate, retire via the same
        // epilogue as A1, leaving C as the sole remaining RT1 user.
        let Some(rdi) = light_rdi(active, *saved_rdi) else {
            TELEMETRY.record_lighting_a2_skip();
            if !WARNED_MISSING_DIL.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "lighting: the first part ended without readying RT1 or the predicate, so the second part is left out of this frame; every skip is counted as lighting_a2_skips on the subrender schedule stats line. Report repeated lighting issues (said once)"
                );
            }
            return base + LIGHT_END;
        };
        *saved_rdi = rdi;
    }
    if matches!(boundary, Boundary::LightBegin | Boundary::WaterBegin) {
        // SAFETY: the prologue installed this worker's state and the thunk passes rdi.
        unsafe { bind_part(base, part, object) };
    }
    base + target
}

// All seven calls use at most rcx and rdx. dil_call takes only ecx.
// Preserve both registers across route, with
// Win64 shadow space and alignment. A redirect discards just the return
// address of the replaced call. The private slot above shadow space carries
// rbx for B/C and the same value with A1's dil for A2.
std::arch::global_asm!(
    r#"
    .macro phase_call name, site, target
    .globl \name
\name:
    push rcx
    push rdx
    sub rsp, 0x28
    mov ecx, \site
    mov rdx, rdi
    lea r8, [rsp + 0x20]
    mov [r8], rbx
    call {route}
    mov r10, [rsp + 0x20]
    add rsp, 0x28
    pop rdx
    pop rcx
    test rax, rax
    jnz 1f
    mov rax, [rip + {image}]
    add rax, \target
    jmp rax
1:
    add rsp, 8
    .if \site == 0
    mov rdi, rbx
    mov dil, r10b
    .endif
    jmp rax
    .endm
    phase_call larp_light_begin, 0, {marker}
    phase_call larp_light_dil, 6, {dil_call}
    phase_call larp_light_depth, 1, {depth}
    phase_call larp_light_49, 2, {marker}
    phase_call larp_light_lock, 3, {lock_rt}
    phase_call larp_water_begin, 4, {marker}
    phase_call larp_water_6d, 5, {marker}
    "#,
    route = sym route, image = sym IMAGE, marker = const MARKER, dil_call = const DIL_CALL, depth = const DEPTH, lock_rt = const LOCK_RT,
);

// Both rings store the last consumed index, not the next one to consume.
// The worker ring has an additional 24 bytes before its three counters.
/// # Safety
/// Caller exclusively owns the mapped ring for the duration of the closure.
unsafe fn with_ring<T>(entries: usize, counters: usize, f: impl FnOnce(&mut Ring<'_>) -> T) -> T {
    // SAFETY: the two retail ring layouts each have 128 pointers followed
    // by write, read and count fields at the supplied counter address.
    unsafe {
        let indices = counters as *mut u32;
        let mut ring = Ring {
            entries: &mut *(entries as *mut [usize; CAP]),
            write: indices.read() as usize,
            read: indices.add(1).read() as usize,
            count: indices.add(2).read() as usize,
        };
        let before = ring.count;
        let result = f(&mut ring);
        if ring.count != before {
            indices.write(ring.write as u32);
            indices.add(2).write(ring.count as u32);
        }
        result
    }
}

/// Insert adjacent parts before the original runner starts consuming the list.
pub(in crate::subrender) extern "system" fn run(list: usize, b: usize, c: usize, d: usize) -> u64 {
    let base = image();
    let frame = if list == 0 {
        Frame::default()
    } else {
        // SAFETY: only the render thread runs this entry. No worker has
        // access yet, and the previous call joined all users of EXTRA.
        // Entries address live phases and flags has one u32 per phase ID.
        unsafe {
            let flags = *((list + 0x530) as *const usize);
            let mut extra = EXTRA.lock().unwrap_or_else(|e| e.into_inner());
            EXTRA_ADDRESSES
                .get_or_init(|| extra.each_ref().map(|p| std::ptr::from_ref(p) as usize));
            with_ring(list + 0x50, list + 0x450, |ring| {
                ring.split(
                    base,
                    &mut extra,
                    |p| (p as *const Phase).read(),
                    |id| flags != 0 && (flags as *const u32).add(id as usize).read() != 0x8000_0000,
                )
            })
        }
    };
    reset_frame(frame, false);
    let result = super::super::run_phases(list, b, c, d);
    reset_frame(Frame::default(), true);
    flush();
    result
}

#[derive(Clone, Copy, Default)]
struct Wakes {
    events: [usize; 8],
    len: usize,
}

thread_local! {
    static WAKES: Cell<Wakes> = const { Cell::new(Wakes{events:[0;8],len:0}) };
}

fn wake(event: usize) -> usize {
    // SAFETY: the verified call targets the title's SetEvent wrapper.
    let set: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(image() + EVENT) };
    set(event)
}

extern "system" fn defer_wake(event: usize) -> usize {
    let mut pending = WAKES.get();
    let Some(slot) = pending.events.get_mut(pending.len) else {
        return wake(event);
    };
    *slot = event;
    pending.len += 1;
    WAKES.set(pending);
    1
}

fn flush() {
    let pending = WAKES.take();
    for &event in &pending.events[..pending.len] {
        wake(event);
    }
}

fn lock(mutex: usize) -> usize {
    // SAFETY: this is the checked lock target at both call sites.
    let original: extern "system" fn(usize) -> usize =
        unsafe { std::mem::transmute(image() + LOCK) };
    original(mutex)
}

pub(super) fn decode_headroom(page_count: u32, raw_unreserved: i32) -> Headroom {
    Headroom {
        page_count,
        unreserved: raw_unreserved.max(0) as u32,
    }
}

/// Reads retail transient-pool capacity (`+0x075D_F1C8` `page_count`) and the
/// unmoved signed unreserved budget (`+0x09C3_D7EC`, immediately preceding
/// `subrender_rank_budget` at `+0x09C3_D7F0`).
///
/// # Safety
/// `base` must point to the validated retail title image; both globals are
/// 4-byte aligned in the retail binary and read atomically as advisory counters.
unsafe fn headroom(base: usize) -> Headroom {
    // SAFETY: caller guarantees `base` points to the validated retail image and
    // both globals are 4-byte aligned retail counters read with Relaxed ordering.
    unsafe {
        let page_count = (*((base + PAGE_COUNT) as *const AtomicU32)).load(Ordering::Relaxed);
        let raw_unreserved =
            (*((base + UNRESERVED_BUDGET) as *const AtomicI32)).load(Ordering::Relaxed);
        decode_headroom(page_count, raw_unreserved)
    }
}

/// Reads remaining per-task reserved pages and the Bit-25 go-flag
/// (`0x0200_0000`) from `task + 0x28` (`[0..8]` = allowance, `[8..16]` = used)
/// for a live entry in the `0x30`-stride task table at `+0x09C3_BE60`.
///
/// In retail, bit 25 at `task + 0x28` is the go-flag checked in `0x000049E7`
/// to bypass the page budget and in flushes via `(word & 0x0E00_0000) == 0x0200_0000`
/// (`0x04E80466`, `0x043C5CB1`). Actual retirement is byte `task + 0x20` under
/// `0x09C3D7B0`, which passes rank and pages down via `0x050BB3F0 -> 0x04DEB640`.
///
/// # Safety
/// `task` must point to an entry in the retail `0x30`-stride task table at
/// `base + 0x09C3_BE60` whose `+0x28` budget word is a 4-byte aligned `AtomicU32`
/// updated atomically by the title.
unsafe fn task_budget(task: usize) -> TaskBudget {
    // SAFETY: caller guarantees `task` is a 0x30-stride table entry whose
    // +0x28 budget word is a 4-byte aligned AtomicU32 updated atomically as an
    // advisory counter and go-flag word.
    let word = unsafe { (*((task + 0x28) as *const AtomicU32)).load(Ordering::Relaxed) };
    let allowance = (word & 0xFF) as u8;
    let used = ((word >> 8) & 0xFF) as u8;
    TaskBudget {
        reserved_left: allowance.saturating_sub(used),
        go_flag: (word & 0x0200_0000) != 0,
    }
}

/// Called after acquiring the title's worker queue mutex and before
/// the render thread appends sentinels (`batch == true`) or the worker pops
/// `slot(0)` (`batch == false`).
///
/// # Safety
/// Caller must hold the title's worker queue mutex protecting the ring indices
/// (`+0x09C3_BA30`, `+0x09C3_BE48`) and live task entries up to the first sentinel.
unsafe fn reorder(batch: bool, stale: (bool, u64)) -> (bool, u64) {
    let base = image();
    let workers = WORKERS.load(Ordering::Relaxed);
    // SAFETY: the retail queue lock protects these indices and the live
    // task pointers up to the first sentinel. A nonzero dependency points
    // to the title's aligned semaphore, published by its signalling thread,
    // and headroom/task+0x28 reads invoke the helper contracts documented above.
    unsafe {
        with_ring(base + 0x09C3_BA30, base + 0x09C3_BE48, |ring| {
            let mut s = state();
            s.finish_promoted(stale.0, stale.1);
            let headroom = headroom(base);
            s.reorder(ring, workers, batch, headroom, |s, task| {
                let addr = (task as *const usize).read();
                if addr == 0 {
                    return Job {
                        task,
                        ..Job::default()
                    };
                }
                let phase = (addr as *const Phase).read();
                // Acquire pairs with the title's semaphore release.
                let ready = phase.dep == 0
                    || (*(phase.dep as *const AtomicI32)).load(Ordering::Acquire) < 0;
                s.job(task, addr, phase, base, task_budget(task), ready)
            })
        })
    }
}

extern "system" fn batch_lock(mutex: usize) -> usize {
    let result = lock(mutex);
    if WAKES.get().len != 0 {
        // SAFETY: this call site has just acquired the queue for the first sentinel.
        unsafe { reorder(true, (false, 0)) };
        flush();
    }
    result
}

extern "system" fn pop_lock(mutex: usize) -> usize {
    let result = lock(mutex);
    let stale = PROMOTED.replace((false, 0));
    // SAFETY: this lock immediately precedes the worker's pop.
    PROMOTED.set(unsafe { reorder(false, stale) });
    result
}

extern "system" fn execute(task: usize, ctx: usize, async_ctx: usize) -> u64 {
    let base = image();
    // SAFETY: the worker holds this task until the call returns. Its first
    // field points to the phase whose dependency the worker just consumed.
    let addr = if task == 0 {
        0
    } else {
        unsafe { (task as *const usize).read() }
    };
    let active = {
        let s = state();
        Active {
            part: s.frame.part(addr),
            generation: s.generation,
            dil: None,
        }
    };
    let part = active.part;
    let slot = (addr != 0).then(|| {
        // SAFETY: capture before exec, which can return the phase to the pool.
        let phase = unsafe { (addr as *const Phase).read() };
        estimate(part, phase, base).slot
    });
    let exit = active.enter();
    // SAFETY: original worker call at the verified site, with its three arguments.
    let exec: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(base + EXEC) };
    let start = std::time::Instant::now();
    let result = exec(task, ctx, async_ctx);
    let elapsed = start.elapsed().as_micros();
    drop(exit);
    let (promoted, gen_id) = PROMOTED.replace((false, 0));
    let mut s = state();
    if let Some(slot) = slot {
        s.timings[slot] = ema(s.timings[slot], elapsed);
    }
    s.finish_promoted(promoted, gen_id);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_preflight_rejects_each_changed_byte() {
        let [(start, caller), (upload, _), (notify, _)] = MIRROR_CODE;
        assert_eq!(
            (start, upload, notify),
            (0x025E_851B, 0x04E3_D460, 0x04DA_8E20)
        );
        assert_eq!(start + caller.len(), 0x025E_854A);
        let site = 0x025E_852E - start;
        assert_eq!(&caller[site..site + 5], &[0xE8, 0x2D, 0x4F, 0x85, 0x02]);
        for (offset, target) in [(site, upload), (site + 13, notify)] {
            assert_eq!(caller[offset], 0xE8);
            let rel = i32::from_le_bytes(caller[offset + 1..offset + 5].try_into().unwrap());
            assert_eq!(
                (start + offset + 5).wrapping_add_signed(rel as isize),
                target
            );
        }
        for (site, bytes) in MIRROR_CODE {
            let verify = |data: &[u8]| {
                mirror_matches(|rva, len| {
                    if rva == site {
                        &data[..len]
                    } else {
                        MIRROR_CODE.iter().find(|c| c.0 == rva).unwrap().1
                    }
                })
            };
            let mut data = bytes.to_vec();
            assert!(verify(&data));
            for i in 0..data.len() {
                data[i] ^= 1;
                assert!(!verify(&data), "site {site:#x}, byte {i}");
                data[i] ^= 1;
            }
        }
    }

    #[test]
    fn mirror_weights_capture_before_past_46_and_reach_b_once() {
        let _serial = super::super::tests::LIGHT_TEST.lock().unwrap();
        for producer in [Part::A1, Part::A2] {
            reset_frame(Frame::default(), false);
            let generation = state().generation;
            let active = |part| Active {
                part,
                generation,
                dil: None,
            };
            let mut src = std::array::from_fn::<_, 48, _>(|i| i as u8);
            let original = src;
            MirrorWeights::capture(active(producer), 9, &src);
            src.fill(0);
            for other in [Part::Whole, Part::B, Part::C, Part::WaterA, Part::WaterB] {
                MirrorWeights::capture(active(other), 10, &src);
            }
            for id in [0, 3520, u32::MAX] {
                MirrorWeights::capture(active(producer), id, &src);
            }
            MirrorWeights::capture(active(producer), 11, &src[..47]);
            active(Part::A2).publish(|f| f.past_46 = true);
            MirrorWeights::capture(active(producer), 12, &src);
            assert!(MirrorWeights::take(active(producer)).is_none());
            let weights = MirrorWeights::take(active(Part::B)).unwrap();
            assert_eq!(weights.id, 9);
            assert_eq!(weights.bytes, original);
            assert!(MirrorWeights::take(active(Part::B)).is_none());
        }
        reset_frame(Frame::default(), false);
    }

    #[test]
    fn mirror_weights_skip_empty_frames_and_stale_workers() {
        let _serial = super::super::tests::LIGHT_TEST.lock().unwrap();
        let next = || {
            reset_frame(Frame::default(), false);
            let generation = state().generation;
            [Part::A2, Part::B].map(|part| Active {
                part,
                generation,
                dil: None,
            })
        };
        let [old_a, old_b] = next();
        MirrorWeights::capture(old_a, 9, &[1; 48]);
        old_a.publish(|f| f.past_46 = true);
        // B skipped the resolve, and no mirror was visible in the next frame.
        let [a, b] = next();
        a.publish(|f| f.past_46 = true);
        assert!(MirrorWeights::take(b).is_none());

        let [a, b] = next();
        MirrorWeights::capture(a, 10, &[2; 48]);
        MirrorWeights::capture(old_a, 11, &[3; 48]);
        a.publish(|f| f.past_46 = true);
        assert!(MirrorWeights::take(old_b).is_none());
        assert_eq!(MirrorWeights::take(b).unwrap().bytes, [2; 48]);
        reset_frame(Frame::default(), false);
    }

    fn check_b_handoff(fallback: bool) {
        use std::sync::mpsc;
        use std::time::Duration;

        let _serial = super::super::tests::LIGHT_TEST.lock().unwrap();
        reset_frame(Frame::default(), false);
        let generation = state().generation;
        let [a2, b] = [Part::A2, Part::B].map(|part| Active {
            part,
            generation,
            dil: None,
        });
        a2.publish(|f| {
            f.a1_done = true;
            f.rt4_ready = !fallback;
        });
        let exit = a2.enter();
        assert!(!state().frame.ready_to_hoist(Part::B));
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _exit = b.enter();
            let weights = MirrorWeights::take(b);
            assert!(MirrorWeights::take(b).is_none());
            tx.send(weights).unwrap();
        });
        MirrorWeights::capture(a2, 9, &[7; 48]);
        let mut exit = Some(exit);
        if fallback {
            drop(exit.take());
        } else {
            a2.publish(|f| f.past_46 = true);
        }
        let result = rx.recv_timeout(Duration::from_secs(5));
        drop(exit);
        reset_frame(Frame::default(), false);
        worker.join().unwrap();
        let weights = result.expect("B completes after publication").unwrap();
        assert_eq!((weights.id, weights.bytes), (9, [7; 48]));
    }

    #[test]
    fn part_b_waits_for_past_46_at_enter_even_after_early_rt4_ready() {
        check_b_handoff(false);
    }

    #[test]
    fn part_b_unblocks_on_a2_exit_fallback_and_consumes_weights() {
        check_b_handoff(true);
    }

    #[test]
    fn mirror_rebind_notifies_with_the_new_pointer_and_clears_only_its_slot() {
        extern "system" fn upload(ctx: usize, id: u32, src: *const u8, len: usize) -> usize {
            // SAFETY: the fixture reserves 64 aligned bytes for the trace and payload.
            unsafe {
                (ctx as *mut u32).write(id);
                if len == 48 {
                    std::ptr::copy_nonoverlapping(src, (ctx + 16) as *mut u8, len);
                }
            }
            ctx + 16
        }
        extern "system" fn notify(ctx: usize, id: u32, data: usize) {
            // SAFETY: these aligned trace fields belong to the fixture below.
            unsafe {
                ((ctx + 4) as *mut u32).write(id);
                ((ctx + 8) as *mut usize).write(data);
            }
        }
        let mut context = vec![u64::MAX; 0x7100 / 8];
        let ctx = context.as_mut_ptr() as usize;
        let weights = MirrorWeights {
            id: 9,
            bytes: [0xAB; 48],
        };
        // SAFETY: context covers the trace and slot 2, and both callbacks are synchronous.
        unsafe { weights.bind(ctx, upload, notify) };
        assert_eq!(context[0], 9 | (9 << 32));
        assert_eq!(context[1], (ctx + 16) as u64);
        assert_eq!(&context[2..8], &[0xABAB_ABAB_ABAB_ABAB; 6]);
        assert_eq!(context[0x70C0 / 8], 0xFFFF_0000_FFFF_FFFF);
    }

    #[test]
    fn dil_publishes_only_for_a1_and_depth_keeps_the_first_value() {
        let _serial = super::super::tests::LIGHT_TEST.lock().unwrap();
        reset_frame(Frame::default(), false);
        let generation = state().generation;
        let active = |part| Active {
            part,
            generation,
            dil: None,
        };
        {
            let _exit = active(Part::Whole).enter();
            assert_eq!(route(6, 0xab01, &mut 0), 0);
            assert_eq!(state().frame.dil, None);
        }
        {
            let _exit = active(Part::A1).enter();
            assert_eq!(route(6, 0xab00, &mut 0), 0);
            assert_eq!(state().frame.dil, Some(0));
            assert_eq!(route(1, 0xab01, &mut 0), image() + LIGHT_END);
            assert_eq!(state().frame.dil, Some(0));
        }
        reset_frame(Frame::default(), false);
    }

    #[test]
    fn missing_predicate_retires_a2_without_binding() {
        let _serial = super::super::tests::LIGHT_TEST.lock().unwrap();
        reset_frame(
            Frame {
                a1_done: true,
                rt1_ready: true,
                ..Frame::default()
            },
            false,
        );
        let generation = state().generation;
        {
            let _exit = Active {
                part: Part::A2,
                generation,
                dil: None,
            }
            .enter();
            let mut saved = 0xab01;
            assert_eq!(route(0, 0, &mut saved), image() + LIGHT_END);
            assert_eq!(saved, 0xab01);
        }
        reset_frame(Frame::default(), false);
    }

    #[test]
    fn every_skipped_a2_is_counted_and_a_depth_redirect_is_not() {
        let _serial = super::super::tests::LIGHT_TEST.lock().unwrap();
        let skips = || TELEMETRY.lighting_a2_skips.load(Ordering::Relaxed);
        let before = skips();
        // Control: a Depth redirect in A1 returns LIGHT_END too and is not counted.
        reset_frame(Frame::default(), false);
        {
            let generation = state().generation;
            let _exit = Active {
                part: Part::A1,
                generation,
                dil: None,
            }
            .enter();
            assert_eq!(route(1, 0xab01, &mut 0), image() + LIGHT_END);
        }
        assert_eq!(skips(), before);
        // A1 ended without readying RT1, in two frames in a row: the
        // warning is said once, but each frame's skip is counted.
        for frame in 1..=2 {
            reset_frame(
                Frame {
                    a1_done: true,
                    dil: Some(1),
                    ..Frame::default()
                },
                false,
            );
            let generation = state().generation;
            let _exit = Active {
                part: Part::A2,
                generation,
                dil: None,
            }
            .enter();
            assert_eq!(route(0, 0, &mut 0xab01), image() + LIGHT_END);
            assert_eq!(skips(), before + frame, "skips after frame {frame}");
        }
        reset_frame(Frame::default(), false);
    }

    #[test]
    fn depth_captures_only_the_low_byte() {
        let _serial = super::super::tests::LIGHT_TEST.lock().unwrap();
        for dil in [0, 1] {
            reset_frame(Frame::default(), false);
            let generation = state().generation;
            let _exit = Active {
                part: Part::A1,
                generation,
                dil: None,
            }
            .enter();
            assert_eq!(route(1, 0xab00 | dil, &mut 0), image() + LIGHT_END);
            assert_eq!(state().frame.dil, Some(dil as u8));
        }
        reset_frame(Frame::default(), false);
    }

    #[test]
    fn light_redirect_preserves_the_predicate_and_c_object() {
        for object in [0x1200, 0x12ab] {
            for dil in [0, 1] {
                let mut active = Active {
                    part: Part::A2,
                    generation: 1,
                    dil: Some(dil),
                };
                assert_eq!(light_rdi(active, object), Some(0x1200 + usize::from(dil)));
                active.dil = None;
                assert_eq!(light_rdi(active, object), None);
                active.part = Part::C;
                assert_eq!(light_rdi(active, object), Some(object));
            }
        }
    }

    /// The title's side of the call: the pointer in rcx and at rsp + 98h, which
    /// is read back after it into `saved`.
    #[unsafe(naked)]
    extern "system" fn set_viewport(_viewport: usize, _saved: *mut usize) -> usize {
        core::arch::naked_asm!(
            "push rbx",
            "sub rsp, 0xa0",
            "mov rbx, rdx",
            "mov [rsp + 0x98], rcx",
            "call {stub}",
            "mov rdx, [rsp + 0x98]",
            "mov [rbx], rdx",
            "add rsp, 0xa0",
            "pop rbx",
            "ret",
            stub = sym larp_light_viewport,
        )
    }

    #[test]
    fn each_lighting_part_gets_a_viewport_of_its_own_in_both_places() {
        extern "system" fn set(viewport: usize) -> usize {
            viewport
        }
        let _serial = super::super::tests::LIGHT_TEST.lock().unwrap();
        let before = IMAGE.swap((set as *const () as usize).wrapping_sub(SET_VIEWPORT), Ordering::Relaxed);
        let source = [0xABu8; VIEWPORT_BYTES];
        let at = source.as_ptr() as usize;
        let mut seen = Vec::new();
        for part in [Part::Whole, Part::A1, Part::A2, Part::B, Part::C, Part::WaterA, Part::WaterB] {
            let old = ACTIVE.replace(Active { part, generation: 0, dil: None });
            let mut saved = 0;
            let passed = set_viewport(at, &mut saved);
            ACTIVE.set(old);
            assert_eq!(passed, saved, "{part:?}");
            if matches!(part, Part::Whole | Part::WaterA | Part::WaterB) {
                assert_eq!(passed, at, "{part:?}");
                continue;
            }
            assert!(passed != at && !seen.contains(&passed), "{part:?}");
            seen.push(passed);
            // SAFETY: a whole copy in static memory that this test alone uses.
            let copy = unsafe { &mut *(passed as *mut [u8; VIEWPORT_BYTES]) };
            assert_eq!(*copy, source);
            copy.fill(0);
        }
        IMAGE.store(before, Ordering::Relaxed);
    }

    #[test]
    fn the_viewport_check_ends_at_its_call() {
        assert_eq!(VIEWPORT_CODE.0 + VIEWPORT_CODE.1.len(), 0x015B_4B3A);
        assert!(viewport_matches(|_, len| &VIEWPORT_CODE.1[..len]));
        assert!(!viewport_matches(|_, _| &[0; 15]));
    }

    #[test]
    fn only_later_light_parts_skip_bulk_transitions() {
        use Part::*;
        for part in [Whole, A1, WaterA, WaterB] {
            assert!(run_light_transitions(part), "{part:?}");
        }
        for part in [A2, B, C] {
            assert!(!run_light_transitions(part), "{part:?}");
        }
    }

    #[test]
    fn retail_call_displacements_and_partial_failure() {
        // Original rel32 operands for the retail runner, worker and two phase bodies.
        let expected = [
            (0x043C_407A, 0xFBC4_18B1u32),
            (0x043C_3B41, 0x00AD_7AFA),
            (0x043C_42AC, 0x00AD_738F),
            (0x043C_430F, 0x0000_005C),
            (0x015B_4B3A, 0x03A4_F3A1),
            (0x015B_4B3F, 0x00A7_8AEC),
            (0x015B_4B44, 0x03F3_91F7),
            (0x015B_4B71, 0xFEDB_4EDA),
            (0x015B_4CE2, 0x03D1_D5F9),
            (0x015B_4E0F, 0x03A2_373C),
            (0x015B_5120, 0x03B1_7A4B),
            (0x025E_852E, 0x0285_4F2D),
            (0x015B_5787, 0x03D1_CB54),
            (0x015B_58AE, 0xFEDB_419D),
            (0x015B_5C66, 0xFEDB_3DE5),
            (0x015B_6207, 0x01CE_2304),
            (0x015B_63B4, 0x03D1_BF27),
            (0x0125_8B62, 0xFF11_0EE9),
            (0x0125_90BA, 0xFF11_0991),
        ];
        for fail in 0..=expected.len() {
            let mut placed = 0;
            let result = calls(|site, bytes, hook| {
                assert_eq!(site, expected[placed].0);
                assert_eq!(bytes[0], 0xe8);
                assert_eq!(bytes[1..], expected[placed].1.to_le_bytes());
                assert_ne!(hook, 0);
                if fail == placed {
                    return Err("wrong bytes".into());
                }
                placed += 1;
                Ok(())
            });
            assert_eq!(placed, fail);
            assert_eq!(result.is_ok(), fail == expected.len());
        }
    }

    #[test]
    fn only_split_parts_redirect_and_part_ends_match_the_next_start() {
        use Boundary::*;
        use Part::*;
        let sites = [LightBegin, Depth, Marker49, LockRt, WaterBegin, Marker6d];
        for (part, expected) in [
            (Whole, [0; 6]),
            (A1, [0, 0x15B6D84, 0, 0, 0, 0]),
            (A2, [0x15B5120, 0, 0x15B6D84, 0, 0, 0]),
            (B, [0x15B5C3C, 0, 0, 0x15B6D84, 0, 0]),
            (C, [0x15B63AB, 0, 0, 0, 0, 0]),
            (WaterA, [0, 0, 0, 0, 0, 0x1259375]),
            (WaterB, [0, 0, 0, 0, 0x12590B2, 0]),
        ] {
            assert_eq!(
                sites.map(|site| redirect(site, part).unwrap_or(0)),
                expected,
                "{part:?}"
            );
        }
    }
}
