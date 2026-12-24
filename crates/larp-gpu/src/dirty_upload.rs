//! CPU snapshots of repeatedly closed buffers. The queue retains only
//! promoted mirrors and evicts idle snapshots before admitting another.
use smallvec::SmallVec;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, Mutex};

const CAP: usize = 128 << 20;
const MIN_BYTES: usize = 64 << 10;
const PROMOTE: u32 = 4;
const GAP: usize = 256;
const MAX_SPANS: usize = 16;
const VOLATILE_STREAK_LIMIT: u8 = 2;
const VOLATILE_COOLDOWN: u32 = 128;
pub(crate) static ENABLED: LazyLock<bool> =
    LazyLock::new(|| larp_core::switch::on("LARP_DIRTY_UPLOAD"));

thread_local! {
    /// Reusable per-thread guest read buffer so each mirror only stores a 1x
    /// baseline (`was`) instead of a 2x double buffer.
    static TLS_NOW: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn with_tls_scratch<R>(len: usize, f: impl FnOnce(Option<&mut [u8]>) -> R) -> R {
    TLS_NOW.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let cur = guard.len();
            if cur < len {
                if guard.try_reserve_exact(len - cur).is_err() {
                    return f(None);
                }
                guard.resize(len, 0);
            }
            return f(Some(&mut guard[..len]));
        }
        // Re-entrant fallback on the same thread: temporary buffer, never panics.
        let mut fallback = Vec::new();
        if fallback.try_reserve_exact(len).is_err() {
            return f(None);
        }
        fallback.resize(len, 0);
        f(Some(&mut fallback[..len]))
    })
}

fn alloc_zeroed(len: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).ok()?;
    buf.resize(len, 0);
    Some(buf)
}

pub(crate) type Mirror = Arc<Mutex<DirtyMirror>>;

/// Only upload-backed objects and exclusive taken buffers can opt in.
pub(crate) fn new() -> Option<Mirror> {
    configured(*ENABLED)
}

fn configured(enabled: bool) -> Option<Mirror> {
    enabled.then(Mirror::default)
}

#[derive(Default)]
struct Budget {
    bytes: usize,
    fifo: VecDeque<Mirror>,
}

static BUDGET: Mutex<Budget> = Mutex::new(Budget {
    bytes: 0,
    fifo: VecDeque::new(),
});

impl Budget {
    // Caller holds its mirror, then the budget. Never wait for another
    // mirror under the budget. Evicted buffers are collected into `evicted`
    // so callers drop them strictly outside the budget lock.
    fn admit(
        &mut self,
        owner: &Mirror,
        size: usize,
        cap: usize,
        evicted: &mut SmallVec<[Vec<u8>; 4]>,
    ) -> bool {
        if size > cap {
            return false;
        }
        let mut remaining = self.fifo.len();
        while self.bytes > cap - size {
            if remaining == 0 {
                return false;
            }
            remaining -= 1;
            let Some(victim) = self.fifo.pop_front() else {
                return false;
            };
            if let Ok(mut old) = victim.try_lock() {
                self.bytes -= old.was.len();
                let old_was = std::mem::take(&mut old.was);
                if !old_was.is_empty() {
                    evicted.push(old_was);
                }
                old.valid = false;
                old.volatile_streak = 0;
            } else {
                self.fifo.push_back(victim);
            }
        }
        self.bytes += size;
        self.fifo.push_back(owner.clone());
        true
    }
}

/// Access is serialized from snapshot through enqueue, including fallback
/// uploads. GPU-written buffers cannot be reconstructed from CPU history.
#[derive(Default)]
pub(crate) struct DirtyMirror {
    pub(crate) deferred: bool,
    closes: u32,
    was: Vec<u8>,
    valid: bool,
    gpu_written: bool,
    volatile_streak: u8,
    cooldown: u32,
    // Any intervening close consumes this token. Only the close which
    // requested staging may restore its ready state on successful retry.
    retry: Option<Arc<()>>,
    previous_valid: bool,
    // Uncommitted uploads are authoritative data, never diff baselines.
    // On allocation failure remove the mirror from the global cache first.
    // Retain at most one buffer of unsent bytes until replay or destruction.
    unsent: Vec<u8>,
    unread: Vec<(usize, usize)>,
    recovery: Vec<(usize, usize, usize)>,
    // These closes have not acquired a staging cut yet. The first
    // successful allocator snapshots all of them before returning.
    pub(crate) waiting: SmallVec<[Arc<(u64, u64)>; 2]>,
}

