//! The first lines of a run's log: which larp this is and what it runs on.
//!
//! `play.log` is the run's standard output, so these are plain lines in its
//! column form, said before anything else: a report then starts with the
//! build, the system, the processor and the memory, whatever the player
//! believes they installed. The card's line (`gpu`) follows from the host
//! device once it has chosen an adapter (`larp-gpu` `host.rs`).
//!
//! Nothing here names the user or the machine: no computer or account name,
//! no serial numbers, no addresses. A `LARP_*` variable whose value is a
//! path is listed by its name alone.

use std::io::Read;
use std::path::Path;

/// The release this executable was built as (`LARP_BUILD` at compile time),
/// or "dev".
pub fn build_name() -> &'static str {
    match option_env!("LARP_BUILD") {
        Some(name) if !name.trim().is_empty() => name.trim(),
        _ => "dev",
    }
}

/// The source commit `build.rs` found (`LARP_COMMIT`, else git's), or
/// "unknown".
pub fn commit() -> &'static str {
    match option_env!("LARP_COMMIT_BUILT") {
        Some(commit) if !commit.trim().is_empty() => commit.trim(),
        _ => "unknown",
    }
}

/// Which of the release lines a build name belongs to, where the name says
/// so (`v1.3.0-amd`, `linux-v1.3.0`, `nv-v1.1.9`).
fn flavor(build: &str) -> &'static str {
    let name = build.to_ascii_lowercase();
    let has = |word: &str| name.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| part == word);
    if name == "dev" {
        "a development build, not a release"
    } else if has("amd") {
        "AMD build"
    } else if has("linux") {
        "Linux build"
    } else if has("nv") || has("nvidia") {
        "NVIDIA build"
    } else {
        "release line not named by the build"
    }
}

/// `larp ...`: the build's name, its release line and its commit.
fn larp_line(build: &str, commit: &str) -> String {
    format!("larp           build {build} ({}), commit {commit}", flavor(build))
}

/// `exe ...`: the program's size and SHA-256, to compare with a release's
/// published file.
fn exe_line(exe: Option<(u64, [u8; 32])>) -> String {
    match exe {
        Some((bytes, hash)) => {
            let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
            format!("exe            larp.exe {bytes} bytes, SHA-256 {hex}")
        }
        None => "exe            larp.exe could not be read for its SHA-256".to_owned(),
    }
}

/// What the system says of itself.
#[derive(Default)]
pub struct System {
    /// `(major, minor, build)` of Windows, or of the Windows that Wine shows.
    pub windows: Option<(u32, u32, u32)>,
    /// Under Wine: its version, its build id, and the host's system and release.
    pub wine: Option<Wine>,
    pub cpu: Option<String>,
    pub logical_processors: Option<usize>,
    /// Physical memory and commit limit (memory and page file), bytes.
    pub memory: Option<(u64, u64)>,
}

#[derive(Default)]
pub struct Wine {
    pub version: String,
    pub build_id: Option<String>,
    pub host: Option<(String, String)>,
}

fn os_line(system: &System) -> String {
    let windows = match system.windows {
        Some((major, minor, build)) => format!("Windows {major}.{minor} build {build}"),
        None => "version unknown".to_owned(),
    };
    match &system.wine {
        None => format!("os             {windows}"),
        Some(wine) => {
            let mut line = format!("os             Wine {}", wine.version);
            // Proton and other builds name themselves in the build id.
            if let Some(id) = wine.build_id.as_deref().filter(|id| !id.is_empty() && *id != wine.version) {
                line.push_str(&format!(" ({id})"));
            }
            if let Some((system, release)) = &wine.host {
                line.push_str(&format!(" on {system} {release}"));
            }
            line.push_str(&format!("; shown to the program as {windows}"));
            line
        }
    }
}

fn cpu_line(system: &System) -> String {
    let name = system.cpu.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or("model unknown");
    match system.logical_processors {
        Some(n) => format!("cpu            {name}, {n} logical processors"),
        None => format!("cpu            {name}"),
    }
}

