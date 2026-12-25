//! The DXIL validator in `dxil.dll` (`IDxcValidator`), for the offline
//! batch. Translated shaders do not need it: they carry the
//! container hash we compute (`container::hash`).
//!
//! The DLL is found at `LARP_DXIL` if set, else in the newest Windows SDK's
//! `bin\<version>\x64` ([`in_sdk`]), else wherever `LoadLibrary` finds it. A test
//! that goes on without it says so on stderr, also when it passes.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type Hresult = i32;

#[cfg(windows)]
#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

#[cfg(windows)]
const CLSID_DXC_VALIDATOR: Guid = Guid(
    0x8ca3_e215,
    0xf728,
    0x4cf3,
    [0x8c, 0xdd, 0x88, 0xaf, 0x91, 0x75, 0x87, 0xa1],
);
#[cfg(windows)]
const IID_IDXC_VALIDATOR: Guid = Guid(
    0xa6e8_2bd2,
    0x1fd7,
    0x4826,
    [0x98, 0x11, 0x28, 0x57, 0xe7, 0x97, 0xf4, 0x9a],
);
/// `DxcValidatorFlags_InPlaceEdit`: sign the container we pass.
const IN_PLACE_EDIT: u32 = 1;

#[cfg(windows)]
type CreateInstance =
    unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> Hresult;

/// COM object: a pointer to a table of method pointers.
type Object = *mut *const usize;

unsafe fn method<F: Copy>(obj: Object, slot: usize) -> F {
    // SAFETY: the caller names a slot of the object's interface.
    unsafe { std::mem::transmute_copy(&*(*obj).add(slot)) }
}

unsafe fn release(obj: Object) {
    if !obj.is_null() {
        // SAFETY: slot 2 of every COM interface is Release.
        unsafe { method::<unsafe extern "system" fn(Object) -> u32>(obj, 2)(obj) };
    }
}

/// An `IDxcBlob` over our bytes: QueryInterface, AddRef, Release,
/// GetBufferPointer, GetBufferSize. Lives on the caller's stack.
#[repr(C)]
struct Blob {
    vtable: *const BlobVtable,
    data: *mut u8,
    len: usize,
}

/// IUnknown and IDxcBlob, as raw GUID bytes.
const IUNKNOWN: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
const IDXC_BLOB: [u8; 16] = [
    0x08, 0xfb, 0xa5, 0x8b, 0x95, 0x51, 0xe2, 0x40, 0xac, 0x58, 0x0d, 0x98, 0x9c, 0x3a, 0x01, 0x02,
];