/// A compact staging cut in increasing destination order.
#[derive(Default)]
pub(crate) struct Diff {
    spans: [(usize, usize); MAX_SPANS],
    count: usize,
    pub(crate) len: usize,
}

impl Diff {
    pub(crate) fn spans(&self) -> &[(usize, usize)] {
        &self.spans[..self.count]
    }

    pub(crate) fn between(now: &[u8], was: &[u8]) -> Self {
        let mut d = Self::default();
        if now.len() == was.len() {
            for_each_change(now, was, |a, n| {
                let start = a & !3;
                let end = (a + n).next_multiple_of(4).min(now.len());
                if d.count != 0 && start <= d.spans[d.count - 1].1 + GAP {
                    d.spans[d.count - 1].1 = end.max(d.spans[d.count - 1].1);
                } else if d.count < MAX_SPANS {
                    d.spans[d.count] = (start, end);
                    d.count += 1;
                } else {
                    d.count = 1;
                    d.spans[0] = (0, now.len());
                }
            });
            d.len = d.spans().iter().map(|(a, b)| b - a).sum();
        }
        if now.len() != was.len() || d.len > now.len() * 3 / 4 {
            d.spans[0] = (0, now.len());
            d.len = now.len();
            d.count = 1;
        }
        d
    }
}

impl DirtyMirror {
    // Equal spans may have independent allocators. Only the owner of
    // this particular request can withdraw it after a failed allocation.
    pub(crate) fn cancel(&mut self, request: &Arc<(u64, u64)>) -> bool {
        let Some(i) = self.waiting.iter().position(|r| Arc::ptr_eq(r, request)) else {
            return false;
        };
        self.waiting.swap_remove(i);
        true
    }

    pub(crate) fn rollback_snapshot(&mut self) {
        self.valid = self.previous_valid;
    }

    pub(crate) fn reserve_retry(&mut self) -> Arc<()> {
        let token = Arc::new(());
        self.retry = Some(token.clone());
        token
    }

    pub(crate) fn begin_close(&mut self, retry: Option<Arc<()>>) -> bool {
        self.retry
            .take()
            .zip(retry)
            .is_some_and(|(a, b)| Arc::ptr_eq(&a, &b))
    }

    pub(crate) fn has_gpu_writes(&self) -> bool {
        self.gpu_written
    }

    pub(crate) fn gpu_written(&mut self, range: (usize, usize)) {
        self.gpu_written = true;
        self.invalidate();
        self.supersede(range);
        if !self.recovering() {
            self.unsent = Vec::new();
        }
    }

    fn supersede(&mut self, (start, end): (usize, usize)) {
        if start >= end {
            return;
        }
        for i in (0..self.unread.len()).rev() {
            let (a, b) = self.unread[i];
            if a < end && start < b {
                self.unread.swap_remove(i);
                if a < start {
                    self.unread.push((a, start));
                }
                if end < b {
                    self.unread.push((end, b));
                }
            }
        }
        if self.recovery.is_empty() {
            return;
        }
        let mut i = self.recovery.len();
        while i != 0 {
            i -= 1;
            let (a, b, offset) = self.recovery[i];
            if a < end && start < b {
                self.recovery.swap_remove(i);
                if a < start {
                    self.recovery.push((a, start, offset));
                }
                if end < b {
                    self.recovery.push((end, b, offset + (end - a)));
                }
            }
        }
    }

    pub(crate) fn recovering(&self) -> bool {
        !self.recovery.is_empty() || !self.unread.is_empty()
    }

    pub(crate) fn recover(&mut self, mut write: impl FnMut(usize, &[u8])) {
        for (a, b, offset) in self.recovery.drain(..) {
            write(a, &self.unsent[offset..offset + (b - a)]);
        }
        self.unsent = Vec::new();
    }

    pub(crate) fn save_close(
        &mut self,
        owner: &Mirror,
        len: usize,
        (a, b): (usize, usize),
        read: impl FnOnce(&mut [u8]) -> bool,
    ) -> bool {
        self.invalidate();
        if a >= b || b > len {
            return false;
        }
        // A failed read must never leave the previous version eligible
        // for replay. Retry that interval only with no writers open.
        self.supersede((a, b));
        if self.store_closed(owner, a, b, read) {
            return true;
        }
        self.unread.push((a, b));
        false
    }

