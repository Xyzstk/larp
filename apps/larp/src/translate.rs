//! The offline batch: every shader found goes through the translator, and
//! what it cannot handle yet is tallied (decision 0003).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use larp_shader::emit::host::{self, Host};
use larp_shader::emit::{self, validator::Validator};
use larp_shader::structure::{self, Atom, LaneExit};
use larp_shader::{
    Container, FourCC, HwStage, NativeProgram, RootType, ShaderError, ir, native_programs,
};
use larp_shader::{io, resource};

use crate::shader::{MAX_FILE, Source, sources, visit_containers};
use larp_hle::modules::d3d12x::shader_replace;

/// Visit local shader inputs without loading a graphics host or touching a cache.
pub(crate) fn discover_preparable_shaders(paths: &[PathBuf]) -> Result<()> {
    scan_preparable_shaders(paths, |_| {}).map(|_| ())
}

pub(crate) fn prepare_shaders(
    paths: &[PathBuf],
    title_dir: &Path,
    console: Option<crate::Console>,
) -> Result<()> {
    use anyhow::Context as _;
    let manifest = title_dir.join("MicrosoftGame.config");
    let manifest_text = std::fs::read_to_string(&manifest)
        .with_context(|| format!("reading title manifest {}", manifest.display()))?;
    let title = larp_hle::runtime::Title::from_manifest(&manifest_text);
    anyhow::ensure!(title.id != 0, "title manifest has no usable title ID");
    let cfg = larp_core::Config::load()?;
    let title_data = cfg.data_dir.join(format!("{:08X}", title.id));
    let settings = title_data.join("settings.ini");
    let _ = crate::run::menu_choices_from_settings(&settings, None, None);
    larp_hle::runtime::set_title(larp_hle::runtime::Title {
        storage: title_data.join("storage"),
        ..title
    });
    let console = crate::run::console_of_run(console, &settings);
    larp_hle::console::set(match console {
        crate::Console::SeriesX => larp_hle::console::Console::SeriesX,
        crate::Console::SeriesS => larp_hle::console::Console::SeriesS,
    });
    crate::open_shader_replacements()?;

    let dir = cfg.effective_cache_subdir("shaders");
    let cache = larp_gpu::shader_cache::OfflineShaderCache::open(dir.clone())?;
    println!(
        "shader cache: title {:08X}; {}; ordinary shader.dxil entries only",
        larp_hle::runtime::title().id, dir.display()
    );
    let mut failures = 0usize;
    let scanned = scan_preparable_shaders(paths, |bytes| {
        if let Err(error) = cache.prepare(bytes) {
            failures = failures.saturating_add(1);
            if failures == 1 {
                eprintln!("shader cache: first preparation error: {error}");
            }
        }
    })?;
    let (hits, written) = cache.stats();
    println!("shader cache: {hits} already present, {written} published, {failures} failed");
    anyhow::ensure!(scanned.unique != 0, "no matching shader containers found");
    anyhow::ensure!(
        failures == 0 && scanned.incomplete == 0,
        "shader cache preparation incomplete: {failures} translation/write failures, {} unread or oversized inputs",
        scanned.incomplete
    );
    Ok(())
}

mod input;
mod known;

struct Discovery {
    unique: usize,
    incomplete: usize,
}

fn scan_preparable_shaders(paths: &[PathBuf], prepare: impl FnMut(&[u8])) -> Result<Discovery> {
    scan_but(paths, MAX_FILE, known::holds_no_shader, prepare)
}

/// Reads every file in `paths` but those that `holds_no_shader` answers for. A
/// file that is itself in `paths` is read in any case. One of more than `most`
/// bytes counts as one whose shaders are missing.
fn scan_but(
    paths: &[PathBuf],
    most: u64,
    holds_no_shader: impl Fn(&Path, u64) -> bool,
    mut prepare: impl FnMut(&[u8]),
) -> Result<Discovery> {
    // Keep at most one candidate file, one unpacked record and the hash set in memory.
    let mut probe = input::Probe::default();
    let mut seen = HashSet::new();
    let mut files = 0usize;
    let mut duplicates = 0usize;
    let mut ignored = 0usize;
    let mut incomplete = 0usize;
    let mut read_bytes = 0u64;
    // Files left out, and their bytes.
    let mut left_out = (0usize, 0u64);
    let mut last_report = std::time::Instant::now();
    for root in paths {
        let metadata = std::fs::symlink_metadata(root)
            .map_err(|error| anyhow::anyhow!("cannot inspect input {}: {error}", root.display()))?;
        anyhow::ensure!(metadata.is_file() || metadata.is_dir(),
            "input must be a regular file or directory: {}", root.display());
        for entry in walkdir::WalkDir::new(root).follow_root_links(false).sort_by_file_name() {
            let Ok(entry) = entry else {
                incomplete = incomplete.saturating_add(1);
                continue;
            };
            if entry.file_type().is_dir() {
                continue;
            }
            if !entry.file_type().is_file() {
                ignored = ignored.saturating_add(1);
                continue;
            }
            let metadata = entry.metadata().ok();
            // Before the limit on the size, which many of these are above.
            if let Some(size) = metadata.as_ref().map(|m| m.len())
                && entry.depth() != 0
                && holds_no_shader(entry.path(), size)
            {
                left_out = (left_out.0 + 1, left_out.1 + size);
                continue;
            }
            let examined = metadata.and_then(|metadata| {
                if metadata.len() > most {
                    return None;
                }
                let file = std::fs::File::open(entry.path()).ok()?;
                probe.read(file, metadata.len(), most).ok()
            });
            let Some(input) = examined else {
                incomplete = incomplete.saturating_add(1);
                continue;
            };
            files = files.saturating_add(1);
            read_bytes = read_bytes.saturating_add(input.bytes_read);
            if let Some(data) = input.candidate {
                duplicates =
                    duplicates.saturating_add(discover_unique(&data, &mut seen, &mut prepare));
            }
            if last_report.elapsed().as_secs() >= 2 {
                println!("containers   scanning: {files} files, {} unique", seen.len());
                last_report = std::time::Instant::now();
            }
        }
    }
    if left_out.0 != 0 {
        println!(
            "containers   {} files of the game without shaders not read, {} MB",
            left_out.0,
            left_out.1 / 1_000_000
        );
    }
    println!(
        "containers   {} unique, {duplicates} duplicates; {files} files, {ignored} ignored, {incomplete} unread or oversized, {read_bytes} bytes read",
        seen.len()
    );
    Ok(Discovery { unique: seen.len(), incomplete })
}

