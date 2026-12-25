//! A placed texture on the card, through the drains of submissions with and
//! without upload memory ([`Host::texture_drain`]). With `LARP_D3D12_DEBUG=1`
//! the debug layer's messages fail it too.

use super::*;
use crate::texevents::unfilled_tests::{BYTES, entry, no_memory_left, pattern, refuse_uploads, view};

/// Sends what the drain of submission `number` records and waits for it.
fn drain(h: &Host, number: u64) {
    let mut pre = PreSend::default();
    h.texture_send(number, &mut pre);
    let list = pre.close();
    assert!(list.is_some(), "drain {number} records something");
    run(h, list);
    pre.sent(number);
}

fn run(h: &Host, list: Option<ID3D12CommandList>) {
    // SAFETY: a closed list whose resources the caller holds until the fence
    // says it has run.
    unsafe {
        let done: ID3D12Fence = h.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        h.with_queue(crate::queues::GRAPHICS, |q| {
            q.ExecuteCommandLists(&[list]);
            q.Signal(&done, 1).unwrap();
        });
        let start = std::time::Instant::now();
        while done.GetCompletedValue() == 0 {
            assert!(start.elapsed().as_secs() < 30, "the list did not run");
            std::thread::yield_now();
        }
        assert_eq!(done.GetCompletedValue(), 1, "the device was removed");
    }
}

/// The bytes of the one level of `texture`, which is in `state` and stays so.
fn read_back(h: &Host, texture: &ID3D12Resource, state: D3D12_RESOURCE_STATES) -> Vec<u8> {
    let buffer = h.read_back_buffer(Pool::FedHeap, BYTES as u64).expect("a read-back buffer");
    let (allocator, list) = h.own_pair().expect("a list");
    // SAFETY: live objects; the footprint is the texture's one level, inside
    // the buffer, which is read after the list has run.
    unsafe {
        list.Reset(&allocator, None).unwrap();
        list.ResourceBarrier(&[transition(texture, state, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: texture.GetDesc().Format,
                        Width: 256,
                        Height: 256,
                        Depth: 1,
                        RowPitch: (BYTES / 256) as u32,
                    },
                },
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        list.ResourceBarrier(&[transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, state)]);
        list.Close().unwrap();
        run(h, Some(list.cast().unwrap()));
        let mut data = std::ptr::null_mut();
        buffer.Map(0, None, Some(&mut data)).unwrap();
        let bytes = std::slice::from_raw_parts(data.cast::<u8>(), BYTES).to_vec();
        buffer.Unmap(0, None);
        bytes
    }
}

/// A first copy with no upload memory is not counted as sent and comes with a
/// later drain; an update with none leaves the contents, and comes too.
#[test]
fn a_placed_texture_gets_its_bytes_once_there_is_upload_memory() {
    alone_in_process::alone(module_path!(), "a_placed_texture_gets_its_bytes_once_there_is_upload_memory", &[], || {
        let Some(h) = host() else {
            eprintln!("skipped: no host GPU here");
            return;
        };
        let mut title = pattern();
        let address = title.as_ptr() as u64;
        refuse_uploads(true);
        crate::texevents::placed(&view(address));
        let hosted = entry(address).expect("the event's texture");
        drain(h, 1);
        assert!(hosted.unfilled(), "no copy was made");
        assert!(refuse_uploads(false) > 0, "the drain asked for memory");
        drain(h, 2);
        assert!(hosted.ready() && !hosted.unfilled());
        let texture = hosted.made().expect("made").clone();
        assert!(read_back(h, &texture, hosted.rest()) == title, "the title's bytes");

        // An update, which would fit the memory the first copy was given.
        no_memory_left();
        let before = title.clone();
        title.iter_mut().for_each(|b| *b = !*b);
        refuse_uploads(true);
        crate::texevents::ours(address as usize, 4);
        let mut pre = PreSend::default();
        h.texture_send(3, &mut pre);
        assert!(pre.list.is_none(), "nothing to send");
        assert!(hosted.ready() && !hosted.unfilled());
        assert!(read_back(h, &texture, hosted.rest()) == before, "its contents stay");
        assert!(refuse_uploads(false) > 0, "the drain asked for memory");
        drain(h, 4);
        assert!(read_back(h, &texture, hosted.rest()) == title, "the update is not lost");
        crate::texevents::released(address as usize, BYTES);
        check_feed_debug_layer(h);
    });
}

/// Releasing a first upload that is still waiting does not publish a copy.
#[test]
fn a_released_retry_is_not_sent_as_a_copy() {
    alone_in_process::alone(module_path!(), "a_released_retry_is_not_sent_as_a_copy", &[], || {
        let Some(h) = host() else {
            eprintln!("skipped: no host GPU here");
            return;
        };
        let title = pattern();
        let address = title.as_ptr() as u64;
        refuse_uploads(true);
        crate::texevents::placed(&view(address));
        let hosted = entry(address).expect("the event's texture");
        drain(h, 1);
        assert!(hosted.unfilled());
        assert!(refuse_uploads(false) > 0);

        // A release drops the queued retry, but the texture has already moved
        // to its resting state. The next drain must not pretend to copy it.
        crate::texevents::released(address as usize, BYTES);
        let mut pre = PreSend::default();
        h.texture_send(2, &mut pre);
        assert!(pre.list.is_none(), "a dropped copy needs no GPU work");
        assert!(hosted.unfilled());
        assert!(entry(address).is_none());
        check_feed_debug_layer(h);
    });
}
