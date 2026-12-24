//! Keeps the D3D12 runtime's background threads off the processors a frame
//! needs (`LARP_BACKGROUND_QUIET`).
//!
//! The runtime has the card driver compile shaders again on its "D3D
//! Background Thread"s, for minutes after pipelines were made or loaded. That
//! work is not part of a frame, but its threads may run on every processor.
//! Here each of them is asked to stay on a few processors that `larp-hle`'s
//! placement chose ([`set_driver_thread_cpus`]).
//!
//! The limit is a CPU set, not an affinity mask: the system's scheduler
//! follows it as long as it can, and the work itself is neither stopped nor
//! given another priority. A thread that already has CPU sets of its own
//! keeps them, and any call that fails leaves its thread as it was.
//!
//! Nothing is done under Wine, for a process that may not use every
//! processor, or before the title has its input and no pipeline is queued or
//! being made: until then the player waits for that work.

use std::collections::HashMap;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::OnceLock;
use std::time::Duration;

use windows_sys::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::SystemInformation::GetSystemCpuSetInformation;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessIdOfThread, GetThreadDescription, GetThreadSelectedCpuSets,
    GetThreadTimes, OpenThread,
    SetThreadSelectedCpuSets, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
};

/// Between two looks at the process's threads in play.
const EVERY: Duration = Duration::from_secs(10);
/// Between two looks at whether the start is over.
const NOT_YET: Duration = Duration::from_secs(1);
/// How the runtime names its background threads, a number behind it.
const NAME: &str = "D3D Background Thread";
/// A thread gets its name after it starts, so one with another name or none
/// is looked at this many times before it counts as somebody else's.
const LOOKS: u8 = 3;

#[derive(Clone, Copy)]
struct Asked {
    system: usize,
    cpus: usize,
}

static ASKED: OnceLock<Asked> = OnceLock::new();

/// Has the runtime's background threads kept to the processors in `cpus`
/// (processor group 0) once the title is played. `system` is every processor
/// of the PC; if the process may not use all of them by then, nothing is
/// done. Called once, before the device is made.
pub fn set_driver_thread_cpus(system: usize, cpus: usize) {
    let _ = ASKED.set(Asked { system, cpus });
}

/// Starts the watch if [`set_driver_thread_cpus`] asked for it. Called once
/// the device is made; `background_off`: the runtime does no such work.
pub(crate) fn start(background_off: bool) {
    let Some(&asked) = ASKED.get() else { return };
    if background_off || crate::host::on_wine() {
        tracing::info!(
            background_off,
            "driver threads: LARP_BACKGROUND_QUIET has nothing to do (the runtime's background work is off, or this is Wine)"
        );
        return;
    }
    if let Err(error) = std::thread::Builder::new().name("larp-driver-threads".into()).spawn(move || watch(asked)) {
        tracing::warn!(%error, "driver threads: no thread to watch them; they run on every processor");
    }
}

fn watch(asked: Asked) {
    let [_, _, mut active, mut queued] = crate::pipeline::host_counts();
    while crate::pipeline::input_given_at().is_none() || active != 0 || queued != 0 {
        std::thread::sleep(NOT_YET);
        [_, _, active, queued] = crate::pipeline::host_counts();
    }
    if !crate::affinity::unrestricted_process(asked.system) {
        tracing::info!("driver threads: this process may not use every processor; they are left alone");
        return;
    }
    let sets = cpu_sets().and_then(|bytes| ids_of(&bytes, asked.cpus));
    let Some(sets) = sets else {
        tracing::warn!("driver threads: the system names no free CPU sets for the processors chosen; they are left alone");
        return;
    };
    // SAFETY: a plain call.
    let process = unsafe { GetCurrentProcessId() };
    let mut known = Known::default();
    loop {
        let found = known.pass(&threads(), |tid| open(tid, process), |thread| hold(thread, &sets));
        if found.held + found.refused > 0 {
            tracing::info!(
                held = found.held,
                refused = found.refused,
                processors = format_args!("{:#x}", asked.cpus),
                "driver threads: the runtime's background threads are kept to these processors (LARP_BACKGROUND_QUIET)"
            );
        }
        std::thread::sleep(EVERY);
    }
}

/// What [`hold`] did with a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Yes,
    /// One of the runtime's, but it has CPU sets already or the call failed.
    Refused,
    /// Not one of the runtime's by its name.
    Other,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Pass {
    held: u32,
    refused: u32,
}

