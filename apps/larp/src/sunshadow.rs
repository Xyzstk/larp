//! Byte-checked title patch redirecting the two sun angular reach loads to a
//! near writable [`AtomicU32`] cell managed by [`larp_hle::sunreach`].

use std::sync::atomic::AtomicU32;

/// Target instruction RVAs in retail `game_scarlett_master.exe`
/// (`vmulss xmm0, xmm0, [rip+disp32]`, 8 bytes each).
const AT: [usize; 2] = [0x97_feb0, 0x97_eb10];

/// Original read-only float constant RVA (`0.5f32.to_radians()`, `0x3c0e_fa35`).
const WAS: usize = 0x615_be20;

/// Byte length of `vmulss xmm0, xmm0, [rip+disp32]`.
const INSN_LEN: usize = 8;

/// Prefix of `vmulss xmm0, xmm0, dword ptr [rip+disp32]`.
const VMULSS_RIP_PREFIX: [u8; 4] = [0xc5, 0xfa, 0x59, 0x05];

/// Encodes `vmulss xmm0, xmm0, [rip+disp32]` at `site` reading `target`, or
/// returns `None` if the relative displacement overflows `i32`.
fn encode_vmulss(site: usize, target: usize) -> Option<[u8; INSN_LEN]> {
    let next_rip = site.checked_add(INSN_LEN)?;
    let disp = i32::try_from((target as i128).checked_sub(next_rip as i128)?).ok()?;
    let disp_bytes = disp.to_le_bytes();
    Some([
        VMULSS_RIP_PREFIX[0],
        VMULSS_RIP_PREFIX[1],
        VMULSS_RIP_PREFIX[2],
        VMULSS_RIP_PREFIX[3],
        disp_bytes[0],
        disp_bytes[1],
        disp_bytes[2],
        disp_bytes[3],
    ])
}

/// Verifies both `vmulss` instructions and the `TITLE` float at `WAS`, then
/// allocates a near writable cell and redirects both loads to it. Leaves the
/// image untouched if any byte differs or the image is smaller than expected.
///
/// # Safety
/// `base..base + image_size` must be the mapped title image before any title
/// threads begin executing.
pub unsafe fn install(base: usize, image_size: usize) {
    if AT
        .iter()
        .any(|&rva| rva.saturating_add(INSN_LEN) > image_size)
        || WAS.saturating_add(4) > image_size
    {
        tracing::info!(
            "shadow sharpness: image too small for known sun-reach sites, leaving stock"
        );
        return;
    }

    let expected_const = larp_hle::sunreach::TITLE.to_le_bytes();
    // SAFETY: bounds checked above against `image_size`.
    let actual_const = unsafe { std::slice::from_raw_parts((base + WAS) as *const u8, 4) };
    if actual_const != expected_const {
        tracing::info!(
            rva = format_args!("{WAS:#x}"),
            "shadow sharpness: sun angular reach constant mismatch, leaving stock"
        );
        return;
    }

    let mut expected_insns = [[0u8; INSN_LEN]; 2];
    for (i, &rva) in AT.iter().enumerate() {
        let Some(expected) = encode_vmulss(rva, WAS) else {
            return;
        };
        // SAFETY: bounds checked above against `image_size`.
        let actual = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, INSN_LEN) };
        if actual != expected {
            tracing::info!(
                rva = format_args!("{rva:#x}"),
                "shadow sharpness: sun-reach instruction bytes differ, leaving stock"
            );
            return;
        }
        expected_insns[i] = expected;
    }

    let page = match larp_loader::near_data(base + AT[0], 4096) {
        Ok(addr) => addr,
        Err(e) => {
            tracing::warn!(error = %e, "shadow sharpness: could not allocate near data page");
            return;
        }
    };
    if page % std::mem::align_of::<AtomicU32>() != 0 {
        tracing::warn!(
            address = format_args!("{page:#x}"),
            "shadow sharpness: unaligned near data page"
        );
        return;
    }

    let mut patched_insns = [[0u8; INSN_LEN]; 2];
    for (i, &rva) in AT.iter().enumerate() {
        let Some(patched) = encode_vmulss(base + rva, page) else {
            tracing::warn!(
                rva = format_args!("{rva:#x}"),
                "shadow sharpness: near data page out of RIP-relative reach"
            );
            return;
        };
        patched_insns[i] = patched;
    }

    // SAFETY: `page` is a fresh aligned writable 4096-byte allocation that
    // lives for the remainder of the process.
    let cell: &'static AtomicU32 = unsafe {
        let ptr = page as *mut AtomicU32;
        ptr.write(AtomicU32::new(larp_hle::sunreach::TITLE));
        &*ptr
    };

    // SAFETY: both sites were byte-verified above before title threads start.
    let patch = |site: usize, from: &[u8; INSN_LEN], to: &[u8; INSN_LEN]| unsafe {
        larp_loader::patch(base + AT[site], from, to)
    };
    match patch_pair(&expected_insns, &patched_insns, patch) {
        Ok(()) => {}
        Err(PairPatchError::First(error)) => {
            tracing::warn!(error = %error, rva = format_args!("{:#x}", AT[0]), "shadow sharpness: first patch failed");
            return;
        }
        Err(PairPatchError::SecondRolledBack(error)) => {
            tracing::warn!(error = %error, rva = format_args!("{:#x}", AT[1]), "shadow sharpness: second patch failed, first one rolled back");
            return;
        }
        Err(PairPatchError::RollbackFailed { second, rollback }) => {
            tracing::warn!(
                error = %second,
                %rollback,
                rollback_rva = format_args!("{:#x}", AT[0]),
                rva = format_args!("{:#x}", AT[1]),
                "shadow sharpness: second patch failed and the first could not be rolled back; the first site's current state is unknown"
            );
            return;
        }
    }
    larp_hle::sunreach::placed(cell);
    tracing::info!("shadow sharpness: sun angular reach cell installed");
}

