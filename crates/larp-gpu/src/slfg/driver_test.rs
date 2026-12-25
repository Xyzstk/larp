//! Run alone with LARP_D3D12_DEBUG=1 and LARP_D3D12_DRED=1. The composition
//! chain has no window. This tests the inputs to Streamline, not DLSS-G.
use super::*;
use crate::host::transition as barrier;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

fn wait_for(fence: &ID3D12Fence, value: u64) {
    let start = std::time::Instant::now();
    // SAFETY: the fence stays live for the whole poll.
    while !fence_reached(unsafe { fence.GetCompletedValue() }, value) {
        assert!(start.elapsed().as_secs() < 10, "fence timed out");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires a D3D12 adapter and SDK layers in a fresh process"]
fn copy_and_resize_with_pending_ring_fences() {
    assert!(crate::host::d3d12_debug_on() && crate::host::dred_on());
    let host = crate::host::host().expect("D3D12 host");
    let device = &host.device;
    let messages: ID3D12InfoQueue = device.cast().expect("debug layer");
    let size = [64, 32];
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let texture = || Hudless::create_ring_texture(host, size, format, "test colour").unwrap();
    let colour = texture();
    let copy = texture();
    let read = host
        .read_back_buffer(crate::hostmem::Pool::ReadBack, 16384)
        .unwrap();
    const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    const SRC: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
    const DST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;
    // SAFETY: one open direct list. Each descriptor names a live texture.
    // Both 64x32 RGBA8 footprints use 256-byte pitch at aligned offsets
    // in the 16 KiB readback. The list and resources live through completion.
    unsafe {
        let direct = D3D12_COMMAND_LIST_TYPE_DIRECT;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(direct).unwrap();
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, direct, &allocator, None)
            .unwrap();
        let queue = || -> ID3D12CommandQueue {
            device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: direct,
                    ..Default::default()
                })
                .unwrap()
        };
        let present = queue();
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size[0],
            Height: size[1],
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            Scaling: DXGI_SCALING_STRETCH,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let swap = factory
            .CreateSwapChainForComposition(&present, &desc, None)
            .unwrap();
        let before = messages.GetNumStoredMessages();
        let footprint = |buffer: &ID3D12Resource, offset| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: offset,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: 64,
                        Height: 32,
                        Depth: 1,
                        RowPitch: 256,
                    },
                },
            },
        };
        let subresource = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let (upload, ptr) = host
            .upload_buffer(crate::hostmem::Pool::Upload, 16384)
            .unwrap();
        // One green scene and the same scene with a red interface stripe.
        // The mapping is write-only and covers both complete footprints.
        for i in 0..4096 {
            let red = i >= 2048 && i % 64 < 16;
            ptr.add(i * 4).cast::<[u8; 4]>().write(if red {
                [255, 0, 0, 255]
            } else {
                [0, 255, 0, 255]
            });
        }
        list.ResourceBarrier(&[barrier(&colour, REST, DST), barrier(&copy, REST, DST)]);
        list.CopyTextureRegion(&subresource(&colour), 0, 0, 0, &footprint(&upload, 0), None);
        list.ResourceBarrier(&[barrier(&colour, DST, SRC)]);
        list.CopyResource(&copy, &colour);
        list.ResourceBarrier(&[barrier(&colour, SRC, DST)]);
        list.CopyTextureRegion(
            &subresource(&colour),
            0,
            0,
            0,
            &footprint(&upload, 8192),
            None,
        );
        list.ResourceBarrier(&[barrier(&colour, DST, REST)]);
        record_hudless(
            host,
            &list,
            size,
            format,
            &colour,
            format,
            Scene::WithInterface,
            Some(copy),
        );
        assert_eq!(HUDLESS.lock().unwrap().kind, Some(Bare::Copy));
        let (bare, _) = take_hudless().unwrap();
        let ui = acquire_ring_texture(&UI, host, size, UI_FORMAT, "test UI").unwrap();
        list.ResourceBarrier(&[barrier(&ui, REST, DST), barrier(&bare, REST, SRC)]);
        list.CopyResource(&ui, &bare);
        list.ResourceBarrier(&[barrier(&ui, DST, REST), barrier(&bare, SRC, REST)]);
        for (texture, offset) in [(&colour, 0), (&bare, 8192)] {
            let dst = footprint(&read, offset);
            let src = subresource(texture);
            list.ResourceBarrier(&[barrier(texture, REST, SRC)]);
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            list.ResourceBarrier(&[barrier(texture, SRC, REST)]);
        }
        list.Close().unwrap();
        let fence = || -> ID3D12Fence { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() };
        let gate = fence();
        drop((bare, ui));
        // Delay both completion signals. Release the gates even on panic.
        struct Open(ID3D12Fence);
        impl Drop for Open {
            fn drop(&mut self) {
                // SAFETY: the gate is live and owned by this test.
                let _ = unsafe { self.0.Signal(2) };
            }
        }
        // A driver that synchronizes all queues inside ResizeBuffers must
        // fail the test rather than leave the graphics queue waiting forever.
        let (cancel, timeout) = std::sync::mpsc::channel::<()>();
        let emergency = gate.clone();
        let watchdog = std::thread::spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                timeout.recv_timeout(std::time::Duration::from_secs(5))
            {
                let _ = emergency.Signal(2);
                panic!("driver blocked with a pending ring");
            }
        });
        let open = Open(gate);
        host.with_test_graphics(|gfx| {
            gfx.Wait(&open.0, 1).unwrap();
            gfx.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        });
        after_present(host, true, 1, true, false);
        let presented = fence();

        swap.ResizeBuffers(2, 128, 64, format, DXGI_SWAP_CHAIN_FLAG(0))
            .unwrap();
        assert_eq!(swap.GetDesc1().unwrap().Width, 128);
        present.Wait(&open.0, 2).unwrap();
        present.Signal(&presented, 1).unwrap();
        for ring in [&HUDLESS, &UI] {
            acquire_ring_texture(ring, host, [128, 64], format, "resized").unwrap();
        }
        let collect = |expected: usize, p: u64| {
            for (ring, count) in [(&HUDLESS, 2), (&UI, 1)] {
                let f = ring.lock().unwrap().fence.clone().unwrap();
                if expected > 0 {
                    wait_for(&f, 1);
                }
                let g = f.GetCompletedValue();
                assert_eq!((g, presented.GetCompletedValue()), (expected as u64, p));
                let dropped = ring.lock().unwrap().age_retired_at(g, Some(p));
                drop(dropped);
                let held = ring.lock().unwrap().retired.len();
                eprintln!("graphics={g} present={p} retired={held}");
                assert_eq!(held, if p == 0 { count } else { 0 });
            }
        };
        collect(0, 0);
        open.0.Signal(1).unwrap();
        collect(1, 0);
        open.0.Signal(2).unwrap();
        wait_for(&presented, 1);
        collect(1, 1);
        cancel.send(()).unwrap();
        watchdog.join().unwrap();
        let mut data = std::ptr::null_mut();
        read.Map(0, None, Some(&mut data)).unwrap();
        let pixels = std::slice::from_raw_parts(data.cast::<u8>(), 16384).to_vec();
        read.Unmap(0, None);
        for (i, pixel) in pixels.chunks_exact(4).enumerate() {
            let red = i < 2048 && i % 64 < 16;
            assert_eq!(
                pixel,
                if red {
                    &[255, 0, 0, 255]
                } else {
                    &[0, 255, 0, 255]
                }
            );
        }
        eprintln!(
            "Bare::Copy matched 2048 scene and 2048 full-colour pixels after 64x32 -> 128x64 resize"
        );
        device.GetDeviceRemovedReason().unwrap();
        assert_eq!(messages.GetNumMessagesDiscardedByMessageCountLimit(), 0);
        for i in 0..messages.GetNumStoredMessages() {
            let mut bytes = 0;
            messages.GetMessage(i, None, &mut bytes).unwrap();
            let mut words = vec![0u64; bytes.div_ceil(8)];
            let msg = words.as_mut_ptr().cast::<D3D12_MESSAGE>();
            messages.GetMessage(i, Some(msg), &mut bytes).unwrap();
            let msg = &*msg;
            // SAFETY: the queue filled the description inside the aligned
            // buffer sized by the first GetMessage call, still live here.
            let text = std::slice::from_raw_parts(msg.pDescription, msg.DescriptionByteLength);
            eprintln!("{:?} {}", msg.Severity, String::from_utf8_lossy(text));
            assert!(msg.Severity.0 > D3D12_MESSAGE_SEVERITY_ERROR.0);
            if i >= before {
                assert!(msg.Severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0);
            }
        }
    }
}