/// A thread seen before.
#[derive(Clone, Copy)]
struct Seen {
    /// When it began. A number is given out again once its thread is gone,
    /// also between two looks; the time tells the two apart.
    began: u64,
    /// How often it may still be looked at.
    looks: u8,
}

/// The threads seen so far, by number.
#[derive(Default)]
struct Known(HashMap<u32, Seen>);

impl Known {
    /// Looks at the threads of `live` that are not settled yet. `open` gives
    /// when a thread began and what `hold` takes; `None` leaves it to a later
    /// pass.
    fn pass<T>(
        &mut self,
        live: &[u32],
        mut open: impl FnMut(u32) -> Option<(u64, T)>,
        mut hold: impl FnMut(&T) -> Held,
    ) -> Pass {
        let mut now = HashMap::with_capacity(live.len());
        let mut pass = Pass::default();
        for &tid in live {
            let Some((began, thread)) = open(tid) else { continue };
            let looks = self.0.get(&tid).filter(|seen| seen.began == began).map_or(LOOKS, |seen| seen.looks);
            let left = if looks == 0 {
                0
            } else {
                match hold(&thread) {
                    Held::Yes => {
                        pass.held += 1;
                        0
                    }
                    Held::Refused => {
                        pass.refused += 1;
                        0
                    }
                    Held::Other => looks - 1,
                }
            };
            now.insert(tid, Seen { began, looks: left });
        }
        self.0 = now;
        pass
    }
}

/// The numbers of this process's threads.
fn threads() -> Vec<u32> {
    let mut all = Vec::new();
    // SAFETY: a plain call; the handle it returns is checked before it is owned.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return all;
    }
    // SAFETY: a valid handle that nothing else owns.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    // SAFETY: a plain call.
    let process = unsafe { GetCurrentProcessId() };
    let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
    // SAFETY: a live snapshot and a writable entry that carries its size.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while more != 0 {
        if entry.th32OwnerProcessID == process {
            all.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    all
}

/// Opens thread `tid` if it is one of `process`'s: since the snapshot its
/// number may have gone to a thread of another program. Gives when it began,
/// too. While the handle is open, the number is not given out again.
fn open(tid: u32, process: u32) -> Option<(u64, OwnedHandle)> {
    // SAFETY: a plain call; the handle it returns is checked before it is owned.
    let thread = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION, 0, tid) };
    if thread.is_null() {
        return None;
    }
    // SAFETY: a valid handle that nothing else owns.
    let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
    // SAFETY: a live handle. (0: the call failed.)
    let owner = unsafe { GetProcessIdOfThread(thread.as_raw_handle()) };
    if owner == 0 || owner != process {
        return None;
    }
    let [mut began, mut ended, mut kernel, mut user] = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    // SAFETY: a live handle and four writable times.
    let told = unsafe { GetThreadTimes(thread.as_raw_handle(), &mut began, &mut ended, &mut kernel, &mut user) };
    (told != 0).then(|| (u64::from(began.dwHighDateTime) << 32 | u64::from(began.dwLowDateTime), thread))
}

/// Asks `thread` to stay on `sets` if it is one of the runtime's.
fn hold(thread: &OwnedHandle, sets: &[u32]) -> Held {
    if !is_driver_thread(&name(thread)) {
        return Held::Other;
    }
    let mut own = 0;
    // SAFETY: a live handle and a writable count for a query that reads no ids.
    let asked = unsafe { GetThreadSelectedCpuSets(thread.as_raw_handle(), std::ptr::null_mut(), 0, &mut own) };
    if asked == 0 || own != 0 {
        return Held::Refused;
    }
    // SAFETY: a live handle and ids of the count given.
    let set = unsafe { SetThreadSelectedCpuSets(thread.as_raw_handle(), sets.as_ptr(), sets.len() as u32) };
    if set == 0 { Held::Refused } else { Held::Yes }
}

fn is_driver_thread(name: &str) -> bool {
    name.starts_with(NAME)
}

/// The description a thread was given; empty if it has none.
fn name(thread: &OwnedHandle) -> String {
    let mut text = std::ptr::null_mut();
    // SAFETY: a live handle and a writable pointer.
    if unsafe { GetThreadDescription(thread.as_raw_handle(), &mut text) } < 0 || text.is_null() {
        return String::new();
    }
    // SAFETY: the call succeeded, so `text` is a string that ends in 0 and
    // belongs to this call; it is freed once, after its last read.
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        name
    }
}

