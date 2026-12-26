//! The console's audio hardware (`AcpHal.dll`):
//!
//! * the APU heap: host memory with 32-bit device addresses;
//! * SHAPE context arrays allocated from it;
//! * the audio coprocessor's command and message queues, where every
//!   command completes at once and is acknowledged as the hardware would;
//! * the XMA decoder: enabled XMA contexts are decoded on a thread of ours
//!   into their output rings, like the hardware does.
//!
//! SHAPE's other units (rate conversion, EQ, filters, mixing through
//! flowgraphs) are not emulated, so voices that need them stay silent.
//! Mixed audio leaves through the host's WASAPI, which titles and
//! middleware reach through COM like on PC. fmod's console build sets up
//! the coprocessor inside `System_Create` and waits there for its first
//! command to be acknowledged; the title uses only XMA contexts.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

/// Measures how long `Sleep(1)` takes in diagnostics builds (1 ms vs 15.6 ms).
#[cfg(feature = "diagnostics")]
pub fn timing_probe() {
    if !tracing::enabled!(tracing::Level::TRACE) {
        return;
    }
    let _ = std::thread::Builder::new().name("larp timing probe".into()).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let at = Instant::now();
            // SAFETY: plain wait.
            unsafe { windows_sys::Win32::System::Threading::Sleep(1) };
            let ms = at.elapsed().as_secs_f32() * 1000.0;
            tracing::trace!(ms, "Sleep(1): took");
        }
    });
}

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// The APU heap.

/// Reference-counted ownership of a heap-allocated APU buffer so concurrent
/// `ApuFree` calls cannot deallocate backing memory while a worker or submit
/// handler is still accessing a slice inside it.
struct Backing {
    ptr: *mut u8,
    layout: Layout,
    /// Held in the process's working set (`LARP_AUDIO_LOCK`).
    locked: bool,
}

// SAFETY: `Backing` exclusively owns the `alloc_zeroed` allocation until the
// last `Arc<Backing>` drops, and APU buffers are shared across audio threads.
unsafe impl Send for Backing {}
// SAFETY: as above.
unsafe impl Sync for Backing {}

impl Drop for Backing {
    fn drop(&mut self) {
        if self.locked {
            unlock_audio_pages(self.ptr, self.layout.size());
        }
        // SAFETY: allocated by `heap_alloc` with `self.layout`.
        unsafe { std::alloc::dealloc(self.ptr, self.layout) };
    }
}

struct Block {
    size: usize,
    apu: u32,
    backing: Arc<Backing>,
    /// From the non-cached heap (`APU_ALLOC_NONCACHED`).
    non_cached: bool,
}

struct Heap {
    /// By host address.
    blocks: BTreeMap<usize, Block>,
    /// Host address by device address.
    by_apu: BTreeMap<u32, usize>,
    /// Free device address ranges, start to end, merged with neighbours.
    free: BTreeMap<u32, u32>,
    /// Set by `ApuCreateHeap` or the first allocation: the heap exists.
    created: bool,
    /// The cached and non-cached sizes `ApuCreateHeap` was given (0 for a
    /// heap made by the first allocation).
    sizes: [u32; 2],
}

static HEAP: Mutex<Heap> = Mutex::new(Heap {
    blocks: BTreeMap::new(),
    by_apu: BTreeMap::new(),
    free: BTreeMap::new(),
    created: false,
    sizes: [0; 2],
});

/// Device addresses start above 0, which means "none" to titles.
const APU_BASE: u32 = 0x0001_0000;

impl Heap {
    /// First fit in the free ranges.
    fn take(&mut self, size: u32, align: u32) -> Option<u32> {
        if self.free.is_empty() && !self.created {
            self.free.insert(APU_BASE, u32::MAX);
        }
        self.created = true;
        let (start, end, apu) = self.free.iter().find_map(|(&start, &end)| {
            let apu = start.checked_next_multiple_of(align)?;
            (apu.checked_add(size)? <= end).then_some((start, end, apu))
        })?;
        self.free.remove(&start);
        if start < apu {
            self.free.insert(start, apu);
        }
        if apu + size < end {
            self.free.insert(apu + size, end);
        }
        Some(apu)
    }

    fn give_back(&mut self, mut start: u32, mut end: u32) {
        if let Some((&before, &before_end)) = self.free.range(..start).next_back()
            && before_end == start
        {
            self.free.remove(&before);
            start = before;
        }
        if let Some(after_end) = self.free.remove(&end) {
            end = after_end;
        }
        self.free.insert(start, end);
    }
}

/// Why the APU heap could not give a block.
#[derive(Debug)]
enum HeapRefusal {
    /// No free device-address range fits the request.
    NoDeviceRange { size: usize, align: usize },
    /// The host allocator returned null for the block.
    HostAllocator { len_bytes: usize },
}

impl HeapRefusal {
    /// Reports the refusal. Called with no lock held: a host refusal is
    /// written to `crashes.log`, so its cause is on record if the title fails
    /// after it.
    fn report(&self) {
        match *self {
            Self::NoDeviceRange { size, align } => tracing::warn!(
                size,
                align,
                "no free APU device-address range fits the request"
            ),
            Self::HostAllocator { len_bytes } => tracing::warn!(
                len_bytes,
                "host allocator refused APU heap allocation"
            ),
        }
    }
}

/// Zeroed host memory and its device address.
fn heap_alloc(size: usize, align: usize, non_cached: bool) -> Result<(*mut u8, u32), HeapRefusal> {
    let fit = Layout::from_size_align(size.max(1), align.max(16))
        .ok()
        .and_then(|layout| {
            let apu = lock(&HEAP).take(
                u32::try_from(layout.size()).ok()?,
                u32::try_from(align).ok()?,
            )?;
            Some((layout, apu))
        });
    let Some((layout, apu)) = fit else {
        return Err(HeapRefusal::NoDeviceRange { size, align });
    };
    // SAFETY: non-zero size.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        lock(&HEAP).give_back(apu, apu + layout.size() as u32);
        return Err(HeapRefusal::HostAllocator {
            len_bytes: layout.size(),
        });
    }
    let locked = lock_audio_pages(ptr, layout.size());
    let backing = Arc::new(Backing {
        ptr,
        layout,
        locked,
    });
    let mut heap = lock(&HEAP);
    heap.blocks.insert(
        ptr as usize,
        Block {
            size,
            apu,
            backing,
            non_cached,
        },
    );
    heap.by_apu.insert(apu, ptr as usize);
    drop(heap);
    // The big ones are named in the log: they are the title's audio memory
    // given out of our allocator, which the memory line counts as ours.
    if size >= 32 << 20 {
        tracing::info!(mb = size >> 20, at = ?ptr, "audio memory for the title from our allocator");
    }
    Ok((ptr, apu))
}

fn heap_free(ptr: *mut u8) {
    let block = {
        let mut heap = lock(&HEAP);
        let Some(block) = heap.blocks.remove(&(ptr as usize)) else {
            return;
        };
        heap.by_apu.remove(&block.apu);
        heap.give_back(block.apu, block.apu + block.backing.layout.size() as u32);
        block
    };
    // Dropped outside `HEAP`; deallocation runs only once all retained
    // `HeapSlice` accesses finish.
    drop(block);
}


/// Whether APU heap blocks stay in the process's working set
/// (`LARP_AUDIO_LOCK=1`: yes). The title's XMA input and rings live on this
/// heap; when a long session has paged most of larp's committed memory out,
/// a burst of new voices (a camera move) waits on those pages and the mixer
/// misses its deadline, which is heard as crackle. Locking the heap keeps
/// those pages resident. Off until asked; at most 1 GiB is locked.
fn audio_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on("LARP_AUDIO_LOCK"))
}

#[cfg(any(windows, test))]
const AUDIO_LOCK_CAP: usize = 1 << 30;
// Keep extra working-set headroom while audio pages are locked so normal
// process growth does not crowd out VirtualLock.
#[cfg(any(windows, test))]
const AUDIO_LOCK_HEADROOM: usize = 64 << 20;

// Serialize the process-wide quota read/modify/write independently of
// HEAP. The decoder only needs HEAP and never waits on these host calls.
#[cfg(windows)]
static AUDIO_LOCKED: Mutex<AudioQuota> = Mutex::new(AudioQuota {
    held: 0,
    peak: 0,
    baseline: None,
});

#[cfg(any(windows, test))]
struct AudioQuota {
    held: usize,
    // Largest reservation covered by a successful resize since the last full release.
    peak: usize,
    baseline: Option<(usize, usize)>,
}

#[cfg(any(windows, test))]
impl AudioQuota {
    fn reserve(&mut self, size: usize) -> bool {
        if size > AUDIO_LOCK_CAP - self.held {
            return false;
        }
        self.held += size;
        true
    }

    fn needs_growth(&self) -> bool {
        self.baseline.is_none() || self.held > self.peak
    }

    fn limits(&self) -> Option<(usize, usize)> {
        let (base_min, base_max) = self.baseline?;
        let target = self.peak.max(self.held);
        let extra = if target == 0 {
            0
        } else {
            target.checked_add(AUDIO_LOCK_HEADROOM)?
        };
        let min = base_min.checked_add(extra)?;
        let max = base_max.max(base_min).checked_add(extra)?;
        Some((min, max))
    }

    #[cfg(windows)]
    fn resize(&mut self, growing: bool) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetProcessWorkingSetSize, SetProcessWorkingSetSize,
        };
        // SAFETY: pseudo-handle for this process, never closed.
        let process = unsafe { GetCurrentProcess() };
        if self.baseline.is_none() {
            if self.held == 0 {
                return;
            }
            let (mut min, mut max) = (0, 0);
            // SAFETY: two writable outputs and our own process.
            if unsafe { GetProcessWorkingSetSize(process, &mut min, &mut max) } == 0 {
                return;
            }
            self.baseline = Some((min, max));
        }
        if let Some((min, max)) = self.limits() {
            // SAFETY: the saved process quota plus at most AUDIO_LOCK_CAP + AUDIO_LOCK_HEADROOM.
            let ok = unsafe { SetProcessWorkingSetSize(process, min, max) } != 0;
            // Keep the baseline on failure so a retry cannot compound it.
            if ok {
                self.peak = self.held;
                if self.held == 0 {
                    self.baseline = None;
                }
            } else if growing {
                let error = std::io::Error::last_os_error();
                static RESIZE_REFUSED: std::sync::Once = std::sync::Once::new();
                RESIZE_REFUSED.call_once(|| {
                    tracing::warn!(
                        min_bytes = min,
                        max_bytes = max,
                        held_bytes = self.held,
                        %error,
                        "audio: SetProcessWorkingSetSize refused to grow working-set quota (said once)"
                    );
                });
            }
        }
    }

    // Returns whether the process working-set limits need restoring.
    fn release(&mut self, size: usize) -> bool {
        self.held -= size;
        if self.held != 0 {
            return false;
        }
        self.peak = 0;
        true
    }
}

#[cfg(windows)]
fn release_audio_quota(size: usize) {
    let mut quota = lock(&AUDIO_LOCKED);
    if quota.release(size) {
        quota.resize(false);
    }
}

fn lock_audio_pages(ptr: *mut u8, size: usize) -> bool {
    if !audio_lock() || size == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        let mut quota = lock(&AUDIO_LOCKED);
        if !quota.reserve(size) {
            static CAP: std::sync::Once = std::sync::Once::new();
            CAP.call_once(|| {
                tracing::warn!("audio: locked memory reached the 1 GiB limit (said once)")
            });
            return false;
        }
        if quota.needs_growth() {
            quota.resize(true);
        }
        drop(quota);
        // SAFETY: heap_alloc owns the new allocation of size bytes.
        if unsafe { windows_sys::Win32::System::Memory::VirtualLock(ptr.cast(), size) } == 0 {
            release_audio_quota(size);
            static REFUSED: std::sync::Once = std::sync::Once::new();
            REFUSED.call_once(|| {
                tracing::warn!("audio: Windows refused to lock audio memory (said once)")
            });
            return false;
        }
        if size >= (1 << 20) {
            static LOCKED: std::sync::Once = std::sync::Once::new();
            LOCKED.call_once(|| {
                tracing::info!(
                    size_bytes = size,
                    "LARP_AUDIO_LOCK: audio heap kept in the working set"
                )
            });
        }
        true
    }
    #[cfg(not(windows))]
    {
        let _ = ptr;
        false
    }
}

fn unlock_audio_pages(ptr: *mut u8, size: usize) {
    #[cfg(windows)]
    {
        // SAFETY: the last Backing owner releases a successfully locked block.
        unsafe { windows_sys::Win32::System::Memory::VirtualUnlock(ptr.cast(), size) };
        release_audio_quota(size);
    }
    #[cfg(not(windows))]
    {
        let _ = (ptr, size);
    }
}

/// Sizes the heap once, before anything is allocated from it. The console
/// reserves both parts up front; we allocate per block, so the sizes only
/// decide whether the call is valid.
// shortcut: the cached and non-cached sizes are not enforced as limits;
// enforce them if a title relies on running out.
pub extern "system" fn ApuCreateHeap(cached: u32, non_cached: u32) -> HRESULT {
    const ALREADY_ALLOCATED: HRESULT = 0x8ACA_0001_u32 as i32;
    if cached == 0 {
        return E_INVALIDARG;
    }
    let mut heap = lock(&HEAP);
    if heap.created {
        return ALREADY_ALLOCATED;
    }
    heap.created = true;
    heap.sizes = [cached, non_cached];
    heap.free.insert(APU_BASE, u32::MAX);
    S_OK
}

/// The host address of a device address, null outside the heap.
pub extern "system" fn ApuMapApuAddress(apu: u32) -> *mut c_void {
    heap_unmap(apu).map_or(std::ptr::null_mut(), |p| p.cast())
}

/// The device address of any byte of a heap block, 0 elsewhere.
fn heap_map(ptr: usize) -> u32 {
    let heap = lock(&HEAP);
    match heap.blocks.range(..=ptr).next_back() {
        Some((&start, block)) if ptr < start + block.size.max(1) => {
            block.apu + (ptr - start) as u32
        }
        _ => 0,
    }
}

/// The host address of a device address, if a heap block holds it.
fn heap_unmap(apu: u32) -> Option<*mut u8> {
    let heap = lock(&HEAP);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = &heap.blocks[&host];
    (apu < start.saturating_add(block.size.max(1) as u32))
        .then(|| (host + (apu - start) as usize) as *mut u8)
}

fn heap_range_fits(size: usize, offset: usize, len: usize) -> bool {
    offset.checked_add(len).is_some_and(|end| end <= size)
}

/// A retained sub-slice of a live APU heap allocation. Holding this keeps the
/// backing host memory allocated even if `ApuFree` runs concurrently.
struct HeapSlice {
    _backing: Arc<Backing>,
    ptr: *mut u8,
    len: usize,
}

impl HeapSlice {
    /// Borrows the retained range for reading, tied to `&self` so callers can
    /// never outlive `self._backing`.
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: `self._backing` keeps `[self.ptr, self.ptr + self.len)` live
        // and within the allocation (`heap_range_fits`).
        unsafe { std::slice::from_raw_parts(self.ptr.cast_const(), self.len) }
    }

    fn copy_into(&self, dst: &mut [u8]) {
        assert_eq!(self.len, dst.len());
        // SAFETY: `self._backing` keeps `self.ptr` live for `self.len` bytes and
        // `dst` is a distinct caller buffer.
        unsafe { std::ptr::copy_nonoverlapping(self.ptr.cast_const(), dst.as_mut_ptr(), self.len) };
    }

    fn write_at(&self, offset: usize, src: &[u8]) {
        assert!(heap_range_fits(self.len, offset, src.len()));
        // SAFETY: `self._backing` keeps `self.ptr` live and `offset + src.len() <= self.len`.
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), self.ptr.add(offset), src.len()) };
    }
}

/// `len` bytes of title memory at a device address, if one heap block holds
/// them all, keeping the backing allocation alive until the returned handle drops.
fn heap_slice(apu: u32, len: usize) -> Option<HeapSlice> {
    let heap = lock(&HEAP);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = &heap.blocks[&host];
    let offset = (apu - start) as usize;
    heap_range_fits(block.size, offset, len).then(|| HeapSlice {
        _backing: Arc::clone(&block.backing),
        // SAFETY: `heap_range_fits` guarantees `offset <= block.size <= layout.size()`.
        ptr: unsafe { block.backing.ptr.add(offset) },
        len,
    })
}

pub extern "system" fn ApuAlloc(
    out: *mut *mut c_void,
    apu: *mut u32,
    size: u32,
    align: u32,
    flags: u32,
) -> HRESULT {
    if out.is_null() || size == 0 || align < 4 || !align.is_power_of_two() {
        return E_INVALIDARG;
    }
    const NON_CACHED: u32 = 2;
    let (ptr, address) = match heap_alloc(size as usize, align as usize, flags & NON_CACHED != 0) {
        Ok(block) => block,
        Err(refusal) => {
            refusal.report();
            return E_OUTOFMEMORY;
        }
    };
    // SAFETY: checked non-null; optional out parameter checked below.
    unsafe {
        out.write(ptr.cast());
        if !apu.is_null() {
            apu.write(address);
        }
    }
    S_OK
}

/// `ApuHeapState`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApuHeapState {
    pub bytes_free: u32,
    pub bytes_allocated: u32,
    pub bytes_lost: u32,
    pub largest_free_block: u32,
    pub allocations: u32,
}

/// `ApuHeapGetState(state out, APU_ALLOC_CACHED or _NONCACHED)`: what the
/// title allocated from that heap; free is what is left of the size it
/// created the heap with (nothing for a heap made by the first
/// allocation), lost what blocks were rounded up by.
// shortcut: blocks are separate host allocations, so the free space is one
// block, as large as all of it.
pub extern "system" fn ApuHeapGetState(state: *mut ApuHeapState, flags: u32) -> HRESULT {
    const NOT_ALLOCATED: HRESULT = 0x8ACA_0002_u32 as i32;
    let non_cached = match flags {
        1 => false,
        2 => true,
        _ => return E_INVALIDARG,
    };
    if state.is_null() {
        return E_INVALIDARG;
    }
    let heap = lock(&HEAP);
    if !heap.created {
        return NOT_ALLOCATED;
    }
    let mut s = ApuHeapState::default();
    let mut used = 0u64;
    for block in heap.blocks.values().filter(|b| b.non_cached == non_cached) {
        s.allocations += 1;
        s.bytes_allocated = s.bytes_allocated.saturating_add(block.size as u32);
        s.bytes_lost = s.bytes_lost.saturating_add((block.backing.layout.size() - block.size) as u32);
        used += block.backing.layout.size() as u64;
    }
    s.bytes_free = u64::from(heap.sizes[usize::from(non_cached)]).saturating_sub(used) as u32;
    s.largest_free_block = s.bytes_free;
    // SAFETY: checked non-null.
    unsafe { state.write(s) };
    S_OK
}

pub extern "system" fn ApuFree(ptr: *mut c_void) {
    heap_free(ptr.cast());
}

pub extern "system" fn ApuMapVirtualAddress(ptr: *const c_void) -> u32 {
    heap_map(ptr as usize)
}

pub extern "system" fn ApuIsVirtualAddressValid(ptr: *const c_void, align: u32) -> bool {
    let apu = heap_map(ptr as usize);
    apu != 0 && (align == 0 || apu.is_multiple_of(align))
}

// SHAPE context arrays.

/// Six counts (rate conversion, EQ/compression, filter/volume, DMA, XMA,
/// PCM), then the six arrays and their device addresses.
#[repr(C, packed)]
pub struct ShapeContexts {
    counts: [u32; 6],
    arrays: [*mut c_void; 6],
    apu: [u32; 6],
}

/// Bytes per context: rate conversion, DMA and XMA as fmod clears them;
/// the others (not seen yet) get a generous upper bound.
const CONTEXT_BYTES: [usize; 6] = [32, 256, 256, 16, 64, 256];

static CONTEXTS: Mutex<Option<[usize; 6]>> = Mutex::new(None);

pub extern "system" fn AcpHalAllocateShapeContexts(contexts: *mut ShapeContexts) -> HRESULT {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    let mut allocated = lock(&CONTEXTS);
    if allocated.is_some() {
        return E_FAIL;
    }
    // SAFETY: the title passes its request; packed fields are copied out.
    let counts = unsafe { std::ptr::addr_of!((*contexts).counts).read_unaligned() };
    let mut arrays: [*mut c_void; 6] = [std::ptr::null_mut(); 6];
    let mut addresses = [0u32; 6];
    for i in 0..6 {
        if counts[i] == 0 {
            continue;
        }
        let (ptr, apu) = match heap_alloc(counts[i] as usize * CONTEXT_BYTES[i], 256, false) {
            Ok(block) => block,
            Err(refusal) => {
                arrays.iter().for_each(|&p| heap_free(p.cast()));
                drop(allocated);
                refusal.report();
                return E_OUTOFMEMORY;
            }
        };
        (arrays[i], addresses[i]) = (ptr.cast(), apu);
    }
    // SAFETY: as above.
    unsafe {
        std::ptr::addr_of_mut!((*contexts).arrays).write_unaligned(arrays);
        std::ptr::addr_of_mut!((*contexts).apu).write_unaligned(addresses);
    }
    *allocated = Some(arrays.map(|p| p as usize));
    let pool = BufferPool::new(counts[4] as usize);
    let previous = std::mem::replace(&mut *lock(&BUFFERS), pool);
    drop(previous);
    let mut xma = XMA.write().unwrap_or_else(|e| e.into_inner());
    xma.array = arrays[4] as usize;
    xma.slots = (0..counts[4]).map(|_| Slot::default()).collect();
    S_OK
}

pub extern "system" fn AcpHalReleaseShapeContexts() -> HRESULT {
    match lock(&CONTEXTS).take() {
        Some(arrays) => {
            *XMA.write().unwrap_or_else(|e| e.into_inner()) = Xma::EMPTY;
            lock(&CARRIES).kept.clear();
            lock(&SEEN_FLOWGRAPHS).clear();
            let previous = std::mem::take(&mut *lock(&BUFFERS));
            drop(previous);
            arrays.iter().for_each(|&p| heap_free(p as *mut u8));
            S_OK
        }
        None => E_FAIL,
    }
}

// The XMA decoder.
//
// An XMA context (16 words in the shared context array) names up to two
// input buffers of 2 KiB packets, a ring of 256-byte output blocks the
// hardware fills with 16-bit PCM, and the read offset the title advances
// by command. Words and bit fields, as titles write them:
// 0: input 0 size in packets (0-11), loop count (12-19, 255 forever),
//    valid inputs (20-21), output size in blocks (22-26), write block
//    (27-31, hardware);
// 1: input 1 size (0-11), loop end subframe (12-13), loop start subframes
//    to skip (17-19), subframes to skip at the start (24-26), sample rate
//    (27-28: 24, 32, 44.1, 48 kHz), stereo (29), output writable (31);
// 2: read position in bits (0-25), error status (26-30), error (31);
// 3: loop start in bits (0-25); 4: loop end in bits (0-25), current input
//    (31); 5, 6: input addresses; 7: output address; 8: overlap buffer;
//    9: read block (0-4).
// Titles read back only the write block, "writable" and the read block,
// and take whatever lies between read and write.
//
// The overlap buffer (word 8) is how one voice's consecutive contexts go
// on from each other: the title copies it from one to the next. A context
// with one keeps what its decoder carries when its input runs out, instead
// of flushing it into the output; a context enabled with one written so
// goes on from it, so the seam is not decoded from a cold state.
//
// The title sizes the buffer for the hardware's own state, which need not
// hold our decoder's carry (half a frame per channel, 2 KiB stereo):
// writing it all could run past the buffer into the title's memory, or not
// fit the buffer's heap block and be lost. So the carry itself stays with
// us, and the buffer holds only a small marker naming it
// (`CARRY_MARK_BYTES`): whether the title passes the buffer's address on or
// copies its bytes, the marker reaches the next context.
//
// shortcut: a voice that ends on a context with an overlap buffer loses
// its last half frame (5 ms at 48 kHz), which the next context would have
// added to.

