//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/`, compiled. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source, any include (`*.hlsli`, `*.h`
//! under `shaders/`), or the compiler; and a `.views` or `.interface` file
//! beside a source of the same name is byte-synced beside the output and listed
//! in `shader-replacements.txt` so missing sidecars are diagnosed at startup. A source
//! that uses `LARP_RT_COUNTS` (itself or through an include) is compiled
//! once more with it defined, into `rt-counts/`: the diagnostic counters,
//! which only a diagnostics build of the layer loads. A file that fails,
//! is misnamed, or names no source, and a subdirectory under
//! `shaders/replace`, fails the build.
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path: the file `PATH` (with
//! `PATHEXT` on Windows) gives for it, as for a bare name in `DXC`
//! (`build_support/dxc_path.rs`). Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads;
//! `-Qstrip_debug` defensively ensures no debug container section is emitted
//! (without `-Zi`/`-Zs`, current SDK 10.0.26100 emits none, keeping `.dxil`
//! outputs byte-for-byte identical).
//!
//! The script runs again when anything under `shaders/` changes, when the
//! resolved dxc.exe does (with `DXC`, and `PATH` and `PATHEXT` when the
//! compiler is found by them; one that is no file cannot be watched, and the
//! build warns), and when the output folder does: a compiled file
//! taken out of it (to see a fault go with a replacement) is put back by the
//! next build. A build that wrote into that folder is therefore followed by
//! one more run of the script, which writes nothing.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

/// The commit the program is built from, for the first line of its log
/// (`src/header.rs`): `LARP_COMMIT` where the build sets it (a source
/// archive has no repository), else what git says of the checkout, with
/// `-dirty` when tracked files differ from it. "unknown" without either.
fn source_commit() {
    println!("cargo:rerun-if-env-changed=LARP_COMMIT");
    println!("cargo:rerun-if-env-changed=LARP_BUILD");
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git").args(args).output().ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        (out.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
    };
    // A commit or a checkout moves HEAD's log (a linked worktree has its own).
    for file in ["HEAD", "logs/HEAD"] {
        if let Some(path) =
            git(&["rev-parse", "--git-path", file]).filter(|p| Path::new(p).exists())
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    // Without a HEAD reflog (`core.logAllRefUpdates=false`) a commit on the same branch
    // leaves HEAD's file as it was, so watch the branch's ref too: its loose file where
    // there is one, else the folder the next commit creates it in, and `packed-refs`.
    // A detached HEAD is covered by HEAD itself.
    if let Some(branch) = git(&["rev-parse", "--symbolic-full-name", "HEAD"]).filter(|r| r.starts_with("refs/")) {
        for file in [branch.as_str(), "packed-refs"] {
            let Some(path) = git(&["rev-parse", "--git-path", file]) else {
                continue;
            };
            let path = Path::new(&path);
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            } else if file != "packed-refs"
                && let Some(parent) = path.parent().filter(|parent| parent.is_dir())
            {
                println!("cargo:rerun-if-changed={}", parent.display());
            }
        }
    }
    let commit = std::env::var("LARP_COMMIT").ok().filter(|c| !c.trim().is_empty()).or_else(|| {
        let commit = git(&["rev-parse", "--short=12", "HEAD"])?;
        let dirty = Command::new("git").args(["diff", "--quiet", "HEAD"]).status().is_ok_and(|s| !s.success());
        Some(if dirty { format!("{commit}-dirty") } else { commit })
    });
    let commit = commit.unwrap_or_else(|| "unknown".to_owned());
    let commit: String = commit.trim().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')).collect();
    println!("cargo:rustc-env=LARP_COMMIT_BUILT={commit}");
}

