//! A memory dump of the process when an exception nobody handles is about
//! to end it, next to the crash log, so a crash can be studied in a
//! debugger (WinDbg, Visual Studio) and not from its registers alone.
//!
//! `LARP_CRASH_DUMP`:
//! - unset or `small` (the default): threads and their stacks, the memory
//!   their registers and stacks point at, the modules' data sections (the
//!   title's globals among them) and the address space's layout. About
//!   250 MB on 1.0.2.1 in the world.
//! - `full`: all of the process's memory, as large as the process (often
//!   over 10 GB).
//! - `0`: none.
//!
//! The dump is written from outside the process. `MiniDumpWriteDump`
//! called on its own process stops the other threads while it reads them,
//! and it needs locks of the process (the loader's, the process heap's) as
//! it goes: when one of the stopped threads held one, the dump never ended,
//! nothing was resumed, and the faulting thread's bounded wait could not
//! end it either, as that thread was stopped too (a crash at the title's
//! streaming check left the game frozen for minutes with a 0-byte
//! `.dmp.part`). Microsoft's documentation of the function says to call it
//! from another process wherever possible for that reason. So:
//!
//! - A thread of its own, `larp-crash-dump`, is made when the crash log is
//!   set up ([`prepare`]) and parked until a crash wakes it, along with
//!   what the helper needs that can be known then (this program's path,
//!   the folder). At crash time the faulting thread only copies the
//!   exception, wakes it and waits a bounded time ([`Kind::fault_wait_ms`]):
//!   it starts no thread, allocates nothing and takes no lock it can wait on.
//!   The dump thread's stack is committed as it starts ([`precommit_stack`]):
//!   a crash at the system's commit limit could not grow it page by page.
//! - That thread makes the dump's file itself ([`Reserved`]): a new file
//!   (`CREATE_NEW`, never one already there, never through a link), shared
//!   with nobody while it is open, readable by this user only ([`Private`]).
//! - It then starts the helper, this same program with a subcommand
//!   (`larp crash-dump kind=… pid=… thread=… pointers=… process=… file=…`,
//!   see [`crash_dump_helper`]), and waits for it a bounded time. The
//!   helper is handed two handles and inherits nothing else
//!   (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`): one on this process, one on
//!   the file; `process=` and `file=` are their values. It opens nothing by
//!   pid or by name: it reads the exception through pointers to a copy the
//!   dump thread made for it ([`Handed`]: the faulting thread's own are gone
//!   once its wait ends, which can be before the helper reads them) and
//!   writes the dump into the handed file. Nothing of ours is stopped while
//!   the helper starts, so a lock another thread holds is let go; while the
//!   dump is written all of our threads may be stopped, and the helper needs
//!   none of our locks.
//! - The helper serves only the process that started it, by the handle it
//!   was handed ([`check`]): its parent, named by `pid=`, another instance of
//!   this same program (by its full path), and a file on a disk. Anything
//!   else (another `larp.exe` named by hand, this process) is refused before
//!   it reads, writes or ends anything.
//! - The helper gives up after [`Kind::wait_ms`] and then ends the crashed
//!   process itself, with the exception's code: if it was the one keeping
//!   our threads stopped, none of them could end it. It starts no dump it
//!   could not end that way: without a handle to end the crashed process
//!   with, or a thread to keep the limit, it fails before it stops anything.
//!
//! The dump is written as `….dmp.part` and named `….dmp` only once the helper
//! ended saying it is whole and the file has something in it ([`settle`]), so
//! a process ended while writing (the title's watchdog, during a long `full`
//! dump) leaves no cut-off file that looks like a dump. The file is named, or
//! deleted when the dump failed, through the handle it was made with: only the
//! file this attempt made is ever renamed or deleted, and a `.dmp` already
//! there is never replaced. The newest [`KEEP`] completed dumps are kept.
//! Interrupted writes can leave parts behind, and so does a dump the helper
//! said is whole whose file could not be looked at. Then the faulting thread goes
//! on to the title's filter and the system's end of the process, as it did
//! before.
//!
//! The dump is written inside the process, by the parked thread, as before
//! this was moved out, when `LARP_CRASH_DUMP_INSIDE=1` asks for it, under
//! Wine (its `MiniDumpWriteDump` of another process is not known to work
//! there), or when the helper cannot be started (then into the file made for
//! the helper, which it never had). That way keeps the risk
//! described above: a dump that never ends can hang the process. Chosen
//! from the start (the switch, Wine), it also keeps the faulting thread's
//! wait as it was before there was a helper ([`Kind::fault_wait_ms`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_HANDLE,
    ERROR_INVALID_PARAMETER, ERROR_TIMEOUT, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};

use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, GetLengthSid, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, DELETE, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_INFO,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_RENAME_INFO, FILE_TYPE_DISK,
    FileDispositionInfo, FileRenameInfo, GetFileType, SetFileInformationByHandle,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_POINTERS, EXCEPTION_RECORD, MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE, MiniDumpWithDataSegs,
    MiniDumpWithFullMemory, MiniDumpWithFullMemoryInfo, MiniDumpWithHandleData,
    MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules,
    MiniDumpWriteDump, ReadProcessMemory,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateEventW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetExitCodeProcess, GetProcessId, INFINITE,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROCESS_BASIC_INFORMATION, PROCESS_DUP_HANDLE, PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION,
    PROCESS_TERMINATE, PROCESS_VM_READ, QueryFullProcessImageNameW, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
    SetEvent, SetThreadStackGuarantee, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

/// Dumps kept in the folder; the oldest beyond these are deleted.
const KEEP: usize = 3;
/// The file names' start, to find our dumps among other files.
const PREFIX: &str = "crash-";
/// A dump being written, until it is whole.
const PART: &str = ".part";
/// The dump thread's stack.
const STACK: usize = 1 << 20;
/// The helper's subcommand (`apps/larp`'s `crash-dump`).
const SUBCOMMAND: &str = "crash-dump";
/// How much longer than the helper's own limit the dump thread waits for
/// the helper, and the faulting thread for the dump thread: each gives the
/// one it waits for time to end on its own first.
const HELPER_SLACK_MS: u32 = 30 * 1000;
const FAULT_SLACK_MS: u32 = 60 * 1000;
/// The dump thread's stack committed as it starts, well inside [`STACK`]:
/// what `MiniDumpWriteDump` and the file calls around it use, with room.
const PRECOMMIT_STACK: usize = 512 << 10;
/// The host's page: the step [`precommit_stack`] touches the stack in.
const STACK_PAGE: usize = 4096;
/// The stack kept for the dump thread's own stack-overflow handling.
const STACK_GUARANTEE: u32 = 64 << 10;

/// What `LARP_CRASH_DUMP` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Off,
    Small,
    Full,
}

impl Kind {
    /// From the variable's value; anything unknown is the default.
    pub(crate) fn parse(value: Option<&str>) -> Kind {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("0" | "off" | "none") => Kind::Off,
            Some("full") => Kind::Full,
            _ => Kind::Small,
        }
    }

    /// How long a dump may take: a `small` one took seconds on a real
    /// crash, a `full` one of a large process minutes; a lock the crash left
    /// held is never freed, so neither waits forever. The helper's limit.
    fn wait_ms(self) -> u32 {
        match self {
            Kind::Full => 20 * 60 * 1000,
            _ => 2 * 60 * 1000,
        }
    }

    /// How long the faulting thread waits for the dump thread. With a
    /// helper (`outside`), longer than the dump thread waits for the
    /// helper, so that each ends on its own first. With the dump written in
    /// the process from the start (`LARP_CRASH_DUMP_INSIDE`, Wine) nobody
    /// waits for anybody else, and the wait is what it was before there was
    /// a helper: the dump's own limit. (A helper that did not start leaves
    /// the longer wait: that dump, written in the process after all, is
    /// given a minute more than those.)
    fn fault_wait_ms(self, outside: bool) -> u32 {
        if outside { self.wait_ms() + FAULT_SLACK_MS } else { self.wait_ms() }
    }

    /// The word the helper's command line gives it in.
    fn word(self) -> &'static str {
        match self {
            Kind::Full => "full",
            _ => "small",
        }
    }

    fn from_env() -> Kind {
        Kind::parse(std::env::var("LARP_CRASH_DUMP").ok().as_deref())
    }

    fn flags(self) -> MINIDUMP_TYPE {
        let common = MiniDumpWithThreadInfo
            | MiniDumpWithUnloadedModules
            | MiniDumpWithHandleData
            | MiniDumpWithFullMemoryInfo;
        match self {
            Kind::Full => common | MiniDumpWithFullMemory,
            _ => common | MiniDumpWithDataSegs | MiniDumpWithIndirectlyReferencedMemory,
        }
    }
}

/// A Win32 event, auto-reset; never closed (it lives for the process).
#[derive(Clone, Copy)]
struct Event(HANDLE);
// SAFETY: an event handle may be used from any thread.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Event, String> {
        // SAFETY: no name, no security attributes: a fresh unnamed event.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if handle.is_null() {
            return Err(format!("CreateEventW: {}", std::io::Error::last_os_error()));
        }
        Ok(Event(handle))
    }

    fn set(self) {
        // SAFETY: our own live event.
        unsafe { SetEvent(self.0) };
    }

    /// Waits at most `ms` for it to be set.
    fn wait(self, ms: u32) -> Waited {
        // SAFETY: as above.
        let returned = unsafe { WaitForSingleObject(self.0, ms) };
        waited(returned, last_error())
    }
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    /// What was waited for happened within the time.
    Done,
    /// The time ran out first.
    Expired,
    /// The wait itself failed, with this Windows error. Nothing is known
    /// then of what was waited for, least of all that its time ran out.
    Failed(u32),
}

/// What `WaitForSingleObject` returned, read. `error` is the thread's last
/// error after the call; it counts only when the wait failed.
fn waited(returned: u32, error: u32) -> Waited {
    match returned {
        WAIT_OBJECT_0 => Waited::Done,
        WAIT_TIMEOUT => Waited::Expired,
        // `WAIT_FAILED`: an event or a process gives nothing else.
        _ => Waited::Failed(error),
    }
}

/// The filter may return before the worker runs. Keep only the primary
/// exception and fixed-size context, never pointers into the filter's stack,
/// not even as a number for the helper: the faulting thread's wait can end
/// before the dump thread takes the request, or while the helper is at work.
#[derive(Default)]
struct Snapshot {
    thread: u32,
    present: bool,
    record: EXCEPTION_RECORD,
    context: CONTEXT,
}

// SAFETY: the chain is detached before publication. ExceptionAddress is
// diagnostic data only. No raw pointer is dereferenced across threads.
unsafe impl Send for Snapshot {}

/// What the helper reads out of this process: the exception's pair of
/// pointers and the two records they point at, copies of the faulting
/// thread's. Each helper is given one of its own, never freed and never
/// written again, so that what it reads is the exception whichever wait
/// ends first and whatever is asked of the dump thread next, for as long
/// as this process lives. (The faulting thread's wait and the helper's
/// limit start at different times: a helper slow to start is still at work
/// when the faulting thread has gone on and its stack is used again.)
#[repr(C)]
struct Handed {
    pointers: EXCEPTION_POINTERS,
    record: EXCEPTION_RECORD,
    context: CONTEXT,
}

impl Snapshot {
    /// The address in this process of the exception's pointers for a
    /// helper ([`Handed`]), or 0 if there was no exception. Allocates: for
    /// the dump thread, not the faulting one.
    fn hand_over(&self) -> usize {
        if !self.present {
            return 0;
        }
        let handed = Box::leak(Box::new(Handed {
            pointers: EXCEPTION_POINTERS { ExceptionRecord: std::ptr::null_mut(), ContextRecord: std::ptr::null_mut() },
            record: self.record,
            context: self.context,
        }));
        // Only once it is where it stays: it points into itself.
        handed.pointers = EXCEPTION_POINTERS {
            ExceptionRecord: &raw mut handed.record,
            ContextRecord: &raw mut handed.context,
        };
        &raw const handed.pointers as usize
    }
}

/// How the dump thread starts the helper: what is known before a crash.
struct Helper {
    /// The program, NUL-terminated (`lpApplicationName`).
    program: Vec<u16>,
    /// The command line up to the subcommand: the quoted program (and, in
    /// the tests, the test harness's words).
    lead: String,
}

