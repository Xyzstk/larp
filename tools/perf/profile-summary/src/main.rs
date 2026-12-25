//! Summarises a samply CPU profile (`samply record -s --unstable-presymbolicate -o x.json.gz`):
//! per thread the weight of its samples, then for the busiest threads the functions with the
//! most self and the most inclusive weight (a function counted once per sample).
//!
//! The weight is the CPU time used since the thread's previous sample (`threadCPUDelta`). A
//! profile without that column counts each sample's `weight`, or 1. A null delta means the CPU
//! time was not measured: such samples are told in the output and not counted.
//!
//! Usage: profile-summary <profile.json.gz> [threads to detail, default 6] [functions, default 25] [process]
//!
//! Symbols come from the `<profile>.syms.json` sidecar samply writes with
//! `--unstable-presymbolicate`; frames it cannot resolve are shown as `lib+0xrva`.
//!
//! Memory: the input is read once, and the threads are decoded one at a time from it
//! ([`Profile::threads`] borrows each thread's JSON text), so only one thread's tables are
//! expanded at any moment. An ETW import of a whole system can run to several GB.

use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use std::collections::HashMap;
use std::io::Read;

struct Symbols {
    /// debug name (lowercase) -> sorted (rva, size, name)
    by_lib: HashMap<String, Vec<(u64, u64, String)>>,
}

impl Symbols {
    fn none() -> Symbols {
        Symbols {
            by_lib: HashMap::new(),
        }
    }

    /// A missing sidecar is normal (addresses only); an unreadable one is an error.
    fn load(path: &str) -> Result<Symbols, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("no symbol sidecar at {path}: addresses only");
                return Ok(Symbols::none());
            }
            Err(e) => return Err(format!("cannot read the symbol sidecar {path}: {e}")),
        };
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| format!("{path} is not a samply symbol sidecar (JSON: {e})"))?;
        Ok(Symbols::from_json(&v))
    }

    fn from_json(v: &Value) -> Symbols {
        let mut by_lib = HashMap::new();
        let strings: Vec<String> = v["string_table"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|s| s.as_str().unwrap_or("").to_owned())
                    .collect()
            })
            .unwrap_or_default();
        for lib in v["data"].as_array().into_iter().flatten() {
            let name = lib["debug_name"].as_str().unwrap_or("").to_lowercase();
            let mut table: Vec<(u64, u64, String)> = lib["symbol_table"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| {
                    let rva = e["rva"].as_u64().unwrap_or(0);
                    let size = e["size"].as_u64().unwrap_or(0);
                    let sym = match &e["symbol"] {
                        Value::Number(n) => strings
                            .get(n.as_u64().unwrap_or(0) as usize)
                            .cloned()
                            .unwrap_or_default(),
                        Value::String(s) => s.clone(),
                        _ => String::new(),
                    };
                    (rva, size, sym)
                })
                .collect();
            table.sort_by_key(|t| t.0);
            by_lib.insert(name, table);
        }
        Symbols { by_lib }
    }

    fn lookup(&self, lib: &str, rva: u64) -> Option<&str> {
        let table = self.by_lib.get(&lib.to_lowercase())?;
        let i = table.partition_point(|t| t.0 <= rva);
        if i == 0 {
            return None;
        }
        let (start, size, name) = &table[i - 1];
        let in_range = *size == 0 || (*start).checked_add(*size).is_some_and(|end| rva < end);
        if in_range { Some(name.as_str()) } else { None }
    }
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
}

fn idx(v: &Value) -> Option<usize> {
    v.as_u64().map(|n| n as usize)
}

/// Rust symbols carry a `::h<16 hex>` hash suffix; drop it, and shorten long generic paths.
fn tidy(name: &str) -> String {
    let mut s = name.to_owned();
    if let Some(p) = s.rfind("::h")
        && s.len() - p == 19
        && s[p + 3..].chars().all(|c| c.is_ascii_hexdigit())
    {
        s.truncate(p);
    }
    if s.len() > 140 {
        let mut end = 140;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push('…');
    }
    s
}

/// The profile's top level. The metadata may come after the thread list in the file, so
/// each thread stays as its unparsed JSON text (borrowed from the input) until its turn.
#[derive(Deserialize)]
struct Profile<'a> {
    #[serde(default)]
    libs: Value,
    #[serde(default)]
    shared: Value,
    #[serde(default)]
    meta: Value,
    #[serde(borrow, default)]
    threads: Option<Vec<&'a RawValue>>,
}