use larp_formats::xma;

const ENABLE_XMA: u32 = 5;
const ENABLE_XMAS: u32 = 6;
const DISABLE_XMA: u32 = 7;
const DISABLE_XMAS: u32 = 8;
const ADVANCE_XMA_READ: u32 = 18;

const BLOCK_BYTES: usize = 256;
const SAMPLES_PER_BLOCK: usize = BLOCK_BYTES / 2;
/// Error status: the input ran out.
const INPUT_INVALID: u32 = 4;

/// The marker in an overlap buffer: a tag, the channel count, three bytes
/// unused, then the key of the carry we keep for it.
const CARRY_TAG: [u8; 4] = *b"VXO2";
const CARRY_MARK_BYTES: usize = 16;
/// Carries kept at most; past this the oldest go (a voice that never went
/// on from its buffer).
const CARRIES_KEPT: usize = 1024;

/// The carries named by overlap-buffer markers, by key; keys only grow, so
/// the first is the oldest.
struct Carries {
    next: u64,
    kept: BTreeMap<u64, xma::Carry>,
}

static CARRIES: Mutex<Carries> = Mutex::new(Carries { next: 1, kept: BTreeMap::new() });

/// The key a marker names, if `bytes` hold one for `channels`.
fn carry_mark(bytes: &[u8], channels: usize) -> Option<u64> {
    (bytes[..4] == CARRY_TAG && usize::from(bytes[4]) == channels)
        .then(|| u64::from_le_bytes(bytes[8..16].try_into().unwrap()))
}

/// Keeps what `decoder` carries for the context's overlap buffer: whether
/// it was kept (there is a buffer, in the heap, with room for the marker).
fn save_carry(context: ContextWords, decoder: &xma::Decoder) -> bool {
    let address = context.get(8);
    let channels = decoder.channels();
    if address == 0 {
        return false;
    }
    let Some(out) = heap_slice(address, CARRY_MARK_BYTES) else {
        return false;
    };
    let mut buf = [0u8; CARRY_MARK_BYTES];
    out.copy_into(&mut buf);
    let mut carries = lock(&CARRIES);
    // A marker already there names a carry nobody went on from: replaced.
    if let Some(old) = carry_mark(&buf, channels) {
        carries.kept.remove(&old);
    }
    let key = carries.next;
    carries.next += 1;
    carries.kept.insert(key, decoder.carry());
    while carries.kept.len() > CARRIES_KEPT {
        carries.kept.pop_first();
    }
    buf[..4].copy_from_slice(&CARRY_TAG);
    buf[4] = channels as u8;
    buf[5..8].fill(0);
    buf[8..16].copy_from_slice(&key.to_le_bytes());
    out.write_at(0, &buf);
    true
}

/// A decoder that goes on from the carry the context's overlap buffer
/// names, if a context of the same channels kept one there; the marker is
/// cleared and the carry dropped, so a buffer is gone on from once.
fn resume_carry(context: ContextWords, channels: usize, rate: u32) -> Option<xma::Decoder> {
    let address = context.get(8);
    if address == 0 {
        return None;
    }
    let bytes = heap_slice(address, CARRY_MARK_BYTES)?;
    let mut buf = [0u8; CARRY_MARK_BYTES];
    bytes.copy_into(&mut buf);
    let key = carry_mark(&buf, channels)?;
    bytes.write_at(0, &[0u8; 4]);
    let carry = lock(&CARRIES).kept.remove(&key)?;
    let mut decoder = xma::Decoder::new(channels, rate);
    decoder.resume(&carry).then_some(decoder)
}

/// Only samples awaiting publication belong to a voice and survive turns.
/// Decoder overlap history lives separately in [`CARRIES`].
struct VoiceBuffers {
    pcm: VecDeque<i16>,
}

impl VoiceBuffers {
    fn new() -> Self {
        Self {
            // A complete stereo frame plus a partial output block.
            pcm: VecDeque::with_capacity(2 * xma::FRAME_SAMPLES + SAMPLES_PER_BLOCK),
        }
    }

    fn clear(&mut self) {
        self.pcm.clear();
    }
}

/// A worker's temporary compressed frame and decoded samples. A frame's
/// samples are copied to the voice's queue before it can visit another
/// voice. Every worker owns its own storage; neither a voice nor the
/// buffer pool retains it. Allocate once for the largest valid frame.
struct DecodeScratch {
    samples: Vec<i16>,
    frame: Vec<u8>,
}

impl DecodeScratch {
    fn new() -> Self {
        Self {
            samples: Vec::with_capacity(2 * xma::FRAME_SAMPLES),
            frame: Vec::with_capacity(xma::MAX_FRAME_BYTES),
        }
    }

    fn clear(&mut self) {
        self.samples.clear();
        self.frame.clear();
    }
}

/// Sized once with the context array; no growth while returning voices.
#[derive(Default)]
struct BufferPool {
    free: Vec<VoiceBuffers>,
    limit: usize,
}

impl BufferPool {
    fn new(limit: usize) -> Self {
        Self { free: Vec::with_capacity(limit), limit }
    }

    fn put(&mut self, buffers: VoiceBuffers) -> Option<VoiceBuffers> {
        if self.free.len() == self.limit {
            Some(buffers)
        } else {
            self.free.push(buffers);
            None
        }
    }
}

static BUFFERS: Mutex<BufferPool> = Mutex::new(BufferPool { free: Vec::new(), limit: 0 });

fn take_buffers() -> VoiceBuffers {
    let buffers = lock(&BUFFERS).free.pop();
    // First use allocates outside the pool lock; later activations reuse storage.
    buffers.unwrap_or_else(VoiceBuffers::new)
}

fn give_buffers(mut buffers: VoiceBuffers) {
    buffers.clear();
    let excess = lock(&BUFFERS).put(buffers);
    // Teardown or excess buffers are freed outside the pool lock.
    drop(excess);
}

struct Voice {
    // Don't reserve the decoder's coefficient/output arrays for every
    // inactive context. Allocate once on the first frame or a valid carry,
    // retain it for the voice's lifetime, and drop it on disable/re-enable.
    decoder: Option<Box<xma::Decoder>>,
    #[cfg(feature = "xma-packet-cursor")]
    packet_cursor: xma::PacketCursor,
    pcm: VecDeque<i16>,
    /// Samples per channel still to drop (start or loop subframe skips).
    skip: usize,
    ended: bool,
    trace: Trace,
}

#[cfg(feature = "xma-packet-cursor")]
#[inline]
fn reset_packet_cursor(voice: &mut Voice) {
    voice.packet_cursor = xma::PacketCursor::default();
}

#[cfg(not(feature = "xma-packet-cursor"))]
#[inline]
fn reset_packet_cursor(_: &mut Voice) {}


const SLOT_INACTIVE: u8 = 0;
const SLOT_ACTIVE: u8 = 1;
const SLOT_DRAINED: u8 = 2;

/// What a voice did, for the debug log when it is disabled.
struct Trace {
    since: Instant,
    /// Samples per channel written to the ring.
    produced: usize,
    frames: u32,
    bad_frames: u32,
    /// The loudest sample written.
    peak: i16,
    /// Elapsed time after enabling when the input ran out. Keep Duration
    /// compact in the slot; convert to milliseconds only in the log.
    input_ended: Option<Duration>,
}

impl Trace {
    fn input_ended_ms(&self) -> Option<u128> {
        self.input_ended.map(|elapsed| elapsed.as_millis())
    }
}

/// Counts read commands independently of the decoder's state.
#[derive(Clone, Copy, Default)]
struct Taken {
    blocks: usize,
    takes: u32,
    partial_takes: u32,
}

/// The mixer's read command must not wait for decoding: it only takes
/// `ring`, held only for live context snapshots and masked word updates.
/// All Rust accesses to shared context words use it, so that a snapshot is
/// of one moment; the title, which does not know it, is why each word is
/// changed in one step ([`Context::set_field`]). Decoding uses a local
/// snapshot. A decoder pass takes `voice` for one block before moving to
/// the next context, so an empty voice gets a turn before another is filled.
/// When both locks are needed, take `voice` before `ring`.
/// Scheduling ported from the 67a25de source snapshot; decoder semantics,
/// overlap carry, input refill and ring-boundary fixes remain ours.
#[repr(align(64))]
#[derive(Default)]
struct Slot {
    voice: Mutex<Option<Voice>>,
    ring: Mutex<Taken>,
    /// Lock-free state (`SLOT_INACTIVE` / `SLOT_ACTIVE` / `SLOT_DRAINED`) so
    /// `pump` and `voice_log` skip idle slots without locking `voice`.
    state: AtomicU8,
}

struct Xma {
    /// Host address of the context array.
    array: usize,
    /// One entry per context, with separate decoding and ring locks.
    slots: Vec<Slot>,
}

impl Xma {
    const EMPTY: Xma = Xma {
        array: 0,
        slots: Vec::new(),
    };
}

/// Written only when the context arrays are allocated or released.
static XMA: RwLock<Xma> = RwLock::new(Xma::EMPTY);

fn xma() -> RwLockReadGuard<'static, Xma> {
    XMA.read().unwrap_or_else(|e| e.into_inner())
}

/// A context's words in title memory.
#[derive(Clone, Copy)]
struct Context(*mut u32);

impl Context {
    /// A word, which the title reads and writes meanwhile, as the
    /// hardware's: `ring` orders our own threads only.
    fn word(&self, word: usize) -> &AtomicU32 {
        // SAFETY: inside the context array (contexts of 64 bytes, aligned to
        // that), which outlives its contexts; only accessed atomically here.
        unsafe { AtomicU32::from_ptr(self.0.add(word)) }
    }

    fn get(self, word: usize) -> u32 {
        // Acquire: pairs with the title's store of the word, behind the
        // input it names.
        self.word(word).load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn set(self, word: usize, value: u32) {
        self.word(word).store(value, Ordering::Release);
    }

    fn field(self, word: usize, shift: u32, bits: u32) -> u32 {
        (self.get(word) >> shift) & ((1 << bits) - 1)
    }

    /// Changes this field's bits and no other, in one step: the title sets
    /// bits of the same word meanwhile, such as the valid bit of the input it
    /// has just filled (word 0) while the decoder clears the other one's.
    /// Read and written back in two steps, the word lost a bit set between
    /// them, and that input was never played.
    fn set_field(self, word: usize, shift: u32, bits: u32, value: u32) {
        let mask = ((1u32 << bits) - 1) << shift;
        // Release: pairs with the title's load of the word, which then reads
        // the samples in front of a write position. Acquire as in `get`.
        let _ = self.word(word).fetch_update(Ordering::AcqRel, Ordering::Acquire, |now| {
            Some((now & !mask) | ((value << shift) & mask))
        });
    }

    /// The caller holds this slot's ring lock. Copying all words here
    /// also makes diagnostic reads use the same synchronization protocol.
    fn snapshot(self, _ring: &MutexGuard<'_, Taken>) -> ContextWords {
        ContextWords(std::array::from_fn(|word| self.get(word)))
    }
}

/// A worker's private view of the shared words, captured under `ring`.
/// Different fields in a word are still the same memory location: the
/// mixer's writable-bit update conflicts with an unguarded format read.
#[derive(Clone, Copy)]
struct ContextWords([u32; 16]);

impl ContextWords {
    fn get(&self, word: usize) -> u32 {
        self.0[word]
    }

    fn field(&self, word: usize, shift: u32, bits: u32) -> u32 {
        (self.get(word) >> shift) & ((1 << bits) - 1)
    }

    fn set_field(&mut self, word: usize, shift: u32, bits: u32, value: u32) {
        let mask = ((1u32 << bits) - 1) << shift;
        self.0[word] = (self.get(word) & !mask) | ((value << shift) & mask);
    }

    fn channels(&self) -> usize {
        1 + self.field(1, 29, 1) as usize
    }

    fn rate(&self) -> u32 {
        const RATES: [u32; 4] = [24_000, 32_000, 44_100, 48_000];
        RATES[self.field(1, 27, 2) as usize]
    }
}

/// Decode from a private snapshot without holding `ring`. Changes to
/// cursor/error/input state are applied immediately, but only their bit
/// fields are merged into the live words under the short ring lock.
/// Never write back a whole stale snapshot over the mixer's updates.
struct DecoderContext<'a> {
    live: Context,
    words: ContextWords,
    ring: &'a Mutex<Taken>,
}

impl<'a> DecoderContext<'a> {
    fn new(live: Context, ring: &'a Mutex<Taken>) -> Self {
        let words = live.snapshot(&lock(ring));
        Self { live, words, ring }
    }

    fn get(&self, word: usize) -> u32 {
        self.words.get(word)
    }

    fn field(&self, word: usize, shift: u32, bits: u32) -> u32 {
        self.words.field(word, shift, bits)
    }

    fn channels(&self) -> usize {
        self.words.channels()
    }

    fn rate(&self) -> u32 {
        self.words.rate()
    }

    fn set_field(&mut self, word: usize, shift: u32, bits: u32, value: u32) {
        self.words.set_field(word, shift, bits, value);
        let _ring = lock(self.ring);
        // Word 0 is shared too: the mixer reads its ring-size field while
        // decoding changes its input-valid bits or loop count.
        self.live.set_field(word, shift, bits, value);
    }
}

impl Xma {
    fn context(&self, index: u32) -> Option<Context> {
        ((index as usize) < self.slots.len() && self.array != 0)
            .then(|| Context((self.array + index as usize * 64) as *mut u32))
    }

    fn enable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let mut voice = lock(&slot.voice);
        let words = {
            let mut ring = lock(&slot.ring);
            context.set_field(2, 26, 6, 0);
            *ring = Taken::default();
            context.snapshot(&ring)
        };
        tracing::debug!(
            index,
            words = ?words.0[..10].iter().map(|w| format!("{w:08x}")).collect::<Vec<_>>(),
            "XMA voice enabled"
        );
        #[cfg(feature = "diagnostics")]
        dump_input(index, words);
        // Going on from the context before it, if that one kept its carry.
        let channels = words.channels();
        let decoder = resume_carry(words, channels, words.rate()).map(Box::new);
        if decoder.is_some() {
            tracing::debug!(index, "XMA voice goes on from its overlap buffer");
        }
        let mut buffers = match voice.take() {
            Some(old) => VoiceBuffers { pcm: old.pcm },
            None => take_buffers(),
        };
        buffers.clear();
        let VoiceBuffers { pcm } = buffers;
        *voice = Some(Voice {
            decoder,
            #[cfg(feature = "xma-packet-cursor")]
            packet_cursor: xma::PacketCursor::default(),
            pcm,
            skip: words.field(1, 24, 3) as usize * xma::SUBFRAME_SAMPLES,
            ended: false,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                input_ended: None,
            },
        });
        slot.state.store(SLOT_ACTIVE, Ordering::Release);
        drop(voice);
        wake_decoder_slot(index);
    }

    fn disable(&self, index: u32) {
        let Some(context) = self.context(index) else {
            return;
        };
        let slot = &self.slots[index as usize];
        let (voice, taken, words) = {
            let mut voice = lock(&slot.voice);
            let ring = lock(&slot.ring);
            slot.state.store(SLOT_INACTIVE, Ordering::Release);
            (voice.take(), *ring, context.snapshot(&ring))
        };
        let Some(voice) = voice else {
            return;
        };
        let t = &voice.trace;
        tracing::debug!(
            index,
            ms = t.since.elapsed().as_millis(),
            produced = t.produced,
            taken = taken.blocks * SAMPLES_PER_BLOCK / words.channels(),
            takes = taken.takes,
            partial_takes = taken.partial_takes,
            frames = t.frames,
            bad_frames = t.bad_frames,
            peak = t.peak,
            input_ended_ms = ?t.input_ended_ms(),
            read_bit = words.field(2, 0, 26),
            input_bits = words.field(0, 0, 12) * xma::PACKET_BYTES as u32 * 8,
            "XMA voice disabled"
        );
        give_buffers(VoiceBuffers { pcm: voice.pcm });
    }

    /// Moves the title's read block on, which frees output space, without
    /// touching the process-global decoder worker pool.
    fn advance_read_no_wake(&self, index: u32, blocks: u32) -> bool {
        let Some(context) = self.context(index) else {
            return false;
        };
        // Only short context snapshots/updates share this lock. The
        // decoder never holds it over decoding or copying output samples.
        let mut taken = lock(&self.slots[index as usize].ring);
        let size = context.field(0, 22, 5).max(1);
        // The count is the title's: reduced first, so the sum stays small.
        let read = (context.field(9, 0, 5) + blocks % size) % size;
        context.set_field(9, 0, 5, read);
        if blocks > 0 {
            context.set_field(1, 31, 1, 1);
        }
        taken.blocks += blocks as usize;
        taken.takes += 1;
        taken.partial_takes += u32::from(blocks < size);
        true
    }

    /// Moves the title's read block on, which frees output space.
    fn advance_read(&self, index: u32, blocks: u32) {
        if self.advance_read_no_wake(index, blocks) {
            wake_decoder_slot(index);
        }
    }

    /// Fill enabled contexts one block per round, releasing the voice's
    /// lock between blocks. Reuse the worker's list between passes.
    #[cfg(test)]
    fn pump(&self, busy: &mut Vec<u32>, scratch: &mut DecodeScratch) {
        self.pump_partition(busy, scratch, 0, 1);
    }

    /// Fill the enabled contexts belonging to `worker_id` out of `workers`
    /// (`index % workers == worker_id`), releasing each voice's lock between
    /// blocks so concurrent workers never contend on the same slot.
    fn pump_partition(
        &self,
        busy: &mut Vec<u32>,
        scratch: &mut DecodeScratch,
        worker_id: usize,
        workers: usize,
    ) -> bool {
        if self.array == 0 {
            return false;
        }
        let start = Instant::now();
        busy.clear();
        busy.extend((worker_id..self.slots.len()).step_by(workers).filter_map(|i| {
            (self.slots[i].state.load(Ordering::Acquire) != SLOT_INACTIVE).then_some(i as u32)
        }));
        let has_non_inactive_slots = !busy.is_empty();
        let mut active = 0;
        let mut first = true;
        while !busy.is_empty() {
            busy.retain(|&index| {
                let Some(context) = self.context(index) else {
                    return false;
                };
                let slot = &self.slots[index as usize];
                let state = slot.state.load(Ordering::Acquire);
                if state == SLOT_INACTIVE {
                    return false;
                }
                if state == SLOT_DRAINED {
                    let ring = lock(&slot.ring);
                    if context.field(0, 20, 2) == 0 {
                        return false;
                    }
                    drop(ring);
                }
                let mut voice = lock(&slot.voice);
                let Some(voice) = &mut *voice else {
                    return false;
                };
                active += u32::from(first);
                let more = step(context, voice, &slot.ring, scratch);
                let next_state = if voice.ended && voice.pcm.is_empty() {
                    SLOT_DRAINED
                } else {
                    SLOT_ACTIVE
                };
                slot.state.store(next_state, Ordering::Release);
                more
            });
            first = false;
        }
        let took = start.elapsed();
        if took.as_millis() >= 4 {
            tracing::debug!(active, ms = took.as_millis(), "slow XMA decoding pass");
        }
        has_non_inactive_slots
    }
}

/// Computes the output block device address without `u32` truncation wraparound.
fn step_output_address(base: u32, write: u32) -> Option<u32> {
    write
        .checked_mul(BLOCK_BYTES as u32)
        .and_then(|offset| base.checked_add(offset))
}

/// Write the private PCM queue's at-most-two spans as one complete block.
/// Keep the retained output allocation and publication protocol unchanged;
/// no title/source alias is introduced by avoiding the temporary byte block.
fn write_pcm_block(out: &HeapSlice, first: &[i16], second: &[i16], mut peak: i16) -> i16 {
    assert_eq!(out.len, BLOCK_BYTES);
    assert!(first.len() <= SAMPLES_PER_BLOCK && second.len() <= SAMPLES_PER_BLOCK - first.len());
    #[cfg(target_endian = "little")]
    if first.len() + second.len() == SAMPLES_PER_BLOCK {
        fn bytes(samples: &[i16]) -> &[u8] {
            // SAFETY: i16 has no padding; every initialized byte of these
            // private PCM slices is readable as u8. No mutable borrow.
            unsafe { std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), size_of_val(samples)) }
        }
        let peak = first.iter().chain(second).fold(peak, |p, v| p.max(v.saturating_abs()));
        if !first.is_empty() {
            out.write_at(0, bytes(first));
        }
        if !second.is_empty() {
            out.write_at(size_of_val(first), bytes(second));
        }
        return peak;
    }

    // Final partial blocks keep the single padded write. This is also the
    // endian-independent fallback: the output is always little-endian PCM.
    let mut pcm_bytes = [0u8; BLOCK_BYTES];
    let (a, b) = pcm_bytes.as_chunks_mut::<2>().0.split_at_mut(first.len());
    for (pair, &sample) in a.iter_mut().zip(first) {
        peak = peak.max(sample.saturating_abs());
        *pair = sample.to_le_bytes();
    }
    for (pair, &sample) in b.iter_mut().zip(second) {
        peak = peak.max(sample.saturating_abs());
        *pair = sample.to_le_bytes();
    }
    out.write_at(0, &pcm_bytes);
    peak
}

/// Decode and publish at most one output block. The mixer can advance its
/// read position throughout decoding; shared words are read from a snapshot.
fn step(
    context: Context,
    voice: &mut Voice,
    ring: &Mutex<Taken>,
    scratch: &mut DecodeScratch,
) -> bool {
    let mut decoding = DecoderContext::new(context, ring);
    let size = decoding.field(0, 22, 5);
    if size == 0 || decoding.field(1, 31, 1) == 0 {
        return false;
    }
    // Preserve complete-block publication and the bounded empty-step guard
    // for skipped frames, input boundaries and malformed looping streams.
    for _ in 0..8 {
        if voice.pcm.len() >= SAMPLES_PER_BLOCK || !decode(&mut decoding, voice, scratch) {
            break;
        }
    }
    if voice.pcm.is_empty() || (voice.pcm.len() < SAMPLES_PER_BLOCK && !voice.ended) {
        return false;
    }
    // Keep our out-of-range ring-offset fix. Only the decoder moves this
    // write position; samples are ready before the ring lock is taken.
    let write = decoding.field(0, 27, 5) % size;
    let Some(address) = step_output_address(decoding.get(7), write) else {
        return false;
    };
    let Some(out) = heap_slice(address, BLOCK_BYTES) else {
        return false;
    };
    let take = voice.pcm.len().min(SAMPLES_PER_BLOCK);
    let (s0, s1) = voice.pcm.as_slices();
    let n0 = take.min(s0.len());
    let n1 = take - n0;
    voice.trace.peak = write_pcm_block(&out, &s0[..n0], &s1[..n1], voice.trace.peak);
    voice.pcm.drain(..take);
    voice.trace.produced += SAMPLES_PER_BLOCK / decoding.channels();
    publish(context, size, (write + 1) % size, ring);
    true
}

/// Recheck the live read position. A mixer read during decoding may have
/// freed room, so using the snapshot here could lose that update.
fn publish(context: Context, size: u32, write: u32, ring: &Mutex<Taken>) {
    let _ring = lock(ring);
    context.set_field(0, 27, 5, write);
    // Keep our read-offset wrap fix too: an out-of-range read block must
    // not leave a looping stream filling forever.
    if write == context.field(9, 0, 5) % size {
        context.set_field(1, 31, 1, 0);
    }
}