unsafe extern "system" fn blob_qi(
    this: *mut Blob,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> Hresult {
    // SAFETY: the validator passes valid pointers.
    unsafe {
        if *iid == IUNKNOWN || *iid == IDXC_BLOB {
            *out = this.cast();
            0
        } else {
            *out = std::ptr::null_mut();
            0x8000_4002_u32 as i32 // E_NOINTERFACE
        }
    }
}
unsafe extern "system" fn blob_ref(_: *mut Blob) -> u32 {
    1
}
unsafe extern "system" fn blob_ptr(this: *mut Blob) -> *mut u8 {
    // SAFETY: `this` is our blob.
    unsafe { (*this).data }
}
unsafe extern "system" fn blob_len(this: *mut Blob) -> usize {
    // SAFETY: `this` is our blob.
    unsafe { (*this).len }
}

#[repr(C)]
struct BlobVtable {
    qi: unsafe extern "system" fn(*mut Blob, *const [u8; 16], *mut *mut c_void) -> Hresult,
    add_ref: unsafe extern "system" fn(*mut Blob) -> u32,
    release: unsafe extern "system" fn(*mut Blob) -> u32,
    ptr: unsafe extern "system" fn(*mut Blob) -> *mut u8,
    len: unsafe extern "system" fn(*mut Blob) -> usize,
}

static BLOB_VTABLE: BlobVtable = BlobVtable {
    qi: blob_qi,
    add_ref: blob_ref,
    release: blob_ref,
    ptr: blob_ptr,
    len: blob_len,
};

pub struct Validator {
    object: Object,
}

/// The validator of the newest Windows SDK at `kits` that has one: `dxil.dll` among its tools,
/// else `dxcompiler.dll`, which has the validator in it where an SDK comes without the other
/// file (seen with DXC 1.8.2502). The SDK's `Redist\D3D` is not looked at: beside those tools
/// it still holds validator 1.7, which refuses shaders of ours that newer ones accept.
fn in_sdk(kits: &Path) -> Option<PathBuf> {
    let mut versions: Vec<PathBuf> = std::fs::read_dir(kits.join("bin"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path().join("x64"))
        .collect();
    versions.sort();
    let dll = |x64: &PathBuf| ["dxil.dll", "dxcompiler.dll"].map(|n| x64.join(n)).into_iter().find(|p| p.exists());
    versions.iter().rev().find_map(dll)
}

/// Says once for each test that it goes on without the validator. Written to stderr itself:
/// the harness keeps what `eprintln!` says in a test that passes.
#[cfg(test)]
fn say_skipped(why: &str) {
    use std::io::Write;
    static SAID: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let thread = std::thread::current();
    let test = thread.name().unwrap_or("a test");
    if SAID.lock().unwrap_or_else(|e| e.into_inner()).insert(test.to_owned()) {
        let _ = std::io::stderr()
            .write_all(format!("DXIL VALIDATION SKIPPED in {test}: {why}\n").as_bytes());
    }
}

// SAFETY: the validator object is free-threaded (DXC's validator has no
// thread affinity); calls are serialised by `&mut self`.
unsafe impl Send for Validator {}

impl Validator {
    /// Where `dxil.dll` is looked for; `None` where none loads.
    pub fn default_path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("LARP_DXIL") {
            return Some(p.into());
        }
        let found = in_sdk(Path::new(r"C:\Program Files (x86)\Windows Kits\10"))
            .or_else(|| Self::load(None).is_ok().then(|| "dxil.dll".into()));
        #[cfg(test)]
        if found.is_none() {
            say_skipped("no DXIL validator found; install the Windows SDK or name one with LARP_DXIL");
        }
        found
    }

    /// Off Windows there is no `dxil.dll` to load. The Win32 loader is not
    /// named here, so a test that asks for the validator on such a host
    /// still links and goes on without it.
    #[cfg(not(windows))]
    pub fn load(_path: Option<&std::path::Path>) -> Result<Self, String> {
        Err("dxil.dll loads on Windows only".to_owned())
    }

    /// Loads `path`'s validator (or `dxil.dll` from the DLL search path).
    #[cfg(windows)]
    pub fn load(path: Option<&std::path::Path>) -> Result<Self, String> {
        let loaded = Self::load_library(path);
        #[cfg(test)]
        if let (Some(path), Err(why)) = (path, &loaded) {
            say_skipped(&format!("{}: {why}", path.display()));
        }
        loaded
    }

    #[cfg(windows)]
    fn load_library(path: Option<&std::path::Path>) -> Result<Self, String> {
        let name: Vec<u16> = path
            .map_or_else(|| "dxil.dll".into(), |p| p.as_os_str().to_owned())
            .to_string_lossy()
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: plain Win32 calls with a NUL-terminated name.
        unsafe {
            let module = LoadLibraryW(name.as_ptr());
            if module.is_null() {
                return Err(format!("cannot load {}", String::from_utf16_lossy(&name)));
            }
            let create = GetProcAddress(module, c"DxcCreateInstance".as_ptr().cast())
                .ok_or("dxil.dll lacks DxcCreateInstance")?;
            let create: CreateInstance = std::mem::transmute(create);
            let mut object = std::ptr::null_mut();
            let hr = create(&CLSID_DXC_VALIDATOR, &IID_IDXC_VALIDATOR, &mut object);
            if hr < 0 || object.is_null() {
                return Err(format!("DxcCreateInstance(validator) failed: {hr:#x}"));
            }
            Ok(Validator {
                object: object.cast(),
            })
        }
    }

    /// Validates `container` and signs it in place; the error text if it
    /// is rejected.
    pub fn validate(&mut self, container: &mut [u8]) -> Result<(), String> {
        let mut blob = Blob {
            vtable: &BLOB_VTABLE,
            data: container.as_mut_ptr(),
            len: container.len(),
        };
        // SAFETY: IDxcValidator::Validate (slot 3) with our blob; then
        // IDxcOperationResult GetStatus (3) and GetErrorBuffer (5), and
        // IDxcBlob GetBufferPointer (3) / GetBufferSize (4).
        unsafe {
            let mut result: Object = std::ptr::null_mut();
            let validate: unsafe extern "system" fn(
                Object,
                *mut Blob,
                u32,
                *mut Object,
            ) -> Hresult = method(self.object, 3);
            let hr = validate(self.object, &mut blob, IN_PLACE_EDIT, &mut result);
            if hr < 0 || result.is_null() {
                return Err(format!("Validate failed: {hr:#x}"));
            }
            let mut status = 0;
            let get_status: unsafe extern "system" fn(Object, *mut Hresult) -> Hresult =
                method(result, 3);
            get_status(result, &mut status);
            let mut text = String::new();
            if status < 0 {
                let mut errors: Object = std::ptr::null_mut();
                let get_errors: unsafe extern "system" fn(Object, *mut Object) -> Hresult =
                    method(result, 5);
                if get_errors(result, &mut errors) >= 0 && !errors.is_null() {
                    let ptr: unsafe extern "system" fn(Object) -> *const u8 = method(errors, 3);
                    let len: unsafe extern "system" fn(Object) -> usize = method(errors, 4);
                    let bytes = std::slice::from_raw_parts(ptr(errors), len(errors));
                    text = String::from_utf8_lossy(bytes)
                        .trim_end_matches('\0')
                        .trim()
                        .into();
                    release(errors);
                }
                if text.is_empty() {
                    text = format!("rejected ({status:#x})");
                }
            }
            release(result);
            if status < 0 { Err(text) } else { Ok(()) }
        }
    }
}

impl Drop for Validator {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe { release(self.object) };
    }
}

