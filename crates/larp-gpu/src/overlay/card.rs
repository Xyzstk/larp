//! A shown panel's picture in the card's own memory.
//!
//! A large panel (the menu is as large as the output) lies in upload memory,
//! and every present reads it from there over the bus. With
//! `LARP_OVERLAY_CARD_COPY=1` an upload slot shown for the second time is also
//! copied into a buffer on the card, and later lists read that one.
//!
//! Lists that draw a panel go to more than one queue and may be recorded by
//! two presenters at once, so nothing may read the card's buffer before the
//! list that fills it has finished on the card. [`CardCopy`] keeps that rule:
//! one list fills, it and all others read the upload buffer meanwhile, and
//! the buffer is offered only when the filling list's token
//! (`super::copy::Held`) is let go, which its owner does behind the fence. A
//! list that never ran leaves the copy to be made by a later one.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// The least picture a copy is made of. A smaller one costs less to fetch
/// than the copy is worth.
const LEAST: u64 = 256 << 10;
const IDLE_TRIM_MS: u64 = 5000;

/// `LARP_OVERLAY_CARD_COPY`.
pub(super) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on("LARP_OVERLAY_CARD_COPY"))
}

/// Experimental retirement of idle duplicate card copies, separate from the
/// existing opt-in: the normal card-copy cache is unchanged unless both ask.
pub(super) fn trim_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| trim_value(std::env::var_os("LARP_OVERLAY_CARD_IDLE_TRIM").as_deref()))
}

fn trim_value(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_OVERLAY_CARD_IDLE_TRIM", value).unwrap_or(false)
}

/// A newly written picture no list has drawn yet.
const NEW: u8 = 0;
/// Drawn once. A picture that changes with every frame gets no further.
const SHOWN: u8 = 1;
/// One list has the copy recorded and is not known to have finished.
const FILLING: u8 = 2;
/// The card's buffer holds the picture, and the list that filled it has finished.
const READY: u8 = 3;
/// No copy of this picture: no memory for one.
const REFUSED: u8 = 4;

/// What a list about to draw the picture does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Read {
    /// Read the upload buffer.
    Upload,
    /// Read the upload buffer, and record the copy to the card too. The caller
    /// answers with [`CardCopy::filled`] or [`CardCopy::refused`].
    Fill,
    /// Read the card's buffer.
    Card,
}

/// The card's side of one upload slot.
pub(super) struct CardCopy<B = ID3D12Resource> {
    state: AtomicU8,
    /// As large as the slot, so it serves every picture the slot holds.
    buffer: OnceLock<B>,
    /// First sweep finding the old pooled slot solely owned by its cache.
    /// Accessed only under exclusive slot ownership, cleared on every checkout.
    idle_since: Option<u64>,
}

impl<B> CardCopy<B> {
    pub(super) const fn new() -> Self {
        Self { state: AtomicU8::new(NEW), buffer: OnceLock::new(), idle_since: None }
    }

    /// What the next list reads a picture of `bytes` from.
    pub(super) fn next(&self, bytes: u64) -> Read {
        if bytes < LEAST {
            return Read::Upload;
        }
        let step = self.state.fetch_update(Ordering::Relaxed, Ordering::Acquire, |state| match state {
            NEW => Some(SHOWN),
            SHOWN => Some(FILLING),
            _ => None,
        });
        // The failed update's Acquire pairs with the Release store in `filled`.
        match step {
            Ok(SHOWN) => Read::Fill,
            Err(READY) => Read::Card,
            _ => Read::Upload,
        }
    }

    /// The filling list is done with: it has finished on the card (`ran`), or
    /// it never went to a queue.
    pub(super) fn filled(&self, ran: bool) {
        // Release: pairs with the Acquire in `next`.
        self.state.store(if ran { READY } else { SHOWN }, Ordering::Release);
    }

    /// The copy could not be recorded: this picture stays in the upload buffer.
    pub(super) fn refused(&self) {
        self.state.store(REFUSED, Ordering::Release);
    }

    /// Another picture goes into the slot. No list or presenter holds it.
    pub(super) fn rewritten(&mut self) {
        *self.state.get_mut() = NEW;
        self.idle_since = None;
    }