fn discover_unique(
    data: &[u8],
    seen: &mut HashSet<blake3::Hash>,
    mut prepare: impl FnMut(&[u8]),
) -> usize {
    let mut duplicates = 0usize;
    visit_containers(data, |raw| {
        if seen.insert(blake3::hash(raw)) {
            prepare(raw);
        } else {
            duplicates = duplicates.saturating_add(1);
        }
    });
    duplicates
}

#[cfg(test)]
mod discovery_tests {
    use super::*;


    #[test]
    fn discovery_prepares_generated_packed_shader_before_raw_and_dedups_padding() {
        let ps = host::stub_ps();
        let vs = host::stub_vs(&ps).expect("vertex stub for the generated pixel shader");
        for shader in [&ps, &vs] {
            let parsed = Container::parse(&shader.dxil).expect("generated shader container");
            assert!(parsed.part(FourCC::DXIL).is_some());
        }

        let mut padded = ps.dxil.clone();
        padded.extend([0u8; 19]);
        // A raw DEFLATE stream with one final stored block. It makes the
        // genuine DXBC bytes visible to the raw scanner as well as the
        // packed reader, without adding a test compressor dependency.
        let len = u16::try_from(padded.len()).expect("one stored fixture block");
        let record_len = u32::from(len) + 17; // 12-byte record fields + 5-byte block header
        let mut archive = b"SGD5\x00\x32".to_vec();
        archive.extend(record_len.to_le_bytes());
        archive.extend([0xe7, 0xdc, 0x0d, 0x00]);
        archive.extend(record_len.to_le_bytes());
        archive.extend(u32::from(len).to_le_bytes());
        archive.push(1);
        archive.extend(len.to_le_bytes());
        archive.extend((!len).to_le_bytes());
        archive.extend(padded);

        // Visit the packed pixel shader before the vertex shader even
        // though the raw vertex bytes precede SGD5 in the input.
        let input = [vs.dxil.as_slice(), archive.as_slice(), ps.dxil.as_slice()].concat();
        let mut seen = HashSet::new();
        let mut prepared = Vec::new();
        let duplicates = discover_unique(&input, &mut seen, |bytes| prepared.push(bytes.to_vec()));
        assert_eq!(duplicates, 2, "stored pixel shader plus its standalone raw copy");
        assert_eq!(prepared, [ps.dxil, vs.dxil]);
        assert_eq!(seen.len(), 2);
    }