impl Helper {
    /// This program, unless `LARP_CRASH_DUMP_INSIDE=1` or Wine keeps the
    /// dump inside the process (see the module's documentation).
    fn choose() -> Option<Helper> {
        if larp_core::switch::on("LARP_CRASH_DUMP_INSIDE") || larp_core::wine::on_wine() {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let mut lead = String::new();
        quote(exe.to_str()?, &mut lead);
        Some(Helper::new(&exe, lead))
    }

    fn new(program: &Path, lead: String) -> Helper {
        use std::os::windows::ffi::OsStrExt;
        Helper { program: program.as_os_str().encode_wide().chain([0]).collect(), lead }
    }

    /// Has the helper write the dump of the exception at `pointers` (an
    /// address in this process, or 0) on thread `thread` into `file` and
    /// waits for it a bounded time; what becomes of the file then. The
    /// error: the helper did not start (the dump is then written in this
    /// process, into the same file).
    fn dump(&self, file: &Reserved, kind: Kind, thread: u32, pointers: usize) -> Result<Settle, String> {
        // SAFETY: no arguments.
        let pid = unsafe { GetCurrentProcessId() };
        // What the helper is handed: inheritable copies of a handle on this
        // process and of the file's, closed again here once it started. Only
        // these two are passed on (the list below), whatever else is
        // inheritable. (Another thread starting a program with all of its
        // inheritable handles in these few lines could pass them on too.)
        // SAFETY: no arguments.
        let process = inheritable(unsafe { GetCurrentProcess() }, HELPER_ACCESS)?;
        // The file to read and write only: naming or deleting it stays ours.
        let out = inheritable(file.handle(), FILE_GENERIC_READ | FILE_GENERIC_WRITE)?;
        let handed = [process.0, out.0];
        let mut only = Inherit::only(&handed)?;
        let line = command_line(&self.lead, kind, pid, thread, pointers, process.0 as usize, out.0 as usize);
        let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
        // SAFETY: plain data, for which all zeros is a value.
        let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // No standard handles (all null): they are not among the two handed
        // down, so their values would name nothing there, or another handle.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = only.as_ptr();
        // SAFETY: as above.
        let mut started: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a NUL-terminated program and a writable NUL-terminated
        // command line; the extended startup information, whose list names
        // the only handles inherited, lives until this returns; the
        // environment and the folder are this process's.
        let ok = unsafe {
            CreateProcessW(
                self.program.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
                std::ptr::null(),
                std::ptr::null(),
                (&raw const startup).cast::<STARTUPINFOW>(),
                &mut started,
            )
        } != 0;
        let error = std::io::Error::last_os_error();
        // The helper has its own copies now, if it started.
        drop(only);
        drop((process, out));
        if !ok {
            return Err(format!("CreateProcessW: {error}"));
        }
        let limit = kind.wait_ms() + HELPER_SLACK_MS;
        // SAFETY: the handles CreateProcessW gave, each closed once.
        let ended = unsafe {
            CloseHandle(started.hThread);
            let returned = WaitForSingleObject(started.hProcess, limit);
            let ended = Ended::of(waited(returned, last_error()), || {
                let mut code = 0;
                if GetExitCodeProcess(started.hProcess, &mut code) != 0 { Ok(code) } else { Err(last_error()) }
            });
            CloseHandle(started.hProcess);
            ended
        };
        Ok(settle(ended, file.size(), limit / 1000))
    }
}

/// The access the helper is handed on the crashed process: to read it for
/// the dump, and to end it past the dump's limit.
const HELPER_ACCESS: u32 = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE | PROCESS_TERMINATE;

/// An inheritable copy of this process's `handle`, with `access`. Of
/// `GetCurrentProcess()`, a real handle on this process.
fn inheritable(handle: HANDLE, access: u32) -> Result<Owned, String> {
    let mut copy = std::ptr::null_mut();
    // SAFETY: handles of this process; the copy is written to a local.
    let ok = unsafe {
        let us = GetCurrentProcess();
        DuplicateHandle(us, handle, us, &mut copy, access, 1, 0)
    } != 0;
    if !ok {
        return Err(format!("DuplicateHandle: {}", std::io::Error::last_os_error()));
    }
    Ok(Owned(copy))
}

/// A thread attribute list that names the only handles a new process
/// inherits (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`). It points at the handles,
/// which outlive it.
struct Inherit<'a> {
    list: Vec<u64>,
    _handles: std::marker::PhantomData<&'a [HANDLE]>,
}

impl<'a> Inherit<'a> {
    fn only(handles: &'a [HANDLE]) -> Result<Inherit<'a>, String> {
        let os = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        let mut size = 0;
        // SAFETY: no list: asks only for its size.
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size) };
        let mut list = vec![0u64; size.div_ceil(8)];
        // SAFETY: a buffer of at least `size` bytes, aligned for the list.
        if unsafe { InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), 1, 0, &mut size) } == 0 {
            return Err(os("InitializeProcThreadAttributeList"));
        }
        // From here on, dropped is deleted.
        let mut inherit = Inherit { list, _handles: std::marker::PhantomData };
        // SAFETY: a list made above; the handles live as long as it does.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                inherit.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        } != 0;
        if !ok {
            return Err(os("UpdateProcThreadAttribute"));
        }
        Ok(inherit)
    }

    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.list.as_mut_ptr().cast()
    }
}

impl Drop for Inherit<'_> {
    fn drop(&mut self) {
        // SAFETY: a list initialized in `only`, deleted once.
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

/// A security descriptor that lets only this process's user at what is
/// made with it (the dump: it holds what the game's memory held), and does
/// not take what the folder would give. Made before a crash.
struct Private {
    descriptor: Box<SECURITY_DESCRIPTOR>,
    /// What `descriptor` points at.
    _acl: Vec<u32>,
}

// SAFETY: plain memory of its own, read by the dump thread only.
unsafe impl Send for Private {}

impl Private {
    fn new() -> Result<Private, String> {
        /// `SECURITY_DESCRIPTOR_REVISION`.
        const REVISION: u32 = 1;
        let os = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        let mut token = std::ptr::null_mut();
        // SAFETY: this process's pseudo handle; the token is written to a local.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(os("OpenProcessToken"));
        }
        let token = Owned(token);
        // A TOKEN_USER and its SID (68 bytes at most), aligned.
        let mut user = vec![0u64; 64];
        let mut len = 0;
        // SAFETY: a buffer of the size passed.
        let ok = unsafe {
            GetTokenInformation(token.0, TokenUser, user.as_mut_ptr().cast(), (user.len() * 8) as u32, &mut len)
        } != 0;
        if !ok {
            return Err(os("GetTokenInformation"));
        }
        // SAFETY: filled in above as a TOKEN_USER, whose SID is in the buffer.
        let sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: a valid SID.
        let sid_len = unsafe { GetLengthSid(sid) } as usize;
        let size = size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + sid_len;
        let mut acl = vec![0u32; size.div_ceil(4)];
        let at = acl.as_mut_ptr().cast::<ACL>();
        // SAFETY: a zeroed, aligned buffer of the size passed, and a valid
        // SID; the descriptor is ours and points at `acl`, kept with it.
        let mut descriptor: Box<SECURITY_DESCRIPTOR> = Box::new(unsafe { std::mem::zeroed() });
        let sd = (&raw mut *descriptor).cast();
        unsafe {
            if InitializeAcl(at, (acl.len() * 4) as u32, ACL_REVISION) == 0 {
                return Err(os("InitializeAcl"));
            }
            if AddAccessAllowedAce(at, ACL_REVISION, FILE_ALL_ACCESS, sid) == 0 {
                return Err(os("AddAccessAllowedAce"));
            }
            if InitializeSecurityDescriptor(sd, REVISION) == 0 {
                return Err(os("InitializeSecurityDescriptor"));
            }
            if SetSecurityDescriptorDacl(sd, 1, at, 0) == 0 {
                return Err(os("SetSecurityDescriptorDacl"));
            }
            if SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0 {
                return Err(os("SetSecurityDescriptorControl"));
            }
        }
        Ok(Private { descriptor, _acl: acl })
    }
}

/// The file one dump attempt made, and only it: made new, never opened by
/// its name again, and named a dump or deleted through the handle it was
/// made with. Dropped, it is closed and left as it is.
struct Reserved {
    file: std::fs::File,
    /// Its name while being written.
    part: PathBuf,
    /// Its name once whole.
    path: PathBuf,
}

impl Reserved {
    /// Makes the `.part` of the dump named for `now` and `pid` in `folder`
    /// (see [`names`]): only if nothing is there by that name, a link
    /// included, which is then left as it is; shared with nobody while
    /// open; with `private`'s access, else the folder's.
    fn create(folder: &Path, now: u64, pid: u32, private: Option<&Private>) -> Result<Reserved, String> {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::FromRawHandle;
        let (path, part) = names(folder, now, pid);
        let wide: Vec<u16> = part.as_os_str().encode_wide().chain([0]).collect();
        let security = private.map(|private| SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&raw const *private.descriptor).cast_mut().cast(),
            bInheritHandle: 0,
        });
        // SAFETY: a NUL-terminated name; the descriptor, if any, lives
        // while this runs.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
                0,
                security.as_ref().map_or(std::ptr::null(), |s| s as *const SECURITY_ATTRIBUTES),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("{}: {}", part.display(), std::io::Error::last_os_error()));
        }
        // SAFETY: a file handle just made, owned from here on.
        Ok(Reserved { file: unsafe { std::fs::File::from_raw_handle(handle) }, part, path })
    }

    fn handle(&self) -> HANDLE {
        use std::os::windows::io::AsRawHandle;
        self.file.as_raw_handle()
    }

    /// Its size, from its handle.
    fn size(&self) -> std::io::Result<u64> {
        self.file.metadata().map(|m| m.len())
    }

    /// Names it `….dmp` (it is whole, of `size`), never in place of a file
    /// already so named: then it stays as the `.part`. Then prunes `folder`.
    fn publish(self, size: u64, folder: &Path) -> Result<(PathBuf, u64), String> {
        use std::os::windows::ffi::OsStrExt;
        let name: Vec<u16> = self.path.as_os_str().encode_wide().collect();
        let at = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        // Zeroed: ReplaceIfExists false, no root directory.
        let mut info = vec![0u64; (at + 2 * (name.len() + 1)).div_ceil(8)];
        let rename = info.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        // SAFETY: a buffer that holds the structure and the whole name,
        // aligned for it; then our own handle, with DELETE access.
        let ok = unsafe {
            (*rename).FileNameLength = (2 * name.len()) as u32;
            std::ptr::copy_nonoverlapping(name.as_ptr(), (&raw mut (*rename).FileName).cast::<u16>(), name.len());
            SetFileInformationByHandle(self.handle(), FileRenameInfo, rename.cast(), (info.len() * 8) as u32)
        } != 0;
        if !ok {
            let error = std::io::Error::last_os_error();
            return Err(format!("{} to {}: {error}; kept as {}", self.part.display(), self.path.display(), self.part.display()));
        }
        drop(self.file);
        prune(folder, KEEP);
        Ok((self.path, size))
    }

    /// Deletes it: this file, whatever is named like it by then.
    fn discard(self) {
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: our own handle, with DELETE access; deleted once closed,
        // as it is when this returns.
        unsafe {
            SetFileInformationByHandle(self.handle(), FileDispositionInfo, (&raw const info).cast(), size_of_val(&info) as u32)
        };
    }
}

/// Does to the dump's `file` what [`settle`] decided: the dump and its
/// size, or why there is none.
fn apply(settled: Settle, file: Reserved, folder: &Path) -> Result<(PathBuf, u64), String> {
    match settled {
        Settle::Rename(size) => file.publish(size, folder),
        Settle::Remove(why) => {
            file.discard();
            Err(why)
        }
        Settle::Leave(why) => Err(why),
        Settle::Keep(why) => Err(format!("{why}; kept as {}", file.part.display())),
    }
}

/// What the dump thread knows of the helper once it waited for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// It ended, with this exit code.
    Exit(u32),
    /// It was still running when the wait's time ran out.
    Running,
    /// Not known: the wait, or reading the exit code, failed, with this
    /// Windows error. That is not a dump that took too long.
    Unknown(u32),
}

impl Ended {
    /// From how the wait for the helper's process ended and, only if it
    /// ended, what reading its exit code gives (the code, or the Windows
    /// error).
    fn of(waited: Waited, exit_code: impl FnOnce() -> Result<u32, u32>) -> Ended {
        match waited {
            Waited::Done => match exit_code() {
                Ok(code) => Ended::Exit(code),
                Err(error) => Ended::Unknown(error),
            },
            Waited::Expired => Ended::Running,
            Waited::Failed(error) => Ended::Unknown(error),
        }
    }
}

