//! The counters of the traced rays' materials, for the replacements that add to them by bytes
//! (`LARP_RAW_RAY_COUNTERS`).
//!
//! The programs that trace reflections, bounced light and water count how many rays hit each
//! material, and later dispatches light each material's rays by that count. The title's view of
//! the counters is a typed buffer of 32-bit integers, and its programs add to them through it.
//! The replacements of these programs add through a byte-address buffer of the same entry
//! ([`PROGRAMS`]). D3D12 asks for a raw view there; other cards take the typed one, but Xe2
//! (Arc B) is reported to lose the additions past the first 64 counters. Those materials' rays are
//! then never lit and leave blurry squares.
//!
//! There a stage that runs such a program gets a raw view of the same bytes at these entries, in
//! single slots of its own list (`crate::draw`, `stage_lists`). Every other program keeps the
//! title's view, and no shader changes.

use crate::descriptor::View;
use larp_shader::RootType;
use larp_shader::emit::HostShader;

/// The user-data dword that holds the table with the counters, in every program below.
const TABLE_WORD: u32 = 5;

/// The replacements that count through a byte-address buffer, by the title's program, and the
/// entries of the table they count in, which they use in no other way. In order of the names.
///
/// The replacements of the lamps' shadow rays are left out: they add to the first two counters of
/// their buffer alone, and read the same entry through the typed view.
const PROGRAMS: [(&str, &[u32]); 21] = [
    ("08e50a381bf0a55d", &[11, 15]),
    ("0f9382de73901605", &[6]),
    ("0fa0a1fcb90a8d21", &[10, 14]),
    ("306e8053bb5c7b83", &[8]),
    ("3592426e3e9142d8", &[9, 11, 12]),
    ("36f04a4ed0ad1d9b", &[9]),
    ("381ef16494cc782d", &[10, 14]),
    ("3adb6fc86da11a5b", &[8]),
    ("3d121c93c7f9a057", &[9]),
    ("41d9434155880e8a", &[11, 15]),
    ("6d7fe7745ab9c6d8", &[11, 15]),
    ("8e5d070d8d4793ea", &[11, 15]),
    ("9ac4b1d124bf5473", &[8]),
    ("a74a0746279f960d", &[9, 11, 12]),
    ("aeb93e0888250bd3", &[9, 11, 12]),
    ("b58eb3ca6ee46427", &[9, 11, 12]),
    ("ca91c1392fd098a4", &[6]),
    ("caf96a3229145fa6", &[11]),
    ("d5f6125b52723fc9", &[6]),
    ("f22a76fcb967ee59", &[8]),
    ("f76abe011ea678b3", &[6]),
];

/// Where a stage's program counts: the root parameter of the table and its entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Counters {
    pub(crate) slot: u8,
    pub(crate) entries: &'static [u32],
}

/// Whether the counters get views of their own: as `asked`, else on Arc B under Windows.
fn wanted(asked: Option<bool>, battlemage: bool) -> bool {
    asked.unwrap_or(battlemage)
}

/// [`wanted`] of this host, asked once at the first bind of a replacement (the device is made).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = larp_core::switch::asked("LARP_RAW_RAY_COUNTERS");
        let on = wanted(asked, crate::host::is_intel_battlemage());
        if on {
            tracing::info!(
                ?asked,
                "ray counters: the replacements that count the rays of each material get a raw view of the counters \
                 (LARP_RAW_RAY_COUNTERS)"
            );
        }
        on
    })
}

/// Where the replacement of program `hash` counts, as `host` binds it; None for a program that
/// does not count so.
fn counters(hash: &str, host: &HostShader) -> Option<Counters> {
    let at = PROGRAMS.binary_search_by_key(&hash, |p| p.0).ok()?;
    let table = host.user_data.iter().find(|u| u.index == TABLE_WORD && u.root == RootType::Table)?;
    Some(Counters { slot: table.slot, entries: PROGRAMS[at].1 })
}

/// [`counters`] of a replacement at its bind, where the host needs them.
pub(crate) fn of(hash: &str, host: &HostShader) -> Option<Counters> {
    if on() { counters(hash, host) } else { None }
}