    /// A game folder with a known file, the same file changed, and one that was
    /// added: only the first is left out, and nothing that is read is missed.
    #[test]
    fn only_a_known_file_without_shaders_is_left_out_of_a_folder() {
        // Small enough to be a whole container.
        let shader = |n: u8| {
            let mut raw = vec![0u8; 32];
            raw[..4].copy_from_slice(b"DXBC");
            raw[4] = n;
            raw[24] = 32;
            raw
        };
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("larp-scan-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(dir.join("pack/mod")).unwrap();
        // The known file's bytes hold a marker, so that reading it would show.
        let known = [shader(1), vec![0; 68]].concat();
        for (name, bytes) in [
            ("levels.rpf", known.clone()),
            ("pack/levels.rpf", [known.as_slice(), &[0]].concat()),
            ("pack/mod/added.rpf", shader(2)),
            ("game.exe", shader(3)),
        ] {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        let is_known = |path: &Path, size: u64| size == 100 && path.extension().is_some_and(|e| e == "rpf");
        // What is found, and how many files are above the limit on the size.
        let found_under = |most, paths: &[PathBuf], known: &dyn Fn(&Path, u64) -> bool| {
            let mut found = Vec::new();
            let scanned = scan_but(paths, most, known, |raw| found.push(raw[4])).unwrap();
            assert_eq!(scanned.unique, found.len());
            found.sort_unstable();
            (found, scanned.incomplete)
        };
        let found = |paths: &[PathBuf], known: &dyn Fn(&Path, u64) -> bool| {
            let (found, above) = found_under(1000, paths, known);
            assert_eq!(above, 0);
            found
        };
        let folder = [dir.clone()];
        // 1 is found in the changed copy only.
        assert_eq!(found(&folder, &is_known), [1, 2, 3]);
        std::fs::remove_file(dir.join("pack/levels.rpf")).unwrap();
        assert_eq!(found(&folder, &is_known), [2, 3]);
        assert_eq!(found(&folder, &|_, _| false), [1, 2, 3]);
        // A known file above the limit is not one whose shaders are missing.
        assert_eq!(found_under(99, &folder, &is_known), (vec![2, 3], 0));
        assert_eq!(found_under(99, &folder, &|_, _| false), (vec![2, 3], 1));
        // Asked for by name, it is read.
        assert_eq!(found(&[dir.join("levels.rpf")], &is_known), [1]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn streamed_discovery_matches_source_list_across_dense_and_malformed_inputs() {
        let make = |n: u32| {
            let mut raw = vec![0u8; 48];
            raw[..4].copy_from_slice(b"DXBC");
            raw[4..8].copy_from_slice(&n.to_le_bytes());
            raw[24..28].copy_from_slice(&48u32.to_le_bytes());
            raw[28] = 1;
            raw[32] = 36;
            raw[36..40].copy_from_slice(b"TEST");
            raw[40] = 4;
            raw
        };
        let mut data = b"DXBC invalid".to_vec();
        for n in 0..1024 {
            data.extend(make(n % 31));
            if n % 17 == 0 {
                data.extend_from_slice(b"DXBC truncated");
            }
        }
        let mut expected = Vec::new();
        for bytes in sources(&data).iter().filter_map(Source::bytes) {
            if let Ok(c) = Container::parse(&bytes) {
                expected.push(c.raw.to_vec());
            }
        }
        let mut actual = Vec::new();
        visit_containers(&data, |raw| actual.push(raw.to_vec()));
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 1024);
        let mut unique = Vec::new();
        let duplicates = discover_unique(&data, &mut HashSet::new(), |raw| unique.push(raw.to_vec()));
        assert_eq!(duplicates, 1024 - 31);
        assert_eq!(unique, (0..31).map(make).collect::<Vec<_>>());
    }

    #[test]
    fn bounded_probe_preserves_packed_before_raw_order_and_duplicate_fallback() {
        let mut raw = [0u8; 32];
        raw[..4].copy_from_slice(b"DXBC");
        raw[24] = 32;
        // A stored shader may precede the file's SGD5 marker; offsets and padding
        // alone cannot establish that the earlier bytes were irrelevant.
        let packed = b"\x00\x32\x17\0\0\0\xe7\xdc\x0d\0\x17\0\0\0\x20\0\0\0\x73\x89\x70\x72\x66\xc0\x02\x14\xa0\x34\x00";
        let mut file = vec![b'X'; 2 << 20];
        file[64..64 + packed.len()].copy_from_slice(packed);
        file[1 << 20..(1 << 20) + raw.len()].copy_from_slice(&raw);
        let mut probe = input::Probe::default();
        for packed_file in [false, true] {
            if packed_file {
                file[(1 << 20) + 99..(1 << 20) + 103].copy_from_slice(b"SGD5");
            }
            let size = file.len() as u64;
            let filtered = probe.read(std::io::Cursor::new(&file), size, size).unwrap();
            let scanned = |bytes: &[u8]| {
                let mut unique = Vec::new();
                let duplicates =
                    discover_unique(bytes, &mut HashSet::new(), |s| unique.push(s.to_vec()));
                (unique, duplicates)
            };
            let baseline = scanned(&file);
            assert_eq!(baseline, (vec![raw.to_vec()], usize::from(packed_file)));
            assert_eq!(scanned(&filtered.candidate.expect("raw shader")), baseline);
        }
    }

    #[test]
    fn discovery_counts_duplicates_across_raw_and_packed_inputs() {
        let mut shader = [0u8; 32];
        shader[..4].copy_from_slice(b"DXBC");
        shader[24] = 32;
        let archive = b"SGD5\x00\x32\x17\0\0\0\xe7\xdc\x0d\0\x17\0\0\0\x20\0\0\0\x73\x89\x70\x72\x66\xc0\x02\x14\xa0\x34\x00";

        let mut seen = HashSet::new();
        let mut prepared = Vec::new();
        assert_eq!(discover_unique(b"truncated DXBC", &mut seen, |_| panic!("invalid input")), 0);
        assert!(seen.is_empty());
        assert_eq!(discover_unique(&shader, &mut seen, |b| prepared.push(b.to_vec())), 0);
        assert_eq!(seen.len(), 1);
        assert_eq!(discover_unique(archive, &mut seen, |_| panic!("duplicate input")), 1);
        assert_eq!(prepared, [shader]);
    }
}

#[derive(Default)]
struct Tally {
    containers: usize,
    duplicates: usize,
    programs: usize,
    translated: usize,
    instructions: usize,
    structured: usize,
    vector: usize,
    guarded: usize,
    /// Guards that read a mask the pass cannot see into.
    opaque: usize,
    lane_branches: usize,
    uniform_branches: usize,
    tracked: usize,
    loaded: usize,
    built: usize,
    constant: usize,
    /// Descriptors and scalar accesses with a computed address term.
    dynamic: usize,
    scalar: usize,
    used: usize,
    /// Used-resource entries whose root parameter no descriptor traces
    /// to, by resource and root type.
    untraced_used: BTreeMap<String, usize>,
    /// Root parameters descriptors trace to that no used entry names.
    unlisted: usize,
    /// Vertex and pixel programs, and those whose I/O was raised.
    io_programs: usize,
    io_raised: usize,
    interpolated: usize,
    vertex_values: usize,
    /// Exports by target kind.
    exports: BTreeMap<&'static str, usize>,
    /// Exports still packed as f16 pairs after the export patch.
    compressed: usize,
    /// Vertex and pixel programs every earlier stage handled, and how far
    /// emission got with them.
    emit_programs: usize,
    emitted: usize,
    validated: usize,
    pipelines: usize,
    /// The same for compute programs.
    cs_programs: usize,
    cs_emitted: usize,
    cs_validated: usize,
    cs_pipelines: usize,
    /// The same for mesh programs.
    ms_programs: usize,
    ms_emitted: usize,
    ms_validated: usize,
    ms_pipelines: usize,
    /// Programs whose code was replaced by our own (`shader_replace`).
    replaced: usize,
    /// Pixel programs emitted whose killed lanes go on with their quad, their kills (a quad
    /// without a live lane leaves there; every lane goes on), and those translated with
    /// killed lanes leaving at the kill, as before (`structure::without_live_quads`).
    live_quads: usize,
    live_quad_kills: [usize; 2],
    live_quads_before: usize,
    /// Compute programs emitted as console waves in two host waves that meet around their LDS
    /// accesses (`emit::HostShader::lds_meetings`), and their meetings made and left out.
    lds_split: usize,
    lds_meetings: [usize; 2],
    /// Reason → programs stopped by it, and the first one.
    failed: BTreeMap<String, (usize, String)>,
    /// With `--list`: one line per program and outcome.
    list: bool,
    lines: Vec<String>,
}

impl Tally {
    fn fail(&mut self, reason: String, example: impl FnOnce() -> String) {
        if self.list {
            let e = example();
            self.lines.push(format!("{e}  {reason}"));
            self.failed.entry(reason).or_insert((0, e)).0 += 1;
            return;
        }
        self.failed
            .entry(reason)
            .or_insert_with(|| (0, example()))
            .0 += 1;
    }

    fn merge(&mut self, other: Tally) {
        self.containers += other.containers;
        self.duplicates += other.duplicates;
        self.programs += other.programs;
        self.translated += other.translated;
        self.instructions += other.instructions;
        self.structured += other.structured;
        self.vector += other.vector;
        self.guarded += other.guarded;
        self.opaque += other.opaque;
        self.lane_branches += other.lane_branches;
        self.uniform_branches += other.uniform_branches;
        self.tracked += other.tracked;
        self.loaded += other.loaded;
        self.built += other.built;
        self.constant += other.constant;
        self.dynamic += other.dynamic;
        self.scalar += other.scalar;
        self.used += other.used;
        for (k, n) in other.untraced_used {
            *self.untraced_used.entry(k).or_default() += n;
        }
        self.unlisted += other.unlisted;
        self.io_programs += other.io_programs;
        self.io_raised += other.io_raised;
        self.interpolated += other.interpolated;
        self.vertex_values += other.vertex_values;
        self.compressed += other.compressed;
        self.emit_programs += other.emit_programs;
        self.emitted += other.emitted;
        self.validated += other.validated;
        self.pipelines += other.pipelines;
        self.cs_programs += other.cs_programs;
        self.cs_emitted += other.cs_emitted;
        self.cs_validated += other.cs_validated;
        self.cs_pipelines += other.cs_pipelines;
        self.ms_programs += other.ms_programs;
        self.ms_emitted += other.ms_emitted;
        self.ms_validated += other.ms_validated;
        self.ms_pipelines += other.ms_pipelines;
        self.replaced += other.replaced;
        self.live_quads += other.live_quads;
        self.live_quad_kills[0] += other.live_quad_kills[0];
        self.live_quad_kills[1] += other.live_quad_kills[1];
        self.live_quads_before += other.live_quads_before;
        self.lds_split += other.lds_split;
        self.lds_meetings[0] += other.lds_meetings[0];
        self.lds_meetings[1] += other.lds_meetings[1];
        for (k, n) in other.exports {
            *self.exports.entry(k).or_default() += n;
        }
        self.lines.extend(other.lines);
        for (reason, (n, example)) in other.failed {
            self.failed.entry(reason).or_insert((0, example)).0 += n;
        }
    }
}

/// The optional checks after emission, one set per thread.
struct Checks {
    validator: Option<Validator>,
    host: Option<(Host, emit::HostShader)>,
}

pub fn run(
    paths: Vec<PathBuf>,
    validate: bool,
    pipelines: bool,
    list: bool,
    jobs: Option<usize>,
) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    // As the layer does, with our replacements (`shader_replace`).
    crate::open_shader_replacements()?;
    // `LARP_HOST_MAX_WAVE=32`: translate as for a host whose waves have
    // at most 32 lanes (as the runtime does on such a card).
    if let Some(n) = host_max_wave_from_env(std::env::var("LARP_HOST_MAX_WAVE").ok().as_deref()) {
        larp_shader::emit::set_host_max_wave(n);
    }
    let nvidia = std::env::var("LARP_HOST_NVIDIA").ok().is_some_and(|v| {
        let s = v.trim();
        s == "1" || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true")
    });
    larp_shader::emit::set_host_nvidia(nvidia);
    // `LARP_HOST_INTEL=1`: translate as for an Intel card (under Windows its forms are on,
    // `larp_shader::emit::intel_forms`, and `LARP_NO_LIVE_QUADS` takes its default there).
    if std::env::var("LARP_HOST_INTEL").ok().is_some_and(|v| {
        let s = v.trim();
        s == "1" || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true")
    }) {
        larp_shader::emit::set_host_intel(true);
    }
    let dll = validate.then(Validator::default_path).flatten();
    if validate {
        Validator::load(dll.as_deref()).map_err(anyhow::Error::msg)?;
        println!(
            "validator    {}",
            dll.as_ref()
                .map_or("dxil.dll".into(), |p| p.display().to_string())
        );
    }
    let asked = larp_gpu::native16_env_override();
    let (checked, f32tof16) = if pipelines {
        let host = Host::new().map_err(anyhow::Error::msg)?;
        // As the runtime decides for its device; without one (no `--pipelines`) the card's own
        // f16 conversions stay off.
        let f16_conversion =
            larp_gpu::probe_device_f16_conversion(&host.device, None, host.f16_conversion(), asked);
        larp_shader::emit::set_host_f16_conversion(f16_conversion);
        if f16_conversion {
            println!("f16          by the card's own conversions (RADV under Wine)");
        }
        let native16 = larp_gpu::probe_device_native16(&host.device, None, asked);
        (Some(native16), Some(larp_gpu::probe_device_f32tof16(&host.device, None)))
    } else {
        (None, None)
    };
    if !larp_gpu::apply_host_native16(checked, asked)
        && asked == Some(true)
        && larp_shader::emit::native_f16_asked()
    {
        eprintln!("LARP_HOST_NATIVE16=1 ignored: the host device did not pass the check");
    }
    // Without a device, `LARP_HOST_F32TOF16=1` alone turns the host's conversion on.
    if !larp_gpu::apply_host_f32tof16(f32tof16) && larp_shader::emit::host_f32tof16_asked() {
        eprintln!("LARP_HOST_F32TOF16=1 ignored: the host device did not pass the check");
    }
    let threads =
        jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let seen = Mutex::new(HashSet::new());
    let total = Mutex::new(Tally::default());
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            let named = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    s.spawn(|| {
                        if cfg!(feature = "tracy") || larp_tracy::connected() {
                            let n = named.fetch_add(1, Ordering::Relaxed);
                            larp_tracy::thread_name(&format!("larp-translate-{n}"));
                        }
                        let mut t = Tally {
                            list,
                            ..Tally::default()
                        };
                        let mut checks = Checks {
                            validator: validate
                                .then(|| Validator::load(dll.as_deref()).ok())
                                .flatten(),
                            host: pipelines
                                .then(|| Host::new().ok().map(|h| (h, host::stub_ps())))
                                .flatten(),
                        };
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            translate(job, entry.path(), &seen, &mut t, &mut checks);
                        }
                        lock(&total).merge(t);
                    });
                }
            });
        }
    }
    let t = total.into_inner().unwrap_or_else(|e| e.into_inner());
    println!(
        "containers   {} ({} duplicates skipped)",
        t.containers, t.duplicates
    );
    println!(
        "programs     {} translated of {} ({} IR instructions)",
        t.translated, t.programs, t.instructions
    );
    println!(
        "structured   {} of {} ({} vector instructions, {} guarded, {} on opaque masks; \
         branches {} per lane, {} uniform)",
        t.structured,
        t.translated,
        t.vector,
        t.guarded,
        t.opaque,
        t.lane_branches,
        t.uniform_branches
    );
    println!(
        "resources    {} of {} tracked (descriptors {} loaded, {} built, {} constant; \
         {} scalar accesses; {} with a computed term)",
        t.tracked, t.translated, t.loaded, t.built, t.constant, t.scalar, t.dynamic
    );
    println!(
        "  used-resource entries {}: {} not traced {:?}; {} traced parameters not listed",
        t.used,
        t.untraced_used.values().sum::<usize>(),
        t.untraced_used,
        t.unlisted
    );
    println!(
        "I/O          {} of {} vertex and pixel programs raised ({} interpolations, \
         {} vertex values; exports {:?}, {} still f16 pairs)",
        t.io_raised, t.io_programs, t.interpolated, t.vertex_values, t.exports, t.compressed
    );
    println!(
        "DXIL         {} emitted of {} vertex and pixel programs; {} validated, {} pipelines",
        t.emitted, t.emit_programs, t.validated, t.pipelines
    );
    println!(
        "             {} emitted of {} compute programs; {} validated, {} pipelines",
        t.cs_emitted, t.cs_programs, t.cs_validated, t.cs_pipelines
    );
    println!(
        "             {} emitted of {} mesh programs; {} validated, {} pipelines",
        t.ms_emitted, t.ms_programs, t.ms_validated, t.ms_pipelines
    );
    println!(
        "live quads   {} pixel programs whose killed lanes go on with their quad ({} kills a quad \
         without a live lane leaves at, {} every lane goes on past; listed with --list); {} \
         translated with them leaving at the kill, as before",
        t.live_quads, t.live_quad_kills[0], t.live_quad_kills[1], t.live_quads_before
    );
    println!(
        "LDS meetings {} compute programs whose console waves are two host waves meeting around their \
         LDS accesses: {} meetings made, {} left out where no LDS write lies since they met (listed with --list)",
        t.lds_split, t.lds_meetings[0], t.lds_meetings[1]
    );
    let [_, refused, untranslated] = shader_replace::counts();
    println!(
        "replaced     {} programs by our own code; {refused} replacements refused, {untranslated} for programs that do not translate",
        t.replaced
    );
    let mut lines = t.lines;
    lines.sort();
    for l in lines {
        println!("{l}");
    }
    let mut failed: Vec<_> = t.failed.into_iter().collect();
    failed.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
    for (reason, (n, example)) in failed {
        println!("  {n:>7}  {reason}  (e.g. {example})");
    }
    Ok(())
}

