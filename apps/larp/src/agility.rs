//! Microsoft's Agility SDK runtime for the host device.
//!
//! The D3D12 loader reads two data exports of the program,
//! `D3D12SDKVersion` and `D3D12SDKPath`, and loads that version's
//! `D3D12Core.dll` (and `d3d12SDKLayers.dll`, the debug layer of the same
//! version) from the path, relative to the program, in place of the
//! system's. `build.rs` exports them. The layer needs it for buffer views
//! by byte offset (`larp_gpu` `byteviews`): the system's runtime of
//! Windows 11 24H2 has no `ID3D12Device15`.
//!
//! With the exports and no such folder the loader makes no device, so the
//! two files (the package `Microsoft.Direct3D.D3D12` on nuget.org, its
//! `build/native/bin/x64`; both redistributable) go into `D3D12\` beside
//! `larp.exe`. vkd3d-proton reads neither export.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use larp_gpu::capabilities::AgilityRuntime;

/// The version of the runtime in `D3D12\` (`D3D12_SDK_VERSION` of package
/// 1.620.2), or what [`choose`] puts in its place before Direct3D 12 is
/// loaded. (An atomic: the same bytes as a `u32`, in memory that can be
/// written.)
#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: AtomicU32 = AtomicU32::new(620);

/// Windows reads [`D3D12SDKVersion`] when `d3d12.dll` is loaded; `build.rs`
/// has that load wait for its first use, so this, first thing in `main`,
/// sets the version Windows reads:
///
/// - `LARP_AGILITY=0`: Windows' own runtime (System32's `D3D12Core.dll`,
///   by the version it exports), so a device removal that goes with the
///   Agility SDK's runtime can be told from one that does not. Buffer views
///   are then made by element (that runtime has no `ID3D12Device15`).
/// - no `D3D12\D3D12Core.dll` beside the program: Windows' own, in place
///   of a loader that makes no device.
/// - a `D3D12Core.dll` there of another version than 620: that version
///   (asking for 620 of a 1.618 or 1.614 file makes Windows refuse
///   Direct3D 12 altogether, 0x887E0003).
pub fn choose() {
    let off = std::env::var("LARP_AGILITY")
        .is_ok_and(|v| larp_core::switch::match_word(&v, &["0", "off", "system"]).is_some());
    let core = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("D3D12").join("D3D12Core.dll")));
    let bytes = core.as_ref().and_then(|c| std::fs::read(c).ok());
    let (version, why, tell) = decide(
        off,
        bytes.as_deref().map(larp_core::agility::agility_version),
        os_runtime,
    );
    let _ = DECISION.set((version, why));
    D3D12SDKVersion.store(version, Ordering::Relaxed);
    if tell {
        eprintln!("D3D12 runtime: asking Windows for SDK version {version} ({why})");
    }
}

/// What [`choose`] decides, with the system runtime resolved only by the
/// branches that need it: the common local-Agility-620 path never reads
/// System32's `D3D12Core.dll`.
fn decide(
    off: bool,
    local: Option<Option<u32>>,
    os_runtime: impl FnOnce() -> u32,
) -> (u32, &'static str, bool) {
    match (off, local) {
        (true, _) => (os_runtime(), "LARP_AGILITY=0", true),
        (false, None) => (
            os_runtime(),
            "no D3D12\\D3D12Core.dll beside larp.exe",
            true,
        ),
        (false, Some(None)) => (
            os_runtime(),
            "D3D12\\D3D12Core.dll is no Agility SDK runtime",
            true,
        ),
        (false, Some(Some(620))) => (
            620,
            "the version of D3D12\\D3D12Core.dll beside larp.exe",
            false,
        ),
        (false, Some(Some(v))) => (v, "the version of D3D12\\D3D12Core.dll", true),
    }
}

/// The runtime choice [`choose`] made, for `larp gpu-report`. `None` only if
/// no report ever asked before `choose` ran (it runs first in `main`). The
/// system runtime's version is resolved here, so a normal launch does not
/// read System32's `D3D12Core.dll` for a report it will not print.
pub fn runtime() -> Option<AgilityRuntime> {
    let (requested_sdk_version, source) = *DECISION.get()?;
    Some(AgilityRuntime {
        requested_sdk_version,
        system_sdk_version: os_runtime(),
        source: source.to_owned(),
    })
}

/// The choice [`choose`] made, without allocating: the report's accessor
/// fills in the system runtime only when it is asked for.
static DECISION: OnceLock<(u32, &'static str)> = OnceLock::new();

/// The version Windows' own runtime exports (System32's `D3D12Core.dll`);
/// asking for it, or less, keeps that runtime. 4 (the first Agility SDK's)
/// where the file is missing or unreadable.
fn os_runtime() -> u32 {
    larp_core::agility::system_runtime()
        .filter(|&v| v >= 4)
        .unwrap_or(4)
}

/// A pointer to a constant string, as the export is declared in C
/// (`const char*`).
#[repr(transparent)]
pub struct Path(*const u8);
// SAFETY: it points to a constant.
unsafe impl Sync for Path {}

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: Path = Path(c".\\D3D12\\".as_ptr().cast());

#[cfg(test)]
mod tests {
    use super::decide;
    #[test]
    fn agility_off_words_are_case_insensitive() {
        for value in [
            "0", "off", "OFF", "Off", "oFf", " off ", "system", "SYSTEM", "System", "sYsTeM",
            " SYSTEM ",
        ] {
            assert!(
                larp_core::switch::match_word(value, &["0", "off", "system"]).is_some(),
                "{value:?} should choose Windows' own runtime"
            );
        }
        // Only `0`, `off` and `system` choose it, as this reader has always
        // taken them; `false` and `no` keep the bundled Agility SDK.
        for value in [
            "", "1", "on", "true", "false", "FALSE", "no", "NO", "systems",
        ] {
            assert!(
                larp_core::switch::match_word(value, &["0", "off", "system"]).is_none(),
                "{value:?} should keep the bundled Agility SDK"
            );
        }
    }

    #[test]
    fn the_system_runtime_is_resolved_only_where_a_launch_needs_it() {
        use std::cell::Cell;
        for (off, local, expected_version, expect_call, expect_tell) in [
            (false, Some(Some(620)), 620, false, false),
            (false, None, 616, true, true),
            (false, Some(None), 616, true, true),
            (true, Some(Some(620)), 616, true, true),
            (false, Some(Some(614)), 614, false, true),
        ] {
            let calls = Cell::new(0u32);
            let (version, why, tell) = decide(off, local, || {
                calls.set(calls.get() + 1);
                616
            });
            assert_eq!(version, expected_version, "off={off} local={local:?}");
            assert_eq!(
                calls.get(),
                u32::from(expect_call),
                "off={off} local={local:?}"
            );
            assert_eq!(tell, expect_tell, "off={off} local={local:?}");
            assert!(!why.is_empty());
        }
    }

    #[test]
    fn the_620_decision_does_not_mention_a_system_runtime() {
        let (version, why, tell) = decide(false, Some(Some(620)), || panic!("must stay lazy"));
        assert_eq!(version, 620);
        assert_eq!(why, "the version of D3D12\\D3D12Core.dll beside larp.exe");
        assert!(!tell);
    }
}