fn memory_line(system: &System) -> String {
    match system.memory {
        Some((physical, commit)) => format!(
            "memory         {} MB of RAM; commit limit {} MB (RAM and page file)",
            physical >> 20,
            commit >> 20
        ),
        None => "memory         unknown".to_owned(),
    }
}

/// Whether a variable's value is (or holds) a path, which may name the user.
fn is_path(value: &str) -> bool {
    value.contains(['\\', '/']) || value.as_bytes().get(1) == Some(&b':')
}

/// `launch ...`: the run's options, and the `LARP_*` variables set, by name
/// and value except where the value is a path.
fn launch_line(options: &str, env: &[(String, String)]) -> String {
    let mut vars: Vec<String> = env
        .iter()
        .filter(|(name, _)| name.starts_with("LARP_"))
        .map(|(name, value)| if is_path(value) { format!("{name}=<path>") } else { format!("{name}={value}") })
        .collect();
    vars.sort();
    let vars = if vars.is_empty() { "no LARP_* variable set".to_owned() } else { vars.join(" ") };
    format!("launch         {options}; {vars}")
}

/// The header's lines, in the order they are said.
fn lines(build: &str, commit: &str, exe: Option<(u64, [u8; 32])>, system: &System, options: &str, env: &[(String, String)]) -> Vec<String> {
    vec![
        larp_line(build, commit),
        exe_line(exe),
        os_line(system),
        cpu_line(system),
        memory_line(system),
        launch_line(options, env),
    ]
}

/// Says the header, and keeps the build's line for the summary of a run
/// that crashes. `options` are `larp run`'s own, in words.
pub fn print(options: &str) {
    let exe = std::env::current_exe().ok();
    let env: Vec<(String, String)> = std::env::vars_os()
        .map(|(name, value)| (name.to_string_lossy().into_owned(), value.to_string_lossy().into_owned()))
        .collect();
    let system = system();
    larp_core::runinfo::set("larp", format!("build {} ({}), commit {}", build_name(), flavor(build_name()), commit()));
    for line in lines(build_name(), commit(), exe.as_deref().and_then(hash_file), &system, options, &env) {
        println!("{line}");
    }
}

/// A file's size and SHA-256, read in bounded chunks rather than into a file-sized allocation.
fn hash_file(path: &Path) -> Option<(u64, [u8; 32])> {
    hash_reader(std::fs::File::open(path).ok()?)
}

/// SHA-256 for a reader. Its only input buffer is 64 KiB, independent of file size.
fn hash_reader(mut reader: impl Read) -> Option<(u64, [u8; 32])> {
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut bytes = 0u64;
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        if read == 0 {
            break;
        }
        bytes = bytes.checked_add(read as u64)?;
        hasher.update(&buffer[..read]);
    }
    Some((bytes, hasher.finish()))
}

/// SHA-256 (FIPS 180-4), for the program's own file only: the published
/// releases are listed by this hash, and the workspace has no crate for it.
fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finish()
}

struct Sha256 {
    state: [u32; 8],
    length: u64,
    tail: [u8; 64],
    tail_len: usize,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            length: 0,
            tail: [0; 64],
            tail_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.tail_len != 0 {
            let count = (64 - self.tail_len).min(data.len());
            self.tail[self.tail_len..self.tail_len + count].copy_from_slice(&data[..count]);
            self.tail_len += count;
            data = &data[count..];
            if self.tail_len == 64 {
                sha256_block(&mut self.state, &self.tail);
                self.tail_len = 0;
            } else {
                return;
            }
        }