fn translate(
    source: &Source,
    path: &Path,
    seen: &Mutex<HashSet<blake3::Hash>>,
    t: &mut Tally,
    checks: &mut Checks,
) {
    let example = || format!("{}{}", path.display(), source.label());
    let Some(bytes) = source.bytes() else {
        return t.fail("corrupt record".into(), example);
    };
    // The hash a run's log names the shader by (`hash=` in "first bind",
    // "shader does not translate", "host pipeline refused").
    let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
    let _zone = larp_tracy::zone!("translate (offline)", "{hash}");
    let example = || format!("{}{} #{hash}", path.display(), source.label());
    t.containers += 1;
    let Ok(container) = Container::parse(&bytes) else {
        return t.fail("no DXIL part (SM5 or older)".into(), example);
    };
    let Some(dxil) = container.part(FourCC::DXIL).map(|p| p.data) else {
        return t.fail("no DXIL part (SM5 or older)".into(), example);
    };
    // `~`: the hash of the code alone; containers that differ only around
    // it are translated once, the others listed as duplicates of it.
    let code = blake3::hash(dxil);
    let code8 = code.to_hex()[..8].to_owned();
    let example = || format!("{} ~{code8}", example());
    if !lock(seen).insert(code) {
        t.duplicates += 1;
        if t.list {
            t.lines.push(format!("{}  duplicate", example()));
        }
        return;
    }
    let programs = match native_programs(dxil) {
        Ok(p) => p,
        Err(e) => return t.fail(e.to_string(), example),
    };
    translate_programs(&container, &hash, emit::container_hash(&container), programs, &example, t, checks);
}