/// What becomes of the helper's `.part` once it was waited for.
#[derive(Debug, PartialEq, Eq)]
enum Settle {
    /// Whole: named `.dmp` (its size).
    Rename(u64),
    /// Not whole: deleted, and why.
    Remove(String),
    /// The helper may still be writing it: left alone, and why.
    Leave(String),
    /// The helper said it is whole, but the file could not be looked at:
    /// kept under its `.part` name (it may well be a dump), and why.
    Keep(String),
}

/// The `.part` is a dump only when the helper ended saying so (exit code
/// 0) and left a file with something in it. `ended`: what is known of the
/// helper after a wait of `waited_s`; `size`: the part's size, or why it
/// could not be read. Only "no such file" means there is none: any other
/// error says nothing of the file (a lookup can fail for a moment under a
/// scanner or on a network drive), and a dump of hundreds of megabytes is
/// not deleted on it.
fn settle(ended: Ended, size: std::io::Result<u64>, waited_s: u32) -> Settle {
    match (ended, size) {
        (Ended::Running, _) => Settle::Leave(format!(
            "the dump was not written within {waited_s} s; its helper was left to finish if it can"
        )),
        (Ended::Unknown(error), _) => Settle::Leave(format!(
            "the dump's helper could not be waited for: {}; it and its file were left as they are",
            std::io::Error::from_raw_os_error(error as i32)
        )),
        (Ended::Exit(0), Ok(size)) if size > 0 => Settle::Rename(size),
        (Ended::Exit(0), Ok(_)) => Settle::Remove("the dump's helper ended without a file".into()),
        (Ended::Exit(0), Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Settle::Remove("the dump's helper ended without a file".into())
        }
        (Ended::Exit(0), Err(e)) => Settle::Keep(format!(
            "the dump's helper ended saying the dump is whole, but its file could not be looked at ({e})"
        )),
        (Ended::Exit(code), _) => Settle::Remove(format!(
            "the dump's helper failed: {} ({code:#x})",
            std::io::Error::from_raw_os_error(code as i32)
        )),
    }
}

/// `arg` as one word of a Windows command line (the rules programs built
/// with Microsoft's C runtime, and Rust's, split by), appended to `out`.
fn quote(arg: &str, out: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        if c == '\\' {
            backslashes += 1;
            continue;
        }
        let doubled = if c == '"' { 2 * backslashes + 1 } else { backslashes };
        out.extend(std::iter::repeat_n('\\', doubled));
        out.push(c);
        backslashes = 0;
    }
    out.extend(std::iter::repeat_n('\\', 2 * backslashes));
    out.push('"');
}

/// The helper's command line: `lead`, the subcommand, and its words.
/// `process` and `file` are the values of the handles it inherits.
fn command_line(lead: &str, kind: Kind, pid: u32, thread: u32, pointers: usize, process: usize, file: usize) -> String {
    format!(
        "{lead} {SUBCOMMAND} kind={} pid={pid} thread={thread} pointers={pointers:#x} process={process:#x} file={file:#x}",
        kind.word()
    )
}

/// What the helper is asked to do.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    kind: Kind,
    pid: u32,
    thread: u32,
    /// The crashed process's `EXCEPTION_POINTERS`, or 0.
    pointers: usize,
    /// The handed handle on the crashed process (a `HANDLE`'s value).
    process: usize,
    /// The handed handle on the dump's file.
    file: usize,
}

/// The helper's words (after the subcommand), as [`command_line`] writes
/// them: each once, and nothing else.
fn parse_request(words: &[OsString]) -> Result<Request, String> {
    /// Sets `slot` to `value`, unless `word` gave it already.
    fn once<T>(slot: &mut Option<T>, value: T, word: &str) -> Result<(), String> {
        if slot.replace(value).is_some() {
            return Err(format!("{word:?}: given twice"));
        }
        Ok(())
    }
    let (mut kind, mut pid, mut thread, mut pointers) = (None, None, None, None);
    let (mut process, mut file) = (None, None);
    for word in words {
        let word = word.to_str().ok_or_else(|| format!("{word:?} is not Unicode"))?;
        let (key, value) = word.split_once('=').ok_or_else(|| format!("{word:?} is not key=value"))?;
        let bad = |e: std::num::ParseIntError| format!("{word:?}: {e}");
        let hex = || -> Result<usize, String> {
            let digits = value.strip_prefix("0x").ok_or_else(|| format!("{word:?}: not 0x…"))?;
            usize::from_str_radix(digits, 16).map_err(bad)
        };
        match key {
            "kind" => {
                let value = match value {
                    "small" => Kind::Small,
                    "full" => Kind::Full,
                    _ => return Err(format!("{word:?}: small or full")),
                };
                once(&mut kind, value, word)?
            }
            "pid" => once(&mut pid, value.parse::<u32>().map_err(bad)?, word)?,
            "thread" => once(&mut thread, value.parse::<u32>().map_err(bad)?, word)?,
            "pointers" => once(&mut pointers, hex()?, word)?,
            "process" => once(&mut process, hex()?, word)?,
            "file" => once(&mut file, hex()?, word)?,
            _ => return Err(format!("{word:?} is not asked for")),
        }
    }
    let missing = |what: &str| format!("no {what}=");
    Ok(Request {
        kind: kind.ok_or_else(|| missing("kind"))?,
        pid: pid.ok_or_else(|| missing("pid"))?,
        thread: thread.ok_or_else(|| missing("thread"))?,
        pointers: pointers.ok_or_else(|| missing("pointers"))?,
        process: process.ok_or_else(|| missing("process"))?,
        file: file.ok_or_else(|| missing("file"))?,
    })
}

/// `larp crash-dump …` (hidden): writes the dump a crashed larp process
/// asked for ([`command_line`]'s words, after the subcommand), with the
/// handles it was handed. The exit code is 0 for a whole dump, else the
/// Windows error (an `HRESULT` for `MiniDumpWriteDump`'s own failures; past
/// its limit, [`expiry_code`]'s). Loads nothing of the game. The handed
/// handles are not closed: the process ends right after.
pub fn crash_dump_helper(words: &[OsString]) -> i32 {
    match parse_request(words) {
        // SAFETY: a request as the crashed process wrote it; whatever the
        // handles' values are, `check` uses them only to ask what they are.
        Ok(request) => unsafe { dump_process(&request) as i32 },
        Err(why) => {
            eprintln!("larp {SUBCOMMAND}: {why}");
            ERROR_INVALID_PARAMETER as i32
        }
    }
}

/// A uniquely owned Windows handle, closed when its owner is dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this wrapper uniquely owns the handle.
            unsafe { CloseHandle(self.0) };
        }
    }
}

// SAFETY: Windows handles may be used from any thread.
unsafe impl Send for Owned {}

/// Writes the dump `request` asks for, of the process that started this
/// one ([`check`]); 0 or the Windows error. Never closes the handles.
///
/// # Safety
/// As [`write_dump`], once [`check`] passed.
unsafe fn dump_process(request: &Request) -> u32 {
    // SAFETY: forwarded.
    match unsafe { check(request, parent()) } {
        // SAFETY: as above.
        Ok(()) => unsafe { write_dump(request) },
        Err(error) => error,
    }
}

/// The id of the process that started this one.
fn parent() -> Option<u32> {
    // SAFETY: plain data, for which all zeros is a value.
    let mut info: PROCESS_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let mut len = 0;
    // SAFETY: this process's pseudo handle and a buffer of the size passed.
    let status = unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            ProcessBasicInformation,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            &mut len,
        )
    };
    (status >= 0).then_some(info.InheritedFromUniqueProcessId as u32)
}

/// Whether `request` is one to serve, before anything is read, written or
/// armed: its handed process is `parent`, the process that started this
/// one, named by `pid=` and running this same program (it reads and may
/// end that process, which must not be just any); its handed file is a
/// file on a disk. Else `ERROR_ACCESS_DENIED` or `ERROR_INVALID_HANDLE`.
/// A request typed by hand names handles this process was not handed: no
/// process of the given id is behind them.
///
/// # Safety
/// None beyond the call: the handles are only asked what they are.
unsafe fn check(request: &Request, parent: Option<u32>) -> Result<(), u32> {
    let process = request.process as HANDLE;
    // SAFETY: no arguments.
    if request.pid == unsafe { GetCurrentProcessId() } || parent != Some(request.pid) {
        return Err(ERROR_ACCESS_DENIED);
    }
    // SAFETY: any value: one that is not a handle on a process gives 0.
    if unsafe { GetProcessId(process) } != request.pid {
        return Err(ERROR_ACCESS_DENIED);
    }
    // SAFETY: a handle on a process, with whatever access: without
    // PROCESS_QUERY_INFORMATION there is no path, which is refused.
    let theirs = unsafe { image_path(process) };
    let ours = std::env::current_exe().ok();
    if !same_program(theirs.as_deref(), ours.as_deref()) {
        return Err(ERROR_ACCESS_DENIED);
    }
    // SAFETY: any value: one that is not a file's gives another type.
    if unsafe { GetFileType(request.file as HANDLE) } != FILE_TYPE_DISK {
        return Err(ERROR_INVALID_HANDLE);
    }
    Ok(())
}

/// Writes the dump `request` asks for into its handed file, from this,
/// another, process; 0 or the Windows error. Never closes the handles.
///
/// # Safety
/// `request.process` is a handle on the process `request.pid`, with
/// [`HELPER_ACCESS`]; `request.file` one on a file, with write access;
/// `request.pointers` is 0 or the address of the exception's pointers in
/// that process (they are read from there, not here).
unsafe fn write_dump(request: &Request) -> u32 {
    let process = request.process as HANDLE;
    // The deadline: past it, the crashed process is ended, with its
    // exception's code (the end it was on its way to), and so is this one.
    // Its threads may be stopped by the dump that is not ending, and then
    // nothing but this can end it. So with no way to end it no dump is
    // started: ending only this process would leave it stopped for good.
    let mut stop = std::ptr::null_mut();
    // SAFETY: the handed handle, copied to a local, for ending only.
    let ok = unsafe {
        let us = GetCurrentProcess();
        DuplicateHandle(us, process, us, &mut stop, PROCESS_TERMINATE, 0, 0)
    } != 0;
    if !ok {
        return last_error().max(1);
    }
    let stop = Owned(stop);
    // SAFETY: `process` may read the crashed process's memory.
    let code = unsafe { exception_code(process, request.pointers) }.unwrap_or(ERROR_TIMEOUT);
    let limit = std::time::Duration::from_millis(request.kind.wait_ms().into());
    let thread = std::thread::Builder::new().name("larp-dump-deadline".into());
    let written = match arm_deadline(stop, code, limit, thread) {
        Ok(written) => written,
        // No thread to keep the deadline: no dump either.
        Err(e) => return e.raw_os_error().map_or(1, |e| (e as u32).max(1)),
    };
    let exception = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: request.thread,
        ExceptionPointers: request.pointers as *mut EXCEPTION_POINTERS,
        // The pointers are the crashed process's, read from there.
        ClientPointers: 1,
    };
    // SAFETY: a handle with the access the function asks for, a file open
    // for writing, and the exception's pointers in the dumped process,
    // which the caller vouches for.
    let ok = unsafe {
        MiniDumpWriteDump(
            process,
            request.pid,
            request.file as HANDLE,
            request.kind.flags(),
            if request.pointers == 0 { std::ptr::null() } else { &exception },
            std::ptr::null(),
            std::ptr::null(),
        )
    } != 0;
    let error = last_error();
    // The dump ended: the deadline's thread stands down. What the file
    // holds is the crashed process's to keep or delete: it made it.
    drop(written);
    if ok { 0 } else { error.max(1) }
}

/// Starts the deadline's thread (`thread`): past `limit` it ends the
/// process `stop` is on with `code`, and then this one, unless the sender
/// it returns was dropped first. The thread waits on a channel, a wait that
/// cannot fail; only a wait that ran its whole time is the deadline passed
/// ([`expired`]). `stop` is closed as the thread ends, or here when it does
/// not start.
fn arm_deadline(
    stop: Owned,
    code: u32,
    limit: std::time::Duration,
    thread: std::thread::Builder,
) -> std::io::Result<std::sync::mpsc::Sender<()>> {
    let (written, dump) = std::sync::mpsc::channel::<()>();
    thread.spawn(move || {
        let stop = stop;
        if expired(dump.recv_timeout(limit)) {
            // SAFETY: our own handle, not null; then this process.
            unsafe {
                let stopped = if TerminateProcess(stop.0, code) != 0 { Ok(()) } else { Err(last_error()) };
                TerminateProcess(GetCurrentProcess(), expiry_code(stopped));
            }
        }
    })?;
    Ok(written)
}

