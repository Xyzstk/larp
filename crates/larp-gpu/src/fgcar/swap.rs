//! Swaps AMD's frame-interpolation passes for ours (`patches/fsr3-*.patch`,
//! compiled by `build.rs` from `ffx/`) while a context is made
//! ([`creating`]), by a hook on the host device's `CreateComputePipelineState`
//! that is there from the device's making on, in a method table of its own
//! ([`watch`]): no other device's table or calls are touched.
//! AMD's passes are found by their DXBC checksums in the shipped
//! `amd_fidelityfx_framegeneration_dx12.dll` 4.0.2.4555 (FidelityFX SDK
//! v2.4.0). Ours keep AMD's root signatures.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::sync::atomic::{AtomicPtr, AtomicUsize};

use windows::Win32::Foundation::E_UNEXPECTED;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_SHADER_BYTECODE, ID3D12Device, ID3D12Device_Vtbl,
};
use windows::core::{GUID, HRESULT, Interface};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
    PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};

/// The disocclusion pass's permutations; only the depth direction matters.
const DISOCCLUSION: [u128; 8] = [
    0x65ea28952e20124c42d0b201d611f697,
    0x69066bbea278225532180a1ba949bc87,
    0x5083f9e65fa2b31cbfd747e42eac194a,
    0x965cde2b6e2c1a2c8ed242273a8d0c3e,
    0x6c946cbe30564cf4b25f560b8d1b24ff,
    0xaacc252bfd9144d0c612990c36bc794b,
    0xb6f7960897972fe0b433c3bade10d412,
    0x40500befd1463504f09f589f7c3f93de,
];

/// The interpolation pass's permutations; none changes what it does.
const INTERPOLATION: [u128; 4] = [
    0x42087d2125b40d15faf70440a3b81524,
    0xb95690a05f2a575a6b8dc591b5f24ee4,
    0x857e089c7bff8ca919a3ef6d20f5458c,
    0x28d8b64d8cde6d69353fda45537b1c44,
];

static DISOCCLUSION_STANDARD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/disocclusion.dxil"));
static DISOCCLUSION_INVERTED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/disocclusion-inverted.dxil"));
static INTERPOLATION_EDGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/interpolation.dxil"));
static INTERPOLATION_PLAIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/interpolation-no-edge.dxil"));

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) car: bool,
    pub(crate) edge: bool,
}

impl Wanted {
    pub(crate) fn any(self) -> bool {
        self.car || self.edge
    }
}

/// Which of AMD's passes were swapped for ours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Passes {
    pub(crate) disocclusion: bool,
    pub(crate) interpolation: bool,
}

type CreateCompute = unsafe extern "system" fn(
    *mut c_void,
    *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
    *const GUID,
    *mut *mut c_void,
) -> HRESULT;

/// The host device's own method table, and the method that the entry for
/// `CreateComputePipelineState` names in the one it had before.
struct Watched {
    table: usize,
    create: CreateCompute,
}

/// Set by [`watch`], before the device names the table.
static WATCHED: OnceLock<Watched> = OnceLock::new();

thread_local! {
    /// While a context is made on this thread: depth inverted, wanted, swapped so far.
    static MAKING: Cell<Option<(bool, Wanted, Passes)>> = const { Cell::new(None) };
}

/// The checksum of a DXBC container: its bytes 4 to 20.
fn checksum(code: &[u8]) -> Option<u128> {
    let header = code.get(..20)?;
    (header[..4] == *b"DXBC").then(|| u128::from_be_bytes(header[4..20].try_into().unwrap()))
}

/// The method table of `device`.
fn table_of(device: &ID3D12Device) -> *mut ID3D12Device_Vtbl {
    // SAFETY: an interface pointer points at its method table's address.
    unsafe { *(device.as_raw() as *const *mut ID3D12Device_Vtbl) }
}

/// The most words copied of a method table. The device is also used through newer interfaces
/// (`ID3D12Device5` and later), whose methods follow [`ID3D12Device_Vtbl`]'s in the same table. How
/// many an object has is not said anywhere; the newest interface has under a hundred. What follows a
/// table in memory is copied with it and never used.
const WORDS_MOST: usize = 512;

/// The memory region of `at`, if it is there and may be read.
fn region(at: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    const READABLE: [u32; 6] = [
        PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY,
    ];
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: asks about an address, and writes the answer into `info`.
    let answered = unsafe { VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) } != 0;
    (answered && info.State == MEM_COMMIT && READABLE.contains(&info.Protect)).then_some(info)
}