/// `hash64`: the container's hash as the layer takes it ([`emit::container_hash`]).
fn translate_programs(
    container: &Container,
    hash: &str,
    hash64: u64,
    programs: Vec<NativeProgram>,
    example: &dyn Fn() -> String,
    t: &mut Tally,
    checks: &mut Checks,
) {
    for mut p in programs {
        // As the layer does with `LARP_DEPTH_OF_FIELD` off (`emit::translate_native`).
        let left_out = emit::depth_of_field_left_out(hash64, &p);
        if let Some(in_focus) = emit::without_depth_of_field(hash64, &p) {
            p = in_focus;
        }
        if t.list && let Some(left_out) = left_out {
            let what = if left_out { "translated without its blur" } else { "not as expected, keeps its blur" };
            t.lines.push(format!("{} {:?}  {what}", example(), p.stage));
        }
        // A pixel program whose killed lanes go on with their quad and does not translate so:
        // once more with them leaving at the kill, as `emit::translate` does
        // (`structure::without_live_quads`).
        let mut first = Tally { list: t.list, ..Tally::default() };
        let emitted = translate_program(container, hash, &p, example, &mut first, checks);
        let quads = || {
            larp_shader::spill::build(&p).is_ok_and(|q| !structure::live_quad_sources(&q).is_empty())
        };
        if emitted || !quads() {
            t.merge(first);
            continue;
        }
        let mut again = Tally { list: t.list, ..Tally::default() };
        if structure::without_live_quads(|| translate_program(container, hash, &p, example, &mut again, checks)) {
            again.live_quads_before += 1;
            if again.list {
                // (the reason, and where: the example's offset)
                let why = first.failed.iter().next().map_or(String::new(), |(why, (_, e))| {
                    format!("{why}{}", e.rfind(" at 0x").map_or("", |at| &e[at..]))
                });
                again.lines.push(format!(
                    "{} {:?}  killed lanes leave at the kill, as before (going on with their quad: {why})",
                    example(),
                    p.stage
                ));
            }
        }
        t.merge(again);
    }
}