/// Decodes the next frame of the current input into `voice.pcm`; false
/// when there is nothing left to decode.
fn decode(context: &mut DecoderContext<'_>, voice: &mut Voice, scratch: &mut DecodeScratch) -> bool {
    // All exits leave the storage reusable, with no logical samples or
    // partial compressed frame from the previous voice.
    scratch.clear();
    let valid = context.field(0, 20, 2);
    if voice.ended {
        // The title can refill either input while the context stays enabled.
        // Flush the previous tail once and leave the ring idle until a valid
        // buffer is published. The decoder resets its overlap when flushed.
        if valid == 0 {
            return false;
        }
        voice.ended = false;
        if context.field(2, 26, 5) == INPUT_INVALID {
            context.set_field(2, 26, 6, 0);
        }
    }
    let channels = context.channels();
    let mut current = context.field(4, 31, 1);
    if valid & (1 << current) == 0 {
        // A refill can reuse the same storage and bit offset.
        reset_packet_cursor(voice);
        if valid & (1 << (1 - current)) == 0 {
            // Out of input: what the decoder carries goes to the overlap
            // buffer for the context after this one (the decoder keeps it
            // too, should the title refill this one); without a buffer, the
            // overlap tail, then nothing.
            if let Some(decoder) = &mut voice.decoder
                && !save_carry(context.words, decoder)
            {
                decoder.flush(&mut scratch.samples);
                voice.pcm.extend(&scratch.samples);
                scratch.samples.clear();
            }
            voice.ended = true;
            voice.trace.input_ended = Some(voice.trace.since.elapsed());
            context.set_field(2, 26, 5, INPUT_INVALID);
            context.set_field(2, 31, 1, 1);
            return !voice.pcm.is_empty();
        }
        current = 1 - current;
        context.set_field(4, 31, 1, current);
        context.set_field(2, 0, 26, 0);
    }
    let (address, packets) = match current {
        0 => (context.get(5), context.field(0, 0, 12)),
        _ => (context.get(6), context.field(1, 0, 12)),
    };
    let Some(data_slice) = heap_slice(address & !0x7ff, packets as usize * xma::PACKET_BYTES) else {
        reset_packet_cursor(voice);
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    let data = data_slice.as_bytes();
    let mut at = context.field(2, 0, 26) as usize;
    if at < 32 {
        at = 32 + xma::packet(data, 0).map_or(0, |p| p.first_frame_bit as usize);
    }
    #[cfg(feature = "xma-packet-cursor")]
    let frame = voice.packet_cursor.read_frame_into(data, at, &mut scratch.frame);
    #[cfg(not(feature = "xma-packet-cursor"))]
    let frame = xma::read_frame_into(data, at, &mut scratch.frame);
    let Some(frame) = frame else {
        // A truncated frame may have copied a partial payload. Never
        // carry its logical contents into another voice's turn.
        scratch.frame.clear();
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    let decoder = voice.decoder.get_or_insert_with(|| {
        Box::new(xma::Decoder::new(channels, context.rate()))
    });
    voice.trace.frames += 1;
    if let Err(e) = decoder.decode(&scratch.frame, frame.bits, &mut scratch.samples) {
        voice.trace.bad_frames += 1;
        if voice.trace.bad_frames <= 2 {
            tracing::debug!(
                at,
                bits = frame.bits,
                head = ?&scratch.frame[..scratch.frame.len().min(8)],
                %e,
                "XMA frame did not decode"
            );
        }
    }
    let mut next = frame.next.unwrap_or(0);
    let loops = context.field(0, 12, 8);
    let loop_end = context.field(4, 0, 26) as usize;
    let ends_loop = loop_end != 0
        && (frame.start == loop_end
            || (frame.start < loop_end && frame.next.is_none_or(|n| loop_end < n)));
    let looping = loops > 0 && ends_loop;
    if looping {
        reset_packet_cursor(voice);
        let keep = (context.field(1, 12, 2) as usize + 1) * xma::SUBFRAME_SAMPLES * channels;
        scratch.samples.truncate(keep);
        next = context.field(3, 0, 26) as usize;
        if loops != 255 {
            context.set_field(0, 12, 8, loops - 1);
        }
    }
    // What is still to skip is this frame's (the stream's first, or a
    // loop's first when it is its last too).
    let skip = (voice.skip * channels).min(scratch.samples.len());
    voice.skip -= skip / channels;
    voice.pcm.extend(&scratch.samples[skip..]);
    scratch.clear();
    if looping {
        // The loop's own skip is of its first frame, decoded next: not of
        // this one, its last.
        voice.skip = context.field(1, 17, 3) as usize * xma::SUBFRAME_SAMPLES;
    }
    if next == 0 {
        context.set_field(0, 20 + current, 1, 0);
    }
    context.set_field(2, 0, 26, next as u32);
    true
}

/// `LARP_XMA_DUMP=<dir>`: saves the context words (`<n>-<index>.ctx`)
/// and input buffer 0 (`.xma`) of the first 32 voices enabled, to test
/// the decoder on a title's streams outside the title.
#[cfg(feature = "diagnostics")]
fn dump_input(index: u32, context: ContextWords) {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let Some(dir) = std::env::var_os("LARP_XMA_DUMP") else {
        return;
    };
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n >= 32 {
        return;
    }
    let dir = std::path::PathBuf::from(dir);
    let words: Vec<u8> = (0..16).flat_map(|w| context.get(w).to_le_bytes()).collect();
    let input = heap_slice(
        context.get(5) & !0x7ff,
        context.field(0, 0, 12) as usize * xma::PACKET_BYTES,
    );
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("{n:02}-{index}.ctx")), words);
    let _ = std::fs::write(
        dir.join(format!("{n:02}-{index}.xma")),
        input.as_ref().map_or(&[][..], HeapSlice::as_bytes),
    );
}

/// The ms of `LARP_VOICE_LOG=<ms>`, shared with the Opus decoder's log.
#[cfg(feature = "diagnostics")]
pub(crate) fn voice_log_ms() -> Option<u128> {
    static MS: OnceLock<Option<u128>> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LARP_VOICE_LOG")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&ms| ms > 0)
    })
}

/// `LARP_VOICE_LOG=<ms>`: every `ms`, a line per enabled voice with the
/// samples per channel decoded into its ring and taken from it by the title
/// since it was enabled. A voice heard while these stand still would hold a
/// lip sync clip that follows its play position.
#[cfg(feature = "diagnostics")]
fn voice_log(xma: &Xma) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Some(ms) = voice_log_ms() else {
        return;
    };
    let mut last = lock(&LAST);
    if last.is_some_and(|t| t.elapsed().as_millis() < ms) {
        return;
    }
    *last = Some(Instant::now());
    drop(last);
    for (index, slot) in xma.slots.iter().enumerate() {
        if slot.state.load(Ordering::Acquire) == SLOT_INACTIVE {
            continue;
        }
        let Some(context) = xma.context(index as u32) else {
            continue;
        };
        let voice = lock(&slot.voice);
        let Some(voice) = voice.as_ref() else {
            continue;
        };
        let (taken, words) = {
            let ring = lock(&slot.ring);
            (*ring, context.snapshot(&ring))
        };
        let taken = taken.blocks * SAMPLES_PER_BLOCK / words.channels();
        tracing::info!(
            index,
            ms = voice.trace.since.elapsed().as_millis(),
            produced = voice.trace.produced,
            taken,
            read_bit = words.field(2, 0, 26),
            ended = voice.ended,
            "XMA voice position"
        );
    }
}