#[path = "build_support/shader_sources.rs"]
mod shader_sources;
#[path = "build_support/dxc_path.rs"]
mod dxc_path;
use shader_sources::source_files;
#[path = "build_support/pgo.rs"]
mod pgo;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(larp_pgo_generate)");
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").ok();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").ok();
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS").ok();
    if pgo::training_hook(target_os.as_deref(), target_env.as_deref(), flags.as_deref()) {
        println!("cargo:rustc-cfg=larp_pgo_generate");
    }
    println!("cargo:rerun-if-changed=build.rs");
    source_commit();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        // A `winmm.dll` proxy beside the program is loaded by `mods::load_all`,
        // not while Windows starts the process: mods that read the host's
        // name then see `LARP_HOST_NAME` (`src/host_name.rs`).
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:winmm.dll");
        // Windows reads `D3D12SDKVersion` when `d3d12.dll` is loaded: on
        // its first use, after `agility::choose` set it in `main`.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    let built = replacements();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    shader_sources::write_if_changed(&out.join("shader-replacements.txt"), built.join("\n").as_bytes())
        .expect("write replacement filenames");
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [("compute", "cs_6_6"), ("pixel", "ps_6_6"), ("vertex", "vs_6_6"), ("mesh", "ms_6_6")];

/// The target profile of a file named `<16 hex>.<stage>` (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (hash, stage) = name.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Walks `dir` and its subdirectories for the shaders' inputs: a rerun line
/// for every directory and every file the compile reads (sources, includes, and
/// the `.views`/`.interface` copies), and the newest include's modification
/// time, since every `.hlsl` output depends on any include.
fn shader_inputs(dir: &Path, newest: &mut Option<SystemTime>) {
    let inputs = shader_sources::collect_shader_inputs(dir).unwrap_or_else(|e| panic!("{e}"));
    for subdir in inputs.dirs {
        println!("cargo:rerun-if-changed={}", subdir.display());
    }
    for file in inputs.files {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    for include in inputs.includes {
        *newest = (*newest).max(modified(&include));
    }
}

/// The compiler: a file's path wherever one can be told, so that it is
/// watched (`replacements`) and the file watched is the file run.
fn dxc() -> PathBuf {
    let named = std::env::var_os("DXC").filter(|d| !d.is_empty());
    if let Some(named) = &named
        && !dxc_path::is_bare(named)
    {
        return named.into();
    }
    if cfg!(windows) && named.is_none() {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|exe| exe.is_file())
            .collect();
        found.sort();
        if let Some(newest) = found.pop() {
            return newest;
        }
    }
    // A bare name (`DXC=dxc`, or no `DXC` and no Windows Kits) is looked for
    // on the path here, not left to the system when dxc is started: cargo
    // watches files, so only a file found now can be watched, and a path
    // that changes gives another one.
    println!("cargo:rerun-if-env-changed=PATH");
    println!("cargo:rerun-if-env-changed=PATHEXT");
    let name = named.unwrap_or_else(|| "dxc".into());
    let path = std::env::var_os("PATH").unwrap_or_default();
    let pathext = cfg!(windows).then(|| std::env::var("PATHEXT").unwrap_or_default());
    dxc_path::on_path(&name, &path, pathext.as_deref(), Path::is_file).unwrap_or_else(|| name.into())
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays.
fn compile(
    dxc: &Path,
    from: &Path,
    to: &Path,
    profile: &str,
    heap_size: Option<u32>,
    opt_flag: &str,
    define: Option<&str>,
) -> Result<(), String> {
    let part = to.with_extension("dxil.part");
    let mut command = Command::new(dxc);
    command.args([
        "-nologo",
        "-T",
        profile,
        "-E",
        "main",
        "-HV",
        "2021",
        "-enable-16bit-types",
        opt_flag,
        "-Qstrip_reflect",
        "-Qstrip_debug",
    ]);
    if let Some(size) = heap_size {
        command.arg(format!("-DLARP_VIEW_HEAP_SIZE={size}u"));
    }
    if let Some(define) = define {
        command.arg(format!("-D{define}"));
    }
    // Match these translations' PSV0 layout, before entry names were added.
    if matches!(
        from.file_name().and_then(|name| name.to_str()),
        Some(
            "68029c67dca01425.compute.hlsl"
                | "e535cfd7baac93b8.compute.hlsl"
                | "4f4ec7b16673362f.pixel.hlsl"
                | "6539386abadf88c7.pixel.hlsl"
                | "19acd330dacc8f32.pixel.hlsl"
        )
    ) && dxc_supports_validator_1_7(dxc)
    {
        command.args(["-validator-version", "1.7"]);
    }
    let run = command
        .arg(from)
        .arg("-Fo")
        .arg(&part)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name the compiler in DXC", dxc.display()))?;
    if !run.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("{}:\n{}", from.display(), String::from_utf8_lossy(&run.stderr)));
    }
    std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display()))
}