/// [`translate_programs`] of one program: whether it was emitted.
fn translate_program(
    container: &Container,
    hash: &str,
    p: &NativeProgram,
    example: &dyn Fn() -> String,
    t: &mut Tally,
    checks: &mut Checks,
) -> bool {
    let _zone = larp_tracy::zone!("translate program", "{:?}", p.stage);
    t.programs += 1;
    let mut emitted = false;
    match larp_shader::spill::build(p) {
        Ok(program) => {
            // Listed structure walks as host ray queries, as the layer translates them.
            let program = emit::sites::substituted(container, p, &program).unwrap_or(program);
            t.translated += 1;
            t.instructions += program.blocks.iter().map(|b| b.insts.len()).sum::<usize>();
            // Per-lane descriptors are traced on the per-lane form; its
            // failure is listed after the resources' and I/O's.
            let structured = structure::structure(&program);
            let lanes = structured.as_ref().ok();
            let res = match resource::track(&program, &p.layout, p.stage, lanes) {
                Ok(r) => {
                    tally_resources(p, &r, t);
                    Some(r)
                }
                Err(ShaderError::Unsupported { offset, what }) => {
                    t.fail(format!("resources: {what}"), || {
                        format!("{} {:?} at {offset:#x}", example(), p.stage)
                    });
                    None
                }
                Err(e) => {
                    t.fail(e.to_string(), || format!("{} {:?}", example(), p.stage));
                    None
                }
            };
            let graphics = matches!(p.stage, HwStage::Vs | HwStage::Ps);
            let compute = p.stage == HwStage::Cs;
            let mut raised = None;
            if graphics || compute || p.stage == HwStage::Ms {
                t.io_programs += usize::from(graphics);
                match io::raise(&program, p) {
                    Ok(r) => {
                        if graphics {
                            tally_io(&r, t);
                        }
                        raised = Some(r);
                    }
                    Err(ShaderError::Unsupported { offset, what }) => t
                        .fail(format!("I/O: {what}"), || {
                            format!("{} {:?} at {offset:#x}", example(), p.stage)
                        }),
                    Err(e) => t.fail(e.to_string(), || format!("{} {:?}", example(), p.stage)),
                }
            }
            let structured = match structured {
                Ok(s) => {
                    tally_structured(&program, &s, t);
                    Some(s)
                }
                Err(e) => {
                    let reason = match e {
                        ShaderError::Unsupported { what, .. } => format!("structure: {what}"),
                        ShaderError::Isa { reason, .. } => format!("structure: {reason}"),
                        e => e.to_string(),
                    };
                    t.fail(reason, || format!("{} {:?}", example(), p.stage));
                    None
                }
            };
            if let (Some(r), Some(i), Some(s)) = (res, raised, structured) {
                let label = || format!("{} {:?}", example(), p.stage);
                *counter(t, p.stage, 0) += 1;
                match emit::emit(container, p, &program, &s, &i, &r) {
                    Ok(mut shader) => {
                        *counter(t, p.stage, 1) += 1;
                        emitted = true;
                        // Kills whose killed lanes go on with their quad.
                        let [by_quad, on] = emit::live_quads_lowered();
                        if by_quad + on > 0 {
                            t.live_quads += 1;
                            t.live_quad_kills[0] += by_quad as usize;
                            t.live_quad_kills[1] += on as usize;
                            if t.list {
                                t.lines.push(format!(
                                    "{}  killed lanes go on with their quad: {by_quad} kills a quad without a live lane leaves at, {on} every lane goes on past",
                                    label()
                                ));
                            }
                        }
                        let [made, left] = shader.lds_meetings;
                        if made + left > 0 {
                            t.lds_split += 1;
                            t.lds_meetings[0] += made as usize;
                            t.lds_meetings[1] += left as usize;
                            if t.list {
                                t.lines.push(format!("{}  LDS meetings: {made} made, {left} left out", label()));
                            }
                        }
                        // As the layer does, our own code in place of
                        // the translation's; the checks below are then of it.
                        let replaced = shader_replace::stage_name(shader.stage)
                            .and_then(|stage| {
                                // This translation used the switches as set; while they move user
                                // data, the layer translates a replaced program with the console
                                // layout instead, and `apply` refuses this one.
                                let console = !larp_shader::emit::moves_user_data();
                                shader_replace::apply(hash, stage, &mut shader, console)
                            });
                        if let Some(file) = replaced {
                            t.replaced += 1;
                            if t.list {
                                t.lines.push(format!("{}  replaced by {}", label(), file.display()));
                            }
                        }
                        check(shader, t, checks, label);
                    }
                    Err(ShaderError::Unsupported { offset, what }) => t
                        .fail(format!("emit: {what}"), || {
                            format!("{} at {offset:#x}", label())
                        }),
                    Err(e) => t.fail(format!("emit: {e}"), label),
                }
            }
        }
        Err(e) => {
            let reason = match e {
                ShaderError::Unsupported { what, .. } => format!("unsupported: {what}"),
                e => e.to_string(),
            };
            t.fail(reason, || format!("{} {:?}", example(), p.stage));
        }
    }
    if !emitted && let Some(stage) = shader_replace::stage_name(p.stage) {
        // As the layer does: a replacement with an interface of its own made from the layout.
        let replaced = shader_replace::without_translation(hash, stage, p).and_then(|mut shader| {
            shader_replace::apply(hash, stage, &mut shader, true).map(|file| (shader, file))
        });
        match replaced {
            Some((shader, file)) => {
                t.replaced += 1;
                let label = || format!("{} {:?}", example(), p.stage);
                if t.list {
                    t.lines.push(format!("{}  replaced without a translation by {}", label(), file.display()));
                }
                check(shader, t, checks, label);
            }
            None => shader_replace::untranslated(hash, stage),
        }
    }
    emitted
}

