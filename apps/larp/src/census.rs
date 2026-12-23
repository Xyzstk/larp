//! Which imports do titles need, and which do we cover?

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use larp_hle::{HleResolver, HostPolicy};
use larp_loader::Provenance;
use larp_pe::{ImageInfo, ImportSymbol};

#[derive(Default)]
struct DllStats {
    functions: BTreeSet<ImportSymbol>,
    hle: usize,
    host: usize,
    missing: usize,
    images: BTreeSet<PathBuf>,
}

pub fn run(paths: Vec<PathBuf>, strict: bool, list_missing: bool) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });

    let mut images = 0usize;
    let mut failed = Vec::new();
    let mut dlls: BTreeMap<String, DllStats> = BTreeMap::new();
    let mut missing: BTreeMap<(String, String), BTreeSet<PathBuf>> = BTreeMap::new();

    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            let path = entry.path();
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(data) = read_pe(path) else {
                continue;
            };
            let info = match data
                .map_err(anyhow::Error::from)
                .and_then(|d| ImageInfo::parse(&d).map_err(anyhow::Error::from))
            {
                Ok(info) => info,
                Err(e) => {
                    failed.push((path.to_path_buf(), e.to_string()));
                    continue;
                }
            };
            images += 1;
            for module in info.imports.iter().chain(&info.delay_imports) {
                let key = module.dll.to_ascii_lowercase();
                let stats = dlls.entry(key.clone()).or_default();
                stats.images.insert(path.to_path_buf());
                for e in &module.entries {
                    let class = resolver.classify(&module.dll, &e.symbol);
                    if class.is_none() {
                        missing
                            .entry((key.clone(), e.symbol.to_string()))
                            .or_default()
                            .insert(path.to_path_buf());
                    }
                    // Count each dll!function once across all images.
                    if stats.functions.insert(e.symbol.clone()) {
                        match class {
                            Some(Provenance::Hle) => stats.hle += 1,
                            Some(Provenance::Host) => stats.host += 1,
                            Some(Provenance::Title) => unreachable!("census maps no title DLLs"),
                            None => stats.missing += 1,
                        }
                    }
                }
            }
        }
    }

    println!("{images} images scanned, {} unreadable", failed.len());
    for (p, e) in &failed {
        println!("  skipped {}: {e}", p.display());
    }
    println!(
        "\n{:<56} {:>6} {:>6} {:>6} {:>8} {:>7}",
        "dll", "funcs", "hle", "host", "missing", "images"
    );
    let (mut f, mut h, mut o, mut m) = (0, 0, 0, 0);
    for (dll, s) in &dlls {
        println!(
            "{dll:<56} {:>6} {:>6} {:>6} {:>8} {:>7}",
            s.functions.len(),
            s.hle,
            s.host,
            s.missing,
            s.images.len()
        );
        f += s.functions.len();
        h += s.hle;
        o += s.host;
        m += s.missing;
    }
    println!("{:<56} {f:>6} {h:>6} {o:>6} {m:>8}", "TOTAL");

    if list_missing {
        let mut rows: Vec<_> = missing.into_iter().collect();
        rows.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        println!("\nmissing (by number of images using it)");
        for ((dll, sym), users) in rows {
            println!("  {:>4}  {dll}!{sym}", users.len());
        }
    }
    Ok(())
}

/// Read an extension-agnostic PE from one handle. Open/read errors during
/// the cheap MZ sniff keep the old skip behavior; errors after a valid MZ
/// header are returned to the caller for reporting.
fn read_pe(path: &Path) -> Option<std::io::Result<Vec<u8>>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut magic = [0u8; 2];
    if file.read_exact(&mut magic).is_err() || &magic != b"MZ" {
        return None;
    }
    Some({
        let capacity = file
            .metadata()
            .ok()
            .and_then(|metadata| usize::try_from(metadata.len()).ok())
            .unwrap_or(0);
        let mut data = Vec::with_capacity(capacity);
        data.extend_from_slice(&magic);
        file.read_to_end(&mut data).map(|_| data)
    })
}

#[cfg(test)]
mod tests {
    use super::read_pe;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_file(bytes: &[u8]) -> PathBuf {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("larp-census-pe-{}-{id}.bin", std::process::id()));
        fs::write(&path, bytes).expect("write test PE");
        path
    }

    #[test]
    fn read_pe_skips_non_mz_files() {
        let path = temp_file(b"not a PE");
        assert!(read_pe(&path).is_none());
        fs::remove_file(path).expect("remove test file");
    }

    #[test]
    fn read_pe_returns_the_entire_file_from_offset_zero() {
        let bytes = b"MZPE payload";
        let path = temp_file(bytes);
        let actual = read_pe(&path)
            .expect("MZ header")
            .expect("read complete PE");
        assert_eq!(actual, bytes);
        fs::remove_file(path).expect("remove test file");
    }

    #[test]
    fn read_pe_skips_files_shorter_than_the_magic() {
        let path = temp_file(b"M");
        assert!(read_pe(&path).is_none());
        fs::remove_file(path).expect("remove test file");
    }
}
