//! Pass-through to the host's own implementation of shared APIs.

use std::borrow::Cow;

use larp_pe::ImportSymbol;

// Default host DLL allow-list; console-specific semantics remain overridden
// by modules, which always wins over the host.
const DEFAULT_ALLOW: &[&str] = &[
    "api-ms-win-core-*",
    "api-ms-win-eventing-*",
    "api-ms-win-security-*",
    "api-ms-win-crt-*",
    "kernel32.dll",
    "kernelbase.dll",
    "ntdll.dll",
    "ucrtbase.dll",
    "vcruntime140*",
    "msvcp140*",
    // Off-machine traffic is refused in `modules::net`.
    "ws2_32.dll",
    "bcrypt.dll",
    "crypt32.dll",
    "ncrypt.dll",
    "winhttp.dll",
    "sspicli.dll",
    "cabinet.dll",
    "avrt.dll",
    // Window, message and shell APIs: the host's desktop window
    // stands in for the console's single core window.
    "ext-ms-win-rtcore-ntuser-*",
    "api-ms-win-shcore-*",
    "msvcp_win.dll",
    "ole32.dll",
    "advapi32.dll",
    "iphlpapi.dll",
    // The title's crash handler writes minidumps with it (loaded by name).
    "dbghelp.dll",
    // Same APIs as the console's (XAudio2 ordinal 1 is XAudio2Create
    // on both); Media Foundation reads local media files.
    "xaudio2_9.dll",
    "mfplat.dll",
    "mfreadwrite.dll",
];

/// Borrows already-normalized names so cached module lookups avoid allocation.
fn lowercase_dll_key(dll: &str) -> Cow<'_, str> {
    if dll.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(dll.to_ascii_lowercase())
    } else {
        Cow::Borrowed(dll)
    }
}

/// Which DLLs may be satisfied by the host's own implementation.
///
/// Console titles link mostly against Windows API sets that behave the same
/// on PC. Passing those through lets bring-up focus on what really differs.
/// Anything whose semantics differ on console (memory, files, threads) is
/// overridden in `modules`, which always wins over the host.
#[derive(Debug, Clone)]
pub struct HostPolicy {
    /// Lower-case patterns; a trailing `*` matches a prefix.
    pub allow: Vec<String>,
}

impl Default for HostPolicy {
    fn default() -> Self {
        HostPolicy {
            allow: DEFAULT_ALLOW.iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// True if `name` is a bare DLL file name with no directory separators, drive
/// letters, NUL bytes, or `..` traversal components.
pub(crate) fn is_bare_dll_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && !name.contains(['\\', '/', ':', '\0'])
        && !name.contains("..")
}

fn matches_pattern(dll: &str, pattern: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => dll
            .get(..prefix.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix)),
        None => dll.eq_ignore_ascii_case(pattern),
    }
}

impl HostPolicy {
    /// No pass-through at all: shows the full surface a title needs.
    pub fn none() -> Self {
        HostPolicy { allow: Vec::new() }
    }

    /// Checks a DLL name against this policy without allocating a lowercase copy.
    pub fn allows(&self, dll: &str) -> bool {
        is_bare_dll_name(dll)
            && self
                .allow
                .iter()
                .any(|pattern| {
                    let prefix = pattern.strip_suffix('*');
                    let bytes = prefix.unwrap_or(pattern).as_bytes();
                    (prefix.is_some() || dll.len() == bytes.len())
                        && dll.as_bytes().get(..bytes.len()).is_some_and(|candidate| {
                            candidate.iter().zip(bytes).all(|(&x, &p)| x.to_ascii_lowercase() == p)
                        })
                })
    }

    /// Checks the built-in policy without constructing a temporary HostPolicy.
    pub(crate) fn default_allows(dll: &str) -> bool {
        is_bare_dll_name(dll)
            && DEFAULT_ALLOW
                .iter()
                .any(|pattern| matches_pattern(dll, pattern))
    }

    pub(crate) fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Option<usize> {
        if !self.allows(dll) {
            return None;
        }
        imp::resolve(dll, symbol)
    }
}

/// The host's own `name` from the System32 DLL `dll`: what a title import
/// of it is bound to when we do not override it.
pub(crate) fn function(dll: &str, name: &str) -> Option<usize> {
    let name = ImportSymbol::Name {
        hint: 0,
        name: name.into(),
    };
    imp::resolve(dll, &name)
}

/// Loads an allow-listed host DLL by bare name from System32 only (stripping
/// any search-order override flags so the current folder, app directory, and
/// PATH are never searched). Shared by import resolution and `LoadLibraryEx*`.
pub(crate) fn load_system_library(
    dll: &str,
    file: *mut std::ffi::c_void,
    flags: u32,
) -> *mut std::ffi::c_void {
    imp::load_system_library(dll, file, flags)
}

