//! Ignored synthetic save benchmark. Run in two fresh processes, with the
//! switch set to 0 and 1, same executable/disk. No title save path is used.
use super::*;
use std::sync::{OnceLock, mpsc};

#[derive(Clone, Copy, Default)]
struct Work {
    ready: Option<Instant>,
    disk: Option<Instant>,
    flushed: Option<Instant>,
}
#[derive(Default)]
struct Capture {
    work: Vec<Work>,
    peak_jobs: usize,
    peak_bytes: usize,
}
static CAPTURE: OnceLock<Mutex<Capture>> = OnceLock::new();
fn index<D>(update: &Update<D>) -> Option<usize> {
    CAPTURE.get()?;
    update
        .display
        .as_deref()?
        .strip_prefix("bench620-")?
        .parse()
        .ok()
}
pub(super) fn ready<D>(update: &Update<D>) {
    if let Some(i) = index(update) {
        CAPTURE.get().unwrap().lock().unwrap().work[i].ready = Some(Instant::now());
    }
}
pub(super) fn disk<D>(update: &Update<D>) -> Disk {
    let i = index(update);
    if let Some(i) = i {
        CAPTURE.get().unwrap().lock().unwrap().work[i].disk = Some(Instant::now());
    }
    Disk(i)
}
pub(super) struct Disk(Option<usize>);
impl Drop for Disk {
    fn drop(&mut self) {
        if let Some(i) = self.0 {
            CAPTURE.get().unwrap().lock().unwrap().work[i].flushed = Some(Instant::now());
        }
    }
}
pub(super) fn reserved(jobs: usize, bytes: usize) {
    if let Some(c) = CAPTURE.get() {
        let mut c = c.lock().unwrap();
        c.peak_jobs = c.peak_jobs.max(jobs);
        c.peak_bytes = c.peak_bytes.max(bytes);
    }
}
#[derive(Clone)]
struct Done(usize, mpsc::Sender<(usize, Instant, HRESULT)>);
extern "system" fn completed(block: *mut AsyncBlock) {
    // SAFETY: the fixture holds the block/context through receipt. Use only a
    // local sender once receipt can release the fixture storage.
    let Done(index, tx) = unsafe { &*((*block).context.cast::<Done>()) }.clone();
    let _ = tx.send((index, Instant::now(), xasync::XAsyncGetStatus(block, false)));
}
fn percentiles(mut samples: Vec<u128>) -> [u128; 3] {
    samples.sort_unstable();
    [50usize, 95, 99].map(|p| samples[(samples.len() * p).div_ceil(100) - 1])
}
#[test]
#[ignore = "synthetic durable file I/O; compare switch 0 and 1 separately on a quiet disk"]
fn synthetic_save_latency() {
    let capture = CAPTURE.get_or_init(Default::default);
    let this = std::ptr::null();
    let mut queue = std::ptr::null();
    assert_eq!(xasync::XTaskQueueCreate(3, 3, &mut queue), S_OK);
    for bytes in [16 << 10, 1 << 20, 16 << 20] {
        for width in [1, 4] {
            let root = crash_tests::scratch(&format!("latency-{bytes}-{width}"));
            std::fs::create_dir_all(&root).unwrap();
            let name = "slot";
            let dir = container_dir(&root, name);
            let mut caller = Vec::new();
            let mut queue_wait = Vec::new();
            let mut service = Vec::new();
            let mut terminal = Vec::new();
            let mut peak_jobs = 0;
            let mut peak_bytes = 0;
            // Each process writes 5 warmup and 40 measured snapshots per size
            // (8x1 + 8x4); fixture creation is outside timed intervals.
            for batch in 0..=8 {
                *capture.lock().unwrap() = Capture {
                    work: vec![Work::default(); width],
                    ..Capture::default()
                };
                let (tx, rx) = mpsc::channel();
                let mut handles = Vec::new();
                for i in 0..width {
                    let ctx = give(Done(i, tx.clone()));
                    let block = give(AsyncBlock {
                        queue,
                        context: ctx.cast(),
                        callback: Some(completed),
                        internal: [0; 4],
                    });
                    let u = give(UpdateHandle::new(Update {
                        dir: dir.clone(),
                        name: name.into(),
                        display: Some(format!("bench620-{i}")),
                        changes: vec![("blob".into(), Some(vec![(batch * 4 + i) as u8; bytes]))],
                    }));
                    handles.push((u, block, ctx));
                }
                let mut spans = Vec::new();
                for &(u, b, _) in &handles {
                    let start = Instant::now();
                    let hr = submit_async(this, u, b);
                    let end = Instant::now();
                    assert_eq!(hr, S_OK);
                    spans.push((start, end));
                }
                let mut ends = vec![None; width];
                for _ in 0..width {
                    let (i, t, hr) = rx.recv_timeout(Duration::from_secs(30)).unwrap();
                    assert_eq!(hr, S_OK);
                    ends[i] = Some(t);
                }
                if batch != 0 {
                    let c = capture.lock().unwrap();
                    peak_jobs = peak_jobs.max(c.peak_jobs);
                    peak_bytes = peak_bytes.max(c.peak_bytes);
                    for i in 0..width {
                        let w = c.work[i];
                        let (start, returned) = spans[i];
                        caller.push((returned - start).as_micros());
                        queue_wait.push((w.disk.unwrap() - w.ready.unwrap()).as_micros());
                        service.push((w.flushed.unwrap() - w.disk.unwrap()).as_micros());
                        terminal.push((ends[i].unwrap() - start).as_micros());
                    }
                }
                for (u, b, ctx) in handles {
                    close_update(this, u);
                    take(b);
                    take(ctx);
                }
            }
            let c = Container {
                dir: dir.clone(),
                name: name.into(),
            };
            let blobs = read(&c, None).unwrap();
            assert_eq!(blobs[0].1.len(), bytes);
            assert!(blobs[0].1.iter().all(|&b| b == (8 * 4 + width - 1) as u8));
            println!(
                "SAVE620 bytes={bytes} burst={width} n={} caller_us={:?} queue_us={:?} disk_us={:?} terminal_us={:?} peak_jobs={peak_jobs} peak_bytes={peak_bytes}",
                caller.len(),
                percentiles(caller),
                percentiles(queue_wait),
                percentiles(service),
                percentiles(terminal)
            );
            std::fs::remove_dir_all(&root).unwrap();
        }
    }
    xasync::XTaskQueueCloseHandle(queue);
}