/// A copy of the method table at `table`, kept for the run: the word before it (where a C++ class has
/// its type information), then [`WORDS_MOST`] words, or fewer only where the module's memory that can be
/// read ends, and the table with it. Returns where the table begins in the copy.
fn copy_of(table: usize) -> Option<*mut ID3D12Device_Vtbl> {
    const WORD: usize = size_of::<usize>();
    let first = region(table)?;
    let start = if table - WORD >= first.BaseAddress as usize { table - WORD } else { table };
    let most = table + WORDS_MOST * WORD;
    let mut end = first.BaseAddress as usize + first.RegionSize;
    // (A page of it that somebody else made writable is a region of its own.)
    while end < most
        && let Some(next) = region(end).filter(|next| next.AllocationBase == first.AllocationBase)
    {
        end = next.BaseAddress as usize + next.RegionSize;
    }
    let end = end.min(most);
    if end < table + size_of::<ID3D12Device_Vtbl>() {
        return None;
    }
    // SAFETY: aligned words of memory that may be read, up to `end`; atomic, as others may hook the table.
    let words = (start..end).step_by(WORD).map(|at| unsafe { AtomicUsize::from_ptr(at as *mut usize) }.load(Relaxed));
    let copy = Box::leak(words.collect::<Box<[usize]>>());
    Some(copy[(table - start) / WORD..].as_mut_ptr().cast())
}

/// The references to `device` that there are.
fn holders(device: &ID3D12Device) -> u32 {
    // SAFETY: a live object; the reference taken is given back.
    unsafe {
        let unknown = &(*table_of(device)).base__.base__;
        (unknown.AddRef)(device.as_raw());
        (unknown.Release)(device.as_raw())
    }
}

/// Gives the host device a method table of its own, a copy of the whole one it has, with
/// [`create_compute`] in it.
///
/// The table a device comes with belongs to the D3D12 runtime and is the same for every device of the
/// process, also those that other programs' libraries (an overlay) made here. They read it with plain
/// loads at any time, so it is never written: only the word of this one object that says where its
/// table is.
///
/// Called in one place, where the device is made and only that thread has it
/// (`crate::fgcar::device_made`). All others get the device through the lock it is kept in
/// (`crate::host::host`), and this write with it. D3D12 gives everybody who asks for a device of the
/// same card the same object, though. If somebody has it already, that word may be read at this
/// moment, and it is left as it is ([`creating`] then says that there is no fix). What is left is a
/// library that asks for the same card's device for the first time between that look and the write: an
/// aligned word written in one store, which it sees as it was or as it is, and both tables work.
pub(super) fn watch(device: &ID3D12Device) {
    if WATCHED.get().is_some() {
        return;
    }
    let holders = holders(device);
    if holders != 1 {
        tracing::info!(holders, "FSR frame generation fixes: the host device is not ours alone, so it keeps its method table");
        return;
    }
    let object = device.as_raw() as usize;
    if !region(object).is_some_and(|r| [PAGE_READWRITE, PAGE_WRITECOPY, PAGE_EXECUTE_READWRITE].contains(&r.Protect)) {
        return;
    }
    let Some(table) = copy_of(table_of(device) as usize) else { return };
    // SAFETY: our copy, of a device's methods at least, which nobody else has yet; one entry is replaced
    // by a function of its type. The object's first word says where its table is, and may be written.
    unsafe {
        let entry = &raw mut (*table).CreateComputePipelineState;
        let create = entry.read();
        entry.write(create_compute);
        if WATCHED.set(Watched { table: table as usize, create }).is_ok() {
            AtomicPtr::from_ptr(object as *mut *mut c_void).store(table.cast(), Release);
            tracing::debug!("FSR frame generation fixes: the host device's compute pipeline creation is watched");
        }
    }
}

/// Whether `device` has the table that [`watch`] made.
fn watched(device: &ID3D12Device) -> bool {
    WATCHED.get().is_some_and(|w| w.table == table_of(device) as usize)
}