/// `view` as a raw view of the same bytes: for a typed buffer view of 32-bit integers with
/// unordered access; None for every other view.
pub(crate) fn raw(view: &View) -> Option<View> {
    /// D3D12's buffer dimension, in a view's and in a resource's description.
    const BUFFER: u32 = 1;
    const R32_TYPELESS: u32 = 39;
    const R32_UINT: u32 = 42;
    const R32_SINT: u32 = 43;
    /// `D3D12_BUFFER_UAV_FLAG_RAW`, in the description's ninth dword.
    const RAW: u32 = 1;
    let mut view = view.clone();
    let desc: &mut [u32] = match &mut view {
        View::Unordered(_, _, Some(desc)) => desc,
        View::Placed(true, resource, desc) if resource[0] == BUFFER => desc,
        _ => return None,
    };
    if desc[1] != BUFFER || !matches!(desc[0], R32_UINT | R32_SINT) {
        return None;
    }
    // (elements of 4 bytes either way: the first one and their number hold)
    (desc[0], desc[8]) = (R32_TYPELESS, RAW);
    Some(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    /// The identifiers of `text`, in order.
    fn names(text: &str) -> impl DoubleEndedIterator<Item = &str> {
        text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter(|name| !name.is_empty())
    }

    /// The name a line gives a value to, and the value.
    fn assigned(line: &str) -> Option<(&str, &str)> {
        let (left, value) = line.split_once(" = ")?;
        let name = left.rsplit(' ').next()?;
        name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_').then_some((name, value))
    }

    /// The value last given to `name` in `code`.
    fn value<'a>(code: &[&'a str], name: &str) -> Option<&'a str> {
        code.iter().rev().filter_map(|line| assigned(line)).find(|a| a.0 == name).map(|a| a.1)
    }

    /// The table entry `text` finds a view's slot by: the name of the table's place and the
    /// entry's offset in bytes.
    fn place(text: &str) -> Option<(&str, u32)> {
        let left = match text.split_once("u) >> 5u") {
            Some((left, _)) => left,
            None => text.split_once("rt_table_offset(")?.1.split_once("u)")?.0,
        };
        let (table, offset) = left.rsplit_once(" + ")?;
        Some((names(table).next_back()?, offset.parse().ok()?))
    }

    /// The user-data dword `name` holds: a component of one of the user data's rows.
    fn user_word(code: &[&str], name: &str) -> Option<u32> {
        let (row, part) = value(code, name)?.trim_end_matches(';').split_once('.')?;
        let (_, row) = value(code, row)?.split_once("_m0[")?;
        Some(4 * row.split_once("u]")?.0.parse::<u32>().ok()? + "xyzw".find(part)? as u32)
    }

    /// The table entries `code` has atomics on, by (user-data dword, byte offset), each with the
    /// functions that make another view of it than a byte-address buffer; and what the atomics
    /// it finds no entry for are called on.
    fn atomics<'a>(code: &[&'a str]) -> (BTreeMap<(u32, u32), BTreeSet<&'a str>>, BTreeSet<&'a str>) {
        let (mut found, mut others) = (BTreeMap::new(), BTreeSet::new());
        for (n, line) in code.iter().enumerate() {
            let Some((on, _)) = line.split_once(".Interlocked") else { continue };
            let mut text = on;
            let at = (0..10).find_map(|_| {
                let at = place(text);
                if at.is_none() {
                    text = names(text).find_map(|name| value(&code[..n], name)).unwrap_or("");
                }
                at
            });
            let Some((table, offset)) = at else {
                others.insert(on);
                continue;
            };
            let word = user_word(&code[..n], table).expect("the table's user data");
            // every name of the table's place, and the names made from the entry
            let same = format!("{table};");
            let tables = code.iter().filter_map(|line| assigned(line)).filter(|a| a.1 == same).map(|a| a.0);
            let marks: Vec<String> = tables.chain([table]).map(|t| format!("{t} + {offset}u")).collect();
            let mut made = BTreeSet::new();
            let typed: &mut BTreeSet<&str> = found.entry((word, offset)).or_default();
            for line in code {
                if !marks.iter().any(|m| line.contains(m)) && !names(line).any(|name| made.contains(name)) {
                    continue;
                }
                let views: Vec<&str> = names(line).filter(|n| n.starts_with("heap_") || n.starts_with("h_")).collect();
                if let (Some((name, _)), true, false) = (assigned(line), views.is_empty(), line.contains("shift")) {
                    made.insert(name);
                }
                typed.extend(views.iter().filter(|v| !v.contains("RWByteAddressBuffer") && !v.contains("uav_raw")));
            }
        }
        (found, others)
    }

    /// [`PROGRAMS`] are the replacements whose sources count in an entry of the table through
    /// byte-address buffers alone.
    #[test]
    fn every_replacement_that_counts_by_bytes_is_listed() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../shaders/replace");
        let (mut by_bytes, mut read_typed, mut others) = (BTreeMap::new(), BTreeSet::new(), BTreeSet::new());
        for file in std::fs::read_dir(dir).expect(dir) {
            let path = file.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let Some(hash) = name.strip_suffix(".compute.hlsl") else { continue };
            let text = std::fs::read_to_string(&path).unwrap();
            let code: Vec<&str> = text.lines().map(|l| l.split("//").next().unwrap_or("").trim()).collect();
            let (found, rest) = atomics(&code);
            for ((word, offset), typed) in found {
                assert_eq!((word, offset % 32), (TABLE_WORD, 0), "{hash}");
                if typed.is_empty() {
                    by_bytes.entry(hash.to_owned()).or_insert_with(Vec::new).push(offset / 32);
                } else {
                    read_typed.insert(hash.to_owned());
                }
            }
            others.extend(rest.into_iter().filter(|on| *on != "rt_counts").map(|_| hash.to_owned()));
        }
        let listed: BTreeMap<String, Vec<u32>> = PROGRAMS.iter().map(|p| (p.0.to_owned(), p.1.to_vec())).collect();
        assert_eq!(by_bytes, listed);
        // The lamps' shadow rays.
        let lamps = [
            "002e93a6cc2aa355", "07c93bfb77fecebb", "0e64f14fae060d04", "4e816e1ef600ddcf", "559d9f0184e15fe3",
            "96ccb14ef981fd85", "dbdbf36298727135",
        ];
        assert!(read_typed.iter().eq(lamps.iter()), "{read_typed:?}");
        // The title's own view is raw there.
        assert!(others.iter().eq(["1aa247ed3653b616", "d3c330847c597f3c", "ecbdc68c0c21db6f"].iter()), "{others:?}");
        assert!(PROGRAMS.windows(2).all(|p| p[0].0 < p[1].0), "in order");
    }

    #[test]
    fn a_typed_view_of_integers_is_shown_raw_over_the_same_bytes() {
        // (format, dimension, first element, count, stride, flags)
        let desc = |format, dimension, stride, flags| [format, dimension, 6, 0, 4096, stride, 0, 0, flags, 0];
        let object = |desc| View::Unordered(0x1000, 0, Some(desc));
        for format in [42, 43] {
            assert_eq!(raw(&object(desc(format, 1, 0, 0))), Some(object(desc(39, 1, 0, 1))), "{format}");
        }
        // floats, structures, a raw view, a texture
        for other in [desc(41, 1, 0, 0), desc(0, 1, 16, 0), desc(39, 1, 0, 1), desc(42, 4, 0, 0)] {
            assert_eq!(raw(&object(other)), None, "{other:?}");
        }
        assert_eq!(raw(&View::Unordered(0x1000, 0, None)), None);
        assert_eq!(raw(&View::Shader(0x1000, Some(desc(42, 1, 0, 0)))), None);
        // a view of memory without a resource object
        let placed = |unordered, kind, view: [u32; 10]| {
            let (mut resource, mut words) = ([0; 14], [0; 16]);
            resource[0] = kind;
            words[..10].copy_from_slice(&view);
            (words[10], words[11]) = (0x8000, 2);
            View::Placed(unordered, resource, words)
        };
        assert_eq!(raw(&placed(true, 1, desc(42, 1, 0, 0))), Some(placed(true, 1, desc(39, 1, 0, 1))));
        assert_eq!(raw(&placed(false, 1, desc(42, 1, 0, 0))), None);
        assert_eq!(raw(&placed(true, 3, desc(42, 4, 0, 0))), None);
    }

    /// The entries lie in the table that user-data dword 5 names, whatever root parameter it is.
    #[test]
    fn a_listed_replacement_counts_in_the_table_of_its_user_data() {
        let user = |index, slot, root| larp_shader::emit::UserData { index, slot, root, dword: 0 };
        let host = |user_data| HostShader {
            stage: larp_shader::HwStage::Cs,
            dxil: Vec::new(),
            user_data,
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted_srvs: Vec::new(),
        };
        let bound = host(vec![user(4, 0, RootType::Table), user(5, 2, RootType::Table), user(6, 3, RootType::Constants)]);
        for (hash, entries) in PROGRAMS {
            assert_eq!(counters(hash, &bound), Some(Counters { slot: 2, entries }), "{hash}");
        }
        assert_eq!(counters("002e93a6cc2aa355", &bound), None, "the lamps' shadow rays");
        assert_eq!(counters(PROGRAMS[0].0, &host(vec![user(5, 2, RootType::Constants)])), None);
    }

    #[test]
    fn arc_b_gets_raw_counters_and_the_switch_wins() {
        assert!(wanted(None, true) && !wanted(None, false));
        assert!(!wanted(Some(false), true) && wanted(Some(true), false));
    }
}