/// Validates an emitted shader if asked to.
fn check(
    mut shader: emit::HostShader,
    t: &mut Tally,
    checks: &mut Checks,
    label: impl Fn() -> String,
) {
    if t.list && !shader.half_views.is_empty() {
        t.lines.push(format!(
            "{}  moves halves as unsigned integers through table places {:?} ({} accesses)",
            label(),
            shader.half_views,
            shader.half_accesses
        ));
    }
    if t.list && !shader.slot_views.is_empty() {
        t.lines.push(format!(
            "{}  takes as a view's slot alone the table entries (table, entry) {:?}",
            label(),
            shader.slot_views
        ));
    }
    if t.list && shader.root_srvs.contains(&emit::SLOT_SHIFTS) {
        t.lines.push(format!("{}  adds raw view shifts (t253)", label()));
    }
    // `LARP_EMIT_DUMP` with `--list`: every emitted shader as a file.
    if t.list
        && let Ok(dir) = std::env::var("LARP_EMIT_DUMP")
    {
        let name: String = label()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let _ = std::fs::write(
            format!("{dir}/{}.dxil", &name[name.len().saturating_sub(100)..]),
            &shader.dxil,
        );
    }
    if let Some((h, stub_ps)) = &checks.host {
        let made = match shader.stage {
            HwStage::Vs => h.pipeline(&shader, stub_ps).map(drop),
            HwStage::Cs => h.compute_pipeline(&shader).map(drop),
            HwStage::Ms => h.mesh_pipeline(&shader, stub_ps).map(drop),
            _ => host::stub_vs(&shader).and_then(|vs| h.pipeline(&vs, &shader).map(drop)),
        };
        match made {
            Ok(()) => {
                *counter(t, shader.stage, 3) += 1;
                if t.list {
                    t.lines.push(format!("{}  pipeline created", label()));
                }
            }
            Err(e) => t.fail(format!("pipeline: {e}"), &label),
        }
    }
    let Some(v) = checks.validator.as_mut() else {
        return;
    };
    match v.validate(&mut shader.dxil) {
        Ok(()) => {
            *counter(t, shader.stage, 2) += 1;
            if t.list {
                t.lines.push(format!("{}  validated", label()));
            }
        }
        Err(text) => {
            let first = text
                .lines()
                .find(|l| l.contains("error"))
                .unwrap_or(text.lines().next().unwrap_or(""))
                .to_owned();
            if let Ok(dir) = std::env::var("LARP_EMIT_DUMP") {
                let n = t
                    .failed
                    .get(&format!("validator: {first}"))
                    .map_or(0, |f| f.0);
                if n < 3 {
                    let name = format!(
                        "{dir}/{}_{n}",
                        first
                            .chars()
                            .filter(char::is_ascii_alphanumeric)
                            .take(40)
                            .collect::<String>()
                    );
                    let _ = std::fs::write(format!("{name}.dxil"), &shader.dxil);
                    let _ = std::fs::write(format!("{name}.txt"), format!("{}\n{text}", label()));
                }
            }
            t.fail(format!("validator: {first}"), label);
        }
    }
}

/// Emission counts of `stage`'s kind: 0 programs, 1 emitted, 2 validated,
/// 3 pipelines.
fn counter(t: &mut Tally, stage: HwStage, k: usize) -> &mut usize {
    let [a, b, c, d] = match stage {
        HwStage::Cs => [
            &mut t.cs_programs,
            &mut t.cs_emitted,
            &mut t.cs_validated,
            &mut t.cs_pipelines,
        ],
        HwStage::Ms => [
            &mut t.ms_programs,
            &mut t.ms_emitted,
            &mut t.ms_validated,
            &mut t.ms_pipelines,
        ],
        _ => [
            &mut t.emit_programs,
            &mut t.emitted,
            &mut t.validated,
            &mut t.pipelines,
        ],
    };
    [a, b, c, d].into_iter().nth(k).expect("0 to 3")
}

fn tally_io(r: &io::Io, t: &mut Tally) {
    t.io_raised += 1;
    for (_, i) in &r.interps {
        match i {
            io::Interp::Interpolated { .. } => t.interpolated += 1,
            io::Interp::Vertex { .. } => t.vertex_values += 1,
            io::Interp::Weighted { .. } => t.interpolated += 1,
        }
    }
    for e in &r.exports {
        let kind = match e.target {
            io::Target::Color(_) => "color",
            io::Target::Depth => "depth",
            io::Target::Null => "null",
            io::Target::Position(_) => "position",
            io::Target::Param { .. } => "param",
            io::Target::Unread => "unread param",
            io::Target::Primitive => "primitive",
            io::Target::PrimitiveParam { .. } => "primitive param",
        };
        *t.exports.entry(kind).or_default() += 1;
        t.compressed += usize::from(e.compressed);
    }
}

fn tally_resources(p: &NativeProgram, r: &resource::Resources, t: &mut Tally) {
    t.tracked += 1;
    t.scalar += r.scalar.len();
    t.dynamic += r.scalar.iter().filter(|s| s.1.dynamic.is_some()).count();
    let address = |load| r.scalar.iter().find(|s| s.0 == load).map(|s| s.1);
    let mut traced = HashSet::new();
    for leaf in r.descriptors.iter().flat_map(|d| d.source.leaves()) {
        let a = match *leaf {
            resource::Source::Loaded { load, .. } | resource::Source::Fetched { load, .. } => {
                t.loaded += 1;
                address(load)
            }
            resource::Source::Built { address, .. } => {
                t.built += 1;
                t.dynamic += usize::from(address.dynamic.is_some());
                Some(address)
            }
            resource::Source::Constant(_) => {
                t.constant += 1;
                None
            }
            resource::Source::Phi { .. }
            | resource::Source::Select { .. }
            | resource::Source::Lanes { .. }
            | resource::Source::LanePhi { .. } => {
                unreachable!("leaves are no phis, selects or per-lane choices")
            }
        };
        // Heaps hold dynamic resources, which no used entry lists; code
        // tables are no root parameter.
        if let Some(a) = a
            && a.param != resource::CODE
            && !matches!(
                p.layout[a.param].root,
                RootType::ResourceHeap | RootType::SamplerHeap
            )
        {
            traced.insert(p.layout[a.param].user_data);
        }
    }
    // Root constants are listed as a CBV, read straight from the SGPRs.
    traced.extend(
        r.params
            .iter()
            .map(|&(_, param, _)| &p.layout[param])
            .filter(|l| l.root == RootType::Constants)
            .map(|l| l.user_data),
    );
    let listed: HashSet<u8> = p.used.iter().map(|u| u.user_data).collect();
    t.used += p.used.len();
    // Immediate samplers are literals in the code: the distinct sampler
    // values (decoded) are matched against the listed entries, which do not
    // say which value is whose.
    let mut values: Vec<emit::StaticSampler> = Vec::new();
    for d in r
        .descriptors
        .iter()
        .filter(|d| d.role == resource::Role::Sampler)
    {
        for leaf in d.source.leaves() {
            if let resource::Source::Constant(words) = leaf
                && let Ok(w) = <[u32; 4]>::try_from(&words[..words.len().min(4)])
            {
                let s = emit::StaticSampler::from_words(w);
                if !values.contains(&s) {
                    values.push(s);
                }
            }
        }
    }
    // Engines often declare equal samplers at several registers, so equal
    // values may stand for several entries, but never more values than
    // entries.
    let immediate = p
        .used
        .iter()
        .filter(|u| u.root == RootType::ImmediateSampler)
        .count();
    let samplers_match = !values.is_empty() && values.len() <= immediate;
    let matched = |u: &&larp_shader::UsedResource| {
        if u.root == RootType::ImmediateSampler {
            samplers_match
        } else {
            traced.contains(&u.user_data)
        }
    };
    for u in p.used.iter().filter(|u| !matched(u)) {
        *t.untraced_used
            .entry(format!("{:?} via {:?}", u.kind, u.root))
            .or_default() += 1;
    }
    t.unlisted += traced.difference(&listed).count();
}