    pub(crate) fn retry_reads(
        &mut self,
        owner: &Mirror,
        len: usize,
        mut read: impl FnMut(usize, &mut [u8]) -> bool,
    ) {
        for (a, b) in std::mem::take(&mut self.unread) {
            self.save_close(owner, len, (a, b), |dst| read(a, dst));
        }
    }

    pub(crate) fn record_read(&mut self, (a, b): (u64, u64), ok: bool) {
        let span = (a as usize, b as usize);
        self.supersede(span);
        if !ok {
            self.unread.push(span);
        }
    }

    pub(crate) fn full_close(&mut self, len: u64, ok: bool) {
        self.unread.clear();
        self.recover(|_, _| {});
        if !ok {
            self.unread.push((0, len as usize));
        }
    }

    fn release_was_in(&mut self, budget_lock: &Mutex<Budget>, owner: &Mirror) {
        if self.was.is_empty() {
            return;
        }
        let old = {
            let mut budget = budget_lock.lock().unwrap_or_else(|e| e.into_inner());
            budget.bytes -= self.was.len();
            budget.fifo.retain(|m| !Arc::ptr_eq(m, owner));
            std::mem::take(&mut self.was)
        };
        self.valid = false;
        self.volatile_streak = 0;
        // Drop the backing allocation strictly outside the budget lock.
        drop(old);
    }

    fn store_closed(
        &mut self,
        owner: &Mirror,
        a: usize,
        b: usize,
        read: impl FnOnce(&mut [u8]) -> bool,
    ) -> bool {
        let mut closed = Vec::new();
        if closed.try_reserve_exact(b - a).is_err() {
            return false;
        }
        closed.resize(b - a, 0);
        if !read(&mut closed) {
            return false;
        }
        self.release_was_in(&BUDGET, owner);
        let keep = self.recovery.iter().map(|&(x, y, _)| y - x).sum::<usize>();
        if keep != 0
            && self
                .unsent
                .try_reserve_exact((keep + (b - a)).saturating_sub(self.unsent.len()))
                .is_err()
        {
            return false;
        }
        // Store only unsent bytes, even for a buffer larger than CAP.
        // Compact in source order so a move never overwrites a later source.
        self.recovery.sort_unstable_by_key(|r| r.2);
        let mut used = 0;
        for (start, end, offset) in &mut self.recovery {
            let size = *end - *start;
            self.unsent.copy_within(*offset..*offset + size, used);
            *offset = used;
            used += size;
        }
        if used == 0 {
            self.unsent = closed;
        } else {
            self.unsent.truncate(used);
            self.unsent.extend_from_slice(&closed);
        }
        self.recovery.push((a, b, used));
        true
    }