// Outcome of applying two related code patches, including rollback of the first.
enum PairPatchError<E> {
    First(E),
    SecondRolledBack(E),
    RollbackFailed { second: E, rollback: E },
}

// Applies both sites in order and restores site zero if site one fails.
fn patch_pair<E>(
    expected: &[[u8; INSN_LEN]; 2],
    patched: &[[u8; INSN_LEN]; 2],
    mut patch: impl FnMut(usize, &[u8; INSN_LEN], &[u8; INSN_LEN]) -> Result<(), E>,
) -> Result<(), PairPatchError<E>> {
    patch(0, &expected[0], &patched[0]).map_err(PairPatchError::First)?;
    if let Err(second) = patch(1, &expected[1], &patched[1]) {
        return match patch(0, &patched[0], &expected[0]) {
            Ok(()) => Err(PairPatchError::SecondRolledBack(second)),
            Err(rollback) => Err(PairPatchError::RollbackFailed { second, rollback }),
        };
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_pair_rolls_back_the_first_site_when_the_second_fails() {
        let expected = [[1; INSN_LEN], [2; INSN_LEN]];
        let patched = [[3; INSN_LEN], [4; INSN_LEN]];
        let mut calls = Vec::new();
        let result = patch_pair(&expected, &patched, |site, from, to| {
            calls.push((site, *from, *to));
            if site == 1 { Err("second") } else { Ok(()) }
        });
        assert!(matches!(
            result,
            Err(PairPatchError::SecondRolledBack("second"))
        ));
        assert_eq!(
            calls,
            [
                (0, expected[0], patched[0]),
                (1, expected[1], patched[1]),
                (0, patched[0], expected[0]),
            ]
        );
    }

    #[test]
    fn patch_pair_preserves_both_errors_when_rollback_fails() {
        let expected = [[1; INSN_LEN], [2; INSN_LEN]];
        let patched = [[3; INSN_LEN], [4; INSN_LEN]];
        let mut calls = 0;
        let result = patch_pair(&expected, &patched, |site, _, _| {
            calls += 1;
            match (site, calls) {
                (0, 1) => Ok(()),
                (1, 2) => Err("second"),
                (0, 3) => Err("rollback"),
                _ => unreachable!(),
            }
        });
        assert!(matches!(
            result,
            Err(PairPatchError::RollbackFailed {
                second: "second",
                rollback: "rollback"
            })
        ));
        assert_eq!(calls, 3);
    }

    #[test]
    fn patch_pair_does_not_attempt_the_second_site_when_the_first_fails() {
        let expected = [[1; INSN_LEN], [2; INSN_LEN]];
        let patched = [[3; INSN_LEN], [4; INSN_LEN]];
        let mut calls = 0;
        let result = patch_pair(&expected, &patched, |_, _, _| {
            calls += 1;
            Err("first")
        });
        assert!(matches!(result, Err(PairPatchError::First("first"))));
        assert_eq!(calls, 1);
    }
    #[test]
    fn encodes_expected_stock_vmulss_displacements() {
        let insn0 = encode_vmulss(AT[0], WAS).expect("site 0 fits i32");
        assert_eq!(&insn0[..4], &VMULSS_RIP_PREFIX);
        let disp0 = i32::from_le_bytes(insn0[4..8].try_into().unwrap());
        assert_eq!((AT[0] + INSN_LEN) as i64 + i64::from(disp0), WAS as i64);

        let insn1 = encode_vmulss(AT[1], WAS).expect("site 1 fits i32");
        assert_eq!(&insn1[..4], &VMULSS_RIP_PREFIX);
        let disp1 = i32::from_le_bytes(insn1[4..8].try_into().unwrap());
        assert_eq!((AT[1] + INSN_LEN) as i64 + i64::from(disp1), WAS as i64);
    }

    #[test]
    fn rejects_out_of_range_displacement() {
        assert!(encode_vmulss(0x1000, 0x1000 + (i32::MAX as usize) + 64).is_none());
    }
}