fn tally_structured(program: &ir::Program, s: &structure::Structured, t: &mut Tally) {
    t.structured += 1;
    for (block, guards) in program.blocks.iter().zip(&s.guards) {
        t.vector += block
            .insts
            .iter()
            .filter(|i| i.read(ir::Reg::S(ir::EXEC)).is_some())
            .count();
        for &g in guards.iter().flatten() {
            t.guarded += 1;
            let support = s.bools.support(g);
            t.opaque += usize::from(support.iter().any(|a| matches!(a, Atom::Opaque(..))));
        }
    }
    for exit in &s.exits {
        if let LaneExit::Branch { when, .. } = *exit {
            if s.bools
                .support(when)
                .iter()
                .all(|a| matches!(a, Atom::Uniform(_)))
            {
                t.uniform_branches += 1;
            } else {
                t.lane_branches += 1;
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Parses the `LARP_HOST_MAX_WAVE` override. Trim shell-added whitespace,
/// as other LARP switches do.
fn host_max_wave_from_env(value: Option<&str>) -> Option<u32> {
    value.and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod host_max_wave_tests {
    use super::host_max_wave_from_env;

    #[test]
    fn host_max_wave_accepts_shell_whitespace() {
        assert_eq!(host_max_wave_from_env(Some("32 ")), Some(32));
        assert_eq!(host_max_wave_from_env(Some(" 64\n")), Some(64));
        assert_eq!(host_max_wave_from_env(Some("\t32\r\n")), Some(32));
    }

    #[test]
    fn host_max_wave_ignores_missing_or_invalid_values() {
        for value in [None, Some(""), Some("   "), Some("abc"), Some("4294967296")] {
            assert_eq!(host_max_wave_from_env(value), None, "{value:?}");
        }
    }
}

#[cfg(test)]
mod depth_of_field_tests {
    use super::*;
    use larp_shader::native::{ComputeIo, StageIo};
    use larp_shader::{ResourceType, RootParam, UsedResource};

    /// A program that clamps to the circle of confusion's range and stores the result.
    fn clamps_and_stores() -> NativeProgram {
        let words: [u32; 12] = [
            0xbe85_0380, // s_mov_b32 s5, 0: the upper half of the table's address
            0xf408_0202,
            0xfa00_0000, // load the buffer's descriptor into s8..11
            0x7e02_0c00, // v_cvt_f32_u32 v1, s0
            0xbe8c_03ff,
            (-23.0f32).to_bits(), // s_mov_b32 s12, -23.0
            0xd557_0000,
            0xff << 18 | 12 << 9 | 257,
            23.0f32.to_bits(), // v_med3_f32 v0, v1, s12, 23.0
            0xe070_0000,
            0x8002_0000, // store v0
            0xbf81_0000,
        ];
        let param = |root, sgprs, user_data, slot| RootParam {
            root, table_offset_dwords: 0, sgprs, base_register: 0, user_data, slot,
        };
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 16,
            layout: vec![param(RootType::Constants, 4, 0, 0), param(RootType::Table, 1, 4, 1)],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [64, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    /// `larp translate` and the game's path (`emit::translate_native`) give the same program,
    /// with `LARP_DEPTH_OF_FIELD` off and without it. A process reads the switch once, so each
    /// value has a process of its own.
    #[test]
    fn the_offline_command_leaves_the_blur_out_as_the_game_does() {
        const DIR: &str = "TEST_TRANSLATE_DEPTH_OF_FIELD_DIR";
        const SWITCH: &str = "LARP_DEPTH_OF_FIELD";
        const DUMP: &str = "LARP_EMIT_DUMP";
        let Some(dir) = std::env::var_os(DIR).map(PathBuf::from) else {
            let dir = std::env::temp_dir().join(format!("larp-translate-dof-{}", std::process::id()));
            for value in [None, Some("1"), Some("0")] {
                std::fs::create_dir_all(&dir).expect("a folder for the translations");
                let mut cmd = std::process::Command::new(std::env::current_exe().expect("test binary"));
                cmd.args([
                    "--exact",
                    "translate::depth_of_field_tests::the_offline_command_leaves_the_blur_out_as_the_game_does",
                ])
                .env(DIR, &dir)
                .env(DUMP, &dir)
                .env("LARP_SHADER_REPLACE", "0")
                .env_remove(SWITCH);
                if let Some(value) = value {
                    cmd.env(SWITCH, value);
                }
                let out = cmd.output().expect("run the isolated switch test");
                let _ = std::fs::remove_dir_all(&dir);
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(
                    out.status.success() && stdout.contains("test result: ok. 1 passed;"),
                    "{SWITCH}={value:?}: {stdout}{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            return;
        };

        // As `run` does before the first program.
        crate::open_shader_replacements().expect("no replacements");
        let container = Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let native = clamps_and_stores();
        let translated = |hash64: u64| {
            let hash = format!("{hash64:016x}");
            let mut t = Tally { list: true, ..Tally::default() };
            let mut checks = Checks { validator: None, host: None };
            let programs = vec![native.clone()];
            translate_programs(&container, &hash, hash64, programs, &|| format!("#{hash}"), &mut t, &mut checks);
            assert_eq!(t.cs_emitted, 1, "{hash}: {:?}", t.failed);
            let offline = std::fs::read(dir.join(format!("_{hash}_Cs.dxil"))).expect("the offline translation");
            let (game, _) = emit::translate_native(&container, hash64, &native, false, false).expect("translate");
            assert_eq!(offline, game.dxil, "{hash}");
            (offline, t.lines.iter().any(|l| l.ends_with("translated without its blur")))
        };
        // CS_SceneColorTemporalResolveDOFAware, which has one clamp, and a program not listed.
        const LISTED: u64 = 0x83d6_b673_93c1_aa6d;
        let (listed, listed_said) = translated(LISTED);
        let (other, other_said) = translated(LISTED ^ 1);
        let out = std::env::var(SWITCH).is_ok_and(|v| v == "0");
        assert_eq!(listed != other, out, "only the listed program changes, and only with the switch off");
        assert_eq!((listed_said, other_said), (out, false));
    }
}