        let mut blocks = data.chunks_exact(64);
        for block in &mut blocks {
            let block: &[u8; 64] = block.try_into().expect("SHA-256 blocks are 64 bytes");
            sha256_block(&mut self.state, block);
        }
        let remainder = blocks.remainder();
        self.tail[..remainder.len()].copy_from_slice(remainder);
        self.tail_len = remainder.len();
    }

    fn finish(mut self) -> [u8; 32] {
        let bit_len = self.length.wrapping_mul(8);
        self.tail[self.tail_len] = 0x80;
        self.tail_len += 1;
        if self.tail_len > 56 {
            self.tail[self.tail_len..].fill(0);
            sha256_block(&mut self.state, &self.tail);
            self.tail = [0; 64];
            self.tail_len = 0;
        }
        self.tail[self.tail_len..56].fill(0);
        self.tail[56..64].copy_from_slice(&bit_len.to_be_bytes());
        sha256_block(&mut self.state, &self.tail);

        let mut out = [0u8; 32];
        for (bytes, word) in out.chunks_exact_mut(4).zip(self.state) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

fn sha256_block(state: &mut [u32; 8], block: &[u8; 64]) {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut w = [0u32; 64];
    for (word, bytes) in w.iter_mut().zip(block.chunks_exact(4)) {
        *word = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *s = s.wrapping_add(v);
    }
}

#[cfg(windows)]
fn system() -> System {
    use std::ffi::{CStr, c_char};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    /// `RTL_OSVERSIONINFOW`.
    #[repr(C)]
    struct OsVersion {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersion) -> i32;
    }
    let mut version =
        OsVersion { size: size_of::<OsVersion>() as u32, major: 0, minor: 0, build: 0, platform: 0, service_pack: [0; 128] };
    // SAFETY: fills the structure, whose size it is told.
    let windows = (unsafe { RtlGetVersion(&mut version) } >= 0).then_some((version.major, version.minor, version.build));

    // SAFETY: plain lookups in ntdll, always loaded; Wine's exports take no
    // arguments or two places for a pointer each, and return strings that
    // live as long as the process.
    let wine = unsafe {
        let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        let text = |p: *const c_char| (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned());
        let lookup = |name: &CStr| if ntdll.is_null() { None } else { GetProcAddress(ntdll, name.as_ptr().cast()) };
        if !larp_core::wine::on_wine() {
            None
        } else if let Some(f) = lookup(c"wine_get_version") {
            type Get = unsafe extern "C" fn() -> *const c_char;
            type GetHost = unsafe extern "C" fn(*mut *const c_char, *mut *const c_char);
            let version = text(std::mem::transmute::<_, Get>(f)()).unwrap_or_else(|| "version unknown".to_owned());
            let build_id = lookup(c"wine_get_build_id").and_then(|f| text(std::mem::transmute::<_, Get>(f)()));
            let host = lookup(c"wine_get_host_version").and_then(|f| {
                let (mut system, mut release) = (std::ptr::null(), std::ptr::null());
                std::mem::transmute::<_, GetHost>(f)(&mut system, &mut release);
                Some((text(system)?, text(release)?))
            });
            Some(Wine {
                version,
                build_id,
                host,
            })
        } else {
            // The version exports were hidden, but the independent kernel32
            // Wine marker is still present.
            Some(Wine { version: "unknown (Wine version export hidden)".to_owned(), build_id: None, host: None })
        }
    };

    // SAFETY: fills the structure, whose size it is told.
    let memory = unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut status) != 0).then_some((status.ullTotalPhys, status.ullTotalPageFile))
    };
    System {
        windows,
        wine,
        cpu: larp_gpu::hwinfo::cpu_name(),
        logical_processors: std::thread::available_parallelism().ok().map(std::num::NonZeroUsize::get),
        memory,
    }
}