struct ThreadSum {
    label: String,
    /// CPU time used (the sum of `threadCPUDelta`), else the samples' weight or count.
    samples: u64,
    /// Samples whose `threadCPUDelta` is null: CPU time was not measured for them.
    unmeasured: u64,
    self_counts: HashMap<String, u64>,
    incl_counts: HashMap<String, u64>,
    lib_counts: HashMap<String, u64>,
}

struct Summary {
    interval_ms: f64,
    /// Threads with any CPU time, busiest first.
    threads: Vec<ThreadSum>,
    /// [`ThreadSum::unmeasured`] of all threads, those without any CPU time included.
    unmeasured: u64,
}

/// Summarises a profile's JSON text; `process_filter` (lowercase, empty: all) keeps the
/// threads of processes whose name contains it.
fn summarize(json: &[u8], process_filter: &str, symbols: &Symbols) -> Result<Summary, String> {
    let profile: Profile = serde_json::from_slice(json)
        .map_err(|e| format!("not a samply (Firefox profiler) profile: {e}"))?;
    let libs: Vec<String> = profile
        .libs
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            l["debugName"]
                .as_str()
                .or(l["name"].as_str())
                .unwrap_or("?")
                .to_owned()
        })
        .collect();
    let shared_strings: Vec<String> = profile
        .shared
        .get("stringArray")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .map(|s| s.as_str().unwrap_or("").to_owned())
                .collect()
        })
        .unwrap_or_default();
    let interval_ms = profile
        .meta
        .get("interval")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0);

    let mut threads = Vec::new();
    let mut unmeasured = 0;
    for (i, raw) in profile.threads.unwrap_or_default().into_iter().enumerate() {
        let t: Value = serde_json::from_str(raw.get())
            .map_err(|e| format!("thread {i} of the profile is not valid JSON: {e}"))?;
        if let Some(sum) = summarize_thread(&t, &libs, &shared_strings, process_filter, symbols)
            .map_err(|e| format!("thread {i} of the profile: {e}"))?
        {
            // A thread with nothing measured has no place in the list, but is not idle either.
            unmeasured += sum.unmeasured;
            if sum.samples > 0 {
                threads.push(sum);
            }
        }
        // `t` and its tables are dropped here, before the next thread is decoded.
    }
    threads.sort_by_key(|t| std::cmp::Reverse(t.samples));
    Ok(Summary {
        interval_ms,
        threads,
        unmeasured,
    })
}

/// samply's sidecar is named after the profile without its `.gz`: `x.json.gz` -> `x.json.syms.json`.
fn syms_path(profile: &str) -> String {
    format!(
        "{}.syms.json",
        profile.strip_suffix(".gz").unwrap_or(profile)
    )
}

/// The profile's bytes, gunzipped when the name ends in `.gz`.
fn read_profile(path: &str) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("cannot open {path}: {e}"))?;
    let mut raw = Vec::new();
    if path.ends_with(".gz") {
        flate2::read::GzDecoder::new(file)
            .read_to_end(&mut raw)
            .map_err(|e| format!("cannot gunzip {path}: {e}"))?;
    } else {
        std::io::BufReader::new(file)
            .read_to_end(&mut raw)
            .map_err(|e| format!("cannot read {path}: {e}"))?;
    }
    Ok(raw)
}