/// The system's description of its CPU sets, as bytes.
fn cpu_sets() -> Option<Vec<u8>> {
    let mut len = 0;
    // SAFETY: the current-process pseudo handle needs no close; a zero-size
    // query writes the length only.
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut len, GetCurrentProcess(), 0) };
    // (In 8-byte words: the entries hold 8-byte fields.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: a buffer of at least `len` bytes, aligned for the entries.
    let told = len != 0
        && unsafe { GetSystemCpuSetInformation(words.as_mut_ptr().cast(), len, &mut len, GetCurrentProcess(), 0) } != 0;
    told.then(|| words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect())
}

/// The ids of the CPU sets of the processors in `cpus`, from
/// `SYSTEM_CPU_SET_INFORMATION` entries: none unless every one of them has a
/// set that is not reserved for another process.
fn ids_of(bytes: &[u8], cpus: usize) -> Option<Vec<u32>> {
    /// Size at 0, type at 4 (0: a CPU set), id at 8, group at 12, processor
    /// at 14, flags at 19.
    const ENTRY: usize = 32;
    const RESERVED: u8 = 2;
    const RESERVED_FOR_US: u8 = 4;
    let dword = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let mut ids = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let size = dword(at)? as usize;
        let entry = bytes.get(at..at.checked_add(size)?)?;
        if size < ENTRY {
            return None;
        }
        let ours = dword(at + 4)? == 0 && entry[12..14] == [0, 0] && entry[14] < 64 && cpus >> entry[14] & 1 != 0;
        if ours {
            if entry[19] & RESERVED != 0 && entry[19] & RESERVED_FOR_US == 0 {
                return None;
            }
            ids.push(dword(at + 8)?);
        }
        at += size;
    }
    (cpus != 0 && ids.len() == cpus.count_ones() as usize).then_some(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_runtimes_background_threads_are_taken() {
        assert!(is_driver_thread("D3D Background Thread 6"));
        assert!(is_driver_thread("D3D Background Thread"));
        for other in ["", "D3D", "larp-pipelines", "my D3D Background Thread", "dstorage 3"] {
            assert!(!is_driver_thread(other), "{other}");
        }
    }

    fn entry(id: u32, group: u16, processor: u8, flags: u8) -> Vec<u8> {
        let mut e = vec![0u8; 32];
        e[0] = 32;
        e[8..12].copy_from_slice(&id.to_le_bytes());
        e[12..14].copy_from_slice(&group.to_le_bytes());
        e[14] = processor;
        e[19] = flags;
        e
    }

    #[test]
    fn cpu_set_ids_come_from_the_systems_own_list() {
        // Ids in no order a processor's number gives.
        let list = [entry(700, 0, 0, 0), entry(300, 0, 1, 0), entry(500, 0, 2, 1), entry(400, 0, 3, 6)].concat();
        assert_eq!(ids_of(&list, 0b0011), Some(vec![700, 300]));
        // Parked, and reserved for this process: both can be used.
        assert_eq!(ids_of(&list, 0b1100), Some(vec![500, 400]));
        assert_eq!(ids_of(&list, 0b1_0001), None, "a processor without a set");
        assert_eq!(ids_of(&list, 0), None);
        assert_eq!(ids_of(&entry(1, 0, 0, 2), 1), None, "reserved for another process");
        assert_eq!(ids_of(&entry(1, 1, 0, 0), 1), None, "another processor group");
        assert_eq!(ids_of(&list[..40], 1), None, "a list cut short");
        assert_eq!(ids_of(&[0; 32], 1), None, "an entry without a size");
    }

    #[test]
    fn a_thread_is_settled_once_and_its_number_can_come_back() {
        let mut known = Known::default();
        let mut looked = Vec::new();
        let mut pass = |live: &[u32], runtime: &[u32]| {
            looked.clear();
            let pass = known.pass(live, |tid| Some((7, tid)), |&tid| {
                looked.push(tid);
                if runtime.contains(&tid) { Held::Yes } else { Held::Other }
            });
            (pass.held, looked.clone())
        };
        // 2 is named only after the first look.
        assert_eq!(pass(&[1, 2, 3], &[1]), (1, vec![1, 2, 3]));
        assert_eq!(pass(&[1, 2, 3], &[1, 2]), (1, vec![2, 3]));
        assert_eq!(pass(&[1, 2, 3], &[1, 2]), (0, vec![3]));
        // 3 was looked at three times and is somebody else's.
        assert_eq!(pass(&[1, 2, 3], &[1, 2]), (0, vec![]));
        assert_eq!(pass(&[2, 3], &[2]), (0, vec![]));
        assert_eq!(pass(&[1, 2, 3], &[1, 2]), (1, vec![1]));
    }

    /// One thread ends and another gets its number between two passes, so no
    /// pass sees the number missing.
    #[test]
    fn a_new_thread_with_a_settled_ones_number_is_looked_at() {
        let mut known = Known::default();
        let mut pass = |began: u64, held: Held| {
            let mut looks = 0;
            let pass = known.pass(&[5], |tid| Some((began, tid)), |_| {
                looks += 1;
                held
            });
            (looks, pass.held)
        };
        assert_eq!(pass(100, Held::Yes), (1, 1));
        assert_eq!(pass(100, Held::Yes), (0, 0), "settled");
        assert_eq!(pass(200, Held::Yes), (1, 1), "another thread");
        // So is one that takes the number of a thread which was somebody else's.
        for _ in 0..LOOKS {
            assert_eq!(pass(300, Held::Other), (1, 0));
        }
        assert_eq!(pass(300, Held::Yes), (0, 0));
        assert_eq!(pass(400, Held::Yes), (1, 1));
        // One that cannot be opened is no thread seen: it is asked again.
        assert_eq!(known.pass(&[5], |_| None::<(u64, u32)>, |_| Held::Yes), Pass::default());
        assert_eq!(known.pass(&[5], |tid| Some((400, tid)), |_| Held::Yes), Pass { held: 1, refused: 0 });
    }

    /// A thread with a name that runs until its sender is dropped: its number,
    /// the sender, and at its end how many CPU sets it had (0 under Wine,
    /// which has no `GetThreadSelectedCpuSets`: the call ends the process).
    fn worker(name: &str) -> (u32, std::sync::mpsc::Sender<()>, std::thread::JoinHandle<u32>) {
        let (tid, told) = std::sync::mpsc::channel();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let run = move || {
            // SAFETY: a plain call.
            let _ = tid.send(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() });
            let _ = stopped.recv();
            let mut own = 0;
            if !crate::host::on_wine() {
                // SAFETY: the current-thread pseudo handle and a writable count.
                unsafe {
                    let thread = windows_sys::Win32::System::Threading::GetCurrentThread();
                    GetThreadSelectedCpuSets(thread, std::ptr::null_mut(), 0, &mut own);
                }
            }
            own
        };
        let thread = std::thread::Builder::new().name(name.into()).spawn(run).unwrap();
        (told.recv().unwrap(), stop, thread)
    }

    /// Needs no CPU set, so a PC that has none to give still checks it.
    #[test]
    fn a_thread_opens_only_for_its_own_process_and_tells_when_it_began() {
        let (tid, stop, thread) = worker("somebody else's");
        assert!(threads().contains(&tid));
        let process = std::process::id();
        let began = open(tid, process).expect("a live thread of this process").0;
        assert_ne!(began, 0);
        assert_eq!(open(tid, process).map(|opened| opened.0), Some(began));
        assert!(open(tid, process ^ 4).is_none(), "as if the number had gone to another program's thread");
        drop(stop);
        thread.join().unwrap();
    }

    #[test]
    fn a_named_thread_of_this_process_gets_the_sets_and_others_do_not() {
        if crate::host::on_wine() {
            return;
        }
        let Some(sets) = cpu_sets().and_then(|bytes| ids_of(&bytes, 1)) else {
            eprintln!("skipped: processor 0 has no CPU set this process may use");
            return;
        };
        let (driver, stop_driver, driver_thread) = worker("D3D Background Thread 99");
        let (other, stop_other, other_thread) = worker("somebody else's");
        let process = std::process::id();
        let look = |process: u32| {
            Known::default().pass(&[driver, other], |tid| open(tid, process), |thread| hold(thread, &sets))
        };
        // As if both numbers had gone to threads of another program: neither is
        // touched, or the next look would find sets.
        assert_eq!(look(process ^ 4), Pass::default());
        assert_eq!(look(process), Pass { held: 1, refused: 0 });
        // It has sets now: they are not replaced.
        assert_eq!(look(process), Pass { held: 0, refused: 1 });
        drop((stop_driver, stop_other));
        assert_eq!(driver_thread.join().unwrap(), 1);
        assert_eq!(other_thread.join().unwrap(), 0);
    }
}