#[cfg(test)]
mod tests {
    use super::Validator;

    /// Off Windows the validator does not load, and asking for it names no
    /// Win32 loader symbol: with one named, this test binary does not link.
    #[cfg(not(windows))]
    #[test]
    fn load_is_an_error_off_windows() {
        assert!(Validator::load(None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn the_newest_sdk_gives_the_validator_from_either_of_its_two_files() {
        use super::in_sdk;
        let kits = std::env::temp_dir().join(format!("larp-dxil-sdk-{}", std::process::id()));
        let put = |place: &str, name: &str| {
            let dir = kits.join(place);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(name), b"").unwrap();
            dir.join(name)
        };
        put(r"Redist\D3D\x64", "dxil.dll");
        assert_eq!(in_sdk(&kits), None, "no tools folder: the redistributable copy is not taken");
        std::fs::create_dir_all(kits.join(r"bin\10.0.28000.0\x64")).unwrap();
        put(r"bin\10.0.22621.0\x64", "dxcompiler.dll");
        let old = put(r"bin\10.0.22621.0\x64", "dxil.dll");
        assert_eq!(in_sdk(&kits), Some(old), "its own file first, and a newer SDK without either is passed over");
        let newest = put(r"bin\10.0.26100.0\x64", "dxcompiler.dll");
        assert_eq!(in_sdk(&kits), Some(newest), "the newer SDK's, though it is only in the compiler");
        let _ = std::fs::remove_dir_all(&kits);
    }

    /// The line must reach the output of a test that passes, which the harness keeps to itself.
    #[cfg(windows)]
    #[test]
    fn a_test_without_the_validator_says_so_though_it_passes() {
        const NAME: &str = "emit::validator::tests::a_test_without_the_validator_says_so_though_it_passes";
        const INSIDE: &str = "TEST_DXIL_SKIP_INSIDE";
        if std::env::var_os(INSIDE).is_some() {
            for _ in 0..2 {
                assert!(Validator::load(Validator::default_path().as_deref()).is_err());
            }
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", NAME, "--test-threads=2"])
            .env(INSIDE, "1")
            .env("LARP_DXIL", r"C:\no such folder\dxil.dll")
            .output()
            .expect("run the test again");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        let said = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = said.lines().filter(|l| l.starts_with("DXIL VALIDATION SKIPPED")).collect();
        assert_eq!(lines.len(), 1, "once for the test: {said}");
        assert!(lines[0].contains(NAME) && lines[0].contains(r"C:\no such folder\dxil.dll"), "{said}");
    }
}