/// Whether `dxc` accepts `-validator-version 1.7` (SDK 1.6 rejects it while
/// already emitting the pre-1.8 PSV0 layout without entry names).
fn dxc_supports_validator_1_7(dxc: &Path) -> bool {
    static SUPPORTS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTS.get_or_init(|| {
        let Ok(out) = Command::new(dxc).arg("--version").output() else {
            return false;
        };
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        dxc_path::supports_validator_1_7(&text)
    })
}

#[path = "build_support/dxc_jobs.rs"]
mod dxc_jobs;

/// How many dxc runs go at once. Large sources need no serial pass: dxc peaks
/// near 260 MB on the largest (3 MiB) source, so the default four workers
/// stay near 1 GB. Cargo's budget can lower that limit, including -j1.
fn parallel_jobs() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let cargo_jobs = std::env::var("NUM_JOBS").ok();
    let override_jobs = std::env::var("LARP_DXC_JOBS").ok();
    dxc_jobs::count(cores, cargo_jobs.as_deref(), override_jobs.as_deref())
}

/// The define of a replacement's build for an Intel or AMD card under Windows (`intel/`).
const INTEL_DEFINE: &str = "LARP_COMMITTED_GUARD";

/// The define of a replacement's build with the diagnostic RT counters (`rt-counts/`).
const RT_COUNTS_DEFINE: &str = "LARP_RT_COUNTS=1";

const FAST_DEFINE: &str = "LARP_FAST_REPLACE=1";