    fn ensure_storage_in(
        &mut self,
        budget_lock: &Mutex<Budget>,
        owner: &Mirror,
        len: usize,
        cap: usize,
        alloc: impl FnOnce(usize) -> Option<Vec<u8>>,
    ) -> bool {
        if self.was.is_empty() {
            let mut evicted = SmallVec::<[Vec<u8>; 4]>::new();
            let admitted = {
                let mut budget = budget_lock.lock().unwrap_or_else(|e| e.into_inner());
                budget.admit(owner, len, cap, &mut evicted)
            };
            // Drop evicted victim allocations strictly outside the budget lock.
            drop(evicted);
            if !admitted {
                return false;
            }
            // Allocate `was` strictly outside the budget lock; roll back budget
            // accounting if allocation fails. `owner` stays locked throughout so
            // no other thread can evict this entry in the meantime.
            let Some(buf) = alloc(len) else {
                let mut budget = budget_lock.lock().unwrap_or_else(|e| e.into_inner());
                budget.bytes -= len;
                budget.fifo.retain(|m| !Arc::ptr_eq(m, owner));
                return false;
            };
            self.was = buf;
        }
        self.was.len() == len
    }

    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
        self.volatile_streak = 0;
    }

    /// Commits a zero-diff close without mutating `was`.
    pub(crate) fn commit_noop(&mut self) {
        debug_assert!(self.previous_valid);
        self.valid = true;
        self.volatile_streak = 0;
    }

    /// Updates `was` only after staging succeeds so a staging retry leaves the
    /// baseline intact. Demotes consistently volatile streaming buffers into a
    /// cooldown window after two consecutive >=75%-dirty closes.
    pub(crate) fn commit_snapshot(&mut self, owner: &Mirror, diff: &Diff, now: &[u8]) {
        self.commit_snapshot_in(&BUDGET, owner, diff, now);
    }

    fn commit_snapshot_in(
        &mut self,
        budget_lock: &Mutex<Budget>,
        owner: &Mirror,
        diff: &Diff,
        now: &[u8],
    ) {
        debug_assert_eq!(self.was.len(), now.len());
        let len = now.len();
        if self.previous_valid {
            if (diff.len as u64) * 4 >= (len as u64) * 3 {
                self.volatile_streak = self.volatile_streak.saturating_add(1);
                if self.volatile_streak >= VOLATILE_STREAK_LIMIT {
                    self.release_was_in(budget_lock, owner);
                    self.cooldown = VOLATILE_COOLDOWN;
                    return;
                }
            } else {
                self.volatile_streak = 0;
            }
            for &(a, b) in diff.spans() {
                self.was[a..b].copy_from_slice(&now[a..b]);
            }
        } else {
            self.volatile_streak = 0;
            self.was.copy_from_slice(now);
        }
        self.valid = true;
    }

    /// Reads guest bytes into reusable thread-local scratch, diffs against the
    /// 1x baseline `was`, and invokes `f` with `Some((&diff, now))` (or `None`
    /// when mirroring is skipped/unavailable) with zero extra copies.
    /// The caller must call [`Self::commit_noop`], [`Self::commit_snapshot`],
    /// [`Self::rollback_snapshot`], or [`Self::invalidate`] to finalize state.
    pub(crate) fn with_snapshot<R>(
        &mut self,
        owner: &Mirror,
        len: usize,
        eligible: bool,
        read: impl FnOnce(&mut [u8]) -> bool,
        f: impl FnOnce(&mut Self, Option<(&Diff, &[u8])>) -> R,
    ) -> R {
        self.with_snapshot_in(&BUDGET, CAP, owner, len, eligible, read, f)
    }

    fn with_snapshot_in<R>(
        &mut self,
        budget_lock: &Mutex<Budget>,
        cap: usize,
        owner: &Mirror,
        len: usize,
        eligible: bool,
        read: impl FnOnce(&mut [u8]) -> bool,
        f: impl FnOnce(&mut Self, Option<(&Diff, &[u8])>) -> R,
    ) -> R {
        let valid = std::mem::take(&mut self.valid);
        if !eligible || self.gpu_written || !(MIN_BYTES..=cap).contains(&len) {
            self.volatile_streak = 0;
            return f(self, None);
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return f(self, None);
        }
        self.closes = self.closes.saturating_add(1);
        if self.closes < PROMOTE {
            return f(self, None);
        }
        // A full close replaces outstanding recovery bytes only after
        // staging succeeds. Until then keep them for exact closes.
        if self.recovering() || !self.ensure_storage_in(budget_lock, owner, len, cap, alloc_zeroed) {
            return f(self, None);
        }
        with_tls_scratch(len, |scratch| {
            let Some(now) = scratch else {
                return f(self, None);
            };
            if !read(now) {
                self.volatile_streak = 0;
                return f(self, None);
            }
            let diff = Diff::between(now, if valid { &self.was } else { &[] });
            self.previous_valid = valid;
            f(self, Some((&diff, now)))
        })
    }

    #[cfg(test)]
    pub(crate) fn baseline(&self) -> &[u8] {
        &self.was
    }
}

#[cfg(feature = "diagnostics")]
static STATS: Mutex<[u64; 4]> = Mutex::new([0; 4]);

#[cfg(feature = "diagnostics")]
pub(crate) fn note(full: u64, sent: u64) {
    let mut s = STATS.lock().unwrap_or_else(|e| e.into_inner());
    s[0] += u64::from(sent < full && sent != 0);
    s[1] += u64::from(sent == 0);
    s[2] += full - sent;
    s[3] += u64::from(full == sent);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    if *ENABLED {
        let [hits, skipped, saved, fallback] = *STATS.lock().unwrap_or_else(|e| e.into_inner());
        tracing::debug!(
            "dirty uploads: {hits} partial, {skipped} skipped, {saved} bytes saved, {fallback} full fallbacks since startup"
        );
    }
}

/// The runs of bytes where `now` differs from `was` (of one length), as
/// (offset, bytes) in order: every differing byte is in a run and no equal
/// byte is.
pub(crate) fn for_each_change_scalar(now: &[u8], was: &[u8], mut emit: impl FnMut(usize, usize)) {
    let n = now.len().min(was.len());
    let mut i = 0;
    while i < n {
        // Equal bytes, eight at a time while they last.
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && now[i] != was[i] {
            i += 1;
        }
        emit(first, i - first);
    }
}