fn summarize_thread(
    t: &Value,
    libs: &[String],
    shared_strings: &[String],
    process_filter: &str,
    symbols: &Symbols,
) -> Result<Option<ThreadSum>, String> {
    let process = t["processName"].as_str().unwrap_or("").to_lowercase();
    if !process_filter.is_empty() && !process.contains(process_filter) {
        return Ok(None);
    }
    let own_strings: Option<Vec<String>> = t
        .get("stringArray")
        .or_else(|| t.get("stringTable"))
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .map(|s| s.as_str().unwrap_or("").to_owned())
                .collect()
        });
    let strings: &[String] = own_strings.as_deref().unwrap_or(shared_strings);
    let name = t["name"].as_str().unwrap_or("?");
    let tid = t["tid"].to_string();
    let samples = &t["samples"];
    let stack_col = arr(samples, "stack");
    // Weight by CPU time actually used since the previous sample where the profile has it
    // (ETW imports sample every thread, also while it sleeps), else by sample count/weight.
    // The format ignores the first delta (it has no previous sample), and a null delta
    // means the CPU time was not measured: such a sample is counted apart, not as idle.
    let cpu_delta = arr(samples, "threadCPUDelta");
    let weights = arr(samples, "weight");
    let stack_table = &t["stackTable"];
    let st_frame = arr(stack_table, "frame");
    let st_prefix = arr(stack_table, "prefix");
    let frame_table = &t["frameTable"];
    let fr_addr = arr(frame_table, "address");
    let fr_func = arr(frame_table, "func");
    let func_table = &t["funcTable"];
    let fn_name = arr(func_table, "name");
    let fn_res = arr(func_table, "resource");
    let res_lib = arr(&t["resourceTable"], "lib");

    // A frame's label: symbol from the sidecar where the frame has a library address,
    // else the function name the profile carries.
    let mut frame_label: HashMap<usize, (String, String)> = HashMap::new();
    let mut label_of = |f: usize| -> (String, String) {
        if let Some(l) = frame_label.get(&f) {
            return l.clone();
        }
        let func = fr_func.get(f).and_then(idx);
        let lib = func
            .and_then(|fi| fn_res.get(fi).and_then(idx))
            .and_then(|ri| res_lib.get(ri).and_then(idx))
            .and_then(|li| libs.get(li).cloned());
        let addr = fr_addr
            .get(f)
            .and_then(|a| a.as_i64())
            .filter(|a| *a >= 0)
            .map(|a| a as u64);
        let label = match (&lib, addr) {
            (Some(lib), Some(rva)) => match symbols.lookup(lib, rva) {
                Some(s) => format!("{} ({})", tidy(s), lib),
                None => format!("{lib}+0x{rva:x}"),
            },
            _ => func
                .and_then(|fi| fn_name.get(fi).and_then(idx))
                .and_then(|si| strings.get(si).cloned())
                .map(|s| tidy(&s))
                .unwrap_or_else(|| "?".into()),
        };
        let l = (label, lib.unwrap_or_else(|| "?".into()));
        frame_label.insert(f, l.clone());
        l
    };

    let mut sum = ThreadSum {
        label: format!("{name} (tid {tid})"),
        samples: 0,
        unmeasured: 0,
        self_counts: HashMap::new(),
        incl_counts: HashMap::new(),
        lib_counts: HashMap::new(),
    };
    for (i, s) in stack_col.iter().enumerate() {
        let Some(mut st) = idx(s) else { continue };
        let w = if cpu_delta.is_empty() {
            weights.get(i).and_then(|w| w.as_u64()).unwrap_or(1)
        } else if i == 0 {
            0
        } else {
            match cpu_delta.get(i).and_then(|w| w.as_f64()) {
                Some(w) => w.max(0.0) as u64,
                None => {
                    sum.unmeasured += 1;
                    0
                }
            }
        };
        if w == 0 {
            continue;
        }
        sum.samples += w;
        let mut seen: Vec<String> = Vec::new();
        let mut leaf = true;
        // A prefix chain longer than the stack table loops: a damaged profile.
        let mut depth = 0;
        while let Some(f) = st_frame.get(st).and_then(idx) {
            depth += 1;
            if depth > st_frame.len() {
                return Err(format!(
                    "stack {st} of thread {tid} loops back through its prefixes"
                ));
            }
            let (label, lib) = label_of(f);
            if leaf {
                *sum.self_counts.entry(label.clone()).or_default() += w;
                *sum.lib_counts.entry(lib).or_default() += w;
                leaf = false;
            }
            if !seen.contains(&label) {
                *sum.incl_counts.entry(label.clone()).or_default() += w;
                seen.push(label);
            }
            match st_prefix.get(st).and_then(idx) {
                Some(p) => st = p,
                None => break,
            }
        }
    }
    Ok(Some(sum))
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("profile-summary: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).ok_or(
        "usage: profile-summary <profile.json.gz> [threads] [functions] [process name filter]",
    )?;
    let show_threads: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(6);
    let show_funcs: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(25);
    // Only threads of processes whose name contains this (case-insensitive); empty: all.
    let process_filter = args.get(4).map(|s| s.to_lowercase()).unwrap_or_default();

    let raw = read_profile(path)?;
    let symbols = Symbols::load(&syms_path(path))?;
    let summary = summarize(&raw, &process_filter, &symbols).map_err(|e| format!("{path}: {e}"))?;
    drop(raw);
    let sums = &summary.threads;

    let total: u64 = sums.iter().map(|s| s.samples).sum();
    println!(
        "profile: {path}\nsampling interval {} ms; {total} weight units (CPU time, else sample weight) in {} threads\n",
        summary.interval_ms,
        sums.len()
    );
    if summary.unmeasured > 0 {
        println!(
            "{} samples of all threads had no CPU time measured and are not counted\n",
            summary.unmeasured
        );
    }
    println!("threads by weight (busiest first):");
    for s in sums.iter().take(20) {
        println!(
            "  {:>7} units  {:>6.1}%  {}",
            s.samples,
            100.0 * s.samples as f64 / total.max(1) as f64,
            s.label
        );
    }
    let top = |m: &HashMap<String, u64>, n: usize| {
        let mut v: Vec<(&String, &u64)> = m.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        v.into_iter()
            .take(n)
            .map(|(k, c)| (k.clone(), *c))
            .collect::<Vec<_>>()
    };
    for s in sums.iter().take(show_threads) {
        println!("\n=== {}  ({} units)", s.label, s.samples);
        if s.unmeasured > 0 {
            println!(
                "  {} samples had no CPU time measured and are not counted",
                s.unmeasured
            );
        }
        println!("  self time by library:");
        for (k, c) in top(&s.lib_counts, 6) {
            println!("    {:>6.1}%  {k}", 100.0 * c as f64 / s.samples as f64);
        }
        println!("  self time (the function itself):");
        for (k, c) in top(&s.self_counts, show_funcs) {
            println!("    {:>6.1}%  {k}", 100.0 * c as f64 / s.samples as f64);
        }
        println!("  inclusive time (the function and what it calls):");
        for (k, c) in top(&s.incl_counts, show_funcs) {
            println!("    {:>6.1}%  {k}", 100.0 * c as f64 / s.samples as f64);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two processes. The larp thread's stacks (leaf last):
    /// stack 0 = main; 1 = main > work; 2 = main > work > work (recursion); 3 = main > sleep.
    /// Samples: work (cpu 300, the first delta, which the format ignores), work>work (cpu 200),
    /// sleep (cpu 0, an idle sample), main (cpu 100).
    /// The shared string table comes after the threads, as samply may write it.
    const FIXTURE: &str = r#"{
      "meta": {"interval": 1.0},
      "libs": [{"name": "larp.exe", "debugName": "larp.pdb"}],
      "threads": [
        {
          "name": "submit", "tid": 7, "processName": "larp.exe",
          "samples": {"stack": [1, 2, 3, 0], "threadCPUDelta": [300, 200, 0, 100]},
          "stackTable": {"frame": [0, 1, 1, 2], "prefix": [null, 0, 1, 0]},
          "frameTable": {"address": [-1, -1, -1], "func": [0, 1, 2]},
          "funcTable": {"name": [0, 1, 2], "resource": [null, null, null]},
          "resourceTable": {"lib": []}
        },
        {
          "name": "other", "tid": 9, "processName": "explorer.exe",
          "samples": {"stack": [0, 0], "threadCPUDelta": [999, 999]},
          "stackTable": {"frame": [0], "prefix": [null]},
          "frameTable": {"address": [-1], "func": [0]},
          "funcTable": {"name": [0], "resource": [null]},
          "resourceTable": {"lib": []}
        }
      ],
      "shared": {"stringArray": ["main", "work", "sleep"]}
    }"#;

    #[test]
    fn self_and_inclusive_time_follow_cpu_time_and_count_a_recursive_function_once() {
        let s = summarize(FIXTURE.as_bytes(), "larp", &Symbols::none()).unwrap();
        assert_eq!(
            s.threads.len(),
            1,
            "the filter keeps larp.exe's thread only"
        );
        let t = &s.threads[0];
        assert_eq!(t.label, "submit (tid 7)");
        // The first delta and the idle sample (threadCPUDelta 0) are not CPU time.
        assert_eq!(t.samples, 300);
        assert_eq!(t.self_counts.get("work"), Some(&200));
        assert_eq!(t.self_counts.get("main"), Some(&100));
        assert_eq!(t.self_counts.get("sleep"), None);
        // work > work counts once, not twice.
        assert_eq!(t.incl_counts.get("work"), Some(&200));
        assert_eq!(t.incl_counts.get("main"), Some(&300));
        assert_eq!(t.unmeasured, 0);
    }

    #[test]
    fn no_filter_keeps_every_process_busiest_first() {
        let s = summarize(FIXTURE.as_bytes(), "", &Symbols::none()).unwrap();
        let labels: Vec<&str> = s.threads.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["other (tid 9)", "submit (tid 7)"]);
        assert_eq!(s.interval_ms, 1.0);
    }

    #[test]
    fn a_null_cpu_delta_is_counted_as_unmeasured_not_as_idle() {
        let json = r#"{"threads":[{"name":"t","tid":1,"processName":"larp.exe",
            "samples":{"stack":[0,0,0],"threadCPUDelta":[null,null,40]},
            "stackTable":{"frame":[0],"prefix":[null]},
            "frameTable":{"address":[-1],"func":[0]},
            "funcTable":{"name":[0],"resource":[null]},
            "stringArray":["f"]}]}"#;
        let s = summarize(json.as_bytes(), "larp", &Symbols::none()).unwrap();
        // The first sample is ignored whatever it holds; the second has no measurement.
        assert_eq!(s.threads[0].samples, 40);
        assert_eq!(s.threads[0].unmeasured, 1);
    }

    #[test]
    fn a_thread_without_any_measured_cpu_time_is_told_not_left_out_in_silence() {
        let json = r#"{"threads":[{"name":"t","tid":1,"processName":"larp.exe",
            "samples":{"stack":[0,0,0],"threadCPUDelta":[null,null,null]},
            "stackTable":{"frame":[0],"prefix":[null]},
            "frameTable":{"address":[-1],"func":[0]},
            "funcTable":{"name":[0],"resource":[null]},
            "stringArray":["f"]}]}"#;
        let s = summarize(json.as_bytes(), "larp", &Symbols::none()).unwrap();
        assert!(s.threads.is_empty());
        assert_eq!(s.unmeasured, 2);
        // A thread of another process says nothing about this one.
        let s = summarize(json.as_bytes(), "explorer", &Symbols::none()).unwrap();
        assert_eq!(s.unmeasured, 0);
    }

    #[test]
    fn a_stack_whose_prefixes_loop_is_an_error_not_a_hang() {
        // Stack 1's prefix is 0 and stack 0's prefix is 1.
        let json = r#"{"threads":[{"name":"t","tid":1,"processName":"larp.exe",
            "samples":{"stack":[1],"weight":[1]},
            "stackTable":{"frame":[0,0],"prefix":[1,0]},
            "frameTable":{"address":[-1],"func":[0]},
            "funcTable":{"name":[0],"resource":[null]},
            "stringArray":["f"]}]}"#;
        let err = summarize(json.as_bytes(), "", &Symbols::none())
            .err()
            .unwrap();
        assert!(err.contains("loops back"), "{err}");
        // A self-referencing stack too.
        let json = json
            .replace(r#""prefix":[1,0]"#, r#""prefix":[0,0]"#)
            .replace(r#""stack":[1]"#, r#""stack":[0]"#);
        assert!(summarize(json.as_bytes(), "", &Symbols::none()).is_err());
    }

    #[test]
    fn without_cpu_deltas_each_sample_counts_its_weight_or_one() {
        let json = r#"{"threads":[{"name":"t","tid":1,"processName":"larp.exe",
            "samples":{"stack":[0,0,0],"weight":[2,1]},
            "stackTable":{"frame":[0],"prefix":[null]},
            "frameTable":{"address":[-1],"func":[0]},
            "funcTable":{"name":[0],"resource":[null]},
            "stringArray":["f"]}]}"#;
        let s = summarize(json.as_bytes(), "larp", &Symbols::none()).unwrap();
        // 2 + 1, and the third sample has no weight: it counts 1.
        assert_eq!(s.threads[0].samples, 4);
        assert_eq!(s.threads[0].self_counts.get("f"), Some(&4));
    }

    #[test]
    fn library_frames_take_the_sidecar_symbol_or_show_their_address() {
        let json = r#"{"libs":[{"name":"larp.exe","debugName":"larp.pdb"}],
          "threads":[{"name":"t","tid":1,"processName":"larp.exe",
            "samples":{"stack":[0,0,1],"threadCPUDelta":[0,10,5]},
            "stackTable":{"frame":[0,1],"prefix":[null,null]},
            "frameTable":{"address":[4096,65536],"func":[0,0]},
            "funcTable":{"name":[0],"resource":[0]},
            "resourceTable":{"lib":[0]},
            "stringArray":["?"]}]}"#;
        let syms = Symbols::from_json(&serde_json::json!({
            "string_table": ["larp_gpu::host::Host::submit::h0123456789abcdef"],
            "data": [{"debug_name": "LARP.PDB", "symbol_table": [{"rva": 4000, "size": 200, "symbol": 0}]}]
        }));
        let s = summarize(json.as_bytes(), "", &syms).unwrap();
        let t = &s.threads[0];
        assert_eq!(
            t.self_counts.get("larp_gpu::host::Host::submit (larp.pdb)"),
            Some(&10)
        );
        assert_eq!(t.self_counts.get("larp.pdb+0x10000"), Some(&5));
        assert_eq!(t.lib_counts.get("larp.pdb"), Some(&15));
    }

    #[test]
    fn overflowing_symbol_ranges_do_not_panic_or_match() {
        let syms = Symbols::from_json(&serde_json::json!({
            "string_table": ["valid", "overflow"],
            "data": [{
                "debug_name": "LARP.PDB",
                "symbol_table": [
                    {"rva": u64::MAX - 16, "size": 4, "symbol": 0},
                    {"rva": u64::MAX - 4, "size": 16, "symbol": 1}
                ]
            }]
        }));
        assert_eq!(syms.lookup("larp.pdb", u64::MAX - 13), Some("valid"));
        assert_eq!(syms.lookup("larp.pdb", u64::MAX - 1), None);
    }

    #[test]
    fn thread_json_is_borrowed_from_the_input_until_its_turn() {
        let input = br#"{"threads":[{"tid":7},{"tid":9}],"shared":{"stringArray":["worker"]}}"#;
        let profile: Profile = serde_json::from_slice(input).unwrap();
        let threads = profile.threads.unwrap();
        assert_eq!(threads.len(), 2);
        for thread in &threads {
            assert!(input.as_ptr_range().contains(&thread.get().as_ptr()));
        }
    }

    #[test]
    fn missing_or_null_thread_list_is_empty() {
        for json in ["{}", r#"{"threads":null}"#] {
            let s = summarize(json.as_bytes(), "", &Symbols::none()).unwrap();
            assert!(s.threads.is_empty());
        }
    }

    #[test]
    fn tidy_truncates_long_unicode_names_at_a_character_boundary() {
        let name = format!("{}{}", "a".repeat(139), "\u{00e9}\u{00e9}");
        let short = tidy(&name);
        assert_eq!(short, format!("{}{}", "a".repeat(139), '\u{2026}'));
    }

    #[test]
    fn malformed_input_is_an_error_not_a_panic() {
        let not_json = summarize(b"not json", "", &Symbols::none()).err().unwrap();
        assert!(not_json.starts_with("not a samply"), "{not_json}");
        let bad_thread = summarize(br#"{"threads":[{"tid":1},{"tid":]}"#, "", &Symbols::none());
        assert!(bad_thread.is_err());
        assert!(
            read_profile("no/such/profile.json.gz")
                .err()
                .unwrap()
                .starts_with("cannot open")
        );
    }

    #[test]
    fn a_missing_sidecar_means_addresses_only_and_a_corrupt_one_is_an_error() {
        let dir = std::env::temp_dir().join(format!("profile-summary-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("absent.syms.json");
        assert!(
            Symbols::load(missing.to_str().unwrap())
                .unwrap()
                .by_lib
                .is_empty()
        );
        let corrupt = dir.join("corrupt.syms.json");
        std::fs::write(&corrupt, "{ not json").unwrap();
        let err = Symbols::load(corrupt.to_str().unwrap()).err().unwrap();
        assert!(err.contains("not a samply symbol sidecar"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_sidecar_name_drops_one_gz_suffix_only() {
        assert_eq!(
            syms_path("run/larp-cpu.json.gz"),
            "run/larp-cpu.json.syms.json"
        );
        assert_eq!(
            syms_path("run/larp-cpu.json"),
            "run/larp-cpu.json.syms.json"
        );
        // trim_end_matches would remove every trailing ".gz".
        assert_eq!(syms_path("x.gz.gz"), "x.gz.syms.json");
    }
}