/// Runs `f`, which makes a context on `device`, with the passes in `wanted`
/// swapped for ours; returns which were, none if `device` is not watched
/// ([`watch`]): the context is then made with AMD's own.
pub(crate) fn creating<T>(
    device: &ID3D12Device,
    inverted: bool,
    wanted: Wanted,
    f: impl FnOnce() -> T,
) -> (T, Option<Passes>) {
    if !wanted.any() {
        return (f(), None);
    }
    if !watched(device) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "FSR frame generation fixes: the host device's method table has no hook of ours from the device's making; \
                 AMD's passes stay as they are (said once)"
            );
        });
        return (f(), None);
    }
    MAKING.set(Some((inverted, wanted, Passes::default())));
    let made = f();
    let swapped = MAKING.replace(None).map(|(_, _, swapped)| swapped);
    (made, swapped)
}

fn ours_for(hash: u128, inverted: bool, wanted: Wanted) -> Option<(&'static [u8], Passes)> {
    if wanted.car && DISOCCLUSION.contains(&hash) {
        let ours = if inverted { DISOCCLUSION_INVERTED } else { DISOCCLUSION_STANDARD };
        Some((ours, Passes { disocclusion: true, interpolation: false }))
    } else if wanted.any() && INTERPOLATION.contains(&hash) {
        let ours = if wanted.edge { INTERPOLATION_EDGE } else { INTERPOLATION_PLAIN };
        Some((ours, Passes { disocclusion: false, interpolation: true }))
    } else {
        None
    }
}