/// # Safety
/// The caller must ensure the processor supports AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn for_each_change_avx2(now: &[u8], was: &[u8], mut emit: impl FnMut(usize, usize)) {
    use std::arch::x86_64::{__m256i, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8};

    let n = now.len().min(was.len());
    let now_ptr = now.as_ptr();
    let was_ptr = was.as_ptr();
    let mut i = 0;
    while i < n {
        // Skip equal bytes 32 at a time using AVX2 unaligned loads.
        while i + 32 <= n {
            // SAFETY: i + 32 <= n <= now.len(), was.len(), and _mm256_loadu_si256
            // permits arbitrary byte alignment.
            let eq = unsafe {
                let a = _mm256_loadu_si256(now_ptr.add(i) as *const __m256i);
                let b = _mm256_loadu_si256(was_ptr.add(i) as *const __m256i);
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32
            };
            if eq == u32::MAX {
                i += 32;
            } else {
                i += (!eq).trailing_zeros() as usize;
                break;
            }
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        // Skip differing bytes 32 at a time using AVX2 unaligned loads.
        while i + 32 <= n {
            // SAFETY: i + 32 <= n <= now.len(), was.len().
            let eq = unsafe {
                let a = _mm256_loadu_si256(now_ptr.add(i) as *const __m256i);
                let b = _mm256_loadu_si256(was_ptr.add(i) as *const __m256i);
                _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32
            };
            if eq == 0 {
                i += 32;
            } else {
                i += eq.trailing_zeros() as usize;
                break;
            }
        }
        while i < n && now[i] != was[i] {
            i += 1;
        }
        emit(first, i - first);
    }
}

