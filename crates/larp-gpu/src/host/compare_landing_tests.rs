use super::*;

#[test]
#[ignore = "requires a D3D12 device and GPU-local mirrored buffers"]
fn disjoint_writes_in_one_piece_land_without_widening() {
    const SIZE: usize = 1 << 20;
    let host = host().expect("D3D12 device");
    let mut storage = vec![0u8; SIZE + 65536];
    let start = (storage.as_mut_ptr() as usize).next_multiple_of(65536);
    crate::shadow::register(start, start as u64, SIZE as u64);
    let shadow = crate::shadow::found(start as u64, SIZE as u64)
        .unwrap()
        .shared();
    assert!(shadow.carded());
    let (upload, mapped) = host.upload_buffer(Pool::Copies, SIZE as u64).unwrap();
    let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let execute = |list: &ID3D12GraphicsCommandList, value| {
        host.run_own(list, &fence, value).unwrap();
        unsafe { fence.SetEventOnCompletion(value, HANDLE::default()) }.unwrap();
    };

    let clear = host.new_list().unwrap();
    unsafe {
        std::ptr::write_bytes(mapped, 0, SIZE);
        clear
            .list
            .CopyBufferRegion(&shadow.buffer, 0, &upload, 0, SIZE as u64);
        clear.list.Close().unwrap();
    }
    execute(&clear.list, 1);
    let declarations = [(
        shadow.clone(),
        vec![(start + 64, start + 65), (start + 4096, start + 4097)],
    )];
    let plan = host
        .card_before(&[], &declarations, true)
        .expect("card comparison");
    let writes = host.new_list().unwrap();
    unsafe {
        mapped.add(64).write(0xa1);
        mapped.add(2048).write(0xcc);
        mapped.add(4096).write(0xb2);
        writes
            .list
            .CopyBufferRegion(&shadow.buffer, 0, &upload, 0, 65536);
        writes.list.Close().unwrap();
    }
    execute(&writes.list, 2);
    execute(&plan.check.as_ref().unwrap().cast().unwrap(), 3);
    host.relay_card_back(&[&plan], &mut None);
    host.card_done(plan);
    crate::shadow::unregister(start, start as u64);
    let offset = start - storage.as_ptr() as usize;
    let title = &storage[offset..offset + SIZE];
    assert_eq!((title[64], title[4096]), (0xa1, 0xb2));
    assert_eq!(title[2048], 0, "undeclared GPU write must not land");
    assert_eq!(title.iter().filter(|&&byte| byte != 0).count(), 2);
}

#[test]
#[ignore = "requires a D3D12 device and GPU-local mirrored buffers"]
fn profile_disjoint_compare_cost() {
    const SIZE: usize = 1 << 20;
    let host = host().expect("D3D12 device");
    let mut storage = vec![0u8; SIZE + 65536];
    let start = (storage.as_mut_ptr() as usize).next_multiple_of(65536);
    crate::shadow::register(start, start as u64, SIZE as u64);
    let shadow = crate::shadow::found(start as u64, SIZE as u64)
        .unwrap()
        .shared();
    assert!(shadow.carded());
    let (upload, mapped) = host.upload_buffer(Pool::Copies, SIZE as u64).unwrap();
    let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let execute = |list: &ID3D12GraphicsCommandList, value| {
        host.run_own(list, &fence, value).unwrap();
        unsafe { fence.SetEventOnCompletion(value, HANDLE::default()) }.unwrap();
    };

    let clear = host.new_list().unwrap();
    unsafe {
        std::ptr::write_bytes(mapped, 0, SIZE);
        clear
            .list
            .CopyBufferRegion(&shadow.buffer, 0, &upload, 0, SIZE as u64);
        clear.list.Close().unwrap();
    }
    execute(&clear.list, 1);

    let mut value = 1;

    for stride in [65536, 256] {
        let ranges: Vec<_> = (0..SIZE)
            .step_by(stride)
            .map(|offset| (start + offset, start + offset + 1))
            .collect();
        let declarations = [(shadow.clone(), ranges)];
        let mut times = Vec::new();
        for round in 0..11 {
            let began = std::time::Instant::now();
            let count = CARD_PASSES[2].load(Ordering::Relaxed);
            let plan = host.card_before(&[], &declarations, true).unwrap();
            let dispatches = CARD_PASSES[2].load(Ordering::Relaxed) - count;
            value += 1;
            execute(&plan.check.as_ref().unwrap().cast().unwrap(), value);
            host.relay_card_back(&[&plan], &mut None);
            host.card_done(plan);
            if round > 1 {
                times.push((began.elapsed().as_micros(), dispatches));
            }
        }
        times.sort_unstable();
        eprintln!(
            "COMPARE ranges={} gpu_dispatches={} median_us={} trials={times:?}",
            declarations[0].1.len(),
            times[times.len() / 2].1, times[times.len() / 2].0
        );
    }
    crate::shadow::unregister(start, start as u64);
}