/// Whether the wait of the helper's deadline ran its whole time. Only then
/// are the crashed process and the helper ended: a wait that ended any
/// other way (the dump ended, or the function writing it returned without
/// saying so) is not a dump that took too long.
fn expired(waited: Result<(), std::sync::mpsc::RecvTimeoutError>) -> bool {
    matches!(waited, Err(std::sync::mpsc::RecvTimeoutError::Timeout))
}

/// The helper's exit code once its deadline passed: `ERROR_TIMEOUT` when
/// it ended the crashed process, else the Windows error of ending it (a
/// process already on its way out refuses with `ERROR_ACCESS_DENIED`). A
/// crashed process that still runs then logs that error, and not a timeout
/// that would have ended it.
fn expiry_code(stopped: Result<(), u32>) -> u32 {
    match stopped {
        Ok(()) => ERROR_TIMEOUT,
        Err(error) => error.max(1),
    }
}

/// The full path of `process`'s program.
///
/// # Safety
/// `process` has `PROCESS_QUERY_INFORMATION` (or the limited form).
unsafe fn image_path(process: HANDLE) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buf = vec![0u16; 32 * 1024];
    let mut len = buf.len() as u32;
    // SAFETY: a buffer of `len` units, its length passed in and out.
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } != 0;
    (ok && len > 0).then(|| PathBuf::from(OsString::from_wide(&buf[..(len as usize).min(buf.len())])))
}

/// Whether two programs' full paths name the same file: compared as they
/// are, ignoring case (no canonicalizing, which fails on some drives).
/// An unknown path is never the same.
fn same_program(theirs: Option<&Path>, ours: Option<&Path>) -> bool {
    match (theirs.and_then(Path::to_str), ours.and_then(Path::to_str)) {
        (Some(a), Some(b)) => !a.is_empty() && a.to_lowercase() == b.to_lowercase(),
        _ => false,
    }
}

/// The calling thread's last Windows error.
fn last_error() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetLastError() }
}

/// The code of the exception whose pointers are at `pointers` in `process`.
///
/// # Safety
/// `process` has `PROCESS_VM_READ`.
unsafe fn exception_code(process: HANDLE, pointers: usize) -> Option<u32> {
    /// Reads a `T` at `at` of `process`.
    unsafe fn read<T>(process: HANDLE, at: usize) -> Option<T> {
        let mut value = std::mem::MaybeUninit::<T>::uninit();
        let mut got = 0;
        // SAFETY: reads into our own buffer of `T`'s size; a short read is refused.
        let ok = unsafe {
            ReadProcessMemory(process, at as *const _, value.as_mut_ptr().cast(), size_of::<T>(), &mut got)
        } != 0;
        // SAFETY: all of `T` was read, and `T` here is plain data.
        (ok && got == size_of::<T>()).then(|| unsafe { value.assume_init() })
    }
    if pointers == 0 {
        return None;
    }
    // SAFETY: plain data, read from the other process.
    let pair: EXCEPTION_POINTERS = unsafe { read(process, pointers) }?;
    // SAFETY: as above.
    let record: EXCEPTION_RECORD = unsafe { read(process, pair.ExceptionRecord as usize) }?;
    Some(record.ExceptionCode as u32)
}

/// The parked dump thread and what passes between it and the faulting one.
struct Worker {
    kind: Kind,
    /// Whether a helper was chosen to write the dump from outside.
    outside: bool,
    /// Set by the faulting thread: write the dump.
    ask: Event,
    /// Set by the dump thread: written, or not.
    done: Event,
    request: Mutex<Snapshot>,
    result: Mutex<Option<Result<(PathBuf, u64), String>>>,
}

impl Worker {
    fn new(kind: Kind) -> Result<Self, String> {
        Ok(Self {
            kind,
            outside: false,
            ask: Event::new()?,
            done: Event::new()?,
            request: Mutex::default(),
            result: Mutex::new(None),
        })
    }

    /// Makes the dump thread for `folder`, parked until [`Worker::dump_outcome`];
    /// it has `helper` write the dump, or writes it itself if there is none
    /// or it does not start. Never freed: it lives for the process.
    fn start(folder: PathBuf, kind: Kind, helper: Option<Helper>) -> Result<&'static Worker, String> {
        let worker: &'static Worker =
            Box::leak(Box::new(Worker { outside: helper.is_some(), ..Worker::new(kind)? }));
        // Made now, while nothing has crashed: the access the dump is made with.
        let private = Private::new()
            .inspect_err(|why| {
                tracing::warn!(%why, "crash dump: no access of its own for the dump; it takes the folder's")
            })
            .ok();
        std::thread::Builder::new()
            .name("larp-crash-dump".into())
            .stack_size(STACK)
            .spawn(move || {
                guarantee_stack();
                precommit_stack();
                loop {
                    if worker.ask.wait(INFINITE) != Waited::Done {
                        return;
                    }
                    let mut saved = worker.take_request();
                    // SAFETY: no arguments.
                    let pid = unsafe { GetCurrentProcessId() };
                    let result = Reserved::create(&folder, now(), pid, private.as_ref()).and_then(|file| {
                        let outside = helper.as_ref().map(|h| h.dump(&file, worker.kind, saved.thread, saved.hand_over()));
                        match outside {
                            Some(Ok(settled)) => apply(settled, file, &folder),
                            not_started => {
                                let pointers = EXCEPTION_POINTERS {
                                    ExceptionRecord: &mut saved.record,
                                    ContextRecord: &mut saved.context,
                                };
                                let info = if saved.present { &raw const pointers } else { std::ptr::null() };
                                // SAFETY: both records and the pointer pair live on this
                                // worker's stack until the synchronous dump call returns.
                                let result = unsafe { write_to(file, &folder, worker.kind, saved.thread, info) };
                                match not_started {
                                    Some(Err(why)) => result.map_err(|e| format!("{e} (written in the process: no helper: {why})")),
                                    _ => result,
                                }
                            }
                        }
                    });
                    *worker.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
                    worker.done.set();
                }
            })
            .map_err(|e| format!("no thread for the dump: {e}"))?;
        Ok(worker)
    }

    fn take_request(&self) -> Snapshot {
        std::mem::take(&mut *self.request.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Outcome of one dump attempt: written, timed out (the worker is still
    /// running and left to finish if it can), or failed outright.
    ///
    /// # Safety
    /// `info` and both records are null or readable until this returns.
    unsafe fn dump_outcome(&self, thread: u32, info: *const EXCEPTION_POINTERS, wait_ms: u32) -> DumpOutcome {
        // SAFETY: forwarded from the caller.
        if let Err(why) = unsafe { self.post(thread, info) } {
            return DumpOutcome::Failed(why);
        }
        self.collect(wait_ms)
    }

    /// The first half of [`Worker::dump_outcome`]: copies the exception and
    /// wakes the dump thread. Nothing of `info` is kept but the copy.
    ///
    /// # Safety
    /// `info` and both records are null or readable until this returns.
    unsafe fn post(&self, thread: u32, info: *const EXCEPTION_POINTERS) -> Result<(), String> {
        {
            let mut saved = self.request.try_lock().map_err(|_| "dump request busy")?;
            saved.thread = thread;
            // SAFETY: the caller keeps the exception and records readable
            // during this copy. No borrowed data survives the lock release.
            if let Some(pair) = unsafe { info.as_ref() }
                && !pair.ExceptionRecord.is_null() && !pair.ContextRecord.is_null()
            {
                // SAFETY: both non-null records are valid by the contract above.
                unsafe {
                    saved.record = *pair.ExceptionRecord;
                    saved.context = *pair.ContextRecord;
                }
                saved.record.ExceptionRecord = std::ptr::null_mut();
                // The optional x64 XSTATE area follows CONTEXT and was not copied.
                #[cfg(target_arch = "x86_64")]
                { saved.context.ContextFlags &= !0x40; }
                saved.present = true;
            }
        }
        self.ask.set();
        Ok(())
    }

    /// The second half of [`Worker::dump_outcome`]: waits for the dump
    /// thread at most `wait_ms`. The dump thread and its helper may still be
    /// at work when this gives up; they hold nothing of the faulting
    /// thread's.
    fn collect(&self, wait_ms: u32) -> DumpOutcome {
        match self.done.wait(wait_ms) {
            Waited::Done => {}
            Waited::Expired => {
                return DumpOutcome::TimedOut(format!(
                    "the dump was not written within {} s (a lock the crash left held?); left to finish if it can",
                    wait_ms / 1000
                ));
            }
            // Not waited for, so not known to have ended either: as above.
            Waited::Failed(error) => {
                return DumpOutcome::TimedOut(format!(
                    "the wait for the dump failed: {}; left to finish if it can",
                    std::io::Error::from_raw_os_error(error as i32)
                ));
            }
        }
        match self.result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            Some(Ok((path, size))) => DumpOutcome::Written(path, size),
            Some(Err(why)) => DumpOutcome::Failed(why),
            None => DumpOutcome::Failed("the dump's thread gave no result".into()),
        }
    }

    /// Has the dump thread write the dump of exception `info` on thread
    /// `thread`, and waits for it at most `wait_ms`.
    ///
    /// # Safety
    /// `info` and both records are null or readable until this returns.
    #[cfg(test)]
    unsafe fn dump(&self, thread: u32, info: *const EXCEPTION_POINTERS, wait_ms: u32) -> Result<(PathBuf, u64), String> {
        // SAFETY: forwarded from the caller.
        unsafe { self.dump_outcome(thread, info, wait_ms) }.into_result()
    }
}

/// What [`Worker::dump_outcome`] ended in.
enum DumpOutcome {
    Written(PathBuf, u64),
    /// The wait ended while the worker was still running; keep the gate in
    /// progress so a second fault does not call it failed.
    TimedOut(String),
    Failed(String),
}

#[cfg(test)]
impl DumpOutcome {
    /// The file and its size, or why there is none (for either reason).
    fn into_result(self) -> Result<(PathBuf, u64), String> {
        match self {
            DumpOutcome::Written(path, size) => Ok((path, size)),
            DumpOutcome::TimedOut(why) | DumpOutcome::Failed(why) => Err(why),
        }
    }
}

/// Raises the stack this thread keeps for its own stack-overflow handling
/// to [`STACK_GUARANTEE`]. Best effort: without it the dump is still tried.
fn guarantee_stack() {
    let mut guarantee = STACK_GUARANTEE;
    // SAFETY: the calling thread's own guarantee, through a writable u32.
    if unsafe { SetThreadStackGuarantee(&mut guarantee) } == 0 {
        tracing::warn!(
            guarantee_kib = STACK_GUARANTEE >> 10,
            error = %std::io::Error::last_os_error(),
            "crash dump: the dump thread's stack guarantee could not be raised; a dump is still tried"
        );
    }
}

/// Commits [`PRECOMMIT_STACK`] bytes of the calling thread's stack below
/// the caller's frame. A thread's stack is committed a page at a time as it
/// grows, through its guard page; at the system's commit limit that growth
/// fails, and the thread dies of a stack overflow. Touched once while commit
/// is plentiful, the pages stay committed for the thread's life.
///
/// One frame of [`STACK_PAGE`] bytes a call, each touched before the next
/// call goes deeper, so no page is skipped past the guard page whatever the
/// compiler's stack probes do.
#[inline(never)]
fn precommit_stack() {
    touch_stack(PRECOMMIT_STACK / STACK_PAGE);
}

#[inline(never)]
fn touch_stack(pages: usize) {
    let mut page = [0u8; STACK_PAGE];
    std::hint::black_box(&mut page);
    if pages > 1 {
        touch_stack(pages - 1);
    }
    // Read after the call, so the frame is live across it and the call is
    // not made a jump.
    std::hint::black_box(&page);
}

/// Whether a dump was tried, and how it ended: once per process.
struct DumpGate(AtomicU8);

impl DumpGate {
    const IDLE: u8 = 0;
    const ATTEMPTING: u8 = 1;
    const WRITTEN: u8 = 2;
    const FAILED: u8 = 3;

    const fn new() -> DumpGate {
        DumpGate(AtomicU8::new(Self::IDLE))
    }

    /// Takes the one attempt, or says why there is none: one is under way
    /// (perhaps on a thread that faulted again), or one ended.
    fn try_begin(&self) -> Result<(), &'static str> {
        // AcqRel on success: pairs with the Release in `finish` and in
        // another taker's success; Acquire on failure, to read how the
        // other attempt ended.
        match self.0.compare_exchange(Self::IDLE, Self::ATTEMPTING, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Ok(()),
            Err(Self::ATTEMPTING) => Err("a dump attempt is already in progress (the dump thread may have failed)"),
            Err(Self::WRITTEN) => Err("one already written by this process"),
            Err(_) => Err("a previous dump attempt by this process failed"),
        }
    }

    /// Ends the attempt [`DumpGate::try_begin`] took: written if `ok`.
    fn finish(&self, ok: bool) {
        // Release: pairs with the Acquire of a later `try_begin`.
        self.0.store(if ok { Self::WRITTEN } else { Self::FAILED }, Ordering::Release);
    }
}