/// # Safety
/// The caller must ensure the processor supports SSE2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
pub(crate) unsafe fn for_each_change_sse2(
    now: &[u8],
    was: &[u8],
    mut emit: impl FnMut(usize, usize),
) {
    use std::arch::x86_64::{__m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8};

    let n = now.len().min(was.len());
    let now_ptr = now.as_ptr();
    let was_ptr = was.as_ptr();
    let mut i = 0;
    while i < n {
        // Skip equal bytes 16 at a time using SSE2 unaligned loads.
        while i + 16 <= n {
            // SAFETY: i + 16 <= n <= now.len(), was.len(), and _mm_loadu_si128
            // permits arbitrary byte alignment.
            let eq = unsafe {
                let a = _mm_loadu_si128(now_ptr.add(i) as *const __m128i);
                let b = _mm_loadu_si128(was_ptr.add(i) as *const __m128i);
                _mm_movemask_epi8(_mm_cmpeq_epi8(a, b)) as u16
            };
            if eq == u16::MAX {
                i += 16;
            } else {
                i += (!eq).trailing_zeros() as usize;
                break;
            }
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        // Skip differing bytes 16 at a time using SSE2 unaligned loads.
        while i + 16 <= n {
            // SAFETY: i + 16 <= n <= now.len(), was.len().
            let eq = unsafe {
                let a = _mm_loadu_si128(now_ptr.add(i) as *const __m128i);
                let b = _mm_loadu_si128(was_ptr.add(i) as *const __m128i);
                _mm_movemask_epi8(_mm_cmpeq_epi8(a, b)) as u16
            };
            if eq == 0 {
                i += 16;
            } else {
                i += eq.trailing_zeros() as usize;
                break;
            }
        }
        while i < n && now[i] != was[i] {
            i += 1;
        }
        emit(first, i - first);
    }
}

pub(crate) fn for_each_change(now: &[u8], was: &[u8], emit: impl FnMut(usize, usize)) {
    #[cfg(target_arch = "x86_64")]
    {
        let n = now.len().min(was.len());
        if n >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime AVX2 feature check succeeded above.
            return unsafe { for_each_change_avx2(now, was, emit) };
        }
        if n >= 16 {
            // SAFETY: SSE2 is guaranteed on x86_64.
            return unsafe { for_each_change_sse2(now, was, emit) };
        }
    }
    for_each_change_scalar(now, was, emit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_recovery_survives_large_buffers_and_newer_full_closes() {
        let owner = Mirror::default();
        let mut m = owner.lock().unwrap();
        assert!(m.save_close(&owner, CAP + 64, (CAP, CAP + 4), |dst| {
            dst.fill(1);
            true
        }));
        assert!(m.was.is_empty());
        assert_eq!(m.unsent.len(), 4);
        m.recover(|a, data| {
            assert_eq!(a, CAP);
            assert_eq!(data, &[1; 4]);
        });
        assert!(m.save_close(&owner, 64, (4, 12), |dst| {
            dst.fill(2);
            true
        }));
        assert!(m.save_close(&owner, 64, (0, 64), |dst| {
            dst.fill(3);
            true
        }));
        assert!(!m.save_close(&owner, 64, (0, 64), |_| false));
        m.gpu_written((4, 12));
        m.recover(|_, _| panic!("stale bytes"));
        m.retry_reads(&owner, 64, |a, dst| {
            assert!(a + dst.len() <= 4 || a >= 12);
            dst.fill(5);
            true
        });
        let mut result = [0; 64];
        m.recover(|a, data| result[a..a + data.len()].copy_from_slice(data));
        assert!(m.unsent.is_empty());
        assert_eq!(&result[..4], &[5; 4]);
        assert_eq!(&result[4..12], &[0; 8]);
        assert_eq!(&result[12..], &[5; 52]);
    }

    #[test]
    fn unread_first_upload_excludes_subsequent_gpu_writes() {
        let owner = Mirror::default();
        let mut m = owner.lock().unwrap();
        m.full_close(64, false);
        m.gpu_written((4, 16));
        m.retry_reads(&owner, 64, |_, dst| {
            dst.fill(3);
            true
        });
        let mut result = [9; 64];
        m.recover(|a, data| result[a..a + data.len()].copy_from_slice(data));
        result[32..36].fill(5);
        assert_eq!(&result[..4], &[3; 4]);
        assert_eq!(&result[4..16], &[9; 12]);
        assert_eq!(&result[16..32], &[3; 16]);
        assert_eq!(&result[32..36], &[5; 4]);
        assert_eq!(&result[36..], &[3; 28]);
    }

    #[test]
    fn failed_full_read_retries_all_except_newer_gpu_and_cpu_writes() {
        let owner = Mirror::default();
        let mut m = owner.lock().unwrap();
        m.record_read((4, 8), false);
        m.retry_reads(&owner, 64, |_, _| false);
        m.full_close(64, false);
        m.gpu_written((8, 24));
        m.record_read((32, 40), true);
        let mut result = [0; 64];
        m.retry_reads(&owner, 64, |_, dst| {
            dst.fill(7);
            true
        });
        m.recover(|a, data| result[a..a + data.len()].copy_from_slice(data));
        for (i, b) in result.into_iter().enumerate() {
            assert_eq!(
                b,
                if (8..24).contains(&i) || (32..40).contains(&i) {
                    0
                } else {
                    7
                }
            );
        }
        m.full_close(64, true);
        assert!(!m.recovering());
    }

    #[test]
    fn disabled_never_constructs_a_mirror() {
        assert!(configured(false).is_none());
        assert!(configured(true).is_some());
    }

    fn run_committed(
        budget: &Mutex<Budget>,
        cap: usize,
        m: &mut DirtyMirror,
        owner: &Mirror,
        len: usize,
        eligible: bool,
        read: impl FnOnce(&mut [u8]) -> bool,
    ) -> Option<(usize, Vec<(usize, usize)>)> {
        m.with_snapshot_in(budget, cap, owner, len, eligible, read, |m, snap| {
            let (diff, now) = snap?;
            let out = (diff.len, diff.spans().to_vec());
            if diff.len == 0 {
                m.commit_noop();
            } else {
                m.commit_snapshot_in(budget, owner, diff, now);
            }
            Some(out)
        })
    }

    #[test]
    fn promotion_skip_sparse_changes_open_lock_resize_and_gpu_writes() {
        let budget = Mutex::new(Budget::default());
        let owner = Mirror::default();
        let mut m = owner.lock().unwrap();
        let len = 65536;
        let fill = |dst: &mut [u8]| {
            dst.fill(7);
            true
        };
        for _ in 0..3 {
            assert!(
                run_committed(&budget, CAP, &mut m, &owner, len, true, |_| panic!(
                    "early snapshot"
                ))
                .is_none()
            );
        }
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, fill)
                .unwrap()
                .0,
            len
        );
        assert_eq!(m.was.len(), len);
        assert_eq!(budget.lock().unwrap().bytes, len);
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, fill)
                .unwrap()
                .0,
            0
        );
        let (dlen, spans) = run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
            dst.fill(7);
            for i in [3, 260, 1002, len - 1] {
                dst[i] = 9;
            }
            true
        })
        .unwrap();
        assert_eq!(spans, &[(0, 264), (1000, 1004), (65532, 65536)]);
        assert_eq!(dlen, 272);
        assert_eq!(m.baseline()[3], 9);
        assert_eq!(m.baseline()[len - 1], 9);
        assert!(
            run_committed(&budget, CAP, &mut m, &owner, len, false, |_| panic!(
                "open lock"
            ))
            .is_none()
        );
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, fill)
                .unwrap()
                .0,
            len
        );
        assert!(run_committed(&budget, CAP, &mut m, &owner, len + 1, true, fill).is_none());
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, fill)
                .unwrap()
                .0,
            len
        );
        assert!(run_committed(&budget, CAP, &mut m, &owner, len, true, |_| false).is_none());
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, fill)
                .unwrap()
                .0,
            len
        );
        m.gpu_written((0, len));
        assert!(!m.valid);
        assert!(run_committed(&budget, CAP, &mut m, &owner, len, true, fill).is_none());
    }

    #[test]
    fn single_buffer_rollback_preserves_baseline_until_commit() {
        let budget = Mutex::new(Budget::default());
        let owner = Mirror::default();
        let mut m = owner.lock().unwrap();
        let len = MIN_BYTES;
        for _ in 0..3 {
            assert!(run_committed(&budget, CAP, &mut m, &owner, len, true, |_| true).is_none());
        }
        // Failed staging on initial seed must keep valid=false and not poison `was`.
        let seeded = m.with_snapshot_in(
            &budget,
            CAP,
            &owner,
            len,
            true,
            |dst| {
                dst.fill(1);
                true
            },
            |m, snap| {
                let (diff, now) = snap.unwrap();
                assert_eq!(diff.len, len);
                assert_eq!(now[0], 1);
                m.rollback_snapshot();
                diff.len
            },
        );
        assert_eq!(seeded, len);
        assert!(!m.valid);
        assert!(m.baseline().iter().all(|&b| b == 0));

        // Successful seed writes `was` and marks valid.
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(2);
                true
            })
            .unwrap()
            .0,
            len
        );
        assert!(m.valid);
        assert!(m.baseline().iter().all(|&b| b == 2));

        // Sparse change whose staging fails rolls back without touching `was`.
        m.with_snapshot_in(
            &budget,
            CAP,
            &owner,
            len,
            true,
            |dst| {
                dst.fill(2);
                dst[17] = 99;
                true
            },
            |m, snap| {
                let (diff, now) = snap.unwrap();
                assert_eq!(diff.spans(), &[(16, 20)]);
                assert_eq!(now[17], 99);
                m.rollback_snapshot();
            },
        );
        assert!(m.valid);
        assert_eq!(m.baseline()[17], 2);

        // Retry observes the exact same 4-byte diff and commits only that span.
        let (dlen, spans) = run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
            dst.fill(2);
            dst[17] = 99;
            true
        })
        .unwrap();
        assert_eq!(dlen, 4);
        assert_eq!(spans, &[(16, 20)]);
        assert_eq!(m.baseline()[17], 99);
        assert_eq!(m.baseline()[0], 2);
        // Subsequent identical close is a 0-byte noop.
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(2);
                dst[17] = 99;
                true
            })
            .unwrap()
            .0,
            0
        );
    }

    #[test]
    fn mirror_budget_evicts_only_idle_snapshots_and_allocates_off_lock() {
        assert_eq!(CAP, 128 << 20);
        let budget = Mutex::new(Budget::default());
        let a = Mirror::default();
        let b = Mirror::default();
        let mut evicted = SmallVec::new();
        {
            let mut b_lock = budget.lock().unwrap();
            assert!(!b_lock.admit(&a, 65, 64, &mut evicted));
            assert!(b_lock.admit(&a, 48, 64, &mut evicted));
        }
        let mut busy = a.lock().unwrap();
        busy.was = vec![2; 48];
        busy.valid = true;
        {
            let mut b_lock = budget.lock().unwrap();
            assert!(!b_lock.admit(&b, 32, 64, &mut evicted));
        }
        assert!(evicted.is_empty());
        drop(busy);

        // Failed allocation must run outside the budget lock and roll back budget accounting.
        {
            let mut bm = b.lock().unwrap();
            let ok = bm.ensure_storage_in(&budget, &b, 32, 64, |_| {
                assert!(
                    budget.try_lock().is_ok(),
                    "allocation must run strictly outside BUDGET.lock()"
                );
                None
            });
            assert!(!ok);
            assert!(bm.was.is_empty());
        }
        {
            let b_lock = budget.lock().unwrap();
            assert_eq!(b_lock.bytes, 0);
            assert!(b_lock.fifo.is_empty());
        }
        // Victim `a` was evicted while admitting `b`.
        let old = a.lock().unwrap();
        assert!(!old.valid && old.was.is_empty());
        drop(old);

        // Re-admitting `a` and then evicting it via `b` collects victim Vec for off-lock drop.
        assert!(a.lock().unwrap().ensure_storage_in(&budget, &a, 48, 64, alloc_zeroed));
        assert!(b.lock().unwrap().ensure_storage_in(&budget, &b, 32, 64, |n| {
            assert!(budget.try_lock().is_ok());
            alloc_zeroed(n)
        }));
        assert_eq!(budget.lock().unwrap().bytes, 32);
        let old = a.lock().unwrap();
        assert!(!old.valid && old.was.is_empty());
    }

    #[test]
    fn volatile_streaming_buffer_demotes_and_repromotes_after_cooldown() {
        let budget = Mutex::new(Budget::default());
        let owner = Mirror::default();
        let mut m = owner.lock().unwrap();
        let len = MIN_BYTES;
        for _ in 0..3 {
            assert!(run_committed(&budget, CAP, &mut m, &owner, len, true, |_| true).is_none());
        }
        // Cold seed is 100% diff with previous_valid=false; must not count as volatile.
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(1);
                true
            })
            .unwrap()
            .0,
            len
        );
        assert_eq!(m.volatile_streak, 0);
        assert_eq!(m.cooldown, 0);
        assert_eq!(budget.lock().unwrap().bytes, len);

        // 1st consecutive >=75% dirty close (valid=true) increments streak to 1.
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(2);
                true
            })
            .unwrap()
            .0,
            len
        );
        assert_eq!(m.volatile_streak, 1);
        assert_eq!(m.cooldown, 0);
        assert!(!m.was.is_empty());

        // A quiet/sparse close resets volatile_streak back to 0.
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(2);
                dst[0] = 3;
                true
            })
            .unwrap()
            .0,
            4
        );
        assert_eq!(m.volatile_streak, 0);

        // Two consecutive >=75%-dirty closes demote the mirror and release budget.
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(4);
                true
            })
            .unwrap()
            .0,
            len
        );
        assert_eq!(m.volatile_streak, 1);
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(5);
                true
            })
            .unwrap()
            .0,
            len
        );
        assert!(m.was.is_empty(), "demoted mirror must release its baseline");
        assert!(!m.valid);
        assert_eq!(m.volatile_streak, 0);
        assert_eq!(m.cooldown, VOLATILE_COOLDOWN);
        assert_eq!(budget.lock().unwrap().bytes, 0);
        assert!(budget.lock().unwrap().fifo.is_empty());

        // Ineligible closes must not decrement cooldown.
        assert!(
            run_committed(&budget, CAP, &mut m, &owner, len, false, |_| panic!(
                "cooldown skip"
            ))
            .is_none()
        );
        assert_eq!(m.cooldown, VOLATILE_COOLDOWN);

        // 128 eligible closes decrement cooldown while skipping mirroring & reads.
        for _ in 0..VOLATILE_COOLDOWN {
            assert!(
                run_committed(&budget, CAP, &mut m, &owner, len, true, |_| panic!(
                    "must not read during cooldown"
                ))
                .is_none()
            );
        }
        assert_eq!(m.cooldown, 0);
        assert!(m.was.is_empty());

        // 129th eligible close re-promotes, seeds `was`, and resumes sparse diffing.
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(6);
                true
            })
            .unwrap()
            .0,
            len
        );
        assert_eq!(m.was.len(), len);
        assert_eq!(budget.lock().unwrap().bytes, len);
        assert_eq!(
            run_committed(&budget, CAP, &mut m, &owner, len, true, |dst| {
                dst.fill(6);
                dst[100] = 7;
                true
            })
            .unwrap()
            .0,
            4
        );
    }

    #[test]
    fn dense_or_fragmented_changes_fall_back_to_one_full_copy() {
        let mut now = [1; 8192];
        let was = [0; 8192];
        now[7000..].fill(0);
        assert_eq!(Diff::between(&now, &was).spans(), &[(0, 8192)]);
        now.fill(0);
        for i in (0..8192).step_by(400) {
            now[i] = 1;
        }
        assert_eq!(Diff::between(&now, &was).spans(), &[(0, 8192)]);
    }
}