/// Whether sound threads enter Windows' `"Pro Audio"` MMCSS class
/// (`LARP_SOUND_THREADS=0|off` disables).
fn parse_sound_threads(raw: Option<&str>) -> bool {
    raw.map(larp_core::switch::unquoted)
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

pub(crate) fn sound_threads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var_os("LARP_SOUND_THREADS");
        let on = parse_sound_threads(raw.as_deref().and_then(|v| v.to_str()));
        tracing::info!(on, "audio: MMCSS Pro Audio sound threads (LARP_SOUND_THREADS)");
        on
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum XmaPriority {
    ProAudio,
    Offset(i32),
}

fn xma_priority(
    raw: Option<&std::ffi::OsStr>,
    sound_threads_on: bool,
    warn_invalid: impl FnOnce(&std::ffi::OsStr),
) -> XmaPriority {
    match raw {
        None if sound_threads_on => XmaPriority::ProAudio,
        None => XmaPriority::Offset(1),
        Some(value) => match value.to_str().and_then(|s| s.trim().parse::<i32>().ok()) {
            Some(offset) => XmaPriority::Offset(offset.clamp(-2, 2)),
            None => {
                warn_invalid(value);
                XmaPriority::Offset(1)
            }
        },
    }
}

#[cfg(windows)]
mod mmcss {
    use super::{OnceLock, XmaPriority};
    use std::cell::OnceCell;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::{
        AVRT_PRIORITY, AVRT_PRIORITY_HIGH, GetCurrentThread, SetThreadPriority,
        THREAD_PRIORITY_ABOVE_NORMAL,
    };
    use windows_sys::core::BOOL;

    type Register = unsafe extern "system" fn(*const u16, *mut u32) -> HANDLE;
    type Revert = unsafe extern "system" fn(HANDLE) -> BOOL;
    type SetPriority = unsafe extern "system" fn(HANDLE, AVRT_PRIORITY) -> BOOL;

    struct Avrt {
        register: Register,
        revert: Revert,
        priority: SetPriority,
    }

    impl Avrt {
        fn load() -> Option<Self> {
            use windows_sys::Win32::System::LibraryLoader::{
                GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            };
            // SAFETY: the System32 module stays loaded for the process lifetime, including
            // TLS teardown. Each named export has the corresponding avrt.h system ABI.
            unsafe {
                let module = LoadLibraryExW(
                    windows_sys::w!("avrt.dll"),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                );
                if module.is_null() {
                    return None;
                }
                let register =
                    GetProcAddress(module, c"AvSetMmThreadCharacteristicsW".as_ptr().cast())?;
                let revert =
                    GetProcAddress(module, c"AvRevertMmThreadCharacteristics".as_ptr().cast())?;
                let priority = GetProcAddress(module, c"AvSetMmThreadPriority".as_ptr().cast())?;
                Some(Self {
                    register: std::mem::transmute::<_, Register>(register),
                    revert: std::mem::transmute::<_, Revert>(revert),
                    priority: std::mem::transmute::<_, SetPriority>(priority),
                })
            }
        }

        fn join(&'static self) -> Option<Registration> {
            let mut index = 0;
            // SAFETY: w! supplies terminated UTF-16 and the first task index is writable and zero.
            let handle = unsafe { (self.register)(windows_sys::w!("Pro Audio"), &mut index) };
            if handle.is_null() {
                return None;
            }
            Some(Registration { handle, api: self })
        }
    }

    /// The raw HANDLE makes the guard !Send and !Sync. Only the joining thread can revert it.
    #[must_use]
    pub(super) struct Registration {
        handle: HANDLE,
        api: &'static Avrt,
    }

    impl Drop for Registration {
        fn drop(&mut self) {
            // SAFETY: join gave this thread sole ownership of a non-null task handle.
            unsafe { (self.api.revert)(self.handle) };
        }
    }

    fn sound_class() -> Option<Registration> {
        static API: OnceLock<Option<Avrt>> = OnceLock::new();
        API.get_or_init(Avrt::load).as_ref()?.join()
    }

    thread_local! {
        static GUEST: OnceCell<Registration> = const { OnceCell::new() };
    }

    /// A feeder can also be detected as a pacer. Only a new registration costs a pacer slot.
    fn register_guest_in(
        slot: &OnceCell<Registration>,
        register: impl FnOnce() -> Option<Registration>,
    ) -> bool {
        slot.get().is_none() && register().is_some_and(|guard| slot.set(guard).is_ok())
    }

    /// Returns true only for the first successful registration on this guest thread.
    pub(super) fn register_guest() -> bool {
        GUEST
            .try_with(|slot| register_guest_in(slot, sound_class))
            .unwrap_or(false)
    }

    fn apply_priority(
        priority: XmaPriority,
        register: impl FnOnce() -> Option<Registration>,
        set_base: impl FnOnce(i32),
    ) -> Option<Registration> {
        let offset = match priority {
            XmaPriority::ProAudio => {
                if let Some(guard) = register() {
                    // SAFETY: the live registration belongs to this decoder thread.
                    let high =
                        unsafe { (guard.api.priority)(guard.handle, AVRT_PRIORITY_HIGH) } != 0;
                    // If the boost is refused, keep the task's default relative priority.
                    tracing::info!(high, "XMA decoder: joined Pro Audio");
                    return Some(guard);
                }
                THREAD_PRIORITY_ABOVE_NORMAL
            }
            XmaPriority::Offset(offset) => offset,
        };
        if offset != 0 {
            set_base(offset);
        }
        None
    }

    /// Keep the returned registration for the lifetime of the decoder loop.
    pub(super) fn decoder(priority: XmaPriority) -> Option<Registration> {
        apply_priority(priority, sound_class, |offset| {
            // SAFETY: the pseudo-handle refers to this thread and the offset is in -2..=2.
            let set = unsafe { SetThreadPriority(GetCurrentThread(), offset) } != 0;
            tracing::info!(offset, set, "XMA decoder: base priority");
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::Cell;

        const TASK: HANDLE = std::ptr::without_provenance_mut(42);
        thread_local! {
            static REVERTS: Cell<(u32, HANDLE)> = const { Cell::new((0, std::ptr::null_mut())) };
            static PRIORITY: Cell<Option<(HANDLE, AVRT_PRIORITY)>> = const { Cell::new(None) };
            static ACCEPT: Cell<BOOL> = const { Cell::new(1) };
        }

        extern "system" fn register(_: *const u16, _: *mut u32) -> HANDLE {
            TASK
        }

        extern "system" fn revert(handle: HANDLE) -> BOOL {
            REVERTS.set((REVERTS.get().0.saturating_add(1), handle));
            1
        }

        extern "system" fn priority(handle: HANDLE, relative: AVRT_PRIORITY) -> BOOL {
            PRIORITY.set(Some((handle, relative)));
            ACCEPT.get()
        }

        static API: Avrt = Avrt {
            register,
            revert,
            priority,
        };

        fn reset_calls(accept_priority: BOOL) {
            ACCEPT.set(accept_priority);
            PRIORITY.set(None);
            REVERTS.set((0, std::ptr::null_mut()));
        }

        #[test]
        fn feeder_and_pacer_share_one_guard_until_thread_state_drops() {
            reset_calls(1);
            let slot = OnceCell::new();
            assert!(register_guest_in(&slot, || API.join()));
            assert!(!register_guest_in(&slot, || panic!(
                "duplicate registration"
            )));
            assert_eq!(PRIORITY.get(), None);
            assert_eq!(REVERTS.get().0, 0);
            drop(slot);
            assert_eq!(REVERTS.get(), (1, TASK));
        }

        #[test]
        fn decoder_keeps_registration_even_when_relative_priority_is_refused() {
            for accepted in [1, 0] {
                reset_calls(accepted);
                let guard = apply_priority(
                    XmaPriority::ProAudio,
                    || API.join(),
                    |_| panic!("registered decoder changed base priority"),
                );
                assert!(guard.is_some());
                assert_eq!(PRIORITY.get(), Some((TASK, AVRT_PRIORITY_HIGH)));
                assert_eq!(REVERTS.get().0, 0);
                drop(guard);
                assert_eq!(REVERTS.get(), (1, TASK));
            }
        }

        #[test]
        fn refused_registration_and_explicit_offsets_only_use_base_priority() {
            extern "system" fn refuse(_: *const u16, _: *mut u32) -> HANDLE {
                std::ptr::null_mut()
            }
            static REFUSED: Avrt = Avrt {
                register: refuse,
                revert,
                priority,
            };
            reset_calls(1);
            for (policy, expected) in [
                (XmaPriority::ProAudio, Some(1)),
                (XmaPriority::Offset(0), None),
                (XmaPriority::Offset(-2), Some(-2)),
                (XmaPriority::Offset(1), Some(1)),
            ] {
                let mut base = None;
                let guard = apply_priority(
                    policy,
                    || {
                        assert_eq!(policy, XmaPriority::ProAudio);
                        REFUSED.join()
                    },
                    |offset| base = Some(offset),
                );
                assert!(guard.is_none());
                assert_eq!(base, expected);
                assert_eq!(PRIORITY.get(), None);
                assert_eq!(REVERTS.get().0, 0);
            }
        }
    }
}

/// Retains a new feeder or pacer registration until the calling thread exits.
pub(crate) fn register_sound_thread() -> bool {
    #[cfg(windows)]
    {
        mmcss::register_guest()
    }
    #[cfg(not(windows))]
    false
}

thread_local! {
    static SOUND_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks a guest thread calling `ADVANCE_XMA_READ` (mixer / packet feeder)
/// and registers it in Windows' `"Pro Audio"` MMCSS class once.
pub(crate) fn sound_thread_seen() {
    if !sound_threads() || SOUND_THREAD.replace(true) {
        return;
    }
    let newly_registered = register_sound_thread();
    #[cfg(windows)]
    // SAFETY: queries the calling thread's OS id.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    #[cfg(not(windows))]
    let thread = 0u32;
    tracing::info!(thread, newly_registered, "audio: packet feeder detected");
}

/// Maximum number of XMA decoder workers supported by the partitioner.
const XMA_WORKERS: usize = 2;

/// Read once when the first voice is enabled. Keep production serial until a
/// representative 1-vs-2 worker benchmark demonstrates a net win.
fn xma_worker_count(value: Option<&std::ffi::OsStr>, default: usize) -> usize {
    let default = default.clamp(1, XMA_WORKERS);
    match value.and_then(|v| v.to_str()).and_then(|v| v.parse::<usize>().ok()) {
        None => default,
        Some(1) => 1,
        Some(2) => 2,
        _ => {
            tracing::warn!(
                ?value,
                default,
                "LARP_XMA_WORKERS must be 1 or 2; using the safe default"
            );
            default
        }
    }
}


/// Computes the worker assignment for a set of spawn outcomes so a partial
/// spawn failure cleanly falls back to 1 worker covering all slots.
fn xma_worker_slots(spawned_ok: &[bool]) -> Vec<(usize, usize)> {
    let total = spawned_ok.iter().filter(|&&ok| ok).count();
    if total == 0 {
        return Vec::new();
    }
    let mut next_id = 0usize;
    let mut out = Vec::with_capacity(total);
    for &ok in spawned_ok {
        if ok {
            out.push((next_id, total));
            next_id += 1;
        }
    }
    out
}

fn spawn_xma_workers_with<T>(
    worker_limit: usize,
    mut spawn: impl FnMut(usize) -> Result<T, std::io::Error>,
) -> (Vec<(usize, T)>, usize) {
    let worker_limit = worker_limit.clamp(1, XMA_WORKERS);
    let mut ok_mask = [false; XMA_WORKERS];
    let mut handles: Vec<Option<T>> = Vec::with_capacity(worker_limit);
    for attempt in 0..worker_limit {
        let worker_id = handles.iter().filter(|h| h.is_some()).count();
        match spawn(worker_id) {
            Ok(handle) => {
                ok_mask[attempt] = true;
                handles.push(Some(handle));
            }
            Err(e) => {
                tracing::warn!(attempt, error = %e, "XMA decoder: worker failed to spawn");
                handles.push(None);
            }
        }
    }
    let plan = xma_worker_slots(&ok_mask[..worker_limit]);
    let total = plan.len();
    let mut out = Vec::with_capacity(total);
    for (handle, (worker_id, _)) in handles.into_iter().flatten().zip(plan) {
        out.push((worker_id, handle));
    }
    (out, total)
}

// Keep independent workers' frequently written flags on separate cache lines.
#[repr(align(64))]
struct WakeFlags {
    parked: AtomicBool,
    dirty: AtomicBool,
}

/// Atomic operations shared by the production wake path and its Loom model.
trait WakeAtomic {
    fn load_acquire(&self) -> bool;
    fn load_seq_cst(&self) -> bool;
    fn store_release(&self, value: bool);
    fn store_seq_cst(&self, value: bool);
    fn swap_acq_rel(&self, value: bool) -> bool;
    fn fence_seq_cst();
}

impl WakeAtomic for AtomicBool {
    #[inline]
    fn load_acquire(&self) -> bool {
        self.load(Ordering::Acquire)
    }

    #[inline]
    fn load_seq_cst(&self) -> bool {
        self.load(Ordering::SeqCst)
    }

    #[inline]
    fn store_release(&self, value: bool) {
        self.store(value, Ordering::Release);
    }

    #[inline]
    fn store_seq_cst(&self, value: bool) {
        self.store(value, Ordering::SeqCst);
    }

    #[inline]
    fn swap_acq_rel(&self, value: bool) -> bool {
        self.swap(value, Ordering::AcqRel)
    }

    #[inline]
    fn fence_seq_cst() {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
}

#[cfg(test)]
impl WakeAtomic for loom::sync::atomic::AtomicBool {
    #[inline]
    fn load_acquire(&self) -> bool {
        self.load(loom::sync::atomic::Ordering::Acquire)
    }

    #[inline]
    fn load_seq_cst(&self) -> bool {
        self.load(loom::sync::atomic::Ordering::SeqCst)
    }

    #[inline]
    fn store_release(&self, value: bool) {
        self.store(value, loom::sync::atomic::Ordering::Release);
    }

    #[inline]
    fn store_seq_cst(&self, value: bool) {
        self.store(value, loom::sync::atomic::Ordering::SeqCst);
    }

    #[inline]
    fn swap_acq_rel(&self, value: bool) -> bool {
        self.swap(value, loom::sync::atomic::Ordering::AcqRel)
    }

    #[inline]
    fn fence_seq_cst() {
        loom::sync::atomic::fence(loom::sync::atomic::Ordering::SeqCst);
    }
}

#[inline]
fn park_if_clean_protocol<A: WakeAtomic>(parked: &A, dirty: &A, park: impl FnOnce()) {
    // Acquire pairs with wake_target_protocol's dirty publication.
    if dirty.load_acquire() {
        return;
    }
    parked.store_seq_cst(true);
    // Paired with the waker's SeqCst fence: both threads cannot miss the
    // other's flag and leave a worker asleep after a notification.
    A::fence_seq_cst();
    if !dirty.load_seq_cst() {
        park();
    }
    // Publishes the end of parking to the waker's acquire load.
    parked.store_release(false);
}

#[inline]
fn wake_target_protocol<A: WakeAtomic>(parked: &A, dirty: &A, unpark: impl FnOnce()) {
    dirty.store_seq_cst(true);
    // Paired with the worker's SeqCst fence above.
    A::fence_seq_cst();
    if parked.load_seq_cst() && parked.swap_acq_rel(false) {
        // Claim the parked state once; an unpark token covers a race before park().
        unpark();
    }
}
struct WorkerWake {
    flags: [WakeFlags; XMA_WORKERS],
}

impl WorkerWake {
    const fn new() -> Self {
        Self {
            flags: [const {
                WakeFlags {
                    parked: AtomicBool::new(false),
                    dirty: AtomicBool::new(false),
                }
            }; XMA_WORKERS],
        }
    }

    fn take_dirty(&self, worker_id: usize) -> bool {
        // Consume wake_target's publication before pumping this partition.
        self.flags[worker_id].dirty.swap(false, Ordering::SeqCst)
    }

    fn park_if_clean(&self, worker_id: usize, timeout: Option<std::time::Duration>) {
        let flags = &self.flags[worker_id];
        park_if_clean_protocol(&flags.parked, &flags.dirty, || {
            if let Some(timeout) = timeout {
                std::thread::park_timeout(timeout);
            } else {
                std::thread::park();
            }
        });
    }

    fn wake_target(&self, threads: &[(usize, std::thread::Thread)], slot_index: Option<usize>) {
        let wake_one = |(worker_id, thread): &(usize, std::thread::Thread)| {
            let flags = &self.flags[*worker_id];
            wake_target_protocol(&flags.parked, &flags.dirty, || thread.unpark());
        };
        if let Some(slot) = slot_index {
            let owner = slot % threads.len();
            wake_one(&threads[owner]);
        } else {
            for entry in threads {
                wake_one(entry);
            }
        }
    }
}

/// Starts the decoder workers on the first enabled voice. Production defaults
/// to one worker until a representative 1-vs-2 A/B benchmark justifies more;
/// \`LARP_XMA_WORKERS=1|2\` is read once at first enable. With two workers,
/// contexts are partitioned by slot index and each slot has a single owner.
///
/// Workers run at \`LARP_XMA_PRIORITY=<-2..2>\` (not given: MMCSS \"Pro Audio\" +
/// \`AVRT_PRIORITY_HIGH\`, falling back to \`ABOVE_NORMAL\` if registration fails),
/// above the GPU's helper and submission threads, which run below normal.
/// \`LARP_SOUND_THREADS\` controls whether the decoder joins MMCSS. If no worker
/// thread starts, the log says so and there is nothing to wake.
fn wake_decoder_impl(slot_index: Option<usize>) {
    static DECODERS: OnceLock<Vec<(usize, std::thread::Thread)>> = OnceLock::new();
    static ACTIVE_WORKERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    static WORKERS_READY: AtomicBool = AtomicBool::new(false);
    static WAKE: WorkerWake = WorkerWake::new();
    let threads = DECODERS.get_or_init(|| {
        let priority = xma_priority(
            std::env::var_os("LARP_XMA_PRIORITY").as_deref(),
            sound_threads(),
            |value| {
                tracing::warn!(
                    ?value,
                    "LARP_XMA_PRIORITY: invalid integer, using priority 1 without MMCSS. \
                     Use -2 to 2 or unset the variable (said once)"
                );
            },
        );
        let default_workers = if cfg!(test) { XMA_WORKERS } else { 1 };
        let worker_limit = xma_worker_count(
            std::env::var_os("LARP_XMA_WORKERS").as_deref(),
            default_workers,
        );
        let (spawned, total) = spawn_xma_workers_with(worker_limit, |worker_id| {
            let res = std::thread::Builder::new()
                .name(format!("larp XMA decoder {worker_id}"))
                .spawn(move || {
                    // Reserve the reusable frame buffers at worker startup,
                    // before joining the real-time audio scheduling class.
                    let mut scratch = DecodeScratch::new();
                    super::placement::apply_thread_denormal_mode();
                    #[cfg(windows)]
                    let _registration = mmcss::decoder(priority);
                    while !WORKERS_READY.load(Ordering::Acquire) {
                        std::thread::park();
                    }
                    // Pair with the count release, including partial spawn success.
                    let workers = ACTIVE_WORKERS.load(Ordering::Acquire).max(1);
                    let mut busy = Vec::new();
                    loop {
                        let _ = WAKE.take_dirty(worker_id);
                        #[cfg(feature = "diagnostics")]
                        if worker_id == 0 {
                            voice_log(&xma());
                        }
                        let has_active_slots = xma().pump_partition(&mut busy, &mut scratch, worker_id, workers);
                        // Active/drained contexts can receive refills through title words.
                        let timeout = has_active_slots.then_some(std::time::Duration::from_millis(2));
                        WAKE.park_if_clean(worker_id, timeout);
                    }
                });
            decoder_thread(res)
        });
        // Publish the final partition count before releasing the workers' ready gate.
        ACTIVE_WORKERS.store(total.max(1), Ordering::Release);
        WORKERS_READY.store(true, Ordering::Release);
        for (_, thread) in &spawned {
            thread.unpark();
        }
        if total == 0 {
            tracing::error!("XMA decoder: no worker thread started; XMA voices stay silent");
        }
        tracing::info!(
            ?priority,
            workers = total,
            "XMA decoder: threads (LARP_XMA_PRIORITY)"
        );
        spawned
    });
    if threads.is_empty() {
        return;
    }
    WAKE.wake_target(threads, slot_index);
}

fn wake_decoder_slot(slot_index: u32) {
    wake_decoder_impl(Some(slot_index as usize));
}

#[cfg(test)]
mod xma_worker_tests {
    use super::{WorkerWake, XMA_WORKERS, spawn_xma_workers_with, xma_worker_slots};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn targeted_wake_unparks_owning_worker_without_lost_notification() {
        let wake = Arc::new(WorkerWake::new());
        let stop = Arc::new(AtomicBool::new(false));
        let wakes = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let mut handles = Vec::new();
        let mut threads = Vec::new();

        for worker_id in 0..2usize {
            let w = wake.clone();
            let s = stop.clone();
            let c = wakes.clone();
            let h = std::thread::spawn(move || {
                while !s.load(Ordering::Acquire) {
                    w.park_if_clean(worker_id, Some(Duration::from_secs(5)));
                    if s.load(Ordering::Acquire) {
                        break;
                    }
                    if w.take_dirty(worker_id) {
                        c[worker_id].fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
            threads.push((worker_id, h.thread().clone()));
            handles.push(h);
        }

        let wait_until = |cond: &dyn Fn() -> bool, msg: &str| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !cond() {
                assert!(Instant::now() < deadline, "timed out waiting for: {msg}");
                std::thread::sleep(Duration::from_millis(1));
            }
        };

        // Wait until both workers are parked.
        wait_until(
            &|| wake.flags.iter().all(|flags| flags.parked.load(Ordering::SeqCst)),
            "both workers parked",
        );

        // Odd slot (1) must wake only worker 1.
        wake.wake_target(&threads, Some(1));
        wait_until(&|| wakes[1].load(Ordering::SeqCst) == 1, "worker 1 woke for slot 1");
        assert_eq!(wakes[0].load(Ordering::SeqCst), 0, "worker 0 must stay parked for odd slot");

        // Wait until worker 1 parks again, then even slot (4) must wake only worker 0.
        wait_until(&|| wake.flags[1].parked.load(Ordering::SeqCst), "worker 1 re-parked");
        wake.wake_target(&threads, Some(4));
        wait_until(&|| wakes[0].load(Ordering::SeqCst) == 1, "worker 0 woke for slot 4");
        assert_eq!(wakes[1].load(Ordering::SeqCst), 1, "worker 1 must stay parked for even slot");

        // Broadcast wake (`None`) wakes both workers without losing either notification.
        wait_until(
            &|| wake.flags.iter().all(|flags| flags.parked.load(Ordering::SeqCst)),
            "both workers re-parked before broadcast",
        );
        wake.wake_target(&threads, None);
        wait_until(
            &|| wakes[0].load(Ordering::SeqCst) == 2 && wakes[1].load(Ordering::SeqCst) == 2,
            "both workers woke on broadcast",
        );

        stop.store(true, Ordering::Release);
        wake.wake_target(&threads, None);
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn worker_count_is_restart_time_and_rejects_other_values() {
        use super::xma_worker_count;
        use std::ffi::OsStr;

        assert_eq!(xma_worker_count(Some(OsStr::new("1")), 1), 1);
        assert_eq!(xma_worker_count(Some(OsStr::new("2")), 1), 2);
        assert_eq!(xma_worker_count(Some(OsStr::new("0")), 1), 1);
        assert_eq!(xma_worker_count(None, 1), 1);
        assert_eq!(xma_worker_count(None, 2), 2);
    }

    #[test]
    fn loom_worker_wake_store_load_protocol_has_no_lost_notification() {
        let mut builder = loom::model::Builder::new();
        builder.preemption_bound = Some(2);
        builder.check(|| {
            use loom::sync::Arc;
            use loom::sync::atomic::{AtomicBool, Ordering};
            use loom::thread;

            let parked = Arc::new(AtomicBool::new(false));
            let dirty = Arc::new(AtomicBool::new(false));

            let worker_parked = parked.clone();
            let worker_dirty = dirty.clone();
            let worker = thread::spawn(move || {
                // Exercise the production protocol with Loom's real park primitive.
                super::park_if_clean_protocol(
                    worker_parked.as_ref(),
                    worker_dirty.as_ref(),
                    thread::park,
                );
                assert!(worker_dirty.swap(false, Ordering::SeqCst));
            });

            let worker_thread = worker.thread().clone();
            let waker_parked = parked.clone();
            let waker_dirty = dirty.clone();
            let waker = thread::spawn(move || {
                super::wake_target_protocol(waker_parked.as_ref(), waker_dirty.as_ref(), || {
                    worker_thread.unpark()
                });
            });

            worker.join().unwrap();
            waker.join().unwrap();
            assert!(!parked.load(Ordering::Acquire));
        });
    }
    #[test]
    fn partial_spawn_failure_falls_back_to_single_worker_covering_all_slots() {
        assert_eq!(xma_worker_slots(&[true, true]), vec![(0, 2), (1, 2)]);
        assert_eq!(xma_worker_slots(&[true, false]), vec![(0, 1)]);
        assert_eq!(xma_worker_slots(&[false, true]), vec![(0, 1)]);
        assert_eq!(xma_worker_slots(&[false, false]), Vec::<(usize, usize)>::new());

        // Exercise the production spawn helper with injected spawn failures.
        let mut attempt = 0usize;
        let (workers, total) = spawn_xma_workers_with(XMA_WORKERS, |worker_id| {
            let cur = attempt;
            attempt += 1;
            if cur == 0 {
                Err(std::io::Error::other("simulated spawn failure"))
            } else {
                Ok(worker_id)
            }
        });
        assert_eq!(total, 1);
        assert_eq!(workers, vec![(0, 0)]);

        // Verify partition coverage for both 2-worker and 1-worker fallback.
        for plan in [xma_worker_slots(&[true, true]), xma_worker_slots(&[false, true])] {
            let mut covered: Vec<usize> = plan
                .iter()
                .flat_map(|&(id, total)| (id..17).step_by(total))
                .collect();
            covered.sort_unstable();
            assert_eq!(covered, (0..17).collect::<Vec<_>>());
        }
    }
}

/// Convert a spawned worker handle to its thread, preserving spawn errors.
fn decoder_thread<T>(
    spawned: std::io::Result<std::thread::JoinHandle<T>>,
) -> std::io::Result<std::thread::Thread> {
    spawned.map(|handle| handle.thread().clone())
}

/// Runs an XMA command; false for one this does not know.
fn xma_command(command: u32, word: impl Fn(usize) -> Option<u32>) -> bool {
    let xma = xma();
    match command {
        ENABLE_XMA => xma.enable(word(0).unwrap_or(u32::MAX)),
        DISABLE_XMA => xma.disable(word(0).unwrap_or(u32::MAX)),
        ENABLE_XMAS | DISABLE_XMAS => {
            for i in 0..xma.slots.len() as u32 {
                if word(i as usize / 32).unwrap_or(0) & (1 << (i % 32)) != 0 {
                    match command {
                        ENABLE_XMAS => xma.enable(i),
                        _ => xma.disable(i),
                    }
                }
            }
        }
        ADVANCE_XMA_READ => xma.advance_read(word(0).unwrap_or(u32::MAX), word(1).unwrap_or(0)),
        _ => return false,
    }
    true
}

// The audio coprocessor.

const LOAD_FLOWGRAPH: u32 = 1;
const REGISTER_MESSAGES: u32 = 2;
const UNREGISTER_MESSAGES: u32 = 3;

const FLOWGRAPH_COMPLETED: u32 = 0x02;
const COMMAND_COMPLETED: u32 = 0x10;
const DISCONNECTED: u32 = 0x80;

/// Flowgraphs the title asked us to load. We acknowledge these requests but
/// do not execute the SHAPE graph yet; report each ID once so silent voices
/// can be tied to the missing host-side processing without flooding the log.
static SEEN_FLOWGRAPHS: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

fn should_report_flowgraph(seen: &mut BTreeSet<u32>, flowgraph: u32) -> bool {
    seen.insert(flowgraph)
}

/// Audio frames of 128 samples at 48 kHz.
const FRAMES_PER_SECOND: u64 = 375;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Message {
    kind: u32,
    dropped: u32,
    usec: u32,
    data: [u8; 16],
}

struct State {
    connected: bool,
    /// Message kinds the title registered for.
    mask: u32,
    messages: VecDeque<Message>,
    /// Queue size given to `connect`.
    capacity: usize,
    /// Messages lost to a full queue since the last one queued.
    dropped: u32,
    since: Instant,
}

impl State {
    fn usec(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    fn frame(&self) -> u32 {
        (self.usec() * FRAMES_PER_SECOND / 1_000_000) as u32
    }

    /// Queues a registered message; a full queue drops it and counts it in
    /// the next one that fits.
    fn post(&mut self, kind: u32, data: &[u8]) {
        if self.mask & kind == 0 {
            return;
        }
        if self.messages.len() >= self.capacity {
            self.dropped = self.dropped.saturating_add(1);
            tracing::debug!(kind, dropped = self.dropped, "coprocessor message dropped");
            return;
        }
        let mut message = Message {
            kind,
            dropped: std::mem::take(&mut self.dropped),
            usec: self.usec() as u32,
            data: [0; 16],
        };
        message.data[..data.len()].copy_from_slice(data);
        self.messages.push_back(message);
    }
}

/// The interface object: its method table, then our state.
#[repr(C)]
pub struct Acp {
    vtable: &'static AcpMethods,
    // Order connect, submit and disconnect without blocking message readers.
    commands: Mutex<()>,
    state: Mutex<State>,
}

// Only the interface pointer is visible to the title. The rest is private.
const _: () = assert!(std::mem::offset_of!(Acp, vtable) == 0);

/// Past the methods we know: a newer title's.
extern "system" fn beyond<const SLOT: usize>(_: *mut Acp) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "audio coprocessor method not implemented"
    );
    E_NOTIMPL
}

#[repr(C)]
struct AcpMethods {
    connect: extern "system" fn(*mut Acp, u32, u32) -> HRESULT,
    disconnect: extern "system" fn(*mut Acp) -> HRESULT,
    submit: extern "system" fn(*mut Acp, u32, u64, u32, *const c_void, u32) -> HRESULT,
    pop_message: extern "system" fn(*mut Acp, *mut Message) -> bool,
    message_count: extern "system" fn(*mut Acp) -> u32,
    release: extern "system" fn(*mut Acp),
    /// So that a method a newer title adds logs instead of jumping into
    /// whatever follows the table.
    spare: [extern "system" fn(*mut Acp) -> HRESULT; 8],
}

static ACP_METHODS: AcpMethods = AcpMethods {
    connect,
    disconnect,
    submit,
    pop_message,
    message_count,
    release,
    spare: [
        beyond::<0x30>,
        beyond::<0x38>,
        beyond::<0x40>,
        beyond::<0x48>,
        beyond::<0x50>,
        beyond::<0x58>,
        beyond::<0x60>,
        beyond::<0x68>,
    ],
};

fn commands(this: *mut Acp) -> MutexGuard<'static, ()> {
    // Lock order: commands before state or XMA. Readers take only state.
    // SAFETY: like state(), this object is live until the title releases it.
    lock(unsafe { &(*this).commands })
}

fn state(this: *mut Acp) -> MutexGuard<'static, State> {
    // SAFETY: title code calls methods on the object `AcpHalCreate` made,
    // which lives until `release`.
    lock(unsafe { &(*this).state })
}

extern "system" fn connect(this: *mut Acp, command_count: u32, messages: u32) -> HRESULT {
    if command_count == 0 {
        return E_INVALIDARG;
    }
    let _commands = commands(this);
    let mut state = state(this);
    state.connected = true;
    state.capacity = messages as usize;
    S_OK
}

extern "system" fn disconnect(this: *mut Acp) -> HRESULT {
    let _commands = commands(this);
    let mut state = state(this);
    if !state.connected {
        return E_FAIL;
    }
    state.post(DISCONNECTED, &[]);
    state.connected = false;
    S_OK
}

/// Writes the 4-byte completion marker `1` when `notification` is non-zero,
/// 4-byte aligned, and fits completely inside a single live APU heap block.
fn write_notification(notification: u32) -> bool {
    if notification == 0 || !notification.is_multiple_of(4) {
        return false;
    }
    let Some(word) = heap_slice(notification, size_of::<u32>()) else {
        return false;
    };
    debug_assert!(word.ptr.cast::<u32>().is_aligned());
    // SAFETY: `heap_alloc` aligns block bases to >= 16 bytes,
    // `notification.is_multiple_of(4)` guarantees 4-byte alignment, `word._backing`
    // retains the allocation across this write, and `heap_slice(..., 4)` ensures
    // all 4 bytes lie within the block.
    unsafe { &*word.ptr.cast::<AtomicU32>() }.store(1, Ordering::Release);
    true
}

/// Done at once: message registrations take effect, a flowgraph completes
/// unprocessed, a command with an id is acknowledged, and its notification
/// word is set.
extern "system" fn submit(
    this: *mut Acp,
    command: u32,
    id: u64,
    _frame: u32,
    data: *const c_void,
    notification: u32,
) -> HRESULT {
    let _commands = commands(this);
    if !state(this).connected {
        return E_FAIL;
    }
    static SEEN: AtomicU64 = AtomicU64::new(0);
    if command < 64 {
        let bit = 1u64 << command;
        if SEEN.load(Ordering::Relaxed) & bit == 0 && SEEN.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
            tracing::info!(command, "first coprocessor command of this kind");
        }
    }
    if command == ADVANCE_XMA_READ {
        sound_thread_seen();
    }
    let word = |at: usize| -> Option<u32> {
        // SAFETY: the command's data starts with these u32 fields.
        (!data.is_null()).then(|| unsafe { data.cast::<u32>().add(at).read_unaligned() })
    };
    match command {
        REGISTER_MESSAGES => state(this).mask |= word(0).unwrap_or(0),
        UNREGISTER_MESSAGES => state(this).mask &= !word(0).unwrap_or(0),
        LOAD_FLOWGRAPH => {
            let flowgraph = word(1).unwrap_or(0);
            if should_report_flowgraph(&mut lock(&SEEN_FLOWGRAPHS), flowgraph) {
                tracing::warn!(
                    flowgraph,
                    "audio flowgraph acknowledged without processing (SHAPE graph execution is not emulated)"
                );
            }
            state(this).post(FLOWGRAPH_COMPLETED, &flowgraph.to_le_bytes());
        }
        _ if xma_command(command, word) => {}
        // shortcut: context updates and the other SHAPE units' commands are
        // acknowledged but not carried out; add them when a title sends
        // them (each kind is logged once above).
        _ => {}
    }
    if id != 0 {
        let mut state = state(this);
        let mut done = [0u8; 16];
        done[..4].copy_from_slice(&command.to_le_bytes());
        done[4..12].copy_from_slice(&id.to_le_bytes());
        done[12..].copy_from_slice(&state.frame().to_le_bytes());
        state.post(COMMAND_COMPLETED, &done);
    }
    write_notification(notification);
    S_OK
}

extern "system" fn pop_message(this: *mut Acp, out: *mut Message) -> bool {
    let Some(message) = state(this).messages.pop_front() else {
        return false;
    };
    if !out.is_null() {
        // SAFETY: the title passes room for one message.
        unsafe { out.write_unaligned(message) };
    }
    true
}

extern "system" fn message_count(this: *mut Acp) -> u32 {
    state(this).messages.len() as u32
}

extern "system" fn release(this: *mut Acp) {
    // SAFETY: made by `AcpHalCreate` with `Box::into_raw`; released once.
    drop(unsafe { Box::from_raw(this) });
}

pub extern "system" fn AcpHalCreate(out: *mut *mut Acp) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let acp = Box::new(Acp {
        vtable: &ACP_METHODS,
        commands: Mutex::new(()),
        state: Mutex::new(State {
            connected: false,
            mask: 0,
            messages: VecDeque::new(),
            capacity: 0,
            dropped: 0,
            since: Instant::now(),
        }),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(acp)) };
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "audio",
        dlls: &["acphal.dll"],
        exports: vec![
            hle_export!(AcpHalAllocateShapeContexts),
            hle_export!(AcpHalReleaseShapeContexts),
            hle_export!(AcpHalCreate),
            hle_export!(ApuAlloc),
            hle_export!(ApuCreateHeap),
            hle_export!(ApuFree),
            hle_export!(ApuHeapGetState),
            hle_export!(ApuIsVirtualAddressValid),
            hle_export!(ApuMapApuAddress),
            hle_export!(ApuMapVirtualAddress),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_range_check_rejects_overflow_and_out_of_bounds() {
        assert!(heap_range_fits(16, 8, 8));
        assert!(heap_range_fits(16, 16, 0));
        assert!(!heap_range_fits(16, 8, 9));
        assert!(!heap_range_fits(16, usize::MAX - 7, 16));
    }

    #[test]
    fn the_coprocessor_table_has_room_after_its_last_method() {
        let bytes = size_of::<AcpMethods>();
        assert!(bytes >= (6 + 8) * 8, "{bytes} bytes of table");
        let table = std::ptr::from_ref(&ACP_METHODS).cast::<*const ()>();
        let mut seen = Vec::new();
        for index in 6..6 + 8 {
            // SAFETY: a `repr(C)` table of function pointers, of at least this many.
            let entry = unsafe { table.add(index).read() };
            assert!(!entry.is_null(), "entry {index}");
            assert!(!seen.contains(&entry), "entry {index} repeats");
            seen.push(entry);
            type Spare = extern "system" fn(*mut Acp) -> HRESULT;
            // SAFETY: a spare entry, which takes the object and returns a result.
            let spare: Spare = unsafe { std::mem::transmute(entry) };
            assert_eq!(
                spare(std::ptr::null_mut()),
                crate::modules::xasync::E_NOTIMPL
            );
        }
    }

    #[test]
    fn heap_maps_every_byte_of_a_block() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 0x100, 128, 1), S_OK);
        assert!(apu != 0 && apu.is_multiple_of(128));
        let inner = ptr.cast::<u8>().wrapping_add(0x40).cast_const().cast();
        assert_eq!(ApuMapVirtualAddress(inner), apu + 0x40);
        assert!(ApuIsVirtualAddressValid(ptr, 128));
        assert_eq!(heap_unmap(apu + 4), Some(ptr.cast::<u8>().wrapping_add(4)));
        ApuFree(ptr);
        assert_eq!(ApuMapVirtualAddress(ptr), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 0x100, 6, 1), E_INVALIDARG);
    }

    /// The context arrays and the heap exist once per process: tests that
    /// allocate from them run one at a time (a concurrent allocation could
    /// take a freed range a test expects back).
    static CONTEXT_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn heap_reuses_freed_addresses() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut a, mut b, mut c) = (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let (mut apu_a, mut apu_b, mut apu_c) = (0, 0, 0);
        assert_eq!(ApuAlloc(&mut a, &mut apu_a, 0x1000, 0x1000, 1), S_OK);
        assert_eq!(ApuAlloc(&mut b, &mut apu_b, 0x1000, 0x1000, 1), S_OK);
        ApuFree(a);
        assert_eq!(ApuAlloc(&mut c, &mut apu_c, 0x800, 0x800, 1), S_OK);
        // The freed range is free again, whichever part `c` took.
        assert!(
            lock(&HEAP)
                .free
                .iter()
                .any(|(&s, &e)| s <= apu_a + 0x800 && apu_a + 0x1000 <= e)
                || apu_c == apu_a
        );
        assert_eq!(
            ApuMapApuAddress(apu_b + 8),
            b.cast::<u8>().wrapping_add(8).cast()
        );
        assert!(ApuMapApuAddress(0).is_null());
        assert_eq!(
            ApuCreateHeap(64 << 20, 0),
            0x8ACA_0001_u32 as i32,
            "too late"
        );
        ApuFree(b);
        ApuFree(c);
    }

    /// The state of each heap counts what was allocated from it. (Other
    /// tests share the heap, so the counts are lower bounds.)
    #[test]
    fn heap_state_counts_each_heap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut ptr = std::ptr::null_mut();
        assert_eq!(ApuAlloc(&mut ptr, std::ptr::null_mut(), 100, 64, 2), S_OK);
        let mut state = ApuHeapState::default();
        assert_eq!(ApuHeapGetState(&mut state, 2), S_OK);
        assert!(state.allocations >= 1 && state.bytes_allocated >= 100, "{state:?}");
        assert_eq!(ApuHeapGetState(&mut state, 3), E_INVALIDARG);
        assert_eq!(ApuHeapGetState(std::ptr::null_mut(), 1), E_INVALIDARG);
        assert_eq!(size_of::<ApuHeapState>(), 20);
        ApuFree(ptr);
    }

    /// Two packets of three silent mono frames each: a fixed one-subframe
    /// layout, no transmitted coefficients.
    fn silent_stream() -> Vec<u8> {
        let mut data = vec![0xffu8; 2 * xma::PACKET_BYTES];
        let mut put = |at: usize, value: u32, width: usize| {
            for i in 0..width {
                let (p, bit) = (at + i, (value >> (width - 1 - i)) & 1);
                data[p / 8] = (data[p / 8] & !(0x80 >> (p % 8))) | ((bit as u8) << (7 - p % 8));
            }
        };
        for packet in 0..2 {
            let base = packet * xma::PACKET_BYTES * 8;
            put(base, 3 << 26, 32);
            for frame in 0..3 {
                let at = base + 32 + frame * 31;
                put(at, 31, 15); // length
                put(at + 15, 0b10, 2); // fixed layout, one 512-sample subframe
                put(at + 17, 0, 8 + 1 + 3 + 2); // gain, no trim, empty subframe
            }
        }
        data
    }

    fn observed_context(index: u32) -> ContextWords {
        let xma = xma();
        let ring = lock(&xma.slots[index as usize].ring);
        xma.context(index).unwrap().snapshot(&ring)
    }

    fn set_context_field(index: u32, word: usize, shift: u32, bits: u32, value: u32) {
        let xma = xma();
        let _ring = lock(&xma.slots[index as usize].ring);
        xma.context(index).unwrap().set_field(word, shift, bits, value);
    }

    /// Run real decoding while the mixer's read command updates the same
    /// context. Also run this under ThreadSanitizer: progress alone does
    /// not detect unsynchronized volatile reads/writes of shared words.
    #[test]
    fn xma_decode_and_mixer_reads_share_context_safely() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 16];
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: the input allocation holds both packets.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, 4 * BLOCK_BYTES as u32, 256, 2), S_OK);
        let mut voice = queued_voice(0);
        voice.ended = false;
        let state = std::sync::Arc::new(Xma {
            array: words.as_mut_ptr() as usize,
            slots: vec![Slot {
                voice: Mutex::new(Some(voice)),
                ring: Mutex::new(Taken::default()),
                state: AtomicU8::new(SLOT_ACTIVE),
            }],
        });
        let context = state.context(0).unwrap();
        context.set(0, 2 | 20 << 12 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, 63);
        context.set(5, input_apu);
        context.set(7, output_apu);
        let start = std::sync::Arc::new(std::sync::Barrier::new(2));
        let decoder = state.clone();
        let decoder_start = start.clone();
        let worker = std::thread::spawn(move || {
            decoder_start.wait();
            let mut busy = Vec::new();
            let mut scratch = DecodeScratch::new();
            for _ in 0..1000 {
                decoder.pump(&mut busy, &mut scratch);
                #[cfg(feature = "diagnostics")]
                voice_log(&decoder);
                std::thread::yield_now();
            }
        });
        start.wait();
        for _ in 0..1000 {
            state.advance_read(0, 1);
            std::thread::yield_now();
        }
        worker.join().unwrap();
        assert_eq!(lock(&state.slots[0].ring).blocks, 1000);
        assert!(lock(&state.slots[0].voice).as_ref().unwrap().trace.frames > 0);
        ApuFree(input);
        ApuFree(output);
    }

    /// Inline decoder reference with worker-owned scratch, deliberately
    /// retained only to isolate the boxing change in the metadata benchmark.
    #[allow(dead_code)]
    struct InlineVoice {
        decoder: Option<xma::Decoder>,
        #[cfg(feature = "xma-packet-cursor")]
        packet_cursor: xma::PacketCursor,
        pcm: VecDeque<i16>,
        skip: usize,
        ended: bool,
        trace: Trace,
    }

    // Only the state is scanned; the other fields preserve the old layout.
    #[repr(align(64))]
    #[derive(Default)]
    #[allow(dead_code)]
    struct InlineSlot {
        voice: Mutex<Option<InlineVoice>>,
        ring: Mutex<Taken>,
        state: AtomicU8,
    }

    /// cargo test --release -p larp-hle --lib xma_slot_layout_throughput -- --ignored --nocapture
    ///
    /// The worker's initial metadata scan only; no driver/game timing and no
    /// concurrent scheduling claims. Two-worker samples sum both partitions.
    #[test]
    #[ignore = "component benchmark"]
    fn xma_slot_layout_throughput() {
        use std::hint::black_box;

        fn scan<S>(
            slots: &[S],
            workers: usize,
            state: impl Fn(&S) -> &AtomicU8,
        ) -> (u128, usize) {
            const PASSES: usize = 3000;
            let mut busy = Vec::new();
            let mut visited = 0;
            let before = Instant::now();
            for _ in 0..PASSES {
                for worker in 0..workers {
                    let slots = black_box(slots);
                    busy.clear();
                    busy.extend((worker..slots.len()).step_by(workers).filter_map(|i| {
                        (state(&slots[i]).load(Ordering::Acquire) != SLOT_INACTIVE)
                            .then_some(i as u32)
                    }));
                    visited += busy.len();
                    black_box(&busy);
                }
            }
            (before.elapsed().as_nanos() / PASSES as u128, visited)
        }

        println!(
            "XMA slot bytes: inline {}, boxed {}, decoder {}",
            std::mem::size_of::<InlineSlot>(),
            std::mem::size_of::<Slot>(),
            std::mem::size_of::<xma::Decoder>(),
        );
        for count in [64, 320, 1024] {
            for active in [0, 1, count / 10, count / 2, count] {
                let inline: Vec<_> = (0..count).map(|_| InlineSlot::default()).collect();
                let boxed: Vec<_> = (0..count).map(|_| Slot::default()).collect();
                for i in 0..active {
                    let at = i * count / active;
                    inline[at].state.store(SLOT_ACTIVE, Ordering::Release);
                    boxed[at].state.store(SLOT_ACTIVE, Ordering::Release);
                }
                for workers in [1, 2] {
                    let mut pairs = Vec::new();
                    for pass in 0..9 {
                        let mut time = [0; 2];
                        for variant in [pass % 2, 1 - pass % 2] {
                            let (ns, visited) = if variant == 0 {
                                scan(&inline, workers, |slot| &slot.state)
                            } else {
                                scan(&boxed, workers, |slot| &slot.state)
                            };
                            assert_eq!(visited, active * 3000);
                            time[variant] = ns;
                        }
                        if pass != 0 {
                            pairs.push(time);
                        }
                    }
                    println!("slots {count}, active {active}, workers {workers}: ns/pair [inline, boxed] {pairs:?}");
                }
            }
        }
    }

    // The latency probes use the real host enable/disable/decode paths,
    // a local context array (not the process-global worker's XMA), and
    // valid synthetic packets. No GPU or audio endpoint is needed.
    struct XmaProbeAllocation {
        pointer: *mut c_void,
        address: u32,
    }

    impl XmaProbeAllocation {
        fn new(size: u32, alignment: u32, flags: u32) -> Self {
            let mut pointer = std::ptr::null_mut();
            let mut address = 0;
            assert_eq!(ApuAlloc(&mut pointer, &mut address, size, alignment, flags), S_OK);
            Self { pointer, address }
        }
    }

    impl Drop for XmaProbeAllocation {
        fn drop(&mut self) {
            ApuFree(self.pointer);
        }
    }

    // Own only this fixture's overlap marker, removing a pending carry if
    // the test unwinds before the re-enable consumes it.
    struct XmaProbeCarry(XmaProbeAllocation);

    impl XmaProbeCarry {
        fn new() -> Self {
            assert!(lock(&CARRIES).kept.len() < CARRIES_KEPT);
            let allocation = XmaProbeAllocation::new(0x100, 0x80, 2);
            heap_slice(allocation.address, CARRY_MARK_BYTES)
                .expect("probe overlap")
                .write_at(0, &[0; CARRY_MARK_BYTES]);
            Self(allocation)
        }
    }

    impl Drop for XmaProbeCarry {
        fn drop(&mut self) {
            if let Some(bytes) = heap_slice(self.0.address, CARRY_MARK_BYTES) {
                let mut marker = [0; CARRY_MARK_BYTES];
                bytes.copy_into(&mut marker);
                if let Some(key) = carry_mark(&marker, 1) {
                    lock(&CARRIES).kept.remove(&key);
                    bytes.write_at(0, &[0; 4]);
                }
            }
        }
    }

    // Match the title's bounded reusable sample-buffer pool, and restore
    // process-global test state even if a probe fails.
    struct XmaProbePool(Option<BufferPool>);

    impl XmaProbePool {
        fn new(count: usize) -> Self {
            assert!(xma().slots.is_empty(), "probe requires no process-global contexts");
            Self(Some(std::mem::replace(&mut *lock(&BUFFERS), BufferPool::new(count))))
        }
    }

    impl Drop for XmaProbePool {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                let current = std::mem::replace(&mut *lock(&BUFFERS), previous);
                drop(current);
            }
        }
    }

    struct XmaActivationProbe {
        state: Xma,
        // The local state points into this allocation; drop it first.
        _words: Vec<u32>,
        input: XmaProbeAllocation,
    }

    impl XmaActivationProbe {
        fn new(count: usize) -> Self {
            let input = XmaProbeAllocation::new(0x1000, 0x800, 1);
            let stream = silent_stream();
            heap_slice(input.address, stream.len())
                .expect("allocated XMA probe input")
                .write_at(0, &stream);
            let mut words = vec![0; count * 16];
            let state = Xma {
                array: words.as_mut_ptr() as usize,
                slots: (0..count).map(|_| Slot::default()).collect(),
            };
            Self { state, _words: words, input }
        }

        fn enable_fresh(&self, index: u32) {
            let context = self.state.context(index).expect("probe context");
            {
                let _ring = lock(&self.state.slots[index as usize].ring);
                for word in 0..16 {
                    context.set(word, 0);
                }
                context.set(0, 2 | (1 << 20) | (4 << 22));
                context.set(1, (1 << 31) | (3 << 27));
                context.set(2, 32);
                context.set(5, self.input.address);
            }
            self.state.enable(index);
        }
    }

    // The caller holds the real voice lock, just as pump_partition does.
    // Return a correctness flag rather than panic in the worker before
    // the coordinator can collect its result.
    fn xma_probe_first_frame(
        state: &Xma,
        index: u32,
        voice: &mut Voice,
        scratch: &mut DecodeScratch,
        verify_pcm: bool,
    ) -> bool {
        let Some(context) = state.context(index) else { return false };
        if voice.decoder.is_some() {
            return false;
        }
        let mut decoding = DecoderContext::new(context, &state.slots[index as usize].ring);
        let pointers = (scratch.samples.as_ptr(), scratch.frame.as_ptr());
        let capacities = (scratch.samples.capacity(), scratch.frame.capacity());
        decode(&mut decoding, voice, scratch)
            && scratch.samples.is_empty()
            && scratch.frame.is_empty()
            && (scratch.samples.as_ptr(), scratch.frame.as_ptr()) == pointers
            && (scratch.samples.capacity(), scratch.frame.capacity()) == capacities
            && voice.decoder.is_some()
            && voice.trace.frames == 1
            && voice.trace.bad_frames == 0
            && voice.pcm.len() == xma::FRAME_SAMPLES
            && (!verify_pcm || voice.pcm.iter().all(|&sample| sample == 0))
    }

    #[derive(Default)]
    struct XmaActivationSamples {
        enable: Vec<u128>,
        first_frame: Vec<u128>,
        complete: Vec<u128>,
        burst: Vec<u128>,
        disable: Vec<u128>,
        carry_reenable: Vec<u128>,
        worker_finished_before_call: usize,
    }

    fn xma_probe_percentiles(label: &str, values: &mut [u128]) {
        if values.is_empty() {
            return;
        }
        values.sort_unstable();
        let percentile = |p: usize| values[(values.len() * p).div_ceil(100) - 1];
        // For this mono 48 kHz fixture, 128 samples is a 2.667 ms period.
        // This only counts component samples above that deadline, not title underruns.
        println!(
            "{label}: {} samples, p50 {} p95 {} p99 {} max {} ns, over 128-sample period {}",
            values.len(), percentile(50), percentile(95), percentile(99),
            values[values.len() - 1], values.iter().filter(|&&ns| ns > 2_666_667).count(),
        );
    }

    fn xma_probe_burst(count: usize, workers: usize, rounds: usize) -> XmaActivationSamples {
        use std::{sync::mpsc::channel, time::Duration};

        let _pool = XmaProbePool::new(count);
        let fixture = XmaActivationProbe::new(count);
        let state = &fixture.state;
        let mut samples = XmaActivationSamples::default();
        samples.enable.reserve(count * rounds);
        samples.disable.reserve(count * rounds);
        samples.burst.reserve(rounds);

        std::thread::scope(|scope| {
            let mut starts = Vec::new();
            let mut finishes = Vec::new();
            let mut tasks = Vec::new();
            for worker in 0..workers {
                let (start_tx, start_rx) = channel::<(Instant, bool)>();
                let (finish_tx, finish_rx) = channel();
                starts.push(start_tx);
                finishes.push(finish_rx);
                tasks.push(scope.spawn(move || {
                    let mut scratch = DecodeScratch::new();
                    let mut first = Vec::with_capacity(count.div_ceil(workers) * rounds);
                    let mut complete = Vec::with_capacity(count.div_ceil(workers) * rounds);
                    while let Ok((epoch, measured)) = start_rx.recv() {
                        let mut valid = true;
                        let mut latest = 0;
                        for index in (worker..count).step_by(workers) {
                            let started = Instant::now();
                            let mut guard = lock(&state.slots[index].voice);
                            valid &= guard.as_mut().is_some_and(|voice| {
                                xma_probe_first_frame(state, index as u32, voice, &mut scratch, !measured)
                            });
                            drop(guard);
                            let elapsed = started.elapsed().as_nanos();
                            latest = epoch.elapsed().as_nanos();
                            if measured {
                                first.push(elapsed);
                                complete.push(latest);
                            }
                        }
                        if finish_tx.send((latest, valid)).is_err() {
                            break;
                        }
                    }
                    (first, complete)
                }));
            }

            // One warmup round is not timed. Persistent workers own separate
            // scratch and decode one first frame per assigned slot after
            // all voices have been enabled. Under the real enable path the
            // process-global workers may also be woken, but they see an
            // empty global XMA; retain the same settings on both A/B arms.
            for round in 0..=rounds {
                for index in 0..count {
                    let started = Instant::now();
                    fixture.enable_fresh(index as u32);
                    if round != 0 {
                        samples.enable.push(started.elapsed().as_nanos());
                    }
                }
                let epoch = Instant::now();
                for start in &starts {
                    start.send((epoch, round != 0)).expect("probe worker started");
                }
                let mut latest = 0;
                for finish in &finishes {
                    let (end, valid) = finish.recv_timeout(Duration::from_secs(5))
                        .expect("probe worker finished first frames");
                    assert!(valid, "valid cold XMA frame was not decoded");
                    latest = latest.max(end);
                }
                if round != 0 {
                    samples.burst.push(latest);
                }
                for index in 0..count {
                    let started = Instant::now();
                    state.disable(index as u32);
                    if round != 0 {
                        samples.disable.push(started.elapsed().as_nanos());
                    }
                }
            }
            drop(starts);
            for task in tasks {
                let (mut first, mut complete) = task.join().expect("probe worker joined");
                samples.first_frame.append(&mut first);
                samples.complete.append(&mut complete);
            }
        });
        samples
    }

    // Attempt overlap of a real first-frame decoder call and a title-side
    // operation on the same slot. A failed try_lock proves the worker holds
    // the voice before release, not that the title's later call must block.
    fn xma_probe_same_slot(rounds: usize, verify_pcm: bool) -> XmaActivationSamples {
        use std::{sync::mpsc::channel, time::Duration};

        let _pool = XmaProbePool::new(1);
        let fixture = XmaActivationProbe::new(1);
        let overlap = XmaProbeCarry::new();
        // A valid silent mono carry, stored outside the timed activation.
        let carry = xma::Decoder::new(1, 48_000);
        let state = &fixture.state;
        let mut samples = XmaActivationSamples::default();
        samples.first_frame.reserve(rounds);
        samples.disable.reserve(rounds);
        samples.carry_reenable.reserve(rounds);
        let worker_finished = AtomicBool::new(false);

        std::thread::scope(|scope| {
            let (start_tx, start_rx) = channel();
            let (ready_tx, ready_rx) = channel();
            let (release_tx, release_rx) = channel();
            let (done_tx, done_rx) = channel();
            let finished = &worker_finished;
            let task = scope.spawn(move || {
                let mut scratch = DecodeScratch::new();
                while start_rx.recv().is_ok() {
                    let mut guard = lock(&state.slots[0].voice);
                    if ready_tx.send(()).is_err() || release_rx.recv().is_err() {
                        break;
                    }
                    let started = Instant::now();
                    let valid = guard.as_mut().is_some_and(|voice| {
                        xma_probe_first_frame(state, 0, voice, &mut scratch, verify_pcm)
                    });
                    drop(guard);
                    finished.store(true, Ordering::Release);
                    if done_tx.send((started.elapsed().as_nanos(), valid)).is_err() {
                        break;
                    }
                }
            });

            for round in 0..rounds {
                fixture.enable_fresh(0);
                let reenable = round % 2 != 0;
                if reenable {
                    let context = state.context(0).expect("probe context");
                    let words = {
                        let ring = lock(&state.slots[0].ring);
                        context.set(8, overlap.0.address);
                        context.snapshot(&ring)
                    };
                    assert!(save_carry(words, &carry));
                }
                worker_finished.store(false, Ordering::Release);
                start_tx.send(()).expect("probe worker started");
                ready_rx.recv_timeout(Duration::from_secs(5)).expect("voice lock held");
                assert!(matches!(state.slots[0].voice.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
                release_tx.send(()).expect("start overlap attempt");
                // True excludes overlap at the call's start; false still
                // does not prove that the title waited for the voice lock.
                samples.worker_finished_before_call += usize::from(worker_finished.load(Ordering::Acquire));
                let started = Instant::now();
                if reenable {
                    // This is the actual title API path: valid carry allocation
                    // before retirement of the previous live voice.
                    state.enable(0);
                    samples.carry_reenable.push(started.elapsed().as_nanos());
                } else {
                    state.disable(0);
                    samples.disable.push(started.elapsed().as_nanos());
                }
                let (first, valid) = done_rx.recv_timeout(Duration::from_secs(5))
                    .expect("probe first-frame decode finished");
                assert!(valid, "cold XMA frame failed during lifecycle contention");
                samples.first_frame.push(first);

                if reenable {
                    let guard = lock(&state.slots[0].voice);
                    let voice = guard.as_ref().expect("re-enabled voice");
                    assert!(voice.decoder.is_some(), "valid carry was not recovered");
                    assert_eq!(voice.trace.frames, 0, "old voice state was retained");
                    assert!(voice.pcm.is_empty(), "old voice PCM was retained");
                    drop(guard);
                    let mut marker = [0; CARRY_MARK_BYTES];
                    heap_slice(overlap.0.address, CARRY_MARK_BYTES)
                        .expect("probe overlap")
                        .copy_into(&mut marker);
                    assert!(carry_mark(&marker, 1).is_none(), "carry marker not consumed");
                    state.disable(0);
                } else {
                    assert!(lock(&state.slots[0].voice).is_none());
                }
            }
            drop(start_tx);
            task.join().expect("probe worker joined");
        });
        samples
    }

    #[test]
    fn concurrent_xma_first_frame_survives_disable_and_carry_reenable() {
        let _serial = lock(&CONTEXT_TESTS);
        let samples = xma_probe_same_slot(2, true);
        assert_eq!(samples.first_frame.len(), 2);
        assert_eq!(samples.disable.len(), 1);
        assert_eq!(samples.carry_reenable.len(), 1);
    }

    /// Run on a quiet host, comparing the same test from base and head.
    /// These timings include the real host decoder/lifecycle functions, but
    /// local worker threads are not registered with Pro Audio and there is
    /// no device or real title cadence. No timing assertion gates tests.
    #[test]
    #[ignore = "component activation latency benchmark; quiet host only"]
    fn xma_activation_tail_latency() {
        let _serial = lock(&CONTEXT_TESTS);
        for count in [8, 32, 64] {
            for workers in [1, 2] {
                let mut samples = xma_probe_burst(count, workers, 120);
                println!("cold XMA burst: {count} voices, {workers} workers");
                xma_probe_percentiles("context setup + enable", &mut samples.enable);
                xma_probe_percentiles("first frame lock+decode", &mut samples.first_frame);
                xma_probe_percentiles("per-voice completion from burst start", &mut samples.complete);
                xma_probe_percentiles("whole worker burst", &mut samples.burst);
                xma_probe_percentiles("disable", &mut samples.disable);
            }
        }
        let mut samples = xma_probe_same_slot(1200, false);
        println!("same-slot overlap attempts: worker had unlocked before title call in {} of {} attempts; other waits not guaranteed",
            samples.worker_finished_before_call, samples.first_frame.len());
        xma_probe_percentiles("first frame lock-held decode", &mut samples.first_frame);
        xma_probe_percentiles("disable overlap attempt", &mut samples.disable);
        xma_probe_percentiles("valid-carry re-enable overlap attempt", &mut samples.carry_reenable);
    }

    #[test]
    fn trace_input_end_keeps_millisecond_log_and_compact_cursor_slot() {
        let mut trace = Trace {
            since: Instant::now(),
            produced: 0,
            frames: 0,
            bad_frames: 0,
            peak: 0,
            input_ended: None,
        };
        for (elapsed, expected) in [
            (None, None),
            (Some(Duration::ZERO), Some(0)),
            (Some(Duration::from_nanos(999_999)), Some(0)),
            (Some(Duration::from_nanos(1_000_001)), Some(1)),
            (Some(Duration::from_millis(12_345)), Some(12_345)),
            (Some(Duration::MAX), Some(u128::from(u64::MAX) * 1_000 + 999)),
        ] {
            trace.input_ended = elapsed;
            assert_eq!(trace.input_ended_ms(), expected);
        }

        // At the measured Windows x64 layout, the cursor must not make
        // the two-worker scan step between 256-byte slots.
        #[cfg(all(windows, target_pointer_width = "64", feature = "xma-packet-cursor"))]
        assert!(
            std::mem::size_of::<Slot>() <= 3 * std::mem::align_of::<Slot>(),
            "packet cursor exceeds three aligned cache lines"
        );
    }

    #[test]
    fn unused_xma_contexts_do_not_preallocate_sample_buffers() {
        let inline = std::mem::size_of::<InlineSlot>();
        let boxed = std::mem::size_of::<Slot>();
        let decoder = std::mem::size_of::<xma::Decoder>();
        assert!(boxed < inline, "boxed decoder did not reduce slot metadata");
        println!("XMA actual metadata bytes: inline (same scratch policy) {inline}, boxed {boxed}, decoder {decoder}");
        // An empty slot must not contain enough inline space for a decoder.
        assert!(
            std::mem::size_of::<Slot>() < std::mem::size_of::<xma::Decoder>() / 8,
            "inactive slots reserve the decoder inline"
        );
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 8, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        {
            let pool = lock(&BUFFERS);
            assert!(pool.free.is_empty(), "unused contexts reserve no sample buffers");
            assert_eq!(pool.limit, 8);
            assert!(pool.free.capacity() >= pool.limit);
        }
        assert!(xma().slots.iter().all(|slot| lock(&slot.voice).is_none()));
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }

    #[test]
    fn xma_buffers_survive_reenable_and_disable_and_release_with_contexts() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 1, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        assert!(lock(&BUFFERS).free.is_empty());
        set_context_field(0, 1, 24, 3, 3);
        xma().enable(0);
        let pointers = {
            let state = xma();
            let mut voice = lock(&state.slots[0].voice);
            let v = voice.as_mut().unwrap();
            assert!(v.decoder.is_none(), "no frame and no carry: no decoder allocation");
            // Stand in for a decoder that has handled a frame. Re-enabling
            // this voice must release it, not keep it with pooled samples.
            v.decoder = Some(Box::new(xma::Decoder::new(1, 48_000)));
            v.pcm.extend([1; 300]);
            v.ended = true;
            state.slots[0].state.store(SLOT_DRAINED, Ordering::Release);
            v.pcm.as_slices().0.as_ptr()
        };
        let check = || {
            let state = xma();
            let voice = lock(&state.slots[0].voice);
            let v = voice.as_ref().unwrap();
            assert!(v.pcm.is_empty());
            assert!(v.decoder.is_none(), "re-enabled voice must start without the previous decoder");
            assert_eq!(v.pcm.as_slices().0.as_ptr(), pointers);
            assert_eq!(v.skip, 3 * xma::SUBFRAME_SAMPLES);
            assert!(!v.ended);
            assert_eq!(state.slots[0].state.load(Ordering::Acquire), SLOT_ACTIVE);
        };
        xma().enable(0);
        check();
        xma().disable(0);
        assert_eq!(lock(&BUFFERS).free.len(), 1);
        xma().enable(0);
        check();
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        let pool = lock(&BUFFERS);
        assert!(pool.free.is_empty());
        assert_eq!(pool.limit, 0);
    }

    #[test]
    fn worker_scratch_is_distinct_and_bounded() {
        // The only per-voice pooled allocation is the PCM queue.
        assert_eq!(std::mem::size_of::<VoiceBuffers>(), std::mem::size_of::<VecDeque<i16>>());
        let pool = VoiceBuffers::new();
        let legacy_samples = Vec::<i16>::with_capacity(2 * xma::FRAME_SAMPLES);
        let legacy_frame = Vec::<u8>::with_capacity(xma::PACKET_BYTES);
        let legacy_bytes = legacy_samples.capacity() * std::mem::size_of::<i16>() + legacy_frame.capacity();
        fn allocate(barrier: &std::sync::Barrier) -> (usize, usize, usize, usize) {
            let scratch = DecodeScratch::new();
            let result = (
                scratch.samples.as_ptr() as usize,
                scratch.frame.as_ptr() as usize,
                scratch.samples.capacity(),
                scratch.frame.capacity(),
            );
            // Both allocations are live at the same time.
            barrier.wait();
            std::hint::black_box(&scratch);
            result
        }
        let barrier = std::sync::Barrier::new(2);
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| allocate(&barrier));
            let second = scope.spawn(|| allocate(&barrier));
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_ne!(first.0, second.0);
        assert_ne!(first.1, second.1);
        assert!(first.2 >= 2 * xma::FRAME_SAMPLES);
        assert!(first.3 >= xma::MAX_FRAME_BYTES);
        assert!(second.2 >= 2 * xma::FRAME_SAMPLES);
        assert!(second.3 >= xma::MAX_FRAME_BYTES);
        println!(
            "XMA actual capacity bytes: per-voice PCM {}, legacy per-voice scratch {}, worker scratch [{}, {}]",
            pool.pcm.capacity() * std::mem::size_of::<i16>(),
            legacy_bytes,
            first.2 * std::mem::size_of::<i16>() + first.3,
            second.2 * std::mem::size_of::<i16>() + second.3,
        );
    }

    #[test]
    fn worker_scratch_reuses_storage_across_failed_frames_and_flush() {
        let _serial = lock(&CONTEXT_TESTS);
        struct Input {
            pointer: *mut c_void,
            apu: u32,
        }
        impl Input {
            fn new(data: &[u8]) -> Self {
                let mut pointer = std::ptr::null_mut();
                let mut apu = 0;
                let len = u32::try_from(data.len()).expect("test stream size fits u32");
                assert_eq!(ApuAlloc(&mut pointer, &mut apu, len, 0x800, 1), S_OK);
                heap_slice(apu, data.len()).expect("allocated test input").write_at(0, data);
                Self { pointer, apu }
            }
        }
        impl Drop for Input {
            fn drop(&mut self) {
                ApuFree(self.pointer);
            }
        }

        let good_bytes = silent_stream();
        let good = Input::new(&good_bytes);
        let mut bad_bytes = vec![0xff; xma::PACKET_BYTES];
        // One frame starts at bit 32, claiming the maximum non-sentinel
        // frame length, but the following packets are absent. Gathering
        // copies a partial payload before failing.
        bad_bytes[..4].copy_from_slice(&(1u32 << 26).to_be_bytes());
        bad_bytes[4..6].copy_from_slice(&(0x7ffeu16 << 1).to_be_bytes());
        let mut partial = Vec::new();
        assert!(xma::read_frame_into(&bad_bytes, 32, &mut partial).is_none());
        assert!(!partial.is_empty(), "fixture must exercise a partial gather");
        let bad = Input::new(&bad_bytes);

        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        let ring = Mutex::new(Taken::default());
        let configure = |apu: u32, packets: u32| {
            for word in 0..16 {
                context.set(word, 0);
            }
            if packets != 0 {
                context.set(0, packets | (1 << 20));
                context.set(2, 32);
                context.set(5, apu);
            }
            context.set(1, 3 << 27); // 48 kHz mono
        };
        let mut scratch = DecodeScratch::new();
        let pointers = (scratch.samples.as_ptr(), scratch.frame.as_ptr());
        let capacities = (scratch.samples.capacity(), scratch.frame.capacity());
        let check_scratch = |scratch: &DecodeScratch| {
            assert!(scratch.samples.is_empty() && scratch.frame.is_empty());
            assert_eq!((scratch.samples.as_ptr(), scratch.frame.as_ptr()), pointers);
            assert_eq!((scratch.samples.capacity(), scratch.frame.capacity()), capacities);
        };
        let run = |voice: &mut Voice, scratch: &mut DecodeScratch| {
            let mut decoding = DecoderContext::new(context, &ring);
            decode(&mut decoding, voice, scratch)
        };

        // Compare the host path to an independent direct decoder of the
        // same valid first frame, and poison scratch with different bytes.
        let frame = xma::read_frame(&good_bytes, 32).expect("valid synthetic frame");
        let mut reference = xma::Decoder::new(1, 48_000);
        let mut expected = Vec::new();
        reference.decode(&frame.data, frame.bits, &mut expected).unwrap();
        let mut first = queued_voice(0);
        first.ended = false;
        configure(good.apu, 2);
        scratch.samples.extend([123, -456]);
        scratch.frame.extend([0xaa, 0x55]);
        assert!(run(&mut first, &mut scratch));
        assert_eq!(first.pcm.iter().copied().collect::<Vec<_>>(), expected);
        check_scratch(&scratch);

        // A different voice's partial failed gather must not consume
        // previous samples or leave compressed bytes for its neighbour.
        let mut failed = queued_voice(0);
        failed.ended = false;
        configure(bad.apu, 1);
        scratch.samples.extend([321, -654]);
        scratch.frame.extend([0x55, 0xaa]);
        assert!(run(&mut failed, &mut scratch));
        assert!(failed.decoder.is_none() && failed.pcm.is_empty());
        assert_eq!(context.field(0, 20, 2), 0);
        check_scratch(&scratch);

        // A nonzero carried overlap, flushed on end-of-input, is copied
        // exactly once to its own voice before scratch is released.
        let carry = xma::Carry {
            block_len: [512, 0],
            samples: (0..xma::FRAME_SAMPLES / 2)
                .map(|i| (i as f32 - 128.0) / 256.0)
                .collect(),
        };
        let mut reference = xma::Decoder::new(1, 48_000);
        assert!(reference.resume(&carry));
        let decoder = reference.clone();
        let mut expected_tail = Vec::new();
        reference.flush(&mut expected_tail);
        assert!(expected_tail.iter().any(|&sample| sample != 0));
        let mut flushing = queued_voice(0);
        flushing.ended = false;
        flushing.decoder = Some(Box::new(decoder));
        configure(0, 0);
        scratch.samples.extend([1, 2, 3]);
        assert!(run(&mut flushing, &mut scratch));
        assert_eq!(flushing.pcm.iter().copied().collect::<Vec<_>>(), expected_tail);
        check_scratch(&scratch);
        assert!(!run(&mut flushing, &mut scratch));
        assert_eq!(flushing.pcm.iter().copied().collect::<Vec<_>>(), expected_tail);
        check_scratch(&scratch);

        let mut next = queued_voice(0);
        next.ended = false;
        configure(good.apu, 2);
        assert!(run(&mut next, &mut scratch));
        assert_eq!(next.pcm.iter().copied().collect::<Vec<_>>(), expected);
        assert_eq!(first.pcm.iter().copied().collect::<Vec<_>>(), expected);
        assert_eq!(flushing.pcm.iter().copied().collect::<Vec<_>>(), expected_tail);
        check_scratch(&scratch);

        // Successfully gather the longest non-sentinel frame from three
        // packets, including its non-byte-aligned tail. Each payload byte
        // is known independently of the reader; packet headers are not
        // part of the gathered frame.
        let max_bits = 0x7ffeusize;
        assert_eq!(max_bits.div_ceil(8), xma::MAX_FRAME_BYTES);
        let payload = xma::PACKET_BYTES - 4;
        let mut expected_frame: Vec<u8> = (0..xma::MAX_FRAME_BYTES)
            .map(|i| (i % 251) as u8)
            .collect();
        // A valid fixed stereo tile header (one 512-sample subframe),
        // no post-processing, no DRC/trim/fill, and an explicitly set
        // reserved subframe bit. The gather succeeds but decode must
        // reject the reserved bit before coefficient parsing.
        expected_frame[..2].copy_from_slice(&((0x7ffeu16 << 1) | 1).to_be_bytes());
        expected_frame[2] = 0;
        expected_frame[3] = 0x08;
        *expected_frame.last_mut().expect("nonempty frame") &= 0xfc;
        assert_eq!(expected_frame.len().div_ceil(payload), 3);
        let mut max_packets = vec![0xcc; 3 * xma::PACKET_BYTES];
        for (index, chunk) in expected_frame.chunks(payload).enumerate() {
            let at = index * xma::PACKET_BYTES;
            // Only packet zero starts a frame. The subsequent two headers
            // describe continuation payload and no new starts.
            let header = match index {
                0 => 1u32 << 26,
                1 => u32::try_from(payload * 8).expect("packet payload") << 11,
                _ => u32::try_from(max_bits - 2 * payload * 8).expect("frame tail") << 11,
            };
            max_packets[at..at + 4].copy_from_slice(&header.to_be_bytes());
            max_packets[at + 4..at + 4 + chunk.len()].copy_from_slice(chunk);
        }
        let max_frame = xma::read_frame_into(&max_packets, 32, &mut scratch.frame)
            .expect("complete maximum frame");
        assert_eq!((max_frame.bits, max_frame.start, max_frame.next), (max_bits, 32, None));
        assert_eq!(scratch.frame, expected_frame);
        assert_eq!((scratch.samples.as_ptr(), scratch.frame.as_ptr()), pointers);
        assert_eq!((scratch.samples.capacity(), scratch.frame.capacity()), capacities);
        scratch.clear();
        check_scratch(&scratch);

        // The real host decode must now gather that same maximum frame
        // (also exercises PacketCursor when enabled), take the *actual*
        // malformed stereo error path, and publish the decoder's full
        // frame of silence to its voice only.
        let max_input = Input::new(&max_packets);
        configure(max_input.apu, 3);
        context.set_field(1, 29, 1, 1);
        let mut reference = xma::Decoder::new(2, 48_000);
        let mut stereo_expected = Vec::new();
        let error = reference.decode(&expected_frame, max_bits, &mut stereo_expected)
            .expect_err("explicit reserved subframe bit must reject stereo frame");
        assert_eq!(error.0, "reserved bit");
        assert_eq!(stereo_expected.len(), 2 * xma::FRAME_SAMPLES);
        assert!(stereo_expected.iter().all(|&sample| sample == 0));
        let mut stereo = queued_voice(0);
        stereo.ended = false;
        assert!(run(&mut stereo, &mut scratch));
        assert_eq!(stereo.pcm.iter().copied().collect::<Vec<_>>(), stereo_expected);
        assert_eq!(stereo.trace.bad_frames, 1);
        check_scratch(&scratch);
    }

    #[test]
    fn xma_pool_never_retains_more_than_the_context_limit() {
        let mut pool = BufferPool::new(1);
        let room = pool.free.capacity();
        assert!(pool.free.is_empty());
        assert!(pool.put(VoiceBuffers::new()).is_none());
        assert!(pool.put(VoiceBuffers::new()).is_some());
        assert_eq!(pool.free.len(), 1);
        assert_eq!(pool.free.capacity(), room);
        let mut disabled = BufferPool::new(0);
        assert!(disabled.put(VoiceBuffers::new()).is_some());
        assert!(disabled.free.is_empty());
        assert_eq!(disabled.free.capacity(), 0);
    }

    /// The title marks an input valid and takes the mark back, over and over,
    /// while the decoder moves its write position in the same word. Each
    /// finds its own bits as it left them.
    #[test]
    fn a_field_set_beside_the_title_loses_none_of_its_bits() {
        const VALID: u32 = 1 << 21;
        const TURNS: u32 = 400_000;
        let words: [AtomicU32; 16] = Default::default();
        let done = AtomicBool::new(false);
        let both = std::sync::Barrier::new(2);
        let lost = std::thread::scope(|threads| {
            let title = threads.spawn(|| {
                both.wait();
                let lost = (0..TURNS)
                    .filter(|turn| {
                        let before = words[0].fetch_xor(VALID, Ordering::Relaxed) & VALID != 0;
                        before != (turn % 2 == 1)
                    })
                    .count();
                done.store(true, Ordering::Relaxed);
                lost
            });
            let context = Context(words[0].as_ptr());
            let mut write = 0;
            both.wait();
            while !done.load(Ordering::Relaxed) {
                write = (write + 1) % 32;
                context.set_field(0, 27, 5, write);
                assert_eq!(context.field(0, 27, 5), write, "the title touches no bit of the decoder's");
            }
            title.join().expect("the title's thread")
        });
        assert_eq!(lost, 0, "of {TURNS} changes of the title's bit, so many were undone");
        assert_eq!(words[0].load(Ordering::Relaxed) & VALID, 0, "an even number of turns");
    }

    #[test]
    fn xma_snapshot_keeps_format_and_merges_only_changed_fields() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 16];
        let state = Xma { array: words.as_mut_ptr() as usize, slots: vec![Slot::default()] };
        let context = state.context(0).unwrap();
        context.set(0, 2 | 1 << 20 | 4 << 22 | 3 << 27);
        // Input 1 size, loop end/start skips, initial skip, 48 kHz stereo;
        // the output starts full (writable is clear).
        context.set(1, 3 | 2 << 12 | 5 << 17 | 2 << 24 | 3 << 27 | 1 << 29);
        let mut decoding = DecoderContext::new(context, &state.slots[0].ring);
        // The snapshot is alive, but holds no ring guard: the mixer can
        // free a block and set writable immediately.
        state.advance_read(0, 1);
        {
            let _ring = lock(&state.slots[0].ring);
            // Model live changes after the snapshot was taken.
            context.set_field(0, 0, 12, 9);
            context.set_field(0, 27, 5, 2);
        }
        decoding.set_field(0, 20, 1, 0);
        let live = context.snapshot(&lock(&state.slots[0].ring));
        assert_eq!(decoding.channels(), 2);
        assert_eq!(decoding.rate(), 48_000);
        assert_eq!(decoding.field(1, 0, 12), 3);
        assert_eq!(decoding.field(1, 12, 2), 2);
        assert_eq!(decoding.field(1, 17, 3), 5);
        assert_eq!(decoding.field(1, 24, 3), 2);
        assert_eq!(decoding.field(1, 31, 1), 0, "format reads use the private snapshot");
        assert_eq!(live.field(1, 31, 1), 1, "the mixer's update survives");
        assert_eq!(live.field(9, 0, 5), 1);
        assert_eq!(live.field(0, 20, 1), 0, "decoder change was applied");
        assert_eq!(live.field(0, 0, 12), 9, "unrelated live fields were not overwritten");
        assert_eq!(live.field(0, 27, 5), 2);
    }

    #[test]
    fn xma_publication_uses_the_live_read_position() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 16];
        let state = Xma { array: words.as_mut_ptr() as usize, slots: vec![Slot::default()] };
        let context = state.context(0).unwrap();
        context.set(0, 4 << 22 | 3 << 27);
        context.set(1, 1 << 31);
        let ring = &state.slots[0].ring;
        let decoding = DecoderContext::new(context, ring);
        assert_eq!(decoding.field(9, 0, 5), 0);
        // A write wrapping to 0 would fill the ring against the snapshot's
        // old read position. A mixer read during decoding makes room.
        state.advance_read(0, 1);
        publish(context, 4, 0, ring);
        let live = context.snapshot(&lock(ring));
        assert_eq!(live.field(0, 27, 5), 0);
        assert_eq!(live.field(9, 0, 5), 1);
        assert_eq!(live.field(1, 31, 1), 1, "do not lose the mixer's freed space");
        // Publication still marks a ring full when its LIVE positions meet.
        state.advance_read(0, 3);
        publish(context, 4, 0, ring);
        assert_eq!(context.snapshot(&lock(ring)).field(1, 31, 1), 0);
    }

    #[test]
    fn xma_read_commands_do_not_wait_for_decoder_state() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 16];
        let state = std::sync::Arc::new(Xma {
            array: words.as_mut_ptr() as usize,
            slots: vec![Slot::default()],
        });
        let context = state.context(0).unwrap();
        context.set(0, 4 << 22);
        let decoding = lock(&state.slots[0].voice);
        let reader = state.clone();
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            reader.advance_read(0, 1);
            done.send(()).unwrap();
        });
        let completed = finished.recv_timeout(std::time::Duration::from_secs(5)).is_ok();
        // Always release/join before asserting, so a regression does not
        // leave a thread using the context after its storage is released.
        drop(decoding);
        worker.join().unwrap();
        assert!(completed, "the mixer waited for the decoder's voice lock");
        assert_eq!(context.field(9, 0, 5), 1);
        assert_eq!(context.field(1, 31, 1), 1);
        assert_eq!(lock(&state.slots[0].ring).blocks, 1);
    }

    fn queued_voice(blocks: usize) -> Voice {
        Voice {
            decoder: None,
            #[cfg(feature = "xma-packet-cursor")]
            packet_cursor: xma::PacketCursor::default(),
            pcm: std::iter::repeat_n(0, blocks * SAMPLES_PER_BLOCK).collect(),
            skip: 0,
            ended: true,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                input_ended: None,
            },
        }
    }

    #[test]
    fn xma_visits_the_next_voice_before_refilling_the_first() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut words = [0u32; 32];
        let state = std::sync::Arc::new(Xma {
            array: words.as_mut_ptr() as usize,
            slots: (0..2).map(|_| Slot {
                voice: Mutex::new(Some(queued_voice(4))),
                ring: Mutex::new(Taken::default()),
                state: AtomicU8::new(SLOT_ACTIVE),
            }).collect(),
        });
        let mut outputs = Vec::new();
        for i in 0..2 {
            let (mut output, mut apu) = (std::ptr::null_mut(), 0);
            assert_eq!(ApuAlloc(&mut output, &mut apu, 4 * BLOCK_BYTES as u32, 256, 2), S_OK);
            outputs.push(output);
            let context = state.context(i).unwrap();
            context.set(0, 4 << 22);
            context.set(1, 1 << 31);
            context.set(7, apu);
        }
        // Block voice 1. Voice 0 must publish only its first block before
        // the scheduler visits voice 1, regardless of CPU timing.
        let second = lock(&state.slots[1].voice);
        let decoder = state.clone();
        let worker = std::thread::spawn(move || decoder.pump(&mut Vec::new(), &mut DecodeScratch::new()));
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let first = loop {
            let produced = state.slots[0].voice.try_lock().ok()
                .and_then(|v| v.as_ref().map(|v| v.trace.produced));
            if produced.is_some_and(|n| n > 0) || Instant::now() >= deadline {
                break produced;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        drop(second);
        worker.join().unwrap();
        outputs.into_iter().for_each(|p| ApuFree(p));
        assert_eq!(first, Some(SAMPLES_PER_BLOCK), "one voice filled before the next got a turn");
    }

    /// A read block past the end of the ring (6 on a ring of four) is block
    /// 2 of it: a stream that loops forever fills blocks 0 and 1 and the
    /// pass ends. It used to fill the ring for good, holding the voice.
    #[test]
    fn xma_read_blocks_past_the_ring_end_wrap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );
        // SAFETY: the ring was just allocated.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x400) };

        // As in `xma_contexts_decode_into_their_output_rings`, but looping
        // forever from the first frame to the last, and read block 6.
        context.set(0, 2 | 255 << 12 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, (xma::PACKET_BYTES * 8 + 32 + 2 * 31) as u32);
        context.set(5, input_apu);
        context.set(7, output_apu);
        context.set(9, 6);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        // A pass on a thread of its own (the decoding thread runs them too),
        // so that one that never ends fails this test instead of hanging it.
        let (done, passed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma().pump(&mut Vec::new(), &mut DecodeScratch::new());
            let _ = done.send(());
        });
        let five = std::time::Duration::from_secs(5);
        let wait = || passed.recv_timeout(five).is_ok();
        let ended = wait();
        if !ended {
            // End it as a full ring would, to release the contexts below.
            set_context_field(1, 1, 31, 1, 0);
            assert!(wait(), "the XMA pass did not end on a full ring either");
        }
        let words = observed_context(1);
        let (write, writable) = (words.field(0, 27, 5), words.field(1, 31, 1));
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x400) }.to_vec();

        submit(DISABLE_XMA, &[1]);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ended, "the XMA pass never ended");
        // Blocks 0 and 1 written (silence), 2 and 3 left for the title.
        assert_eq!((write, writable), (2, 0));
        assert!(ring[..0x200].iter().all(|&b| b == 0));
        assert!(ring[0x200..].iter().all(|&b| b == 0x55));
    }

    /// A write block past the end of the ring (6 on a ring of four) is block
    /// 2 of it: blocks 2, 3 and 0 are filled, up to the read block (1). It
    /// used to write block 6 first, past the ring's end.
    #[test]
    fn xma_write_blocks_past_the_ring_end_wrap() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x800, 0x100, 2),
            S_OK
        );
        // SAFETY: the allocation was just made: the ring (four blocks) and a guard
        // area after it, which the pass must not touch.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x800) };

        // As in `xma_contexts_decode_into_their_output_rings`, but looping
        // forever from the first frame to the last; write block 6, read block 1.
        context.set(0, 2 | 255 << 12 | 1 << 20 | 4 << 22 | 6 << 27);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(3, 32);
        context.set(4, (xma::PACKET_BYTES * 8 + 32 + 2 * 31) as u32);
        context.set(5, input_apu);
        context.set(7, output_apu);
        context.set(9, 1);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        // A pass on a thread of its own (the decoding thread runs them too),
        // so that one that never ends fails this test instead of hanging it.
        let (done, passed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            xma().pump(&mut Vec::new(), &mut DecodeScratch::new());
            let _ = done.send(());
        });
        let five = std::time::Duration::from_secs(5);
        let wait = || passed.recv_timeout(five).is_ok();
        let ended = wait();
        if !ended {
            // End it as a full ring would, to release the contexts below.
            set_context_field(1, 1, 31, 1, 0);
            assert!(wait(), "the XMA pass did not end on a full ring either");
        }
        let words = observed_context(1);
        let (write, writable) = (words.field(0, 27, 5), words.field(1, 31, 1));
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x800) }.to_vec();

        submit(DISABLE_XMA, &[1]);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ended, "the XMA pass never ended");
        // Blocks 2, 3 and 0 written (silence), 1 left for the title, and
        // nothing past the ring.
        assert_eq!((write, writable), (1, 0));
        assert!(ring[0x400..].iter().all(|&b| b == 0x55), "written past the ring");
        let block = |n: usize| &ring[n * 0x100..(n + 1) * 0x100];
        assert!([0, 2, 3].iter().all(|&n| block(n).iter().all(|&b| b == 0)));
        assert!(block(1).iter().all(|&b| b == 0x55));
    }

    #[test]
    fn two_worker_real_decode_matches_serial_with_concurrent_reader() {
        let _serial = lock(&CONTEXT_TESTS);
        const VOICES: usize = 2;
        let stream = silent_stream();

        let make_state = || {
            let mut words = vec![0u32; VOICES * 16];
            let mut slots = Vec::with_capacity(VOICES);
            let mut buffers = Vec::with_capacity(VOICES);

            for index in 0..VOICES {
                let mut input = std::ptr::null_mut();
                let mut input_apu = 0u32;
                assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        stream.as_ptr(),
                        input.cast::<u8>(),
                        stream.len(),
                    );
                }

                let mut output = std::ptr::null_mut();
                let mut output_apu = 0u32;
                assert_eq!(
                    ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
                    S_OK
                );
                unsafe {
                    std::ptr::write_bytes(output.cast::<u8>(), 0x55, 0x400);
                }

                let context = Context(unsafe { words.as_mut_ptr().add(index * 16) });
                context.set(0, 2 | (1 << 20) | (4 << 22));
                context.set(1, (1 << 31) | (3 << 27));
                context.set(2, 32);
                context.set(5, input_apu);
                context.set(7, output_apu);

                slots.push(Slot {
                    voice: Mutex::new(Some(Voice {
                        decoder: None,
                        #[cfg(feature = "xma-packet-cursor")]
                        packet_cursor: xma::PacketCursor::default(),
                        pcm: std::collections::VecDeque::new(),
                        skip: 0,
                        ended: false,
                        trace: Trace {
                            since: Instant::now(),
                            produced: 0,
                            frames: 0,
                            bad_frames: 0,
                            peak: 0,
                            input_ended: None,
                        },
                    })),
                    ring: Mutex::new(Taken::default()),
                    state: AtomicU8::new(SLOT_ACTIVE),
                });
                buffers.push((input, output));
            }

            (
                Xma {
                    array: words.as_mut_ptr() as usize,
                    slots,
                },
                words,
                buffers,
            )
        };

        let run_state = |state: std::sync::Arc<Xma>, workers: usize| {
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            let reader_state = state.clone();
            let reader_deadline = deadline;
            let reader = std::thread::spawn(move || {
                loop {
                    let all_ended = reader_state.slots.iter().all(|slot| {
                        lock(&slot.voice)
                            .as_ref()
                            .map_or(true, |voice| voice.ended && voice.pcm.is_empty())
                    });
                    let mut all_empty = true;
                    for index in 0..reader_state.slots.len() {
                        let context = reader_state.context(index as u32).unwrap();
                        let (read, write, writable) = {
                            let _ring = lock(&reader_state.slots[index].ring);
                            (
                                context.field(9, 0, 5),
                                context.field(0, 27, 5),
                                context.field(1, 31, 1),
                            )
                        };
                        if read != write || writable == 0 {
                            if !reader_state.advance_read_no_wake(index as u32, 1) {
                                return false;
                            }
                            all_empty = false;
                        }
                    }

                    if all_ended && all_empty {
                        return true;
                    }
                    if Instant::now() >= reader_deadline {
                        return false;
                    }
                    std::thread::yield_now();
                }
            });

            let mut worker_handles = Vec::with_capacity(workers);
            for worker_id in 0..workers {
                let worker_state = state.clone();
                let worker_deadline = deadline;
                worker_handles.push(std::thread::spawn(move || {
                    let mut busy = Vec::new();
                    let mut scratch = DecodeScratch::new();
                    loop {
                        worker_state.pump_partition(&mut busy, &mut scratch, worker_id, workers);
                        let done =
                            (worker_id..worker_state.slots.len())
                                .step_by(workers)
                                .all(|index| {
                                    lock(&worker_state.slots[index].voice)
                                        .as_ref()
                                        .map_or(true, |voice| voice.ended && voice.pcm.is_empty())
                                });
                        if done {
                            return true;
                        }
                        if Instant::now() >= worker_deadline {
                            return false;
                        }
                        std::thread::yield_now();
                    }
                }));
            }

            let mut workers_done = true;
            for handle in worker_handles {
                workers_done &= handle.join().unwrap();
            }
            let reader_done = reader.join().unwrap();
            workers_done && reader_done
        };

        let (serial, _serial_words, serial_buffers) = make_state();
        let serial = std::sync::Arc::new(serial);
        assert!(
            run_state(serial.clone(), 1),
            "serial decode/read run completed"
        );

        let (parallel, _parallel_words, parallel_buffers) = make_state();
        let parallel = std::sync::Arc::new(parallel);
        assert!(
            run_state(parallel.clone(), 2),
            "two-worker decode/read run completed"
        );

        for index in 0..VOICES {
            let serial_voice = lock(&serial.slots[index].voice);
            let serial_voice = serial_voice.as_ref().unwrap();
            let parallel_voice = lock(&parallel.slots[index].voice);
            let parallel_voice = parallel_voice.as_ref().unwrap();

            assert!(serial_voice.ended);
            assert!(serial_voice.pcm.is_empty());
            assert!(parallel_voice.ended);
            assert!(parallel_voice.pcm.is_empty());
            assert_eq!(serial_voice.trace.produced, 26 * SAMPLES_PER_BLOCK);
            assert_eq!(parallel_voice.trace.produced, serial_voice.trace.produced);
            assert_eq!(parallel_voice.trace.frames, serial_voice.trace.frames);
            assert_eq!(serial_voice.trace.bad_frames, 0);
            assert_eq!(parallel_voice.trace.bad_frames, 0);

            let serial_context = serial.context(index as u32).unwrap();
            let parallel_context = parallel.context(index as u32).unwrap();
            let serial_ring = lock(&serial.slots[index].ring);
            let serial_read = serial_context.field(9, 0, 5);
            let serial_write = serial_context.field(0, 27, 5);
            let serial_writable = serial_context.field(1, 31, 1);
            drop(serial_ring);
            let parallel_ring = lock(&parallel.slots[index].ring);
            let parallel_read = parallel_context.field(9, 0, 5);
            let parallel_write = parallel_context.field(0, 27, 5);
            let parallel_writable = parallel_context.field(1, 31, 1);
            drop(parallel_ring);

            assert_eq!(serial_read, serial_write);
            assert_eq!(parallel_read, parallel_write);
            assert_eq!(serial_writable, 1);
            assert_eq!(parallel_writable, 1);
            assert_eq!(parallel_read, serial_read);

            let serial_pcm =
                unsafe { std::slice::from_raw_parts(serial_buffers[index].1.cast::<u8>(), 0x400) };
            let parallel_pcm = unsafe {
                std::slice::from_raw_parts(parallel_buffers[index].1.cast::<u8>(), 0x400)
            };
            assert_eq!(parallel_pcm, serial_pcm);
            assert!(serial_pcm.iter().all(|&sample| sample == 0));
        }

        drop(serial);
        drop(parallel);
        for (input, output) in serial_buffers.into_iter().chain(parallel_buffers) {
            ApuFree(input);
            ApuFree(output);
        }
    }

    #[test]
    fn xma_contexts_decode_into_their_output_rings() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 4, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let context = Context(request.arrays[4].cast::<u32>().wrapping_add(16));

        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(
            ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2),
            S_OK
        );
        // SAFETY: the ring was just allocated.
        unsafe { output.cast::<u8>().write_bytes(0x55, 0x400) };

        // As the title sets one up: two packets, input 0 valid, a ring of
        // four blocks, writable, 48 kHz mono, reading from the first frame.
        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(7, output_apu);

        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x1000, 0x1000), S_OK);
        let submit = |command: u32, words: &[u32]| {
            assert_eq!(
                (m.submit)(acp, command, 0xf1, u32::MAX, words.as_ptr().cast(), 0),
                S_OK
            );
        };
        submit(ENABLE_XMA, &[1]);
        xma().pump(&mut Vec::new(), &mut DecodeScratch::new());
        // Full: all four blocks written (silence), the write block wrapped
        // onto the read block, and the ring no longer writable.
        assert_eq!(observed_context(1).field(0, 27, 5), 0);
        assert_eq!(observed_context(1).field(1, 31, 1), 0);
        // SAFETY: the ring.
        let ring = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), 0x400) };
        assert!(ring.iter().all(|&b| b == 0));

        // Read four blocks at a time until the input has run out and the
        // ring keeps room (the decoding thread may fill it too).
        for _ in 0..20 {
            submit(ADVANCE_XMA_READ, &[1, 4]);
            xma().pump(&mut Vec::new(), &mut DecodeScratch::new());
            let words = observed_context(1);
            if words.field(2, 31, 1) == 1 && words.field(1, 31, 1) == 1 {
                break;
            }
        }
        // Six frames and the flushed tail: 3,328 samples, 26 blocks.
        let produced = |x: &Xma| lock(&x.slots[1].voice).as_ref().map(|v| v.trace.produced);
        assert_eq!(produced(&xma()), Some(26 * SAMPLES_PER_BLOCK));
        assert_eq!(observed_context(1).field(0, 20, 2), 0, "input used up");
        assert_eq!(observed_context(1).field(2, 26, 5), INPUT_INVALID);

        // A count near `u32::MAX` wraps the read block like any other
        // (3 + 0xffff_ffff blocks on a ring of four is block 2); the sum
        // used to overflow.
        set_context_field(1, 9, 0, 5, 3);
        submit(ADVANCE_XMA_READ, &[1, u32::MAX]);
        assert_eq!(observed_context(1).field(9, 0, 5), 2);

        // Refill the other input without disabling the voice. The next
        // block must take a fresh snapshot, notice the new valid bit and
        // packet count, and clear the old input-exhaustion flags.
        {
            let state = xma();
            let _ring = lock(&state.slots[1].ring);
            context.set(6, input_apu);
            context.set_field(1, 0, 12, 2);
            context.set_field(0, 21, 1, 1);
        }
        xma().pump(&mut Vec::new(), &mut DecodeScratch::new());
        assert!(produced(&xma()).unwrap() > 26 * SAMPLES_PER_BLOCK);
        let words = observed_context(1);
        assert_eq!(words.field(4, 31, 1), 1, "switched to the refilled input");
        assert_eq!(words.field(2, 26, 6), 0, "input exhaustion flags cleared");

        submit(DISABLE_XMA, &[1]);
        assert_eq!(produced(&xma()), None);
        (m.release)(acp);
        ApuFree(input);
        ApuFree(output);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }

    /// A context with an overlap buffer keeps its carry there when its
    /// input runs out, instead of flushing it; the next context of the voice
    /// goes on from it, once.
    #[test]
    fn consecutive_contexts_go_on_through_the_overlap_buffer() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };
        // A small buffer in a block of its own, smaller than the whole
        // carry: it used to be refused there, so the carry was never kept.
        let (mut overlap, mut overlap_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut overlap, &mut overlap_apu, 0x100, 0x80, 2), S_OK);
        // SAFETY: the buffer just allocated.
        unsafe { overlap.cast::<u8>().write_bytes(0x55, 0x100) };

        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        // Two packets, input 0 valid, 48 kHz mono, an overlap buffer.
        context.set(0, 2 | 1 << 20 | 4 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(2, 32);
        context.set(5, input_apu);
        context.set(8, overlap_apu);
        let mut voice = Voice {
            decoder: None,
            #[cfg(feature = "xma-packet-cursor")]
            packet_cursor: xma::PacketCursor::default(),
            pcm: VecDeque::new(),
            skip: 0,
            ended: false,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                input_ended: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        let mut decoding = DecoderContext::new(context, &ring);
        assert!(voice.decoder.is_none());
        let mut decoder_at = None;
        let mut scratch = DecodeScratch::new();
        for _ in 0..32 {
            let more = decode(&mut decoding, &mut voice, &mut scratch);
            if let Some(decoder) = voice.decoder.as_deref() {
                let at = std::ptr::from_ref(decoder);
                assert_eq!(*decoder_at.get_or_insert(at), at, "one decoder allocation per voice");
            }
            if !more || voice.ended {
                break;
            }
        }
        assert!(decoder_at.is_some(), "decoded frames must have created a decoder");
        assert!(voice.ended);
        // Six frames, and no tail: it went to the buffer.
        assert_eq!(voice.pcm.len(), 6 * xma::FRAME_SAMPLES);
        // SAFETY: the buffer just allocated.
        let kept = unsafe { std::slice::from_raw_parts(overlap.cast::<u8>(), 0x100) }.to_vec();
        assert_eq!((&kept[..4], kept[4]), (&CARRY_TAG[..], 1));
        assert!(kept[CARRY_MARK_BYTES..].iter().all(|&b| b == 0x55), "written past the marker");

        // The next context, given the same buffer, goes on from it; once.
        let mut next = [0u32; 16];
        let following = Context(next.as_mut_ptr());
        following.set(1, 3 << 27);
        following.set(8, overlap_apu);
        let following = following.snapshot(&lock(&ring));
        assert!(resume_carry(following, 1, following.rate()).is_some());
        assert!(resume_carry(following, 1, following.rate()).is_none(), "gone on from once");
        // A context of other channels does not take it.
        assert!(save_carry(decoding.words, voice.decoder.as_ref().unwrap()));
        assert!(resume_carry(following, 2, 48_000).is_none());

        // A title that copies the buffer's bytes to another buffer: the
        // marker goes with them, and the carry with it.
        let (mut copy, mut copy_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut copy, &mut copy_apu, 0x100, 0x80, 2), S_OK);
        // SAFETY: both buffers are 0x100 bytes.
        unsafe { std::ptr::copy_nonoverlapping(overlap.cast::<u8>(), copy.cast::<u8>(), 0x100) };
        let following = overlap_context(copy_apu);
        assert!(resume_carry(following, 1, following.rate()).is_some(), "went on from the copy");
        ApuFree(input);
        ApuFree(overlap);
        ApuFree(copy);
    }

    /// A context of 48 kHz mono reading its overlap from `apu`, as a
    /// worker sees it.
    fn overlap_context(apu: u32) -> ContextWords {
        let mut words = [0u32; 16];
        words[1] = 3 << 27;
        words[8] = apu;
        ContextWords(words)
    }

    /// Past `CARRIES_KEPT` carries the oldest is dropped: its marker then
    /// names nothing, so the context starts afresh rather than going on
    /// from a carry of another voice; newer markers still go on.
    #[test]
    fn the_oldest_carry_is_dropped_and_its_marker_fails_closed() {
        let _serial = lock(&CONTEXT_TESTS);
        let decoder = xma::Decoder::new(1, 48_000);
        let (mut a, mut a_apu) = (std::ptr::null_mut(), 0);
        let (mut b, mut b_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut a, &mut a_apu, 0x100, 0x80, 2), S_OK);
        assert_eq!(ApuAlloc(&mut b, &mut b_apu, 0x100, 0x80, 2), S_OK);
        lock(&CARRIES).kept.clear();
        let (context_a, context_b) = (overlap_context(a_apu), overlap_context(b_apu));

        assert!(save_carry(context_a, &decoder));
        // Each save into `b` over a cleared marker leaves the one before
        // behind, as a buffer the title reused for something else would.
        for _ in 0..CARRIES_KEPT {
            // SAFETY: the buffer just allocated.
            unsafe { b.cast::<u8>().write_bytes(0, CARRY_MARK_BYTES) };
            assert!(save_carry(context_b, &decoder));
        }
        assert_eq!(lock(&CARRIES).kept.len(), CARRIES_KEPT);

        let kept_before = lock(&CARRIES).kept.len();
        assert!(resume_carry(context_a, 1, 48_000).is_none(), "dropped");
        // SAFETY: the buffer just allocated.
        let tag = unsafe { std::slice::from_raw_parts(a.cast::<u8>(), 4) };
        assert_eq!(tag, [0; 4], "the stale marker is cleared");
        assert_eq!(
            lock(&CARRIES).kept.len(),
            kept_before,
            "no other carry taken"
        );
        assert!(resume_carry(context_a, 1, 48_000).is_none());

        // The newest goes on, once.
        assert!(resume_carry(context_b, 1, 48_000).is_some());
        assert!(resume_carry(context_b, 1, 48_000).is_none());
        lock(&CARRIES).kept.clear();
        ApuFree(a);
        ApuFree(b);
    }

    /// Releasing contexts clears saved carries, reusable buffers and seen
    /// flowgraph IDs; an old overlap marker cannot resume afterward.
    #[test]
    fn releasing_the_contexts_drops_carries_and_reusable_buffers() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut request = ShapeContexts {
            counts: [0, 0, 0, 0, 1, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        {
            let pool = lock(&BUFFERS);
            assert_eq!((pool.free.len(), pool.limit), (0, 1));
        }
        set_context_field(0, 1, 24, 3, 3);
        xma().enable(0);
        xma().disable(0);
        assert_eq!(lock(&BUFFERS).free.len(), 1, "release must drop retained storage");
        let (mut buffer, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut buffer, &mut apu, 0x100, 0x80, 2), S_OK);
        let context = overlap_context(apu);
        assert!(save_carry(context, &xma::Decoder::new(1, 48_000)));
        assert!(!lock(&CARRIES).kept.is_empty());
        lock(&SEEN_FLOWGRAPHS).insert(0x1955);
        assert!(!lock(&SEEN_FLOWGRAPHS).is_empty());

        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(lock(&CARRIES).kept.is_empty());
        assert!(lock(&SEEN_FLOWGRAPHS).is_empty());
        {
            let pool = lock(&BUFFERS);
            assert!(pool.free.is_empty());
            assert_eq!(pool.limit, 0);
        }
        assert!(resume_carry(context, 1, 48_000).is_none());
        ApuFree(buffer);
    }

    #[cfg(feature = "xma-packet-cursor")]
    #[test]
    fn xma_refill_at_the_same_address_and_offset_starts_a_new_packet_walk() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut apu, 0x800, 0x800, 1), S_OK);
        let packet = heap_slice(apu, xma::PACKET_BYTES).unwrap();
        packet.write_at(0, &silent_stream()[..xma::PACKET_BYTES]);
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        context.set(0, 1 | 1 << 20);
        context.set(1, 3 << 27);
        context.set(5, apu);
        let ring = Mutex::new(Taken::default());
        let mut decoding = DecoderContext::new(context, &ring);
        let mut scratch = DecodeScratch::new();
        let mut voice = queued_voice(0);
        voice.ended = false;
        assert!(decode(&mut decoding, &mut voice, &mut scratch));
        assert_eq!(context.field(2, 0, 26), 63);

        // The refilled packet has only one start, exactly where the old
        // input had two frames left. The second frame is now padding.
        decoding.set_field(0, 20, 1, 0);
        decode(&mut decoding, &mut voice, &mut scratch);
        assert!(voice.ended);
        packet.write_at(0, &(1u32 << 26 | 31 << 11).to_be_bytes());
        decoding.set_field(0, 20, 1, 1);
        assert!(decode(&mut decoding, &mut voice, &mut scratch));
        assert_eq!(voice.trace.frames, 2);
        assert_eq!(voice.trace.bad_frames, 0);
        assert_eq!(context.field(2, 0, 26), 0);
        assert_eq!(context.field(0, 20, 1), 0);
        ApuFree(input);
    }

    /// A loop over the first two frames, which ends after the second
    /// frame's second subframe and starts two subframes into the first.
    /// Each end of the loop is cut in its own frame.
    #[test]
    fn a_loop_skips_subframes_of_its_first_frame() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
        let stream = silent_stream();
        // SAFETY: two packets were allocated.
        unsafe { std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len()) };

        // Frames start at bits 32, 63 and 94 of each packet.
        let (first, second, third) = (32, 63, 94);
        let (end_subframe, skip_subframes) = (1, 2);
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        // Two packets, one loop, input 0 valid; 48 kHz mono.
        context.set(0, 2 | 1 << 12 | 1 << 20 | 4 << 22);
        context.set(
            1,
            1 << 31 | 3 << 27 | end_subframe << 12 | skip_subframes << 17,
        );
        context.set(2, first);
        context.set(3, first);
        context.set(4, second);
        context.set(5, input_apu);
        let mut voice = Voice {
            decoder: None,
            #[cfg(feature = "xma-packet-cursor")]
            packet_cursor: xma::PacketCursor::default(),
            pcm: VecDeque::new(),
            skip: 0,
            ended: false,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                input_ended: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        let mut decoding = DecoderContext::new(context, &ring);
        let mut scratch = DecodeScratch::new();
        let mut step = |expect_next: u32| {
            let before = voice.pcm.len();
            assert!(decode(&mut decoding, &mut voice, &mut scratch));
            assert_eq!(context.field(2, 0, 26), expect_next);
            voice.pcm.len() - before
        };
        let subframe = xma::SUBFRAME_SAMPLES;
        // Before the loop: the first frame whole.
        assert_eq!(step(second), 4 * subframe);
        // The loop's last frame: its first two subframes, then back.
        assert_eq!(step(first), 2 * subframe, "the loop's last frame");
        assert_eq!(context.field(0, 12, 8), 0, "one loop, taken");
        // The loop's first frame again: without its first two subframes.
        assert_eq!(step(second), 2 * subframe, "the loop's first frame");
        // No loops left: both frames whole, and on to the third.
        assert_eq!(step(third), 4 * subframe);
        ApuFree(input);
    }

    #[test]
    fn each_unprocessed_audio_flowgraph_is_reported_once() {
        let mut seen = BTreeSet::new();
        assert!(should_report_flowgraph(&mut seen, 0x1234));
        assert!(!should_report_flowgraph(&mut seen, 0x1234));
        assert!(should_report_flowgraph(&mut seen, 0x5678));
    }

    #[test]
    fn locked_heap_budget_is_reusable_and_cannot_compound() {
        let mut quota = AudioQuota {
            held: 0,
            peak: 0,
            baseline: Some((1024, 4096)),
        };
        assert!(quota.reserve(AUDIO_LOCK_CAP));
        assert!(!quota.reserve(1));
        assert_eq!(
            quota.limits(),
            Some((
                1024 + AUDIO_LOCK_CAP + AUDIO_LOCK_HEADROOM,
                4096 + AUDIO_LOCK_CAP + AUDIO_LOCK_HEADROOM,
            ))
        );
        assert!(quota.release(AUDIO_LOCK_CAP));
        assert_eq!(quota.limits(), Some((1024, 4096)));
        assert!(quota.reserve(512));
        assert_eq!(
            quota.limits(),
            Some((1536 + AUDIO_LOCK_HEADROOM, 4608 + AUDIO_LOCK_HEADROOM))
        );
    }

    #[test]
    fn locked_heap_reuses_peak_until_the_last_release() {
        let mut quota = AudioQuota {
            held: 4096,
            peak: 4096,
            baseline: Some((1024, 8192)),
        };
        let limits = quota.limits();
        assert!(!quota.release(3072));
        assert_eq!((quota.held, quota.peak), (1024, 4096));
        assert_eq!(quota.limits(), limits);
        assert!(quota.reserve(2048));
        assert!(!quota.needs_growth());
        assert!(quota.reserve(1024));
        assert!(!quota.needs_growth());
        assert!(quota.reserve(1));
        assert!(quota.needs_growth());
        // A failed growth and lock must leave the previous peak usable.
        assert!(!quota.release(1));
        assert!(!quota.needs_growth());
        assert!(quota.release(4096));
        assert_eq!((quota.held, quota.peak), (0, 0));
        assert_eq!(quota.limits(), Some((1024, 8192)));
        assert!(quota.reserve(1024));
        assert!(quota.needs_growth());
    }

    #[test]
    fn disconnected_commands_do_not_register_or_post_messages() {
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        let mask = COMMAND_COMPLETED;
        let register = || submit(acp, REGISTER_MESSAGES, 1, 0, (&raw const mask).cast(), 0);
        assert_eq!(register(), E_FAIL);
        assert_eq!(state(acp).mask, 0);
        assert_eq!(connect(acp, 1, 2), S_OK);
        assert_eq!(register(), S_OK);
        assert_eq!(disconnect(acp), S_OK);
        assert_eq!(register(), E_FAIL);
        assert_eq!(message_count(acp), 1);
        release(acp);
    }

    #[test]
    fn full_message_queues_count_drops() {
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 16, 2), S_OK);
        let mask = COMMAND_COMPLETED;
        assert_eq!(
            (m.submit)(
                acp,
                REGISTER_MESSAGES,
                0,
                u32::MAX,
                (&raw const mask).cast(),
                0
            ),
            S_OK
        );
        for id in 1..=4 {
            assert_eq!((m.submit)(acp, 12, id, u32::MAX, std::ptr::null(), 0), S_OK);
        }
        assert_eq!((m.message_count)(acp), 2);
        let mut message = Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        };
        assert!((m.pop_message)(acp, &mut message) && (m.pop_message)(acp, &mut message));
        assert_eq!((m.submit)(acp, 12, 5, u32::MAX, std::ptr::null(), 0), S_OK);
        assert!((m.pop_message)(acp, &mut message));
        let dropped = message.dropped;
        assert_eq!(dropped, 2);
        (m.release)(acp);
    }

    #[test]
    fn serial_and_two_worker_partitions_produce_identical_output() {
        let _serial = lock(&CONTEXT_TESTS);
        const SLOTS: usize = 6;
        const ROUNDS: usize = 60;
        let stream = silent_stream();

        let make_state = || -> (Xma, Vec<u32>, Vec<(*mut std::ffi::c_void, *mut std::ffi::c_void, u32)>) {
            let mut words = vec![0u32; SLOTS * 16];
            let mut slots = Vec::with_capacity(SLOTS);
            let mut bufs = Vec::with_capacity(SLOTS);
            for i in 0..SLOTS {
                let (mut input, mut input_apu) = (std::ptr::null_mut(), 0);
                let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
                assert_eq!(ApuAlloc(&mut input, &mut input_apu, 0x1000, 0x800, 1), S_OK);
                assert_eq!(ApuAlloc(&mut output, &mut output_apu, 0x4000, 0x800, 1), S_OK);
                // SAFETY: `input` and `output` were just allocated with 0x1000 / 0x4000 bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(stream.as_ptr(), input.cast(), stream.len());
                    output.cast::<u8>().write_bytes(0, 0x4000);
                }
                let mut voice = queued_voice(0);
                // Seed distinct, deterministic non-zero PCM per slot and block so
                // any frame/slot reordering or dropped sample is caught.
                voice.pcm = (0..(ROUNDS + 4) * SAMPLES_PER_BLOCK)
                    .map(|k| (((i as i32 + 1) * 977 + (k as i32) * 31) & 0x7fff) as i16)
                    .collect();
                voice.ended = false;
                slots.push(Slot {
                    voice: Mutex::new(Some(voice)),
                    ring: Mutex::new(Taken::default()),
                    state: AtomicU8::new(SLOT_ACTIVE),
                });
                bufs.push((input, output, output_apu));
                // SAFETY: i < SLOTS and words holds SLOTS contiguous 16-word contexts.
                let ctx = Context(unsafe { words.as_mut_ptr().add(i * 16) });
                ctx.set(0, 2 | 20 << 12 | 1 << 20 | 4 << 22);
                ctx.set(1, 1 << 31 | 3 << 27);
                ctx.set(2, 32);
                ctx.set(3, 32);
                ctx.set(4, 63);
                ctx.set(5, input_apu);
                ctx.set(7, output_apu);
            }
            let xma = Xma {
                array: words.as_mut_ptr() as usize,
                slots,
            };
            (xma, words, bufs)
        };

        let (serial_xma, _serial_words, serial_bufs) = make_state();
        let (par_xma, _par_words, par_bufs) = make_state();

        assert!(!serial_xma.advance_read_no_wake(SLOTS as u32, 1));
        let mut busy = Vec::new();
        let par_xma = std::sync::Arc::new(par_xma);
        let step_in = std::sync::Arc::new(std::sync::Barrier::new(3));
        let step_out = std::sync::Arc::new(std::sync::Barrier::new(3));
        let p0 = par_xma.clone();
        let (in0, out0) = (step_in.clone(), step_out.clone());
        let w0 = std::thread::spawn(move || {
            let mut b0 = Vec::new();
            let mut scratch = DecodeScratch::new();
            for _ in 0..ROUNDS {
                in0.wait();
                p0.pump_partition(&mut b0, &mut scratch, 0, 2);
                out0.wait();
            }
        });
        let p1 = par_xma.clone();
        let (in1, out1) = (step_in.clone(), step_out.clone());
        let w1 = std::thread::spawn(move || {
            let mut b1 = Vec::new();
            let mut scratch = DecodeScratch::new();
            for _ in 0..ROUNDS {
                in1.wait();
                p1.pump_partition(&mut b1, &mut scratch, 1, 2);
                out1.wait();
            }
        });
        let mut mismatch = None;
        let mut scratch = DecodeScratch::new();
        for round in 0..ROUNDS {
            for slot in 0..SLOTS as u32 {
                assert!(serial_xma.advance_read_no_wake(slot, 1));
                assert!(par_xma.advance_read_no_wake(slot, 1));
            }
            serial_xma.pump_partition(&mut busy, &mut scratch, 0, 1);
            step_in.wait();
            step_out.wait();
            // The ring wraps every four blocks. Check before the next overwrite,
            // but defer failure until both workers have left their barriers.
            for i in 0..SLOTS {
                // SAFETY: both buffers hold four 256-byte blocks. Workers cannot
                // write again until the next step_in rendezvous.
                let (serial, parallel) = unsafe {
                    (
                        std::slice::from_raw_parts(serial_bufs[i].1.cast::<u8>(), 4 * 256),
                        std::slice::from_raw_parts(par_bufs[i].1.cast::<u8>(), 4 * 256),
                    )
                };
                if serial != parallel {
                    mismatch.get_or_insert((round, i));
                }
            }
        }
        w0.join().unwrap();
        w1.join().unwrap();
        assert_eq!(mismatch, None, "first PCM mismatch (round, slot)");

        let mut prev_pcm: Option<Vec<u8>> = None;
        for i in 0..SLOTS {
            let s_blocks = lock(&serial_xma.slots[i].ring).blocks;
            let p_blocks = lock(&par_xma.slots[i].ring).blocks;
            assert_eq!(p_blocks, s_blocks, "slot {i} block count mismatch");
            // SAFETY: both output buffers are 0x4000 bytes.
            let s_pcm = unsafe { std::slice::from_raw_parts(serial_bufs[i].1.cast::<u8>(), 0x4000) };
            let p_pcm = unsafe { std::slice::from_raw_parts(par_bufs[i].1.cast::<u8>(), 0x4000) };
            assert!(s_pcm.iter().any(|&b| b != 0), "slot {i} produced all-zero PCM");
            if let Some(prev) = &prev_pcm {
                assert_ne!(s_pcm, prev.as_slice(), "slots must have distinguishable PCM output");
            }
            prev_pcm = Some(s_pcm.to_vec());
            assert_eq!(p_pcm, s_pcm, "slot {i} PCM output mismatch between serial and 2-worker");
            ApuFree(serial_bufs[i].0);
            ApuFree(serial_bufs[i].1);
            ApuFree(par_bufs[i].0);
            ApuFree(par_bufs[i].1);
        }
    }

    #[test]
    fn startup_as_fmod_does_it() {
        let _serial = lock(&CONTEXT_TESTS);
        // Context arrays: rate conversion, DMA and XMA.
        let mut request = ShapeContexts {
            counts: [0x200, 0, 0, 0x400, 0x200, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(size_of::<ShapeContexts>(), 0x60);
        assert_eq!(AcpHalAllocateShapeContexts(&mut request), S_OK);
        let arrays = request.arrays;
        assert!(!arrays[0].is_null() && !arrays[3].is_null() && !arrays[4].is_null());
        assert!(arrays[1].is_null());
        // SAFETY: 0x200 rate-conversion contexts of 32 bytes were allocated.
        unsafe { arrays[0].cast::<u8>().write_bytes(0, 0x200 << 5) };

        // Connect, register every message but frame starts, then wait for
        // the registration to be acknowledged.
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created.
        let m = unsafe { (*acp).vtable };
        assert_eq!((m.connect)(acp, 0x804, 0x804), S_OK);
        let mask = 0xfe_u32;
        let data = (&raw const mask).cast();
        assert_eq!(
            (m.submit)(acp, REGISTER_MESSAGES, 1, u32::MAX, data, 0),
            S_OK
        );
        let mut message = Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        };
        assert!((m.pop_message)(acp, &mut message));
        let (kind, dropped) = (message.kind, message.dropped);
        assert_eq!((kind, dropped), (COMMAND_COMPLETED, 0));
        assert_eq!(
            u64::from_le_bytes(message.data[4..12].try_into().unwrap()),
            1
        );
        assert!(!(m.pop_message)(acp, &mut message));
        assert_eq!((m.disconnect)(acp), S_OK);
        assert_eq!((m.message_count)(acp), 1, "disconnected");
        (m.release)(acp);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
    }

    #[test]
    fn step_copies_wrapped_pcm_ring_via_as_slices() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, 0x400, 0x100, 2), S_OK);

        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        // 2 output blocks, writable, 48 kHz mono, no valid input (ended=true tail drain).
        context.set(0, 2 << 22);
        context.set(1, 1 << 31 | 3 << 27);
        context.set(7, output_apu);
        context.set(9, 1);

        let mut pcm = VecDeque::with_capacity(SAMPLES_PER_BLOCK + 16);
        let cap = pcm.capacity();
        let keep_first = 16usize;
        let pop_count = cap - 32;
        for _ in 0..pop_count {
            pcm.push_back(0);
        }
        for i in 0..keep_first as i16 {
            pcm.push_back((i - 64) * 10);
        }
        for _ in 0..pop_count {
            pcm.pop_front();
        }
        for i in keep_first as i16..SAMPLES_PER_BLOCK as i16 {
            pcm.push_back((i - 64) * 10);
        }
        let (s0, s1) = pcm.as_slices();
        assert!(!s0.is_empty() && !s1.is_empty(), "expected wrapped VecDeque slices");

        let mut voice = Voice {
            decoder: None,
            #[cfg(feature = "xma-packet-cursor")]
            packet_cursor: xma::PacketCursor::default(),
            pcm,
            skip: 0,
            ended: true,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                input_ended: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        assert!(step(context, &mut voice, &ring, &mut DecodeScratch::new()));
        assert!(voice.pcm.is_empty());
        assert_eq!(voice.trace.peak, 640);
        // SAFETY: output holds at least one 256-byte block.
        let written = unsafe { std::slice::from_raw_parts(output.cast::<u8>(), BLOCK_BYTES) };
        for (i, chunk) in written.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(i16::from_le_bytes(*chunk), (i as i16 - 64) * 10);
        }
        ApuFree(output);
    }

    #[test]
    fn direct_pcm_spans_match_old_bytes_peak_and_padded_tail_at_every_split() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        const GUARD: usize = 7; // unaligned output, guards on both sides
        const LEN: usize = BLOCK_BYTES + 2 * GUARD;
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, LEN as u32, 0x100, 2), S_OK);
        let allocation = heap_slice(output_apu, LEN).unwrap();
        let out = heap_slice(output_apu + GUARD as u32, BLOCK_BYTES).unwrap();
        let samples: Vec<_> = (0..SAMPLES_PER_BLOCK).map(|i| match i {
            0 => 0,
            1 => -17,
            2 => 255,
            i if i == SAMPLES_PER_BLOCK - 2 => i16::MIN,
            i if i == SAMPLES_PER_BLOCK - 1 => i16::MAX,
            _ => (i as i16).wrapping_mul(-257),
        }).collect();

        for take in 0..=SAMPLES_PER_BLOCK {
            for split in 0..=take {
                allocation.write_at(0, &[0xA7; LEN]);
                let first = &samples[..split];
                let second = &samples[split..take];
                // Original byte block and peak loop, independent of the copy path.
                let mut expected = [0u8; BLOCK_BYTES];
                let mut peak = 123i16;
                for (pair, sample) in expected.as_chunks_mut::<2>().0.iter_mut().zip(first.iter().chain(second)) {
                    *pair = sample.to_le_bytes();
                    peak = peak.max(sample.saturating_abs());
                }
                assert_eq!(write_pcm_block(&out, first, second, 123), peak);
                assert_eq!(out.as_bytes(), expected);
                assert_eq!(&allocation.as_bytes()[..GUARD], &[0xA7; GUARD]);
                assert_eq!(&allocation.as_bytes()[GUARD + BLOCK_BYTES..], &[0xA7; GUARD]);
            }
        }
        drop(out);
        drop(allocation);
        ApuFree(output);
    }

    /// Compare only the PCM block transport, not voice decoding or game time.
    /// Run with `cargo test -p larp-hle --release bench_pcm_spans -- --ignored --nocapture`.
    #[test]
    #[ignore = "component microbenchmark; run separately"]
    fn bench_pcm_spans() {
        use std::{hint::black_box, time::Instant};

        fn staged(out: &HeapSlice, first: &[i16], second: &[i16], mut peak: i16) -> i16 {
            let mut bytes = [0u8; BLOCK_BYTES];
            let (a, b) = bytes.as_chunks_mut::<2>().0.split_at_mut(first.len());
            for (dst, &sample) in a.iter_mut().zip(first) {
                peak = peak.max(sample.saturating_abs());
                *dst = sample.to_le_bytes();
            }
            for (dst, &sample) in b.iter_mut().zip(second) {
                peak = peak.max(sample.saturating_abs());
                *dst = sample.to_le_bytes();
            }
            out.write_at(0, &bytes);
            peak
        }

        let _serial = lock(&CONTEXT_TESTS);
        let (mut output, mut output_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut output, &mut output_apu, BLOCK_BYTES as u32 + 7, 0x100, 2), S_OK);
        let out = heap_slice(output_apu + 3, BLOCK_BYTES).unwrap();
        let data = std::array::from_fn::<_, 1024, _>(|i| (i as i16).wrapping_mul(4139));
        type Write = fn(&HeapSlice, &[i16], &[i16], i16) -> i16;
        const N: usize = 320_000;
        for (case, n, split) in [("contiguous", 128, 128), ("half", 128, 64),
            ("wrapped", 128, 0), ("end-contiguous", 79, 79), ("end-wrapped", 79, 0)] {
            for round in 0..9 {
                let both: [(&str, Write); 2] = [("staged", staged), ("candidate", write_pcm_block)];
                for j in 0..2 {
                    let (arm, write) = both[(j + round) % 2];
                    let began = Instant::now();
                    let mut checksum = 0i16;
                    for i in 0..N {
                        let k = (i * 17) & 255;
                        let s = if split != 0 { split } else { (i * 7) % (n + 1) };
                        checksum ^= write(black_box(&out), black_box(&data[k..k + s]),
                            black_box(&data[512..512 + n - s]), black_box(127));
                        black_box(out.as_bytes());
                    }
                    black_box(checksum);
                    eprintln!("{case} round={round} {arm}: {:.2} ns/block", began.elapsed().as_nanos() as f64 / N as f64);
                }
            }
        }
        drop(out);
        ApuFree(output);
    }

    /// A decoder thread that does not start leaves no decoder to wake. It
    /// used to be replaced by the calling thread, which never decodes, so
    /// every XMA voice stayed silent and nothing said why.
    #[test]
    fn a_decoder_thread_that_does_not_start_is_not_the_caller() {
        let failed: std::io::Result<std::thread::JoinHandle<()>> =
            Err(std::io::Error::other("injected spawn failure"));
        assert!(decoder_thread(failed).is_err());
        let handle = std::thread::Builder::new().spawn(|| {}).unwrap();
        let id = handle.thread().id();
        let started = decoder_thread(Ok(handle)).expect("a started thread is the decoder");
        assert_eq!(started.id(), id);
        assert_ne!(started.id(), std::thread::current().id());
    }

    #[test]
    fn step_output_address_rejects_u32_overflow_wraparound() {
        assert_eq!(step_output_address(0x1_0000, 0), Some(0x1_0000));
        assert_eq!(
            step_output_address(0x1_0000, 3),
            Some(0x1_0000 + 3 * BLOCK_BYTES as u32)
        );
        // Previously `(base as usize + write * BLOCK_BYTES) as u32` wrapped around u32::MAX.
        assert_eq!(step_output_address(0xFFFF_FE00, 2), None);
        assert_eq!(step_output_address(0xFFFF_FF00, 1), None);

        let _serial = lock(&CONTEXT_TESTS);
        let (mut base_ptr, mut base_apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut base_ptr, &mut base_apu, 0x200, 256, 1), S_OK);
        let mut words = [0u32; 16];
        let context = Context(words.as_mut_ptr());
        // Output size = 2 blocks, write block = 1, valid output buffer = 1.
        context.set(0, (2 << 22) | (1 << 27));
        context.set(1, 1 << 31);
        context.set(7, 0xFFFF_FF00);
        context.set(9, 0);

        let mut voice = Voice {
            decoder: None,
            #[cfg(feature = "xma-packet-cursor")]
            packet_cursor: xma::PacketCursor::default(),
            pcm: VecDeque::from(vec![123i16; SAMPLES_PER_BLOCK]),
            skip: 0,
            ended: true,
            trace: Trace {
                since: Instant::now(),
                produced: 0,
                frames: 0,
                bad_frames: 0,
                peak: 0,
                input_ended: None,
            },
        };
        let ring = Mutex::new(Taken::default());
        assert!(!step(context, &mut voice, &ring, &mut DecodeScratch::new()));
        assert_eq!(voice.pcm.len(), SAMPLES_PER_BLOCK);
        // SAFETY: `base_ptr` still holds 0x200 zeroed bytes.
        assert!(unsafe { std::slice::from_raw_parts(base_ptr.cast::<u8>(), 0x200) }.iter().all(|&b| b == 0));
        ApuFree(base_ptr);
    }

    #[test]
    fn write_notification_rejects_unaligned_and_tail_out_of_bounds() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 10, 16, 1), S_OK);
        let read = |ptr: *mut c_void| -> [u8; 10] {
            let mut buf = [0u8; 10];
            // SAFETY: 10 bytes owned by this allocation until `ApuFree`.
            unsafe { std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), buf.as_mut_ptr(), 10) };
            buf
        };

        assert!(!write_notification(0));
        // Unaligned offset inside the block is rejected without writing.
        assert!(!write_notification(apu + 1));
        assert_eq!(read(ptr), [0; 10]);
        // Tail write `apu + 8..apu + 12` overflows `size == 10` by 2 bytes: rejected.
        assert!(!write_notification(apu + 8));
        assert_eq!(read(ptr), [0; 10]);

        // Aligned 4-byte write completely inside the block succeeds.
        assert!(write_notification(apu + 4));
        let bytes = read(ptr);
        assert_eq!(&bytes[..4], &[0, 0, 0, 0]);
        assert_eq!(&bytes[4..8], &1u32.to_le_bytes());
        assert_eq!(&bytes[8..10], &[0, 0]);

        ApuFree(ptr);
        assert!(!write_notification(apu + 4));
    }

    #[test]
    fn retained_heap_slice_survives_concurrent_apu_free() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 512, 16, 1), S_OK);

        let slice = heap_slice(apu, BLOCK_BYTES).expect("live slice inside block");
        let weak = Arc::downgrade(&slice._backing);

        // Concurrent `ApuFree` unregisters the APU mapping and returns the address
        // range immediately, while the backing host buffer stays alive until `slice` drops.
        ApuFree(ptr);
        assert_eq!(ApuMapVirtualAddress(ptr), 0);
        assert!(ApuMapApuAddress(apu).is_null());
        assert!(weak.upgrade().is_some());

        let payload = [0x5Au8; BLOCK_BYTES];
        slice.write_at(0, &payload);
        assert_eq!(slice.as_bytes(), &payload);

        drop(slice);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn sound_threads_switch_defaults_on_and_disables_on_zero_or_off() {
        assert!(parse_sound_threads(None));
        assert!(parse_sound_threads(Some("")));
        assert!(parse_sound_threads(Some("1")));
        assert!(parse_sound_threads(Some("on")));
        assert!(!parse_sound_threads(Some("0")));
        assert!(!parse_sound_threads(Some(" \"0\" ")));
        assert!(!parse_sound_threads(Some("off")));
        assert!(!parse_sound_threads(Some(" \"OFF\" ")));
    }

    #[test]
    fn xma_only_uses_pro_audio_for_an_absent_override() {
        use XmaPriority::{Offset, ProAudio};
        for (raw, enabled, expected) in [
            (None, true, ProAudio),
            (None, false, Offset(1)),
            (Some(" 0 "), true, Offset(0)),
            (Some("1"), true, Offset(1)),
            (Some("-7"), true, Offset(-2)),
            (Some("9"), false, Offset(2)),
        ] {
            let priority = xma_priority(raw.map(std::ffi::OsStr::new), enabled, |_| {
                panic!("unexpected warning for {raw:?}")
            });
            assert_eq!(priority, expected, "{raw:?}, enabled={enabled}");
        }
    }

    #[test]
    fn invalid_xma_priority_warns_and_preserves_above_normal() {
        let check = |value: &std::ffi::OsStr| {
            for enabled in [false, true] {
                let mut warned = None;
                let priority = xma_priority(Some(value), enabled, |v| warned = Some(v.to_owned()));
                assert_eq!(priority, XmaPriority::Offset(1), "{value:?}");
                assert_eq!(warned.as_deref(), Some(value));
            }
        };
        for value in ["", "  ", "high", "1.5", "2147483648"] {
            check(value.as_ref());
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            check(&std::ffi::OsString::from_wide(&[0xD800]));
        }
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ShapeContexts, 96, { counts: 0, arrays: 24, apu: 72 });
        assert_layout!(Message, 28, { kind: 0, dropped: 4, usec: 8, data: 12 });
    }
}