/// The dump thread, or why there is none.
static WORKER: OnceLock<Result<&'static Worker, String>> = OnceLock::new();

/// Makes the dump thread, parked, for dumps into `folder`, as
/// `LARP_CRASH_DUMP` says; call once, before title code runs.
pub(crate) fn prepare(folder: &Path) {
    WORKER.get_or_init(|| match Kind::from_env() {
        Kind::Off => Err("off (LARP_CRASH_DUMP=0)".into()),
        kind => Worker::start(folder.to_path_buf(), kind, Helper::choose()),
    });
}

/// Writes a dump for the exception `info` on the thread [`prepare`] made,
/// once per process (a second fault while dumping, or the title's filter
/// after ours, writes none). Returns the file and its size, or why there is
/// none.
///
/// # Safety
/// `info` is null or comes from the system, for an exception being
/// dispatched on this thread.
pub(crate) unsafe fn write(info: *const EXCEPTION_POINTERS) -> Result<(PathBuf, u64), String> {
    static GATE: DumpGate = DumpGate::new();
    let worker = match WORKER.get() {
        Some(Ok(worker)) => *worker,
        Some(Err(why)) => return Err(why.clone()),
        None => return Err("no crash log set up".into()),
    };
    GATE.try_begin()?;
    // The dump names the faulting thread: this one.
    // SAFETY: no arguments.
    let thread = unsafe { GetCurrentThreadId() };
    // SAFETY: forwarded from the caller; the exception is being dispatched
    // on this thread, and `dump_outcome` keeps only its own copy of it.
    match unsafe { worker.dump_outcome(thread, info, worker.kind.fault_wait_ms(worker.outside)) } {
        DumpOutcome::Written(path, size) => {
            GATE.finish(true);
            Ok((path, size))
        }
        DumpOutcome::TimedOut(why) => {
            // The dump thread (and its helper) is still at work; leave the
            // gate in ATTEMPTING so a second fault sees "in progress"
            // rather than "failed".
            Err(why)
        }
        DumpOutcome::Failed(why) => {
            GATE.finish(false);
            Err(why)
        }
    }
}

/// Seconds since 1970, for the dump's name.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The dump's name in `folder`, and its name while being written.
fn names(folder: &Path, now: u64, pid: u32) -> (PathBuf, PathBuf) {
    (
        folder.join(format!("{PREFIX}{now}-{pid}.dmp")),
        folder.join(format!("{PREFIX}{now}-{pid}.dmp{PART}")),
    )
}

/// Writes the dump of exception `info` on thread `thread` into `file`,
/// from inside this process, and names it a dump in `folder` if it is
/// whole and has something in it; else deletes it.
///
/// # Safety
/// See [`write`]; `info`, if not null, stays valid while this runs.
unsafe fn write_to(
    file: Reserved,
    folder: &Path,
    kind: Kind,
    thread: u32,
    info: *const EXCEPTION_POINTERS,
) -> Result<(PathBuf, u64), String> {
    // SAFETY: no arguments.
    let pid = unsafe { GetCurrentProcessId() };
    let exception = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: thread,
        ExceptionPointers: info.cast_mut(),
        ClientPointers: 0,
    };
    // SAFETY: our own process and an open file; the exception's pointers
    // are in this process (ClientPointers 0) and live while this runs.
    let ok = unsafe {
        MiniDumpWriteDump(
            GetCurrentProcess(),
            pid,
            file.handle(),
            kind.flags(),
            if info.is_null() { std::ptr::null() } else { &exception },
            std::ptr::null(),
            std::ptr::null(),
        )
    } != 0;
    if !ok {
        let error = std::io::Error::last_os_error();
        file.discard();
        return Err(write_error(&error));
    }
    match file.size() {
        Ok(size) if size > 0 => file.publish(size, folder),
        Ok(_) => {
            file.discard();
            Err("MiniDumpWriteDump wrote nothing".into())
        }
        Err(e) => Err(format!("the dump's file could not be looked at ({e}); kept as {}", file.part.display())),
    }
}

/// The failure of a `MiniDumpWriteDump` call, as [`write_to`] returns it. The
/// message is the system's, in its language, so the error's number is added
/// as `(win32=<code>)`: the tests' retry of a partial copy matches that, not
/// the words. It reaches the console and the crash log too (`larp: no memory
/// dump: ...`), where the number names the failure in any language.
fn write_error(error: &std::io::Error) -> String {
    let code = error.raw_os_error().unwrap_or_default();
    format!("MiniDumpWriteDump: {error} (win32={code})")
}

