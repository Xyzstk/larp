use super::*;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

#[test]
fn signal_event_wakes_consumer_after_result_publication() {
    let input = ConnectInput {
        process: DECODE_OPUS,
        streams: 1,
        commands_per_stream: 1,
        memory: 0x1000,
        frames_per_output: 0,
        options: RESULT_EVENT,
    };
    let mut output = ConnectOutput {
        memory: std::ptr::null_mut(),
        result_event: std::ptr::null_mut(),
    };
    let mut handle = std::ptr::null_mut();
    assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
    assert!(!output.result_event.is_null());

    let handle_addr = handle as usize;
    let event_addr = output.result_event as usize;
    let consumer = std::thread::spawn(move || {
        let handle = handle_addr as *mut Connection;
        let event = event_addr as HANDLE;
        // SAFETY: the connection owns this event until after the consumer joins.
        assert_eq!(unsafe { WaitForSingleObject(event, 1_000) }, 0);

        let mut result = std::mem::MaybeUninit::<ApuResult>::uninit();
        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: XApuDequeueResult wrote the complete result.
        let _ = unsafe { result.assume_init() };
    });

    let command = CommandId {
        kind: NOTIFY,
        stream: 0,
        sequence: 1,
        options: SIGNAL,
        context: 0,
    };
    assert_eq!(
        XApuEnqueueCommand(handle, &raw const command, std::ptr::null_mut()),
        S_OK
    );
    consumer.join().unwrap();
    assert_eq!(XApuDisconnect(handle), S_OK);
}

#[test]
#[ignore = "microbenchmark"]
fn enqueue_signal_lock_contention() {
    use std::sync::Barrier;
    use std::time::Instant;

    const BATCH: usize = 16;
    const ROUNDS: usize = 1024;
    const SAMPLES: usize = 5;

    for threads in [1usize, 4, 8] {
        for signal in [false, true] {
            let mut samples = Vec::with_capacity(SAMPLES);
            for _ in 0..SAMPLES {
                let input = ConnectInput {
                    process: DECODE_OPUS,
                    streams: threads as u32,
                    commands_per_stream: BATCH as u32,
                    memory: 0x4_0000,
                    frames_per_output: 0,
                    options: RESULT_EVENT,
                };
                let mut output = ConnectOutput {
                    memory: std::ptr::null_mut(),
                    result_event: std::ptr::null_mut(),
                };
                let mut handle = std::ptr::null_mut();
                assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
                assert!(!output.result_event.is_null());

                let start_barrier = Barrier::new(threads + 1);
                let batch_barrier = Barrier::new(threads + 1);
                let drained_barrier = Barrier::new(threads + 1);
                let handle_addr = handle as usize;
                let elapsed = std::thread::scope(|scope| {
                    for stream in 0..threads {
                        let start_barrier = &start_barrier;
                        let batch_barrier = &batch_barrier;
                        let drained_barrier = &drained_barrier;
                        let handle_addr = handle_addr;
                        let options = if signal { SIGNAL } else { 0 };
                        scope.spawn(move || {
                            let handle = handle_addr as *mut Connection;
                            start_barrier.wait();
                            for batch in 0..ROUNDS {
                                for seq in 0..BATCH {
                                    let command = CommandId {
                                        kind: NOTIFY,
                                        stream: stream as u32,
                                        sequence: (batch * BATCH + seq) as u32,
                                        options,
                                        context: 0,
                                    };
                                    assert_eq!(
                                        XApuEnqueueCommand(
                                            handle,
                                            &raw const command,
                                            std::ptr::null_mut(),
                                        ),
                                        S_OK
                                    );
                                }
                                batch_barrier.wait();
                                drained_barrier.wait();
                            }
                        });
                    }

                    let start = Instant::now();
                    start_barrier.wait();
                    for _ in 0..ROUNDS {
                        batch_barrier.wait();
                        for _ in 0..(threads * BATCH) {
                            let mut result = std::mem::MaybeUninit::<ApuResult>::uninit();
                            assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
                            // SAFETY: XApuDequeueResult wrote the complete result.
                            let _ = unsafe { result.assume_init() };
                        }
                        drained_barrier.wait();
                    }
                    start.elapsed()
                });
                samples.push(elapsed);
                assert_eq!(XApuDisconnect(handle), S_OK);
            }

            samples.sort_unstable();
            let operations = (threads * ROUNDS * BATCH) as f64;
            let ns_per_command = samples[SAMPLES / 2].as_nanos() as f64 / operations;
            println!(
                "apu-enqueue: threads={threads} signal={signal} median_ns_per_command_with_drain={ns_per_command:.1}"
            );
        }
    }
}