#[test]
#[ignore = "requires a D3D12 adapter and SDK layers in a fresh process"]
fn whole_and_resize_with_pending_ring_fences() {
    assert!(crate::host::d3d12_debug_on() && crate::host::dred_on());
    let host = crate::host::host().expect("D3D12 host");
    let device = &host.device;
    let messages: ID3D12InfoQueue = device.cast().expect("debug layer");
    let size = [64, 32];
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let colour = Hudless::create_ring_texture(host, size, format, "test whole colour").unwrap();
    let read = host
        .read_back_buffer(crate::hostmem::Pool::ReadBack, 16384)
        .unwrap();
    const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    const SRC: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
    const DST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;
    // SAFETY: one open direct list. `colour` is a 64x32 RGBA8 texture with
    // 256-byte row pitch fitting inside the 16 KiB upload/readback buffers.
    unsafe {
        let direct = D3D12_COMMAND_LIST_TYPE_DIRECT;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(direct).unwrap();
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, direct, &allocator, None)
            .unwrap();
        let present: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: direct,
                ..Default::default()
            })
            .unwrap();
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size[0],
            Height: size[1],
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            Scaling: DXGI_SCALING_STRETCH,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let swap = factory
            .CreateSwapChainForComposition(&present, &desc, None)
            .unwrap();
        let before = messages.GetNumStoredMessages();
        let footprint = |buffer: &ID3D12Resource, offset| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: offset,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: 64,
                        Height: 32,
                        Depth: 1,
                        RowPitch: 256,
                    },
                },
            },
        };
        let subresource = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let (upload, ptr) = host
            .upload_buffer(crate::hostmem::Pool::Upload, 8192)
            .unwrap();
        for i in 0..2048 {
            let red = i % 64 < 16;
            ptr.add(i * 4).cast::<[u8; 4]>().write(if red {
                [255, 0, 0, 255]
            } else {
                [0, 255, 0, 255]
            });
        }
        list.ResourceBarrier(&[barrier(&colour, REST, DST)]);
        list.CopyTextureRegion(&subresource(&colour), 0, 0, 0, &footprint(&upload, 0), None);
        list.ResourceBarrier(&[barrier(&colour, DST, SRC)]);
        record_hudless(
            host,
            &list,
            size,
            format,
            &colour,
            format,
            Scene::Whole,
            None,
        );
        list.ResourceBarrier(&[barrier(&colour, SRC, REST)]);
        assert_eq!(HUDLESS.lock().unwrap().kind, Some(Bare::Whole));
        let (bare, _) = take_hudless().unwrap();
        let ui = acquire_ring_texture(&UI, host, size, UI_FORMAT, "test UI whole").unwrap();
        list.ResourceBarrier(&[barrier(&ui, REST, DST), barrier(&bare, REST, SRC)]);
        list.CopyResource(&ui, &bare);
        list.ResourceBarrier(&[barrier(&ui, DST, REST), barrier(&bare, SRC, REST)]);
        for (texture, offset) in [(&colour, 0), (&bare, 8192)] {
            let dst = footprint(&read, offset);
            let src = subresource(texture);
            list.ResourceBarrier(&[barrier(texture, REST, SRC)]);
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            list.ResourceBarrier(&[barrier(texture, SRC, REST)]);
        }
        list.Close().unwrap();
        let fence = || -> ID3D12Fence { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() };
        let gate = fence();
        drop((bare, ui));
        struct Open(ID3D12Fence);
        impl Drop for Open {
            fn drop(&mut self) {
                // SAFETY: the gate is live and owned by this test.
                let _ = unsafe { self.0.Signal(2) };
            }
        }
        let (cancel, timeout) = std::sync::mpsc::channel::<()>();
        let emergency = gate.clone();
        let watchdog = std::thread::spawn(move || {
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                timeout.recv_timeout(std::time::Duration::from_secs(5))
            {
                let _ = emergency.Signal(2);
                panic!("driver blocked with a pending ring");
            }
        });
        let open = Open(gate);
        host.with_test_graphics(|gfx| {
            gfx.Wait(&open.0, 1).unwrap();
            gfx.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
        });
        after_present(host, true, 1, true, false);
        let presented = fence();

        swap.ResizeBuffers(2, 128, 64, format, DXGI_SWAP_CHAIN_FLAG(0))
            .unwrap();
        assert_eq!(swap.GetDesc1().unwrap().Width, 128);
        present.Wait(&open.0, 2).unwrap();
        present.Signal(&presented, 1).unwrap();
        for ring in [&HUDLESS, &UI] {
            acquire_ring_texture(ring, host, [128, 64], format, "resized whole").unwrap();
        }
        let collect = |expected: usize, p: u64| {
            for (ring, count) in [(&HUDLESS, 1), (&UI, 1)] {
                let f = ring.lock().unwrap().fence.clone().unwrap();
                if expected > 0 {
                    wait_for(&f, 1);
                }
                let g = f.GetCompletedValue();
                assert_eq!((g, presented.GetCompletedValue()), (expected as u64, p));
                let dropped = ring.lock().unwrap().age_retired_at(g, Some(p));
                drop(dropped);
                let held = ring.lock().unwrap().retired.len();
                eprintln!("whole graphics={g} present={p} retired={held}");
                assert_eq!(held, if p == 0 { count } else { 0 });
            }
        };
        collect(0, 0);
        open.0.Signal(1).unwrap();
        collect(1, 0);
        open.0.Signal(2).unwrap();
        wait_for(&presented, 1);
        collect(1, 1);
        cancel.send(()).unwrap();
        watchdog.join().unwrap();
        let mut data = std::ptr::null_mut();
        read.Map(0, None, Some(&mut data)).unwrap();
        let pixels = std::slice::from_raw_parts(data.cast::<u8>(), 16384).to_vec();
        read.Unmap(0, None);
        for (i, pixel) in pixels.chunks_exact(4).enumerate() {
            let red = (i % 2048) % 64 < 16;
            assert_eq!(
                pixel,
                if red {
                    &[255, 0, 0, 255]
                } else {
                    &[0, 255, 0, 255]
                }
            );
        }
        eprintln!(
            "Bare::Whole matched 2048 whole-colour pixels (both colour and bare) after 64x32 -> 128x64 resize"
        );
        device.GetDeviceRemovedReason().unwrap();
        assert_eq!(messages.GetNumMessagesDiscardedByMessageCountLimit(), 0);
        for i in 0..messages.GetNumStoredMessages() {
            let mut bytes = 0;
            messages.GetMessage(i, None, &mut bytes).unwrap();
            let mut words = vec![0u64; bytes.div_ceil(8)];
            let msg = words.as_mut_ptr().cast::<D3D12_MESSAGE>();
            messages.GetMessage(i, Some(msg), &mut bytes).unwrap();
            let msg = &*msg;
            // SAFETY: the queue filled the description inside the aligned
            // buffer sized by the first GetMessage call, still live here.
            let text = std::slice::from_raw_parts(msg.pDescription, msg.DescriptionByteLength);
            eprintln!("{:?} {}", msg.Severity, String::from_utf8_lossy(text));
            assert!(msg.Severity.0 > D3D12_MESSAGE_SEVERITY_ERROR.0);
            if i >= before {
                assert!(msg.Severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0);
            }
        }
    }
}