unsafe extern "system" fn create_compute(
    this: *mut c_void,
    desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    // (Set before a device named the table with this function.)
    let Some(&Watched { create, .. }) = WATCHED.get() else {
        return E_UNEXPECTED;
    };
    let Some((inverted, wanted, mut swapped)) = MAKING.get() else {
        // Every other compute pipeline of the run comes here: the call as it was made.
        // SAFETY: the method it was made for, with the caller's own arguments.
        return unsafe { create(this, desc, iid, out) };
    };
    // SAFETY: the call as it was made, to the method it was made for; the
    // caller owns the description and the other pointers.
    unsafe {
        let found = desc.as_ref().map(|asked| asked.CS).and_then(|code| {
            if code.pShaderBytecode.is_null() || code.BytecodeLength < 20 {
                return None;
            }
            let bytes = std::slice::from_raw_parts(code.pShaderBytecode.cast::<u8>(), 20);
            ours_for(checksum(bytes)?, inverted, wanted)
        });
        let Some((ours, pass)) = found else {
            return create(this, desc, iid, out);
        };
        // AMD's root signature, borrowed; only the bytecode changes.
        let mut patched = ManuallyDrop::new(desc.read());
        patched.CS = D3D12_SHADER_BYTECODE { pShaderBytecode: ours.as_ptr().cast(), BytecodeLength: ours.len() };
        let result = create(this, &*patched, iid, out);
        if result.is_ok() {
            swapped.disocclusion |= pass.disocclusion;
            swapped.interpolation |= pass.interpolation;
            MAKING.set(Some((inverted, wanted, swapped)));
            result
        } else {
            tracing::warn!(
                hr = format_args!("{:#x}", result.0),
                disocclusion = pass.disocclusion,
                interpolation = pass.interpolation,
                "FSR frame generation fixes: our pass was refused; AMD's is used"
            );
            create(this, desc, iid, out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::alone_in_process::alone;
    use std::sync::Mutex;
    use windows::Win32::Graphics::Direct3D12::ID3D12PipelineState;

    /// What `device`'s method table names for `CreateComputePipelineState`, read as a call reads it.
    fn entry(device: &ID3D12Device) -> usize {
        // SAFETY: a live table (a device's, or a stand-in's of its size).
        unsafe { (*table_of(device)).CreateComputePipelineState as usize }
    }

    fn ours() -> usize {
        create_compute as CreateCompute as usize
    }

    fn theirs() -> usize {
        noted as CreateCompute as usize
    }

    /// The descriptions a stand-in's method was called with, each with the code it named.
    static CALLS: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

    unsafe extern "system" fn noted(
        _: *mut c_void,
        desc: *const D3D12_COMPUTE_PIPELINE_STATE_DESC,
        _: *const GUID,
        _: *mut *mut c_void,
    ) -> HRESULT {
        // SAFETY: the test's own description.
        let code = unsafe { (*desc).CS.pShaderBytecode };
        CALLS.lock().unwrap().push((desc as usize, code as usize));
        HRESULT(0)
    }

    /// A stand-in: its table's address, then its references.
    #[repr(C)]
    struct Object(AtomicUsize, std::sync::atomic::AtomicU32);

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a stand-in, kept for the run.
        unsafe { &*this.cast::<Object>() }.1.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: as above.
        unsafe { &*this.cast::<Object>() }.1.fetch_sub(1, Relaxed) - 1
    }

    /// The place of `CreateComputePipelineState` in a table.
    const ENTRY: usize = std::mem::offset_of!(ID3D12Device_Vtbl, CreateComputePipelineState) / size_of::<usize>();

    /// The word before a method table, and the table: these methods, and in every other word a number of its own.
    fn stand_in_table() -> &'static [usize] {
        let mut words: Vec<usize> = (0..=WORDS_MOST).map(|i| 0x1000 + i).collect();
        words[2] = add_ref as unsafe extern "system" fn(*mut c_void) -> u32 as usize;
        words[3] = release as unsafe extern "system" fn(*mut c_void) -> u32 as usize;
        words[1 + ENTRY] = theirs();
        Box::leak(words.into_boxed_slice())
    }

    /// A device of `table` with `refs` references, kept for the run.
    fn stand_in(table: &'static [usize], refs: u32) -> ManuallyDrop<ID3D12Device> {
        let object = Box::leak(Box::new(Object(AtomicUsize::new(table[1..].as_ptr() as usize), refs.into())));
        // SAFETY: an object that begins with its table's address. Only the methods set are called, and it is never dropped.
        ManuallyDrop::new(unsafe { ID3D12Device::from_raw((&raw mut *object).cast()) })
    }

    /// Asks `device` for a compute pipeline of `code` as every caller does: the description, and what came to the method.
    fn ask(device: &ID3D12Device, code: &[u8]) -> (usize, Option<(usize, usize)>) {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        CALLS.lock().unwrap().clear();
        // SAFETY: the table's own entry, with arguments that live until it returns.
        unsafe {
            let make: CreateCompute = (*table_of(device)).CreateComputePipelineState;
            assert!(make(device.as_raw(), &desc, &ID3D12PipelineState::IID, &mut std::ptr::null_mut()).is_ok());
        }
        (&raw const desc as usize, CALLS.lock().unwrap().pop())
    }

    /// The hook is there from [`watch`] on or not at all, and in no table but the host device's own: another device of
    /// the same table is called all the while and stays as it is. Making a context changes nothing, a call from any other
    /// thread goes through as it was made, and only the thread that makes the context gets our passes.
    #[test]
    fn only_the_host_device_gets_a_table_of_its_own() {
        alone(module_path!(), "only_the_host_device_gets_a_table_of_its_own", &[], || {
            let car = Wanted { car: true, edge: false };
            let mut amds = b"DXBC".to_vec();
            amds.extend(DISOCCLUSION[0].to_be_bytes());
            let amds = &amds[..];
            let shared = stand_in_table();
            let before = shared.to_vec();
            let (device, other) = (stand_in(shared, 1), stand_in(shared, 1));

            // No hook: the context is made all the same, with AMD's passes, and the table stays as it was.
            let (asked, passes) = creating(&device, false, car, || ask(&device, amds));
            assert_eq!((asked.1, passes), (Some((asked.0, amds.as_ptr() as usize)), None));
            assert_eq!(entry(&device), theirs());

            // Somebody else has this one: the word they read is not written.
            let known = stand_in(shared, 2);
            watch(&known);
            assert_eq!((entry(&known), holders(&known)), (theirs(), 2));

            // An overlay's device of the same table, called without pause while the host's gets its own.
            let (began, done) = (std::sync::Barrier::new(2), std::sync::atomic::AtomicBool::new(false));
            let theirs_raw = other.as_raw() as usize;
            std::thread::scope(|s| {
                s.spawn(|| {
                    // SAFETY: a stand-in kept for the run, borrowed here.
                    let other = ManuallyDrop::new(unsafe { ID3D12Device::from_raw(theirs_raw as *mut c_void) });
                    began.wait();
                    while !done.load(Relaxed) {
                        assert_eq!(entry(&other), theirs());
                        let (desc, came) = ask(&other, amds);
                        assert_eq!(came, Some((desc, amds.as_ptr() as usize)));
                    }
                });
                began.wait();
                watch(&device);
                done.store(true, Relaxed);
            });
            assert_eq!(shared, before, "the table they share is as it was");
            assert_eq!(table_of(&other) as usize, shared[1..].as_ptr() as usize);
            assert_eq!((entry(&device), entry(&other)), (ours(), theirs()));
            // SAFETY: the copy: the word before the table, and as many of it as were taken.
            let own = unsafe { std::slice::from_raw_parts((table_of(&device) as *const usize).sub(1), before.len()) };
            let differ: Vec<usize> = (0..before.len()).filter(|&i| own[i] != before[i]).collect();
            assert_eq!(differ, [1 + ENTRY], "every other method is the runtime's, also those past ID3D12Device");
            let (asked, passes) = creating(&device, false, car, || {
                // Another thread at the same moment, with the same code: its own description, untouched.
                let there = std::thread::scope(|s| s.spawn(|| ask(&device, amds)).join().unwrap());
                assert_eq!(there.1, Some((there.0, amds.as_ptr() as usize)));
                ask(&device, amds)
            });
            assert_eq!(asked.1.map(|(_, code)| code), Some(DISOCCLUSION_STANDARD.as_ptr() as usize));
            assert_eq!(passes, Some(Passes { disocclusion: true, interpolation: false }));
            let after = ask(&device, amds);
            assert_eq!(after.1, Some((after.0, amds.as_ptr() as usize)), "the context is made: nothing is swapped");

            // Another device, and a second making: neither is written to.
            let (_, passes) = creating(&other, false, car, || ask(&other, amds));
            assert_eq!(passes, None);
            watch(&other);
            assert_eq!((entry(&device), entry(&other)), (ours(), theirs()));
        });
    }

    /// In `create` of the host nothing comes between the device's making and the hook, and nothing else asks for it: no
    /// other thread, and no other part of the layer, has the device while it gets its table.
    #[test]
    fn the_hook_comes_before_any_other_use_of_the_host_device() {
        let source = include_str!("../host.rs").replace("\r\n", "\n");
        let (_, create) = source.split_once("\nfn create() -> windows::core::Result<Host> {\n").expect("the host's making");
        let (create, _) = create.split_once("\n}\n").expect("its end");
        let (_, after) = create.split_once("let device = create_host_device()?;\n").expect("the device's making");
        let next = after.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with("//"));
        assert_eq!(next, Some("crate::fgcar::device_made(&device);"));
        assert_eq!(source.matches("fgcar::device_made(").count(), 1);
        assert_eq!(include_str!("mod.rs").matches("swap::watch(").count(), 1);
    }

    /// The host device made with a fix asked for and AMD's runtime there, or without: the hook is there when the
    /// first caller gets the device or never, and the device makes compute pipelines on other threads as before.
    fn check_host_device(name: &str, envs: &[(&str, &str)], hooked: bool) {
        alone(module_path!(), name, envs, || {
            let folder = std::env::temp_dir().join(format!("larp-fg-hook-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("amd_fidelityfx_loader_dx12.dll"), b"").unwrap();
            // SAFETY: set before the host is made, on the one test thread there is.
            unsafe { std::env::set_var("LARP_FSR_PATH", &folder) };
            let host = crate::host::host();
            std::fs::remove_dir_all(&folder).unwrap();
            let Some(host) = host else {
                eprintln!("skipped: no host GPU here");
                return;
            };
            let device = &host.device;
            let first = entry(device);
            assert_eq!(first == ours(), hooked);
            // Another device of the process, made by the same runtime, is none of ours.
            // SAFETY: plain object creation.
            let another: Option<ID3D12Device> = unsafe {
                let factory: windows::Win32::Graphics::Dxgi::IDXGIFactory4 =
                    windows::Win32::Graphics::Dxgi::CreateDXGIFactory1().unwrap();
                let warp: windows::Win32::Graphics::Dxgi::IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
                let mut another = None;
                let level = windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
                windows::Win32::Graphics::Direct3D12::D3D12CreateDevice(&warp, level, &mut another).unwrap();
                another
            };
            let another = another.unwrap();
            assert!(entry(&another) != ours() && !watched(&another));
            // A newer interface is the same object, and its methods past ID3D12Device's are in the table.
            let newer: windows::Win32::Graphics::Direct3D12::ID3D12Device5 = device.cast().unwrap();
            assert_eq!(newer.as_raw(), device.as_raw());
            let mut commands = 0;
            // SAFETY: a plain question to a live device, answered into `commands`.
            unsafe { newer.EnumerateMetaCommands(&mut commands, None) }.unwrap();
            let shader = b"RWByteAddressBuffer dst : register(u0); [numthreads(1, 1, 1)] void main() { dst.Store(0, 1); }";
            let root = crate::host::root_signature_from_params(device, &[
                crate::host::root_param_descriptor(windows::Win32::Graphics::Direct3D12::D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            ])
            .unwrap();
            // SAFETY: a plain compile, and pipelines of descriptions that live until they are made.
            unsafe {
                let mut code = None;
                windows::Win32::Graphics::Direct3D::Fxc::D3DCompile(
                    shader.as_ptr().cast(), shader.len(), windows::core::s!("hook"), None, None,
                    windows::core::s!("main"), windows::core::s!("cs_5_1"), 0, 0, &mut code, None,
                )
                .unwrap();
                let blob = code.unwrap();
                let code = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
                let make = || {
                    device.CreateComputePipelineState::<ID3D12PipelineState>(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })
                };
                let both = Wanted { car: true, edge: true };
                let (made, passes) = creating(device, true, both, || {
                    std::thread::scope(|s| {
                        let theirs = s.spawn(|| (0..16).all(|_| make().is_ok()));
                        make().is_ok() && theirs.join().unwrap()
                    })
                });
                assert!(made);
                assert_eq!(passes, hooked.then(Passes::default), "no pass of AMD's was among them");
            }
            assert_eq!(entry(device), first, "written once or never");
        });
    }

    #[test]
    fn the_host_device_has_the_hook_from_its_making_on() {
        check_host_device("the_host_device_has_the_hook_from_its_making_on", &[("LARP_FG_CAR_FIX", "1")], true);
    }

    #[test]
    fn the_hook_goes_with_the_debug_layer() {
        let envs = [("LARP_FG_EDGE_FIX", "1"), ("LARP_D3D12_DEBUG", "1")];
        check_host_device("the_hook_goes_with_the_debug_layer", &envs, true);
    }

    #[test]
    fn without_a_fix_the_host_device_is_never_hooked() {
        let envs = [("LARP_FG_CAR_FIX", "0"), ("LARP_FG_EDGE_FIX", "0")];
        check_host_device("without_a_fix_the_host_device_is_never_hooked", &envs, false);
    }

    /// Drivers refuse unsigned DXIL (a checksum of zeroes).
    #[test]
    fn ours_are_signed_dxbc_containers() {
        for ours in [DISOCCLUSION_STANDARD, DISOCCLUSION_INVERTED, INTERPOLATION_EDGE, INTERPOLATION_PLAIN] {
            let length = u32::from_le_bytes(ours[24..28].try_into().unwrap()) as usize;
            assert_eq!(length, ours.len());
            assert!(checksum(ours).is_some_and(|hash| hash != 0));
        }
    }

    #[test]
    fn each_pass_is_swapped_only_when_asked() {
        let car = Wanted { car: true, edge: false };
        let edge = Wanted { car: false, edge: true };
        let both = Wanted { car: true, edge: true };
        let (d, i) = (
            Passes { disocclusion: true, interpolation: false },
            Passes { disocclusion: false, interpolation: true },
        );
        let disocclusion = DISOCCLUSION[3];
        let interpolation = INTERPOLATION[2];
        let ours = |hash, inverted, wanted| ours_for(hash, inverted, wanted).map(|(o, p): (&[u8], _)| (o.as_ptr(), p));
        assert_eq!(ours(disocclusion, true, car), Some((DISOCCLUSION_INVERTED.as_ptr(), d)));
        assert_eq!(ours(disocclusion, false, both), Some((DISOCCLUSION_STANDARD.as_ptr(), d)));
        assert!(ours(disocclusion, false, edge).is_none());
        // The car fix takes the interpolation pass for its shadow, with the
        // edge fade only if that is asked for too.
        assert_eq!(ours(interpolation, false, car), Some((INTERPOLATION_PLAIN.as_ptr(), i)));
        assert_eq!(ours(interpolation, true, edge), Some((INTERPOLATION_EDGE.as_ptr(), i)));
        assert_eq!(ours(interpolation, true, both), Some((INTERPOLATION_EDGE.as_ptr(), i)));
        assert!(ours(0x1234, false, both).is_none());
    }
}