mod imp {
    use std::collections::HashMap;
    use std::ffi::{CString, c_void};
    use std::sync::{LazyLock, Mutex};

    use larp_pe::ImportSymbol;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LOAD_LIBRARY_SEARCH_USER_DIRS, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
    };

    const UNSAFE_SEARCH_FLAGS: u32 = LOAD_WITH_ALTERED_SEARCH_PATH
        | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
        | LOAD_LIBRARY_SEARCH_APPLICATION_DIR
        | LOAD_LIBRARY_SEARCH_USER_DIRS
        | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;

    /// Module handles by lower-case DLL name (stored as usize: Send + Sync).
    static MODULES: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

    pub(super) fn load_system_library(
        dll: &str,
        file: *mut c_void,
        flags: u32,
    ) -> *mut c_void {
        if !super::is_bare_dll_name(dll) {
            return std::ptr::null_mut();
        }
        let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        let flags = (flags & !UNSAFE_SEARCH_FLAGS) | LOAD_LIBRARY_SEARCH_SYSTEM32;
        // System32 only: never pick up a same-named DLL from the current folder or PATH.
        // SAFETY: NUL-terminated bare DLL name; only allow-listed host DLLs reach here.
        unsafe { LoadLibraryExW(wide.as_ptr(), file, flags) }
    }

    pub(super) fn resolve(dll: &str, symbol: &ImportSymbol) -> Option<usize> {
        let module = module(dll)?;
        let proc = match symbol {
            ImportSymbol::Name { name, .. } => {
                let name = CString::new(name.as_str()).ok()?;
                // SAFETY: valid module handle, NUL-terminated name.
                unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }
            }
            // SAFETY: MAKEINTRESOURCE-style ordinal lookup on a valid module.
            ImportSymbol::Ordinal(o) => unsafe { GetProcAddress(module as _, *o as usize as _) },
        };
        proc.map(|f| f as *const () as usize)
    }

    fn module(dll: &str) -> Option<usize> {
        if !super::is_bare_dll_name(dll) {
            return None;
        }
        let key = super::lowercase_dll_key(dll);
        let mut cache = MODULES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&m) = cache.get(key.as_ref()) {
            return Some(m);
        }
        let handle = load_system_library(key.as_ref(), std::ptr::null_mut(), 0) as usize;
        (handle != 0).then(|| *cache.entry(key.into_owned()).or_insert(handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_pe::ImportSymbol;

    /// Manual release-mode benchmark. Run with:
    /// `cargo test -p larp-hle --release --lib host_policy_allows_benchmark -- --ignored --nocapture`
    #[test]
    #[ignore = "manual performance benchmark"]
    fn host_policy_allows_benchmark() {
        const ITERATIONS: usize = 20_000;
        let names = [
            "KERNEL32.DLL",
            "API-MS-WIN-CORE-FILE-L1-2-0.DLL",
            "VCRUNTIME140_1.DLL",
            "not-allowed.dll",
        ];
        let policy = HostPolicy::default();
        let start = std::time::Instant::now();
        let mut allowed = 0usize;
        for i in 0..ITERATIONS {
            allowed +=
                std::hint::black_box(policy.allows(std::hint::black_box(names[i % names.len()])))
                    as usize;
        }
        let reused = start.elapsed();
        let start = std::time::Instant::now();
        for i in 0..ITERATIONS {
            allowed += std::hint::black_box(
                HostPolicy::default().allows(std::hint::black_box(names[i % names.len()])),
            ) as usize;
        }
        let rebuilt = start.elapsed();
        let start = std::time::Instant::now();
        for i in 0..ITERATIONS {
            allowed += std::hint::black_box(HostPolicy::default_allows(std::hint::black_box(
                names[i % names.len()],
            ))) as usize;
        }
        let cached = start.elapsed();
        assert_eq!(allowed, ITERATIONS / names.len() * 3 * 3);
        std::hint::black_box(allowed);
        eprintln!(
            "reused policy: {:.1} ns/call; default per call: {:.1} ns/call; default static: {:.1} ns/call; allowed={allowed}",
            reused.as_nanos() as f64 / ITERATIONS as f64,
            rebuilt.as_nanos() as f64 / ITERATIONS as f64,
            cached.as_nanos() as f64 / ITERATIONS as f64,
        );
    }

    #[test]
    fn custom_policy_keeps_pattern_bytes_literal() {
        let custom = HostPolicy {
            allow: vec!["aPI-*".into(), "UPPER.dll".into(), "pré-*".into(), "valid.dll".into()],
        };
        // The legacy contract lowercases input ASCII bytes, not user-supplied patterns.
        for name in ["Api-Trace", "upper.dll", "PRÉ-trace", "unknown.dll"] {
            assert!(!custom.allows(name), "{name}");
        }
        for name in ["PRé-Trace", "VALID.DLL", "valid.dll"] {
            assert!(custom.allows(name), "{name}");
        }
    }

    #[test]
    fn default_host_policy_static_matcher_matches_instance() {
        let policy = HostPolicy::default();
        for dll in [
            "kernel32.dll",
            "KERNEL32.DLL",
            "api-ms-win-core-file-l1-2-0.dll",
            "API-MS-WIN-CORE-FILE-L1-2-0.DLL",
            "vcruntime140_1.dll",
            "VCRUNTIME140_1.DLL",
            "not-allowed.dll",
            r"C:\Windows\System32\kernel32.dll",
            r"..\kernel32.dll",
        ] {
            assert_eq!(HostPolicy::default_allows(dll), policy.allows(dll), "{dll}");
        }
    }

    #[test]
    fn lowercase_dll_key_borrows_normalized_names() {
        let lower = lowercase_dll_key("kernel32.dll");
        assert!(matches!(&lower, Cow::Borrowed(_)));
        assert_eq!(lower.as_ref(), "kernel32.dll");

        let upper = lowercase_dll_key("KERNEL32.DLL");
        assert!(matches!(&upper, Cow::Owned(_)));
        assert_eq!(upper.as_ref(), "kernel32.dll");

        let mixed = lowercase_dll_key("KernelBase.DLL");
        assert!(matches!(&mixed, Cow::Owned(_)));
        assert_eq!(mixed.as_ref(), "kernelbase.dll");

        let non_ascii = lowercase_dll_key("kernel32-é.dll");
        assert!(matches!(&non_ascii, Cow::Borrowed(_)));
        assert_eq!(non_ascii.as_ref(), "kernel32-é.dll");
    }

    #[test]
    #[ignore = "manual allocation benchmark; run in release mode"]
    fn module_cache_key_lookup_benchmark() {
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::time::Instant;

        const ITERATIONS: usize = 50_000;
        const SAMPLES: usize = 5;
        let names = ["kernel32.dll", "kernelbase.dll", "ntdll.dll", "user32.dll"];
        let cache = Mutex::new(
            names
                .iter()
                .map(|name| ((*name).to_owned(), 1usize))
                .collect::<HashMap<_, _>>(),
        );

        let mut old_samples = [0u128; SAMPLES];
        let mut new_samples = [0u128; SAMPLES];
        let mut hits = 0usize;

        for sample in 0..SAMPLES {
            let start = Instant::now();
            for i in 0..ITERATIONS {
                let key = names[i % names.len()].to_ascii_lowercase();
                let guard = cache.lock().unwrap();
                hits += std::hint::black_box(guard.get(&key).copied()).unwrap_or_default();
            }
            old_samples[sample] = start.elapsed().as_nanos();

            let start = Instant::now();
            for i in 0..ITERATIONS {
                let key = lowercase_dll_key(names[i % names.len()]);
                let guard = cache.lock().unwrap();
                hits += std::hint::black_box(guard.get(key.as_ref()).copied()).unwrap_or_default();
            }
            new_samples[sample] = start.elapsed().as_nanos();
        }

        let mut old_sorted = old_samples;
        old_sorted.sort_unstable();
        let mut new_sorted = new_samples;
        new_sorted.sort_unstable();
        eprintln!(
            "lowercase cache lookup: old {:.1} ns/call (spread {:.1}); Cow {:.1} ns/call (spread {:.1}); hits={hits}",
            old_sorted[2] as f64 / ITERATIONS as f64,
            (old_sorted[4] - old_sorted[0]) as f64 / ITERATIONS as f64,
            new_sorted[2] as f64 / ITERATIONS as f64,
            (new_sorted[4] - new_sorted[0]) as f64 / ITERATIONS as f64,
        );
        assert_eq!(hits, ITERATIONS * SAMPLES * 2);
    }

    #[test]
    fn host_policy_and_system_loader_reject_traversal_import_names() {
        let policy = HostPolicy::default();
        let sym = ImportSymbol::Name {
            hint: 0,
            name: "GetCurrentProcessId".into(),
        };
        assert!(policy.allows("kernel32.dll"));
        assert!(policy.allows("vcruntime140_1.dll"));

        for bad in [
            r"api-ms-win-core-..\..\evil.dll",
            r"vcruntime140\..\evil.dll",
            "vcruntime140/../evil.dll",
            "api-ms-win-core-..dll",
            r"C:\Windows\System32\kernel32.dll",
            "kernel32.dll\0evil.dll",
            ".",
            "..",
            "",
        ] {
            assert!(!policy.allows(bad), "policy must reject {bad:?}");
            assert_eq!(policy.resolve(bad, &sym), None, "resolve must reject {bad:?}");
            assert!(
                load_system_library(bad, std::ptr::null_mut(), 0).is_null(),
                "load_system_library must reject {bad:?}"
            );
        }
    }
}