/// Deletes all but the newest `keep` of our dumps in `folder` (by name,
/// which starts with the time). Another process may still be writing a part.
fn prune(folder: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut dumps: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let stem = name.strip_prefix(PREFIX)?;
            let (time, pid) = stem.strip_suffix(".dmp")?.split_once('-')?;
            let time = time.parse::<u64>().ok()?;
            pid.parse::<u32>().ok()?;
            Some((time, e.path()))
        })
        .collect();
    dumps.sort();
    let excess = dumps.len().saturating_sub(keep);
    for (_, path) in dumps.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An owned handle is closed with its owner. In its own process: a
    /// test running beside it could be given the closed handle's value.
    #[test]
    fn owned_handle_closes_on_drop() {
        if ran_in_child() {
            return;
        }
        // SAFETY: plain call; a null handle is checked.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!handle.is_null());
        drop(Owned(handle));
        // SAFETY: a wait on a closed handle fails and touches nothing.
        assert_eq!(unsafe { WaitForSingleObject(handle, 0) }, windows_sys::Win32::Foundation::WAIT_FAILED);
    }

    /// This process's open handles.
    fn handles() -> u32 {
        let mut count = 0;
        // SAFETY: this process's pseudo handle and a local to write.
        unsafe { windows_sys::Win32::System::Threading::GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        count
    }

    /// Runs `round` once (what is opened once per process is opened then,
    /// and a thread it started ends soon after), then again, and says how
    /// many more handles are open after the second than after the first.
    fn handles_left_by(mut round: impl FnMut()) -> u32 {
        round();
        let mut before = u32::MAX;
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            before = before.min(handles());
        }
        round();
        let mut after = handles();
        for _ in 0..400 {
            if after <= before {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
            after = handles();
        }
        after.saturating_sub(before)
    }

    /// Another process running this test binary, idle for two minutes,
    /// whose output says where its exception's pointers are.
    fn idle(output: std::process::Stdio) -> std::process::Child {
        idle_with_marker(output, false)
    }

    fn idle_without_marker(output: std::process::Stdio) -> std::process::Child {
        idle_with_marker(output, true)
    }

    fn idle_with_marker(output: std::process::Stdio, suppress_marker: bool) -> std::process::Child {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "crash_dump::tests::idle_child", "--nocapture", "--test-threads=1"])
            .env("DUMP_IDLE_CHILD", "1")
            .stdout(output);
        if suppress_marker {
            command.env("DUMP_IDLE_CHILD_NO_MARKER", "1");
        }
        command.spawn().unwrap()
    }

    /// Reads the child's readiness line without allowing a broken child to hang the test suite.
    fn wait_for_idle_marker(
        child: &mut std::process::Child,
        timeout: std::time::Duration,
    ) -> Result<String, String> {
        use std::io::BufRead;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "idle child stdout was not piped".to_owned())?;
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            let mut stdout = std::io::BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match stdout.read_line(&mut line) {
                    Ok(0) => {
                        let _ = sender.send(Err("child closed stdout before reporting idle".to_owned()));
                        return;
                    }
                    Ok(_) => {
                        if let Some(at) = line.find("pointers ") {
                            let _ = sender.send(Ok(line[at..].to_owned()));
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Err(format!("failed reading child stdout: {error}")));
                        return;
                    }
                }
            }
        });

        let received = receiver.recv_timeout(timeout);
        if !matches!(&received, Ok(Ok(_))) {
            let _ = child.kill();
            let _ = child.wait();
        }
        let reader_result = reader.join();
        match received {
            Ok(Ok(line)) => {
                reader_result.map_err(|_| "idle stdout reader thread panicked".to_owned())?;
                Ok(line)
            }
            Ok(Err(error)) => {
                let _ = reader_result;
                Err(error)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let _ = reader_result;
                Err(format!("timed out after {timeout:?} waiting for child idle marker"))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let _ = reader_result;
                Err("idle stdout reader disconnected without a result".to_owned())
            }
        }
    }

    /// A handle on process `pid` with what the helper is handed.
    fn open(pid: u32) -> Owned {
        // SAFETY: plain call; a null handle is checked.
        let handle = unsafe { windows_sys::Win32::System::Threading::OpenProcess(HELPER_ACCESS, 0, pid) };
        assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
        Owned(handle)
    }

    /// A request for `process` and `file` as a parent would hand them.
    fn handed(pid: u32, thread: u32, pointers: usize, process: &Owned, file: &std::fs::File) -> Request {
        use std::os::windows::io::AsRawHandle;
        Request {
            kind: Kind::Small,
            pid,
            thread,
            pointers,
            process: process.0 as usize,
            file: file.as_raw_handle() as usize,
        }
    }

    /// A dump that fails once the deadline is armed (a file it may not
    /// write) leaves no handle open, ends nothing and changes no file.
    #[test]
    fn a_failed_dump_leaves_no_handle_open() {
        if ran_in_child() {
            return;
        }
        // Only once the other process is idle: dumped while it still starts,
        // it gains threads and modules between the two rounds, and what
        // MiniDumpWriteDump opens for them is counted as left open.
        let mut child = idle(std::process::Stdio::piped());
        let _idle_line = wait_for_idle_marker(&mut child, std::time::Duration::from_secs(30))
            .expect("the other process reports idle within 30 seconds");
        let dir = folder("failed");
        let earlier = dir.join("earlier.dmp");
        std::fs::write(&earlier, b"an earlier dump").unwrap();
        let process = open(child.id());
        // Read only: MiniDumpWriteDump fails at its first write.
        let file = std::fs::File::open(&earlier).unwrap();
        let request = handed(child.id(), 0, 0, &process, &file);
        let left = handles_left_by(|| {
            // SAFETY: a handle on that process with the handed access, an
            // open file, no pointers.
            let code = unsafe { write_dump(&request) };
            // Wine's MiniDumpWriteDump says it wrote a dump its writes could
            // not make; the handles are what this checks.
            if !larp_core::wine::on_wine() {
                assert_ne!(code, 0);
            }
        });
        assert!(child.try_wait().unwrap().is_none(), "the other process was ended");
        let _ = child.kill();
        let _ = child.wait();
        drop(file);
        assert_eq!(std::fs::read(&earlier).unwrap(), b"an earlier dump");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, 0, "{left} handles left open");
    }

    /// No thread for the deadline: no dump is started, and its handle is
    /// closed. In its own process, as `owned_handle_closes_on_drop`.
    #[test]
    fn a_deadline_that_cannot_start_closes_its_handle() {
        if ran_in_child() {
            return;
        }
        // SAFETY: plain call; a null handle is checked.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!handle.is_null());
        // A stack no thread can be given.
        let thread = std::thread::Builder::new().stack_size(usize::MAX / 2);
        assert!(arm_deadline(Owned(handle), 0, std::time::Duration::from_secs(60), thread).is_err());
        // SAFETY: a wait on a closed handle fails and touches nothing.
        assert_eq!(unsafe { WaitForSingleObject(handle, 0) }, windows_sys::Win32::Foundation::WAIT_FAILED);
    }

    // A lock around DbgHelp cannot stop other tests from unmapping memory
    // while MiniDumpWriteDump reads it (ERROR_PARTIAL_COPY). Give each real
    // dump its own process with only the selected test running.
    fn ran_in_child() -> bool {
        const CHILD: &str = "DUMP_TEST_CHILD";
        let thread = std::thread::current();
        let name = thread.name().expect("named test thread");
        if std::env::var(CHILD).as_deref() == Ok(name) {
            return false;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--test-threads=1"])
            .env(CHILD, name)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{name}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }

    #[test]
    fn the_gate_takes_one_attempt_and_says_how_the_last_ended() {
        let gate = DumpGate::new();
        assert_eq!(gate.try_begin(), Ok(()));
        // Under way: never said as written.
        let busy = gate.try_begin().unwrap_err();
        assert!(busy.contains("already in progress"), "{busy}");
        assert!(!busy.contains("written"), "{busy}");
        gate.finish(true);
        assert_eq!(gate.try_begin(), Err("one already written by this process"));
        // Asked again, still written: the state does not move.
        assert_eq!(gate.try_begin(), Err("one already written by this process"));
    }

    #[test]
    fn a_failed_attempt_is_never_said_as_written() {
        let gate = DumpGate::new();
        assert_eq!(gate.try_begin(), Ok(()));
        gate.finish(false);
        let why = gate.try_begin().unwrap_err();
        assert_eq!(why, "a previous dump attempt by this process failed");
        assert!(!why.contains("written"), "{why}");
    }

    /// Whether every page from `depth` bytes below `top` (a local's address
    /// in the caller's frame) up to `top` is committed.
    fn committed_below(top: usize, depth: usize) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
        let mut at = (top - depth) & !(STACK_PAGE - 1);
        while at < top {
            // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: reads the address space's bookkeeping, not `at`.
            if unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != MEM_COMMIT {
                return false;
            }
            at = info.BaseAddress as usize + info.RegionSize;
        }
        true
    }

    #[test]
    fn a_fresh_thread_has_its_stack_committed_after_precommit() {
        // 384 KiB: inside the 512 KiB touched, with room for the frames
        // between this one and the first page touched.
        const DEPTH: usize = 384 << 10;
        let committed = |precommit: bool| {
            std::thread::Builder::new()
                .stack_size(STACK)
                .spawn(move || {
                    if precommit {
                        precommit_stack();
                    }
                    let top = 0u8;
                    committed_below(std::hint::black_box(&raw const top) as usize, DEPTH)
                })
                .unwrap()
                .join()
                .unwrap()
        };
        // Precondition: on native Windows a fresh thread commits its stack as
        // it grows, so that far below is reserved only. Platforms that commit
        // the whole stack up front (such as Wine) cannot exercise precommit.
        if committed(false) {
            eprintln!("skipping precommit_stack control: host commits fresh thread stacks up front");
            return;
        }
        assert!(committed(true), "precommit_stack left the stack below uncommitted");
    }

    #[test]
    fn kinds() {
        assert_eq!(Kind::parse(None), Kind::Small);
        assert_eq!(Kind::parse(Some("small")), Kind::Small);
        assert_eq!(Kind::parse(Some(" FULL ")), Kind::Full);
        assert_eq!(Kind::parse(Some("0")), Kind::Off);
        assert_eq!(Kind::parse(Some("off")), Kind::Off);
        assert_eq!(Kind::parse(Some("what")), Kind::Small);
    }

    /// Each waits longer than the one it waits for; with no helper chosen
    /// the faulting thread waits as long as it did before there was one.
    #[test]
    fn wait_budgets() {
        for (kind, limit) in [(Kind::Small, 2 * 60 * 1000), (Kind::Full, 20 * 60 * 1000)] {
            assert_eq!(kind.wait_ms(), limit);
            assert_eq!(kind.fault_wait_ms(false), limit);
            // The helper, then the dump thread, then the faulting thread.
            let dump_thread = limit + HELPER_SLACK_MS;
            assert!(limit < dump_thread && dump_thread < kind.fault_wait_ms(true));
            assert_eq!(kind.fault_wait_ms(true), limit + 60 * 1000);
        }
        let helper = Helper::new(Path::new("larp.exe"), String::new());
        assert!(Worker::start(PathBuf::new(), Kind::Small, Some(helper)).unwrap().outside);
        assert!(!Worker::start(PathBuf::new(), Kind::Small, None).unwrap().outside);
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp-dump-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A small dump of this test process, with no exception: a real
    /// minidump file ("MDMP").
    #[test]
    fn writes_a_minidump() {
        if ran_in_child() {
            return;
        }
        let dir = folder("write");
        let file = Reserved::create(&dir, 1, std::process::id(), Some(&Private::new().unwrap())).unwrap();
        // SAFETY: no exception pointers.
        let (path, size) = unsafe { write_to(file, &dir, Kind::Small, GetCurrentThreadId(), std::ptr::null()) }.unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"MDMP");
        assert_eq!(size, bytes.len() as u64);
        assert_eq!(path.extension().unwrap(), "dmp");
        // Named whole: no part left.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// MiniDumpWriteDump reports the partial copy as an HRESULT
    /// (`HRESULT_FROM_WIN32(ERROR_PARTIAL_COPY)`, 0x8007012B), not the bare
    /// Win32 code, so both forms count.
    fn is_partial_copy_error(why: &str) -> bool {
        let code = windows_sys::Win32::Foundation::ERROR_PARTIAL_COPY;
        let hresult = (0x8007_0000 | (code & 0xffff)) as i32;
        why.contains(&format!("(win32={code})")) || why.contains(&format!("(win32={hresult})"))
    }

    /// Attempts at a dump of this live process before a partial copy fails the test.
    const DUMP_ATTEMPTS: usize = 5;

    /// Runs `attempt` until it succeeds, fails with anything but a partial
    /// copy, or has made [`DUMP_ATTEMPTS`]: the last result, and how many ran.
    fn retry_partial_copy<T>(mut attempt: impl FnMut() -> Result<T, String>) -> (Result<T, String>, usize) {
        let mut made = 0;
        loop {
            made += 1;
            match attempt() {
                Err(why) if is_partial_copy_error(&why) && made < DUMP_ATTEMPTS => {}
                last => return (last, made),
            }
        }
    }

    /// Retries only the transient Windows partial-copy failure from a live-process dump.
    fn dump_with_retries(worker: &Worker) -> (PathBuf, u64) {
        // SAFETY: no exception pointers.
        let (last, _) = retry_partial_copy(|| unsafe { worker.dump(GetCurrentThreadId(), std::ptr::null(), 60_000) });
        last.unwrap_or_else(|why| panic!("{why}"))
    }

    /// The failure [`write_to`] returns for `code`, as the dump worker passes it on.
    fn failed_with(code: i32) -> String {
        write_error(&std::io::Error::from_raw_os_error(code))
    }

    /// The partial copy in both forms: MiniDumpWriteDump really sets
    /// `HRESULT_FROM_WIN32(ERROR_PARTIAL_COPY)`, which the Win32 code alone misses.
    fn partial_copies() -> [i32; 2] {
        let code = windows_sys::Win32::Foundation::ERROR_PARTIAL_COPY;
        [code as i32, (0x8007_0000 | (code & 0xffff)) as i32]
    }

    #[test]
    fn a_partial_copy_is_retried_until_the_dump_succeeds() {
        for code in partial_copies() {
            let mut outcomes = vec![Err(failed_with(code)), Ok(7)].into_iter();
            let (last, made) = retry_partial_copy(|| outcomes.next().unwrap());
            assert_eq!((last, made), (Ok(7), 2), "code {code}");
        }
    }

    #[test]
    fn the_fifth_attempt_may_still_succeed() {
        for code in partial_copies() {
            let mut outcomes = vec![Err(failed_with(code)); 4].into_iter().chain([Ok(7)]);
            let (last, made) = retry_partial_copy(|| outcomes.next().unwrap());
            assert_eq!((last, made), (Ok(7), 5), "code {code}");
        }
    }

    #[test]
    fn any_other_failure_ends_the_dump_at_once() {
        let denied = failed_with(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32);
        let mut outcomes = vec![Err(denied.clone()), Ok(7)].into_iter();
        let (last, made) = retry_partial_copy(|| outcomes.next().unwrap());
        assert_eq!((last, made), (Err(denied), 1));
    }

    #[test]
    fn a_partial_copy_that_lasts_fails_after_the_last_attempt() {
        for code in partial_copies() {
            let mut made = 0;
            let (last, counted) = retry_partial_copy(|| -> Result<(), String> {
                made += 1;
                Err(failed_with(code))
            });
            // The number itself, not DUMP_ATTEMPTS: a lowered limit must fail here.
            assert_eq!((made, counted), (5, 5), "code {code}");
            assert_eq!(last, Err(failed_with(code)));
        }
    }

    #[test]
    fn partial_copy_retry_matches_error_code_not_message() {
        // The words are the system's, in its language; only the number counts.
        assert!(!is_partial_copy_error("MiniDumpWriteDump: Only part of a ReadProcessMemory operation"));
        // HRESULT_FROM_WIN32(ERROR_PARTIAL_COPY), written out rather than derived.
        assert!(is_partial_copy_error("MiniDumpWriteDump: localized words (win32=-2147024597)"));
        assert_eq!(0x8007_012B_u32 as i32, -2_147_024_597);
    }

    /// On the parked thread, naming this one, as often as asked.
    #[test]
    fn writes_on_its_own_thread() {
        if ran_in_child() {
            return;
        }
        let dir = folder("thread");
        let worker = Worker::start(dir.clone(), Kind::Small, None).unwrap();
        for _ in 0..2 {
            let (path, _) = dump_with_retries(&worker);
            assert_eq!(&std::fs::read(&path).unwrap()[..4], b"MDMP");
            std::fs::remove_file(path).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delayed_worker_owns_exception_after_timeout() {
        let worker = Worker::new(Kind::Small).unwrap();
        {
            let mut nested = EXCEPTION_RECORD::default();
            let mut record = EXCEPTION_RECORD {
                ExceptionCode: -42,
                ExceptionRecord: &mut nested,
                ..Default::default()
            };
            let mut context = CONTEXT { Rip: 123, ContextFlags: 0x100041, ..Default::default() };
            let info = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context };
            // SAFETY: the pair and both records are live until dump returns.
            assert!(unsafe { worker.dump(7, &info, 0) }.unwrap_err().contains("not written within"));
        }
        // Start the reader only after all of the filter's locals are gone.
        std::thread::spawn(move || {
            assert_eq!(worker.ask.wait(0), Waited::Done);
            let saved = worker.take_request();
            assert!(saved.present);
            assert_eq!(saved.thread, 7);
            assert_eq!(saved.record.ExceptionCode, -42);
            assert!(saved.record.ExceptionRecord.is_null());
            assert_eq!(saved.context.Rip, 123);
            assert_eq!(saved.context.ContextFlags, 0x100001);
        }).join().unwrap();
    }

    /// What a helper given `pointers` reads in this process, the way it
    /// reads it (from outside): the exception's code and where it was.
    fn read_as_helper(pointers: usize) -> (u32, u64) {
        // SAFETY: this process may read its own memory; `pointers` is a
        // `Handed`'s, which is never freed.
        unsafe {
            let code = exception_code(GetCurrentProcess(), pointers).expect("readable pointers");
            let pair = &*(pointers as *const EXCEPTION_POINTERS);
            (code, (*pair.ContextRecord).Rip)
        }
    }

    /// Posts an exception with `code` at `rip` as a filter would, from
    /// records of its own that are written over and gone when this returns.
    /// Returns where its pointers were.
    fn post_and_leave(worker: &Worker, code: u32, rip: u64) -> usize {
        let mut record = EXCEPTION_RECORD { ExceptionCode: code as i32, ..Default::default() };
        let mut context = CONTEXT { Rip: rip, ..Default::default() };
        let info = EXCEPTION_POINTERS { ExceptionRecord: &mut record, ContextRecord: &mut context };
        // SAFETY: the pair and both records are live until post returns.
        unsafe { worker.post(7, &info) }.unwrap();
        record.ExceptionCode = 0x0bad_0bad;
        context.Rip = 0x0bad_0bad;
        std::hint::black_box((&record, &context));
        &raw const info as usize
    }

    /// The faulting thread's wait ended before the dump thread took the
    /// request (it woke late): what the helper is then pointed at is still
    /// the exception, not the filter's stack.
    #[test]
    fn helper_input_survives_a_late_dequeue() {
        let worker = Worker::new(Kind::Small).unwrap();
        let filters = post_and_leave(&worker, 0xC000_0005, 123);
        assert!(worker.collect(0).into_result().unwrap_err().contains("not written within"));
        // Only now does the dump thread take the request.
        assert_eq!(worker.ask.wait(0), Waited::Done);
        let pointers = worker.take_request().hand_over();
        assert_ne!(pointers, filters);
        assert_eq!(read_as_helper(pointers), (0xC000_0005, 123));
    }

    /// The faulting thread's wait ended while the helper was at work, and
    /// the dump thread was asked again meanwhile: the first helper's input
    /// is as it was given.
    #[test]
    fn helper_input_survives_a_timeout_during_work() {
        let worker = Worker::new(Kind::Small).unwrap();
        let filters = post_and_leave(&worker, 0xC000_0005, 123);
        assert_eq!(worker.ask.wait(0), Waited::Done);
        let first = worker.take_request().hand_over();
        // The helper is at work on `first` when the wait ends.
        assert!(worker.collect(0).into_result().unwrap_err().contains("not written within"));
        post_and_leave(&worker, 0x8000_0003, 456);
        assert_eq!(worker.ask.wait(0), Waited::Done);
        let second = worker.take_request().hand_over();
        assert!(first != filters && first != second);
        assert_eq!(read_as_helper(first), (0xC000_0005, 123));
        assert_eq!(read_as_helper(second), (0x8000_0003, 456));
    }

    /// No exception, nothing to point a helper at.
    #[test]
    fn no_exception_hands_over_nothing() {
        assert_eq!(Snapshot::default().hand_over(), 0);
    }

    /// A dump not done in time: the faulting thread goes on, and the dump
    /// thread still finishes and names its file.
    #[test]
    fn waits_a_bounded_time() {
        if ran_in_child() {
            return;
        }
        let dir = folder("bounded");
        let worker = Worker::start(dir.clone(), Kind::Small, None).unwrap();
        // The worker must publish its result before signaling done.
        let gate = worker.result.lock().unwrap();
        // SAFETY: no exception pointers.
        let waited = unsafe { worker.dump(GetCurrentThreadId(), std::ptr::null(), 0) };
        assert!(waited.unwrap_err().contains("not written within 0 s"));
        drop(gate);
        assert_eq!(worker.done.wait(60_000), Waited::Done);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.len() == 1 && names[0].ends_with(".dmp"), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_preserves_live_writer_part() {
        const PARENT: &str = "DUMP_TEST_PARENT_PID";
        if let Ok(pid) = std::env::var(PARENT) {
            let pid = pid.parse::<u32>().unwrap();
            prune(&std::env::temp_dir().join(format!("larp-dump-test-active-{pid}")), 0);
            return;
        }

        let dir = folder("active");
        let pid = std::process::id();
        let part = dir.join(format!("{PREFIX}10-{pid}.dmp{PART}"));
        let writer = std::fs::File::create(&part).unwrap();
        let old = dir.join(format!("{PREFIX}5-{pid}.dmp"));
        std::fs::write(&old, b"x").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_dump::tests::prune_preserves_live_writer_part"])
            .env(PARENT, pid.to_string())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!old.exists(), "child did not prune the completed dump");
        drop(writer);
        std::fs::rename(part, dir.join(format!("{PREFIX}10-{pid}.dmp"))).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_the_newest() {
        let dir = folder("prune");
        for t in [10, 30, 20, 40] {
            std::fs::write(dir.join(format!("{PREFIX}{t}-1.dmp")), b"x").unwrap();
        }
        std::fs::write(dir.join("other.dmp"), b"x").unwrap();
        std::fs::write(dir.join("crash-notes.part"), b"x").unwrap();
        prune(&dir, 2);
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["crash-30-1.dmp", "crash-40-1.dmp", "crash-notes.part", "other.dmp"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The helper's command line, word by word, and its words read back.
    #[test]
    fn command_line_round_trip() {
        let mut lead = String::new();
        quote(r"C:\Games\My Larp\larp.exe", &mut lead);
        let line = command_line(&lead, Kind::Full, 4892, 18284, 0x6c_5e8f_e0a0, 0x2a4, 0x2b0);
        assert_eq!(
            line,
            r#""C:\Games\My Larp\larp.exe" crash-dump kind=full pid=4892 thread=18284 pointers=0x6c5e8fe0a0 process=0x2a4 file=0x2b0"#
        );
        // After the quoted program (two words here) and the subcommand.
        let words: Vec<OsString> = line.split(' ').skip(3).map(OsString::from).collect();
        assert_eq!(
            parse_request(&words),
            Ok(Request { kind: Kind::Full, pid: 4892, thread: 18284, pointers: 0x6c_5e8f_e0a0, process: 0x2a4, file: 0x2b0 })
        );
        let words: Vec<OsString> =
            ["kind=small", "pid=1", "thread=2", "pointers=0x0", "process=0x8", "file=0xc"].map(OsString::from).into();
        assert_eq!(parse_request(&words).unwrap().pointers, 0);
    }

    #[test]
    fn quoting_follows_the_runtime_rules() {
        let q = |arg: &str| {
            let mut out = String::new();
            quote(arg, &mut out);
            out
        };
        assert_eq!(q(r"C:\larp\larp.exe"), r"C:\larp\larp.exe");
        assert_eq!(q("a b"), r#""a b""#);
        assert_eq!(q(""), r#""""#);
        // Backslashes before the closing quote, or a quote, are doubled.
        assert_eq!(q(r"C:\my dir\"), r#""C:\my dir\\""#);
        assert_eq!(q(r#"a\"b"#), r#""a\\\"b""#);
    }

    #[test]
    fn requests_that_are_not_whole_are_refused() {
        let parse = |words: &[&str]| parse_request(&words.iter().map(OsString::from).collect::<Vec<_>>());
        let good = ["kind=small", "pid=1", "thread=2", "pointers=0x10", "process=0x8", "file=0xc"];
        assert!(parse(&good).is_ok());
        for at in 0..good.len() {
            let mut fewer = good.to_vec();
            fewer.remove(at);
            assert!(parse(&fewer).is_err(), "{fewer:?}");
        }
        let wrong = [
            "kind=off", "pid=x", "thread=-1", "pointers=10", "pointers=0xzz", "process=8", "file=0x", "out=c.dmp.part",
            "what=1", "pid",
        ];
        for wrong in wrong {
            let mut words = good.to_vec();
            words.push(wrong);
            assert!(parse(&words).is_err(), "{wrong}");
        }
        // Each word once: a second one, even the same, is refused.
        for twice in good {
            let mut words = good.to_vec();
            words.push(twice);
            assert_eq!(parse(&words), Err(format!("{twice:?}: given twice")));
        }
    }

    /// A part becomes a dump only when the helper ended saying it is whole.
    #[test]
    fn named_a_dump_only_when_whole() {
        let none = || -> std::io::Result<u64> { Err(std::io::ErrorKind::NotFound.into()) };
        assert_eq!(settle(Ended::Exit(0), Ok(250 << 20), 150), Settle::Rename(250 << 20));
        assert_eq!(settle(Ended::Exit(0), Ok(0), 150), Settle::Remove("the dump's helper ended without a file".into()));
        assert_eq!(settle(Ended::Exit(0), none(), 150), Settle::Remove("the dump's helper ended without a file".into()));
        let Settle::Remove(why) = settle(Ended::Exit(0x8007_0005), Ok(4096), 150) else { panic!() };
        assert!(why.starts_with("the dump's helper failed") && why.ends_with("(0x80070005)"), "{why}");
        let Settle::Leave(why) = settle(Ended::Running, Ok(4096), 150) else { panic!() };
        assert!(why.contains("not written within 150 s"), "{why}");
        assert_eq!(settle(Ended::Running, none(), 150), Settle::Leave(why));
    }

    /// The helper said the dump is whole and the file could not be looked
    /// at just then (not: is not there). It is kept, and the reason given
    /// is the error, not a missing or empty file.
    #[test]
    fn a_part_that_could_not_be_looked_at_is_kept() {
        // A sharing violation, as a scanner holding the file gives.
        let busy = || -> std::io::Result<u64> { Err(std::io::Error::from_raw_os_error(32)) };
        let Settle::Keep(why) = settle(Ended::Exit(0), busy(), 150) else { panic!() };
        assert!(why.contains("could not be looked at") && why.contains("os error 32"), "{why}");
        assert!(!why.contains("without a file"), "{why}");
        // A helper that failed left no dump, whatever the lookup says.
        assert!(matches!(settle(Ended::Exit(5), busy(), 150), Settle::Remove(_)));

        // On disk: the part stays, and the log line says where it is.
        let dir = folder("kept");
        let (path, part) = names(&dir, 1, 2);
        let mut file = Reserved::create(&dir, 1, 2, None).unwrap();
        std::io::Write::write_all(&mut file.file, b"MDMP").unwrap();
        let why = apply(settle(Ended::Exit(0), busy(), 150), file, &dir).unwrap_err();
        assert!(part.exists() && !path.exists());
        assert!(why.ends_with(&format!("kept as {}", part.display())), "{why}");
        std::fs::remove_file(&part).unwrap();
        // An empty one is deleted, as before, and a whole one named.
        let file = Reserved::create(&dir, 1, 2, None).unwrap();
        let why = apply(settle(Ended::Exit(0), file.size(), 150), file, &dir).unwrap_err();
        assert!(!part.exists() && why.contains("without a file"), "{why}");
        let mut file = Reserved::create(&dir, 1, 2, None).unwrap();
        std::io::Write::write_all(&mut file.file, b"MDMP").unwrap();
        assert_eq!(apply(settle(Ended::Exit(0), file.size(), 150), file, &dir), Ok((path.clone(), 4)));
        assert!(!part.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"MDMP");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Something already at the part's name, a dump of an earlier run or a
    /// link, is never written, emptied, followed or deleted: the attempt
    /// has no file. Nor is a part made in a folder that is not there.
    #[test]
    fn the_part_is_only_ever_a_new_file() {
        use windows_sys::Win32::Foundation::{ERROR_FILE_EXISTS, ERROR_PATH_NOT_FOUND};
        let dir = folder("taken");
        let (_, part) = names(&dir, 1, 2);
        std::fs::write(&part, b"an earlier dump").unwrap();
        let why = Reserved::create(&dir, 1, 2, None).err().expect("made over a file");
        assert!(why.contains(&format!("os error {ERROR_FILE_EXISTS}")), "{why}");
        assert_eq!(std::fs::read(&part).unwrap(), b"an earlier dump");
        std::fs::remove_file(&part).unwrap();

        // A link to a file elsewhere (when this account may make links).
        let target = dir.join("target");
        std::fs::write(&target, b"not a dump").unwrap();
        if std::os::windows::fs::symlink_file(&target, &part).is_ok() {
            let why = Reserved::create(&dir, 1, 2, None).err().expect("made through a link");
            assert!(why.contains(&format!("os error {ERROR_FILE_EXISTS}")), "{why}");
            assert_eq!(std::fs::read(&target).unwrap(), b"not a dump");
            // The link is still there.
            assert!(std::fs::symlink_metadata(&part).is_ok());
            std::fs::remove_file(&part).unwrap();
            // Nor one whose target is not there: it would be made.
            std::fs::remove_file(&target).unwrap();
            std::os::windows::fs::symlink_file(&target, &part).unwrap();
            assert!(Reserved::create(&dir, 1, 2, None).is_err());
            assert!(!target.exists());
        } else {
            eprintln!("skipping the links: this account may not make them");
        }

        let why = Reserved::create(&dir.join("gone"), 1, 2, None).err().expect("made in no folder");
        assert!(why.contains(&format!("os error {ERROR_PATH_NOT_FOUND}")), "{why}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A whole dump is never named in place of a `.dmp` already there:
    /// that stays as it was, and the new one is kept as its part. A failed
    /// one deletes the file it made, and only it.
    #[test]
    fn only_the_file_made_is_named_or_deleted() {
        let dir = folder("named");
        let (path, part) = names(&dir, 1, 2);
        std::fs::write(&path, b"an earlier dump").unwrap();
        let mut file = Reserved::create(&dir, 1, 2, Some(&Private::new().unwrap())).unwrap();
        std::io::Write::write_all(&mut file.file, b"MDMP").unwrap();
        let why = apply(settle(Ended::Exit(0), file.size(), 150), file, &dir).unwrap_err();
        assert!(why.ends_with(&format!("kept as {}", part.display())), "{why}");
        assert_eq!(std::fs::read(&path).unwrap(), b"an earlier dump");
        // Made readable by this user.
        assert_eq!(std::fs::read(&part).unwrap(), b"MDMP");
        std::fs::remove_file(&part).unwrap();

        // The helper failed: its file goes, the earlier dump stays.
        let mut file = Reserved::create(&dir, 1, 2, None).unwrap();
        std::io::Write::write_all(&mut file.file, b"MD").unwrap();
        assert!(apply(settle(Ended::Exit(5), file.size(), 150), file, &dir).is_err());
        assert!(!part.exists());
        // Still running: left as it is, for the helper to finish.
        let file = Reserved::create(&dir, 1, 2, None).unwrap();
        assert!(apply(settle(Ended::Running, file.size(), 150), file, &dir).is_err());
        assert!(part.exists());
        std::fs::remove_file(&part).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"an earlier dump");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wait that failed is not one whose time ran out, whoever waits:
    /// the read of `WaitForSingleObject`, the dump thread on its helper,
    /// the faulting thread on the dump thread.
    #[test]
    fn a_failed_wait_is_not_a_timeout() {
        use windows_sys::Win32::Foundation::{ERROR_INVALID_HANDLE, WAIT_FAILED};
        assert_eq!(waited(WAIT_OBJECT_0, ERROR_INVALID_HANDLE), Waited::Done);
        assert_eq!(waited(WAIT_TIMEOUT, ERROR_INVALID_HANDLE), Waited::Expired);
        assert_eq!(waited(WAIT_FAILED, ERROR_INVALID_HANDLE), Waited::Failed(ERROR_INVALID_HANDLE));
        // A real one: no handle at all, however long the wait may be.
        let broken = Event(std::ptr::null_mut());
        assert_eq!(broken.wait(150_000), Waited::Failed(ERROR_INVALID_HANDLE));

        // The dump thread: the helper's exit code is read only once it
        // ended, and neither failure is "not written within 150 s".
        let unread = || -> Result<u32, u32> { panic!("the exit code of a helper not known to have ended") };
        assert_eq!(Ended::of(Waited::Expired, unread), Ended::Running);
        assert_eq!(Ended::of(Waited::Failed(ERROR_INVALID_HANDLE), unread), Ended::Unknown(ERROR_INVALID_HANDLE));
        assert_eq!(Ended::of(Waited::Done, || Ok(0)), Ended::Exit(0));
        assert_eq!(Ended::of(Waited::Done, || Err(ERROR_ACCESS_DENIED)), Ended::Unknown(ERROR_ACCESS_DENIED));
        for size in [Ok(250 << 20), Ok(0), Err(std::io::Error::from(std::io::ErrorKind::NotFound))] {
            let Settle::Leave(why) = settle(Ended::Unknown(ERROR_INVALID_HANDLE), size, 150) else { panic!() };
            assert!(why.contains("could not be waited for") && !why.contains("150 s"), "{why}");
        }

        // The faulting thread.
        let worker = Worker { done: broken, ..Worker::new(Kind::Small).unwrap() };
        let why = worker.collect(180_000).into_result().unwrap_err();
        assert!(why.contains("the wait for the dump failed") && !why.contains("180 s"), "{why}");
    }

    /// The helper's deadline has passed only when its wait ran its whole
    /// time, and its exit code says whether it could end the crashed
    /// process.
    #[test]
    fn deadline_passes_only_by_time() {
        use std::time::Duration;
        let (written, dump) = std::sync::mpsc::channel::<()>();
        // Still writing when the time is up.
        assert!(expired(dump.recv_timeout(Duration::ZERO)));
        // The dump ended, said or (the writer gone) not: never an expiry,
        // however long the limit.
        written.send(()).unwrap();
        assert!(!expired(dump.recv_timeout(Duration::from_secs(20 * 60))));
        drop(written);
        assert!(!expired(dump.recv_timeout(Duration::from_secs(20 * 60))));

        assert_eq!(expiry_code(Ok(())), ERROR_TIMEOUT);
        assert_eq!(expiry_code(Err(ERROR_ACCESS_DENIED)), ERROR_ACCESS_DENIED);
        assert_eq!(expiry_code(Err(0)), 1);
    }

    /// The thread and code of a minidump's exception stream.
    fn exception_in(bytes: &[u8]) -> Option<(u32, u32)> {
        let at = |i: usize| bytes.get(i..i + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        let (streams, directory) = (at(8)? as usize, at(12)? as usize);
        (0..streams).find_map(|i| {
            let entry = directory + i * 12;
            // ExceptionStream: ThreadId, alignment, then the record's code.
            (at(entry)? == 6).then(|| at(entry + 8)).flatten().and_then(|rva| Some((at(rva as usize)?, at(rva as usize + 8)?)))
        })
    }

    /// An exception made on this thread's stack, as the system gives one
    /// to a filter: a breakpoint at this point.
    struct Made {
        record: EXCEPTION_RECORD,
        context: crate::crash::Aligned16,
    }

    impl Made {
        fn new() -> Box<Made> {
            let mut made = Box::new(Made {
                record: EXCEPTION_RECORD { ExceptionCode: 0x8000_0003_u32 as i32, ..Default::default() },
                context: crate::crash::Aligned16(CONTEXT::default()),
            });
            // SAFETY: an aligned context of our own.
            unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureContext(&mut made.context.0) };
            made.record.ExceptionAddress = made.context.0.Rip as *mut _;
            made
        }

        fn pointers(&mut self) -> EXCEPTION_POINTERS {
            EXCEPTION_POINTERS { ExceptionRecord: &mut self.record, ContextRecord: &mut self.context.0 }
        }
    }

    /// For [`writes_a_dump_from_outside`]: a process to dump, with an
    /// exception whose pointers it says on its output.
    #[test]
    fn idle_child() {
        if std::env::var_os("DUMP_IDLE_CHILD").is_none() {
            return;
        }
        if std::env::var_os("DUMP_IDLE_CHILD_NO_MARKER").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(120));
            return;
        }
        let mut made = Made::new();
        let info = made.pointers();
        // SAFETY: no arguments.
        println!("pointers {:#x} thread {}", &raw const info as usize, unsafe { GetCurrentThreadId() });
        std::io::Write::flush(&mut std::io::stdout()).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(120));
        std::hint::black_box(&info);
    }

    #[test]
    fn idle_marker_wait_is_bounded() {
        let mut child = idle_without_marker(std::process::Stdio::piped());
        let started = std::time::Instant::now();
        let error = wait_for_idle_marker(&mut child, std::time::Duration::from_millis(100))
            .expect_err("a child that never reports idle must time out");
        assert!(error.contains("timed out"), "{error}");
        assert!(child.try_wait().unwrap().is_some(), "timed-out child was not killed");
        // Far less than the 120 s the child sleeps, and enough for a busy machine.
        assert!(started.elapsed() < std::time::Duration::from_secs(60));
    }

    /// The helper's work once its request passed [`check`], from this
    /// process on another: a dump with the other's exception, read through
    /// its pointers there, into the file it was handed.
    #[test]
    fn writes_a_dump_from_outside() {
        let mut child = idle(std::process::Stdio::piped());
        let said = wait_for_idle_marker(&mut child, std::time::Duration::from_secs(30))
            .expect("the child reports its pointers within 30 seconds");

        let words: Vec<&str> = said.split_whitespace().collect();
        let pointers = usize::from_str_radix(words[1].trim_start_matches("0x"), 16).unwrap();
        let thread: u32 = words[3].parse().unwrap();
        let dir = folder("outside");
        let mut file = Reserved::create(&dir, 1, child.id(), None).unwrap();
        let process = open(child.id());
        let request = handed(child.id(), thread, pointers, &process, &file.file);
        // Were this process its child, it would serve it.
        // SAFETY: only asks what the handles are.
        assert_eq!(unsafe { check(&request, Some(child.id())) }, Ok(()));
        // SAFETY: a handle on the child with the handed access, a file
        // open for writing, and the child's own pointers, live while it
        // sleeps.
        let code = unsafe { write_dump(&request) };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(code, 0);
        let mut bytes = Vec::new();
        std::io::Seek::rewind(&mut file.file).unwrap();
        std::io::Read::read_to_end(&mut file.file, &mut bytes).unwrap();
        assert_eq!(&bytes[..4], b"MDMP");
        assert_eq!(exception_in(&bytes), Some((thread, 0x8000_0003)));
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A process that did not start this one is refused, even another
    /// instance of this same program handed over with all the access a
    /// parent gives, and so are this process, another program's and a
    /// handle on another process than the one named: nothing is read,
    /// written or ended. Only a file on a disk is written.
    #[test]
    fn serves_only_the_process_that_started_it() {
        let mut same = idle(std::process::Stdio::null());
        let mut other = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let dir = folder("refused");
        let (_, part) = names(&dir, 1, same.id());
        std::fs::write(&part, b"an earlier dump").unwrap();
        // Open for writing, as a handed one is: what is refused is not
        // that it cannot be written.
        let file = std::fs::OpenOptions::new().write(true).open(&part).unwrap();
        let ours = parent().expect("this process's parent");
        let (same_h, other_h) = (open(same.id()), open(other.id()));
        // SAFETY: no arguments.
        let us = open(unsafe { GetCurrentProcessId() });
        for (pid, process) in [
            // Another instance of this program, not the parent.
            (same.id(), &same_h),
            // Named as the parent, but the handle is on another process.
            (ours, &same_h),
            // Another program's.
            (other.id(), &other_h),
            // This one.
            (std::process::id(), &us),
        ] {
            let request = handed(pid, 0, 0, process, &file);
            // SAFETY: no pointers.
            assert_eq!(unsafe { dump_process(&request) }, ERROR_ACCESS_DENIED, "{pid}");
        }
        // Not this program's, even as the parent: refused.
        // SAFETY: only asks what the handles are.
        assert_eq!(unsafe { check(&handed(other.id(), 0, 0, &other_h, &file), Some(other.id())) }, Err(ERROR_ACCESS_DENIED));
        // The parent's, but a handle that is not on a disk file: refused.
        // SAFETY: as above.
        let event = Owned(unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) });
        let request = Request { file: event.0 as usize, ..handed(same.id(), 0, 0, &same_h, &file) };
        // SAFETY: as above.
        assert_eq!(unsafe { check(&request, Some(same.id())) }, Err(ERROR_INVALID_HANDLE));
        // Handles of no process at all, as typed by hand.
        let typed = Request { process: 0x1234, file: 0x1238, ..handed(ours, 0, 0, &same_h, &file) };
        // SAFETY: as above.
        assert_eq!(unsafe { check(&typed, Some(ours)) }, Err(ERROR_ACCESS_DENIED));
        assert!(same.try_wait().unwrap().is_none(), "the other instance was ended");
        assert!(other.try_wait().unwrap().is_none(), "the other program was ended");
        for child in [&mut same, &mut other] {
            let _ = child.kill();
            let _ = child.wait();
        }
        drop(file);
        assert_eq!(std::fs::read(&part).unwrap(), b"an earlier dump");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(same_program(Some(Path::new(r"C:\Larp\BIN\larp.exe")), Some(Path::new(r"c:\larp\bin\LARP.EXE"))));
        assert!(!same_program(Some(Path::new(r"C:\Windows\System32\PING.EXE")), Some(Path::new(r"C:\Larp\larp.exe"))));
        assert!(!same_program(None, Some(Path::new(r"C:\Larp\larp.exe"))));
    }

    /// For [`writes_through_the_helper`]: this test binary as the helper,
    /// given the words after the subcommand (other tests' runs pass none).
    #[test]
    fn as_helper() {
        let words: Vec<OsString> = std::env::args_os().collect();
        if let Some(at) = words.iter().position(|w| w == SUBCOMMAND) {
            std::process::exit(crash_dump_helper(&words[at + 1..]));
        }
    }

    /// The whole way: the parked thread makes the file and starts the
    /// helper (this test binary), handing it the file and this process;
    /// the helper dumps this process from outside, exception and all, and
    /// the part is named a dump. In a folder whose path has spaces, twice,
    /// with no handle left open by the second.
    #[test]
    fn writes_through_the_helper() {
        if ran_in_child() {
            return;
        }
        let dir = folder("helper with spaces");
        let exe = std::env::current_exe().unwrap();
        let mut lead = String::new();
        quote(exe.to_str().unwrap(), &mut lead);
        lead.push_str(" --exact crash_dump::tests::as_helper --test-threads=1");
        let worker = Worker::start(dir.clone(), Kind::Small, Some(Helper::new(&exe, lead))).unwrap();
        let left = handles_left_by(|| {
            let mut made = Made::new();
            let info = made.pointers();
            // SAFETY: the pointers and both records live until `dump` returns.
            let (path, size) = unsafe { worker.dump(GetCurrentThreadId(), &info, 60_000) }.unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(&bytes[..4], b"MDMP");
            assert_eq!(size, bytes.len() as u64);
            // SAFETY: no arguments.
            assert_eq!(exception_in(&bytes), Some((unsafe { GetCurrentThreadId() }, 0x8000_0003)));
            // Named whole: no part left.
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            std::fs::remove_file(path).unwrap();
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(left, 0, "{left} handles left open");
    }
}