#[cfg(not(windows))]
fn system() -> System {
    System {
        cpu: larp_gpu::hwinfo::cpu_name(),
        logical_processors: std::thread::available_parallelism().ok().map(std::num::NonZeroUsize::get),
        ..System::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(hash: [u8; 32]) -> String {
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_matches_the_standard_vectors() {
        assert_eq!(hex(sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            hex(sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // A million 'a': many blocks, and a tail that is not a block's start.
        assert_eq!(
            hex(sha256(&vec![b'a'; 1_000_000])),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        // 55, 56 and 64 bytes: the padding's three cases.
        assert_eq!(hex(sha256(&[b'a'; 55])), "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318");
        assert_eq!(hex(sha256(&[b'a'; 56])), "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a");
        assert_eq!(hex(sha256(&[b'a'; 64])), "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb");
    }

    #[test]
    fn the_build_names_its_release_line() {
        assert_eq!(flavor("v1.3.0-amd"), "AMD build");
        assert_eq!(flavor("v1.2.6-rc.2-AMD"), "AMD build");
        assert_eq!(flavor("linux-v1.3.0"), "Linux build");
        assert_eq!(flavor("nv-v1.1.9"), "NVIDIA build");
        assert_eq!(flavor("v1.1.8-NVIDIA"), "NVIDIA build");
        assert_eq!(flavor("dev"), "a development build, not a release");
        // No guess where the name does not say: `v1.2.6-rc.2` is not "an NVIDIA build".
        assert_eq!(flavor("v1.2.6-rc.2"), "release line not named by the build");
        // A word inside another is not the word.
        assert_eq!(flavor("v2-envy"), "release line not named by the build");
    }

    #[test]
    fn the_header_starts_with_the_build_and_names_the_system() {
        let system = System {
            windows: Some((10, 0, 26100)),
            wine: None,
            cpu: Some("AMD Ryzen 7 7800X3D 8-Core Processor".to_owned()),
            logical_processors: Some(16),
            memory: Some((32 << 30, 40 << 30)),
        };
        let env = [
            ("LARP_PROMPTS".to_owned(), "keys".to_owned()),
            ("PATH".to_owned(), r"C:\Windows".to_owned()),
            ("LARP_DATA_DIR".to_owned(), r"D:\Users\Somebody\Larp\data".to_owned()),
            ("LARP_CONTROLS".to_owned(), "mnk".to_owned()),
        ];
        let lines = lines("v1.3.0-amd", "0123456789ab", Some((3, sha256(b"abc"))), &system, "--console series-s --execute", &env);
        assert_eq!(
            lines,
            [
                "larp           build v1.3.0-amd (AMD build), commit 0123456789ab",
                "exe            larp.exe 3 bytes, SHA-256 ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                "os             Windows 10.0 build 26100",
                "cpu            AMD Ryzen 7 7800X3D 8-Core Processor, 16 logical processors",
                "memory         32768 MB of RAM; commit limit 40960 MB (RAM and page file)",
                "launch         --console series-s --execute; LARP_CONTROLS=mnk LARP_DATA_DIR=<path> LARP_PROMPTS=keys",
            ]
        );
        // Every line keeps the log's column: a name, then text from column 16.
        for line in &lines {
            assert!(line.len() > 15 && line.as_bytes()[14] == b' ' && line.as_bytes()[15] != b' ', "{line}");
        }
        // No path from the environment, so no user name with it.
        assert!(!lines.join("\n").contains("Somebody"));
    }

    struct InterruptOnce<R> {
        inner: R,
        interrupted: bool,
    }

    impl<R: std::io::Read> std::io::Read for InterruptOnce<R> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            self.inner.read(buffer)
        }
    }

    #[test]
    fn hash_reader_retries_interrupted_reads() {
        let data = b"interrupted reads are transient";
        let reader = InterruptOnce {
            inner: std::io::Cursor::new(data),
            interrupted: false,
        };
        let (bytes, hash) = hash_reader(reader).unwrap();
        assert_eq!(bytes, data.len() as u64);
        assert_eq!(hash, sha256(data));
    }

    #[test]
    fn sha256_streams_across_arbitrary_chunk_boundaries() {
        let data: Vec<u8> = (0usize..(2 * 64 * 1024 + 129))
            .map(|i| (i as u8).wrapping_mul(37))
            .collect();
        for len in [
            0,
            1,
            55,
            56,
            57,
            63,
            64,
            65,
            119,
            120,
            121,
            127,
            128,
            129,
            4097,
            data.len(),
        ] {
            let input = &data[..len];
            let expected = sha256(input);
            for chunk_size in [1, 7, 55, 63, 64, 65, 255, 1024, 4096] {
                let mut hasher = Sha256::new();
                for chunk in input.chunks(chunk_size) {
                    hasher.update(chunk);
                }
                assert_eq!(
                    hasher.finish(),
                    expected,
                    "length {len}, chunk size {chunk_size}"
                );
            }
        }

        let (bytes, hash) = hash_reader(std::io::Cursor::new(&data)).unwrap();
        assert_eq!(bytes, data.len() as u64);
        assert_eq!(hash, sha256(&data));
    }

    #[test]
    #[ignore = "manual 32 MiB warm-cache hash_file comparison; run with --ignored --nocapture"]
    fn hash_file_streaming_benchmark() {
        use std::io::Write;
        use std::time::{Duration, Instant};

        let path =
            std::env::temp_dir().join(format!("larp-header-hash-{}.bin", std::process::id()));
        let mut file = std::fs::File::create(&path).unwrap();
        let block = [0x5au8; 64 * 1024];
        for _ in 0..512 {
            file.write_all(&block).unwrap();
        }
        drop(file);

        let mut streaming = [Duration::ZERO; 3];
        let mut read_all = [Duration::ZERO; 3];
        for round in 0..3 {
            if round % 2 == 0 {
                let started = Instant::now();
                let streamed = hash_file(&path).unwrap();
                streaming[round] = started.elapsed();

                let started = Instant::now();
                let bytes = std::fs::read(&path).unwrap();
                let all = (bytes.len() as u64, sha256(&bytes));
                read_all[round] = started.elapsed();
                assert_eq!(streamed, all);
            } else {
                let started = Instant::now();
                let bytes = std::fs::read(&path).unwrap();
                let all = (bytes.len() as u64, sha256(&bytes));
                read_all[round] = started.elapsed();

                let started = Instant::now();
                let streamed = hash_file(&path).unwrap();
                streaming[round] = started.elapsed();
                assert_eq!(streamed, all);
            }
        }
        let _ = std::fs::remove_file(&path);
        streaming.sort_unstable();
        read_all.sort_unstable();
        let to_ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
        println!(
            "32 MiB ({} bytes), warm-cache: streaming min/median/max {:.2}/{:.2}/{:.2} ms; read-all min/median/max {:.2}/{:.2}/{:.2} ms",
            512 * 64 * 1024,
            to_ms(streaming[0]),
            to_ms(streaming[1]),
            to_ms(streaming[2]),
            to_ms(read_all[0]),
            to_ms(read_all[1]),
            to_ms(read_all[2]),
        );
    }

    #[test]
    fn the_os_line_names_wine_and_its_host() {
        let mut system = System {
            windows: Some((10, 0, 19045)),
            wine: Some(Wine {
                version: "10.0".to_owned(),
                build_id: Some("wine-10.0-proton-12".to_owned()),
                host: Some(("Linux".to_owned(), "6.12.9".to_owned())),
            }),
            ..System::default()
        };
        assert_eq!(
            os_line(&system),
            "os             Wine 10.0 (wine-10.0-proton-12) on Linux 6.12.9; shown to the program as Windows 10.0 build 19045"
        );
        system.wine = Some(Wine { version: "9.0".to_owned(), build_id: Some("9.0".to_owned()), host: None });
        assert_eq!(os_line(&system), "os             Wine 9.0; shown to the program as Windows 10.0 build 19045");
    }

    #[test]
    fn what_the_system_does_not_say_is_said_as_unknown() {
        let lines = lines("dev", "unknown", None, &System::default(), "no option", &[]);
        assert_eq!(
            lines,
            [
                "larp           build dev (a development build, not a release), commit unknown",
                "exe            larp.exe could not be read for its SHA-256",
                "os             version unknown",
                "cpu            model unknown",
                "memory         unknown",
                "launch         no option; no LARP_* variable set",
            ]
        );
    }

    #[test]
    fn this_machine_gives_every_fact() {
        let system = system();
        assert!(system.logical_processors.is_some_and(|n| n > 0));
        #[cfg(windows)]
        {
            assert!(system.windows.is_some_and(|(major, _, build)| major >= 6 && build > 0));
            assert!(system.memory.is_some_and(|(physical, commit)| physical > 0 && commit > 0));
        }
        #[cfg(target_arch = "x86_64")]
        assert!(system.cpu.is_some_and(|name| !name.is_empty() && !name.contains("  ")));
    }
}