    /// The caller has sole ownership of a pooled, non-current upload slot,
    /// so no list can still read or fill this duplicate. Keep the upload
    /// itself and release only the card buffer, after leaving the cache lock.
    pub(super) fn take_idle(&mut self, now: u64, need: bool) -> Option<B> {
        self.buffer.get()?;
        let since = *self.idle_since.get_or_insert(now);
        if !need || now.saturating_sub(since) < IDLE_TRIM_MS {
            return None;
        }
        let old = self.buffer.take();
        self.rewritten();
        old
    }

    #[cfg(test)]
    pub(super) fn with_buffer_for_test(buffer: B) -> Self {
        let copy = Self::new();
        assert!(copy.buffer.set(buffer).is_ok());
        copy
    }

    pub(super) fn buffer(&self) -> Option<&B> {
        self.buffer.get()
    }
}

impl CardCopy {
    /// Records the copy of the `bytes` the picture takes of `upload` into the
    /// card's buffer, made here at `capacity` bytes if the slot has none.
    /// `false`: nothing was recorded.
    pub(super) fn record(
        &self,
        host: &crate::host::Host,
        list: &ID3D12GraphicsCommandList,
        upload: &ID3D12Resource,
        bytes: u64,
        capacity: u64,
    ) -> bool {
        if self.buffer.get().is_none() {
            let Some(made) = make(host, capacity) else { return false };
            let _ = self.buffer.set(made);
        }
        let Some(card) = self.buffer.get() else { return false };
        // SAFETY: an open list; both buffers hold `capacity` >= `bytes` bytes.
        // The card's buffer is in COMMON, is promoted to a copy's destination
        // here and is back in COMMON when the submission ends. No other list
        // names it before that (`next`).
        unsafe { list.CopyBufferRegion(card, 0, upload, 0, bytes) };
        true
    }
}