fn replacements() -> Vec<String> {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = shaders.join("replace");
    let out = repo.join("target").join("shader-replace");
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", out.display());
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=LARP_DXC_JOBS");
    println!("cargo:rerun-if-env-changed=NUM_JOBS");
    // The compiler is an input too: a newer dxc can emit different DXIL, and
    // an output kept from the old one would never be rebuilt. The compiler's
    // file is watched (`dxc` finds the one a bare name has on the path, and
    // watches `PATH` then); `DXC` itself is watched above. One that is no
    // file cannot be watched: say so, since its outputs are not rebuilt when
    // it is replaced.
    let compiler = dxc();
    if compiler.is_file() {
        println!("cargo:rerun-if-changed={}", compiler.display());
    } else {
        println!(
            "cargo:warning=dxc ({}) is not a file found by DXC, the Windows Kits or PATH: the compiler is not \
             cache-tracked, so replacing it does not rebuild target/shader-replace; name its file in DXC",
            compiler.display()
        );
    }
    let mut files = source_files(&sources).unwrap_or_else(|e| {
        panic!(
            "{e}; include `shaders/replace` (also in sparse checkouts); refusing incomplete build"
        )
    });
    // `source_files` lists one directory: a subdirectory under it would be
    // skipped without a word, so refuse it instead of building a smaller set.
    for path in &files {
        if path.is_dir() {
            panic!(
                "{}: subdirectories under shaders/replace are not compiled; move its files up",
                path.display()
            );
        }
    }
    files.sort();
    let mut publisher =
        shader_sources::OutputPublisher::open(&repo, &out).unwrap_or_else(|e| panic!("{e}"));
    let mut include = None;
    shader_inputs(&shaders, &mut include);
    // The compiler and build script are inputs like an include: an output older
    // than either is rebuilt, so a dxc or compile-flag update does not keep stale DXIL.
    if compiler.is_file() {
        include = include.max(modified(&compiler));
    }
    include = include.max(modified(&Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs")));
    struct VariantSpec<'a> {
        path: &'a Path,
        from: Option<std::time::SystemTime>,
        to: PathBuf,
        profile: &'static str,
        heap_size: Option<u32>,
        opt_flag: &'static str,
        define: Option<&'static str>,
    }

    let mut failed: Vec<String> = Vec::new();
    let mut built = Vec::new();
    let mut expected_rel = std::collections::BTreeSet::new();
    let mut sidecars: Vec<(&Path, PathBuf)> = Vec::new();
    let mut variant_specs: Vec<VariantSpec<'_>> = Vec::new();
    for path in &files {
        let (Some(name), Some(kind)) =
            (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str()))
        else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!("{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}", path.display()));
            continue;
        };
        if kind != "hlsl" {
            // A `.views`/`.interface` is data for the `.hlsl` of the same
            // name (the stem): one without it would be copied for nothing.
            let source = sources.join(format!("{name}.hlsl"));
            if !source.is_file() {
                failed.push(format!(
                    "{}: no source named {}",
                    path.display(),
                    source.display()
                ));
                continue;
            }
            let file_name = format!("{name}.{kind}");
            expected_rel.insert(PathBuf::from(&file_name));
            built.push(file_name.clone());
            sidecars.push((path.as_path(), out.join(file_name)));
            continue;
        }
        let from = modified(path);
        built.push(format!("{name}.dxil"));
        let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let uses_layout = source.lines().any(|line| {
            line.trim_start().starts_with("#include") && line.contains("view_heap_layout.hlsli")
        });
        // The diagnostic RT position counters (u252 atomics) are compiled only
        // with `-DLARP_RT_COUNTS=1`. Every build compiles a source that uses
        // the define (itself or through an include) both ways: without it into
        // the folder, and with it into `rt-counts/`, which only a diagnostics
        // build of the layer reads (`shader_replace`). So neither flavour of
        // the program reads the other's, whichever was built last; the
        // counters are added in diagnostics runs only.
        let uses_rt_counts = shader_sources::mentions(&source, &sources, "LARP_RT_COUNTS", &mut |include| {
            std::fs::read_to_string(include).ok()
        });
        let needs_fast = shader_sources::mentions(&source, &sources, "LARP_FAST_REPLACE", &mut |include| {
            std::fs::read_to_string(include).ok()
        });
        let needs_nvidia_od = name == "191ecaed66eea3b1.compute";
        let counted = out.join("rt-counts");
        // A source that reads a ray query's committed hit has those reads behind a branch
        // under `LARP_COMMITTED_GUARD` (its own, or `trace_shadow_rays.hlsli`'s): compiled
        // with it into `intel/`, the builds a host with the committed guard on takes: an
        // Intel card under Windows by default, AMD there in the AMD package's build or when `LARP_COMMITTED_GUARD=1`
        // asks (`larp-gpu` `shader_replace::host_build`). Without the define the source is what
        // it was, and so are the other folders' files.
        let needs_intel = source.contains(INTEL_DEFINE)
            || source.lines().any(|line| {
                line.trim_start().starts_with("#include") && line.contains("trace_shadow_rays.hlsli")
            });
        let variants: Vec<(PathBuf, Option<u32>, &str, Option<&str>)> = [
            (out.clone(), uses_layout.then_some(1_000_000), "-O3", None),
        ]
        .into_iter()
        .chain(uses_layout.then(|| (out.join("heap-2097152"), Some(2_097_152), "-O3", None)))
        .chain(needs_nvidia_od.then(|| (out.join("nvidia-od"), uses_layout.then_some(1_000_000), "-Od", None)))
        .chain((needs_nvidia_od && uses_layout).then(|| {
            (out.join("nvidia-od").join("heap-2097152"), Some(2_097_152), "-Od", None)
        }))
        .chain(needs_fast.then(|| {
            (out.join("fast"), uses_layout.then_some(1_000_000), "-O3", Some(FAST_DEFINE))
        }))
        .chain((needs_fast && uses_layout).then(|| {
            (out.join("fast").join("heap-2097152"), Some(2_097_152), "-O3", Some(FAST_DEFINE))
        }))
        .chain(needs_intel.then(|| {
            (out.join("intel"), uses_layout.then_some(1_000_000), "-O3", Some(INTEL_DEFINE))
        }))
        .chain((needs_intel && uses_layout).then(|| {
            (out.join("intel").join("heap-2097152"), Some(2_097_152), "-O3", Some(INTEL_DEFINE))
        }))
        .chain(uses_rt_counts.then(|| (counted.clone(), uses_layout.then_some(1_000_000), "-O3", Some(RT_COUNTS_DEFINE))))
        .chain((uses_rt_counts && uses_layout).then(|| (counted.join("heap-2097152"), Some(2_097_152), "-O3", Some(RT_COUNTS_DEFINE))))
        .collect();
        for (dir, heap_size, opt_flag, define) in variants {
            let rel_dir = dir
                .strip_prefix(&out)
                .unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
            let dxil_name = format!("{name}.dxil");
            expected_rel.insert(rel_dir.join(&dxil_name));
            let to = dir.join(dxil_name);
            variant_specs.push(VariantSpec {
                path: path.as_path(),
                from,
                to,
                profile,
                heap_size,
                opt_flag,
                define,
            });
        }
    }
    assert!(
        failed.is_empty(),
        "replacement shaders:\n{}",
        failed.join("\n")
    );
    publisher
        .prepare_targets(&expected_rel)
        .unwrap_or_else(|e| panic!("{e}"));
    for (from, to) in sidecars {
        if let Err(e) = shader_sources::sync_sidecar(from, &to) {
            failed.push(e);
        }
    }
    let mut jobs: Vec<(&Path, PathBuf, &'static str, Option<u32>, &'static str, Option<&'static str>)> = Vec::new();
    for spec in variant_specs {
        if modified(&spec.to).is_some_and(|made| Some(made) >= spec.from && Some(made) >= include) {
            continue;
        }
        jobs.push((spec.path, spec.to, spec.profile, spec.heap_size, spec.opt_flag, spec.define));
    }
    if !jobs.is_empty() {
        // Every job runs in the pool (see `parallel_jobs`), largest first, so
        // the longest compiles never start last and run alone.
        jobs.sort_by_cached_key(|(from, ..)| std::cmp::Reverse(std::fs::metadata(from).map_or(0, |m| m.len())));
        let workers = parallel_jobs().min(jobs.len());
        let next = AtomicUsize::new(0);
        let compile_failed = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&(from, ref to, profile, heap_size, opt_flag, define)) = jobs.get(index) else {
                            break;
                        };
                        if let Err(e) = compile(&compiler, from, to, profile, heap_size, opt_flag, define) {
                            compile_failed.lock().unwrap().push((index, e));
                        }
                    }
                });
            }
        });
        let mut compile_failed = compile_failed.into_inner().unwrap();
        compile_failed.sort_by_key(|(index, _)| *index);
        failed.extend(compile_failed.into_iter().map(|(_, e)| e));
    }
    assert!(
        failed.is_empty(),
        "replacement shaders:\n{}",
        failed.join("\n")
    );
    let pruned = publisher
        .commit(&expected_rel)
        .unwrap_or_else(|e| panic!("{e}"));
    if !pruned.is_empty() {
        let listed: Vec<String> = pruned.iter().map(|p| p.display().to_string()).collect();
        println!(
            "cargo:warning=pruned stale replacement shader outputs: {}",
            listed.join(", ")
        );
    }
    built
}