/// `None` too where the card has no room under its target: not at the price of
/// the title's own memory. Each slot has a buffer of its own, so what the others
/// are making or made since the card was last asked counts as well.
fn make(host: &crate::host::Host, size: u64) -> Option<ID3D12Resource> {
    let reservation = crate::cardmem::reserve_card_under_target(size)?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer.
    let result = unsafe {
        host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    static MADE: std::sync::Once = std::sync::Once::new();
    static FAILED: std::sync::Once = std::sync::Once::new();
    match (result, made) {
        (Ok(()), Some(buffer)) => {
            reservation.commit();
            crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
            MADE.call_once(|| tracing::info!(bytes = size, "overlay: a large panel is read from the card's memory (said once)"));
            Some(buffer)
        }
        (result, _) => {
            drop(reservation);
            FAILED.call_once(|| {
                tracing::warn!(error = ?result.err(), bytes = size, "overlay: no buffer on the card for a panel, it is read from the PC's memory (said once)");
            });
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_card_trim_requires_explicit_on_and_keeps_recheckout_behavior() {
        use std::ffi::OsStr;
        assert!(!trim_value(None));
        for v in ["", "0", "false", "off", "no", "unknown"] {
            assert!(!trim_value(Some(OsStr::new(v))), "{v}");
        }
        for v in ["1", "on", "true", "yes"] {
            assert!(trim_value(Some(OsStr::new(v))), "{v}");
        }
        let mut copy = CardCopy::with_buffer_for_test(7);
        assert!(copy.take_idle(100, true).is_none());
        assert!(copy.take_idle(5099, true).is_none());
        copy.rewritten();
        assert!(copy.take_idle(5100, true).is_none());
        assert!(copy.take_idle(10100, false).is_none());
        assert_eq!(copy.take_idle(10100, true), Some(7));
        assert!(copy.buffer().is_none());
        assert_eq!(copy.next(LEAST), Read::Upload);
        assert_eq!(copy.next(LEAST), Read::Fill);
        assert_eq!(copy.next(LEAST), Read::Upload);
    }

    #[test]
    fn the_card_is_read_only_after_the_filling_list_finished() {
        let copy = CardCopy::<()>::new();
        assert_eq!(copy.next(LEAST), Read::Upload, "a picture shown once is not worth a copy");
        assert_eq!(copy.next(LEAST), Read::Fill);
        // A second presenter, or a list on another queue, before the fence.
        assert_eq!(copy.next(LEAST), Read::Upload);
        assert_eq!(copy.next(LEAST), Read::Upload, "one list fills");
        copy.filled(true);
        assert_eq!(copy.next(LEAST), Read::Card);
        assert_eq!(copy.next(LEAST), Read::Card);
    }

    #[test]
    fn a_filling_list_that_never_ran_leaves_the_copy_to_a_later_one() {
        let copy = CardCopy::<()>::new();
        copy.next(LEAST);
        assert_eq!(copy.next(LEAST), Read::Fill);
        copy.filled(false);
        assert_eq!(copy.next(LEAST), Read::Fill);
    }

    #[test]
    fn a_new_picture_in_the_slot_is_not_read_from_the_old_copy() {
        let mut copy = CardCopy::<()>::new();
        copy.next(LEAST);
        copy.next(LEAST);
        copy.filled(true);
        assert_eq!(copy.next(LEAST), Read::Card);
        copy.rewritten();
        assert_eq!(copy.next(LEAST), Read::Upload);
        assert_eq!(copy.next(LEAST), Read::Fill);
    }

    #[test]
    fn small_and_refused_pictures_stay_in_the_upload_buffer() {
        let small = CardCopy::<()>::new();
        assert!((0..5).all(|_| small.next(LEAST - 1) == Read::Upload));
        let refused = CardCopy::<()>::new();
        refused.next(LEAST);
        assert_eq!(refused.next(LEAST), Read::Fill);
        refused.refused();
        assert!((0..5).all(|_| refused.next(LEAST) == Read::Upload));
    }

    #[test]
    fn of_many_presenters_at_once_one_fills() {
        let copy = CardCopy::<()>::new();
        copy.next(LEAST);
        let fills = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8).map(|_| s.spawn(|| copy.next(LEAST) == Read::Fill)).collect();
            threads.into_iter().map(|t| t.join().unwrap()).filter(|&fill| fill).count()
        });
        assert_eq!(fills, 1);
    }

    /// One of two DIRECT queues of the test's own: a list, its fence and the
    /// card's time of the list.
    struct Lane {
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        sent: u64,
        stamps: ID3D12QueryHeap,
        times: ID3D12Resource,
    }

    impl Lane {
        fn new(host: &crate::host::Host) -> Self {
            let queue = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            let stamps = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 };
            // SAFETY: plain object creation on a live device.
            unsafe {
                let allocator: ID3D12CommandAllocator =
                    host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                list.Close().unwrap();
                let mut heap = None;
                host.device.CreateQueryHeap(&stamps, &mut heap).unwrap();
                Self {
                    queue: host.device.CreateCommandQueue(&queue).unwrap(),
                    allocator,
                    list,
                    fence: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(),
                    sent: 0,
                    stamps: heap.unwrap(),
                    times: host.read_back_buffer(crate::hostmem::Pool::ReadBack, 16).unwrap(),
                }
            }
        }

        fn send<T>(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList) -> T) -> T {
            // SAFETY: the lane's last list has finished (`wait`), and what the
            // list names is kept by the test until the next `wait`.
            unsafe {
                self.allocator.Reset().unwrap();
                self.list.Reset(&self.allocator, None).unwrap();
                self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                let out = record(&self.list);
                self.list.EndQuery(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                self.list.ResolveQueryData(&self.stamps, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &self.times, 0);
                self.list.Close().unwrap();
                self.queue.ExecuteCommandLists(&[Some(self.list.clone().into())]);
                self.sent += 1;
                self.queue.Signal(&self.fence, self.sent).unwrap();
                out
            }
        }

        /// The card's milliseconds of the last list, once it has finished.
        fn wait(&self) -> f64 {
            // SAFETY: a null event makes the call return at the fence's value;
            // the read-back buffer holds two stamps and the list is done.
            unsafe {
                self.fence.SetEventOnCompletion(self.sent, Default::default()).unwrap();
                let mut data = std::ptr::null_mut();
                self.times.Map(0, None, Some(&mut data)).unwrap();
                let [from, to] = data.cast::<[u64; 2]>().read();
                self.times.Unmap(0, None);
                (to - from) as f64 * 1000.0 / self.queue.GetTimestampFrequency().unwrap() as f64
            }
        }
    }

    /// The menu as a painted picture over a 4K output, drawn by two queues in
    /// turn: the same pixels whether a list read the upload buffer, filled the
    /// card's or read that. Prints the card's time of each draw.
    #[test]
    #[ignore = "requires hardware D3D12 and LARP_OVERLAY_CARD_COPY=1; run in isolation"]
    fn two_queues_draw_the_same_menu_from_either_memory() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        assert!(wanted(), "set LARP_OVERLAY_CARD_COPY=1");
        let Some(host) = crate::host::host() else {
            println!("no usable card: skipped");
            return;
        };
        let (w, h) = (3840u32, 2160u32);
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(w),
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut lanes = [Lane::new(host), Lane::new(host)];
        let backs = [0; 2].map(|_| crate::dlssfg::texture(&desc, D3D12_RESOURCE_STATE_COPY_DEST).unwrap());
        let pitch = w * 4;
        let reads = [0; 2].map(|_| {
            host.read_back_buffer(crate::hostmem::Pool::ReadBack, u64::from(pitch) * u64::from(h)).unwrap()
        });
        let draw = |list: &ID3D12GraphicsCommandList, i: usize| {
            let back = &backs[i];
            let to_target = crate::host::transition(back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET);
            let to_copy = crate::host::transition(back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST);
            // SAFETY: an open list and a live render target.
            unsafe {
                list.ResourceBarrier(&[to_target]);
                list.ClearRenderTargetView(host.rtv(0, Some(back), None), &[0.25, 0.5, 0.75, 1.0], None);
                list.ResourceBarrier(&[to_copy]);
            }
            super::super::record(host, list, back, format, w, h).expect("the menu is drawn")
        };
        let pixels = |lane: &mut Lane, i: usize| {
            lane.send(|list| {
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: a borrowed pointer the location never releases.
                    pResource: unsafe { std::mem::transmute_copy(&backs[i]) },
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: as above.
                    pResource: unsafe { std::mem::transmute_copy(&reads[i]) },
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                // SAFETY: an open list; the texture leaves the copy as it came.
                unsafe {
                    list.ResourceBarrier(&[crate::host::transition(&backs[i], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    list.ResourceBarrier(&[crate::host::transition(&backs[i], D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                }
            });
            lane.wait();
            let mut data = std::ptr::null_mut();
            // SAFETY: a read-back buffer of `pitch * h` bytes no list writes now.
            unsafe {
                reads[i].Map(0, None, Some(&mut data)).unwrap();
                let bytes = std::slice::from_raw_parts(data.cast::<u8>(), pitch as usize * h as usize).to_vec();
                reads[i].Unmap(0, None);
                bytes
            }
        };
        let menu = |shade: u32| {
            super::super::show_painted(std::sync::Arc::new(move |w, h| {
                Some((w, h, (0..w * h).map(|i| [(i ^ shade) as u8, (i >> 8) as u8, (i >> 16) as u8, 200]).collect()))
            }));
        };
        // Two pictures one after the other: the second goes into a slot of its
        // own or into the first one's, and must not show the first.
        let mut before: Option<Vec<u8>> = None;
        for shade in [0, 0x55] {
            menu(shade);
            let mut first: Option<Vec<u8>> = None;
            for round in 0..5 {
                // Both lists are out before either is waited for.
                let mut held: Vec<_> = lanes.iter_mut().enumerate().map(|(i, lane)| lane.send(|list| draw(list, i))).collect();
                let took = [lanes[0].wait(), lanes[1].wait()];
                held.iter_mut().for_each(|panels| super::super::sent(panels));
                drop(held);
                println!("picture {shade:#x} round {round}: {took:.3?} ms");
                for (i, lane) in lanes.iter_mut().enumerate() {
                    let now = pixels(lane, i);
                    assert!(first.get_or_insert_with(|| now.clone()) == &now, "round {round}, queue {i}: other pixels");
                }
            }
            assert!(before != first, "the second picture must show");
            before = first;
        }
        super::super::hide();
    }
}
