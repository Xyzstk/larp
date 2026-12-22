//! Runtime sun angular reach cell for live Cascade 0 shadow sharpness.
//!
//! The title scales sun penumbra width by a constant half-degree angular reach
//! (`TITLE = 0x3c0e_fa35`, `0.5f32.to_radians()`). Patching the two
//! `vmulss xmm0, xmm0, [rip+disp32]` sites in `apps/larp/src/sunshadow.rs` to
//! read from a near writable [`AtomicU32`] cell allows narrowing that angular
//! reach live on an exponential 1x..100x curve across `0%..=100%` with zero
//! GPU cost and zero visual change at the default `0%`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// Title's stock sun angular reach constant: `0.5f32.to_radians()`.
pub const TITLE: u32 = 0x3c0e_fa35;

/// Live patched float cell in near writable memory, registered by
/// `apps/larp/src/sunshadow.rs` before the title runs.
static CELL: OnceLock<&'static AtomicU32> = OnceLock::new();

/// Most recently requested IEEE-754 f32 bit pattern (applied immediately if
/// [`CELL`] is already installed, or when [`placed`] runs).
static ASKED_BITS: AtomicU32 = AtomicU32::new(TITLE);

/// Most recently requested sharpness percentage (`0.0..=100.0`) as f32 bits,
/// used for menu status reporting.
static ASKED_PERCENT: AtomicU32 = AtomicU32::new(0.0f32.to_bits());

/// Computes the divisor (`1.0..=100.0`) for `percent` along the exponential
/// curve `100^(p/100)`: `0% -> 1.0x`, `50% -> 10.0x`, `100% -> 100.0x`.
pub fn divisor_for_percent(percent: Option<f64>) -> f32 {
    let Some(p) = percent.filter(|v| v.is_finite() && *v > 0.0) else {
        return 1.0;
    };
    let clamped = p.clamp(0.0, 100.0);
    100.0_f64.powf(clamped / 100.0).clamp(1.0, 100.0) as f32
}

/// Computes the IEEE-754 f32 bits written to the sun angular reach cell for
/// `percent`. `0%` (or `None` / non-finite / `<= 0`) yields exact [`TITLE`].
pub fn bits_for_percent(percent: Option<f64>) -> u32 {
    let Some(p) = percent.filter(|v| v.is_finite() && *v > 0.0) else {
        return TITLE;
    };
    let divisor = divisor_for_percent(Some(p));
    (f32::from_bits(TITLE) / divisor).to_bits()
}

/// Requests a shadow sharpness percentage (`0.0..=100.0`, `None` or `<= 0.0`
/// restores exact [`TITLE`]). Updates the live cell immediately if installed.
pub fn ask_percent(percent: Option<f64>) {
    let clamped_pct = percent
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or(0.0_f32, |v| v.clamp(0.0, 100.0) as f32);
    let bits = bits_for_percent(percent);
    ASKED_PERCENT.store(clamped_pct.to_bits(), Ordering::Relaxed);
    ASKED_BITS.store(bits, Ordering::Release);
    if let Some(cell) = CELL.get() {
        cell.store(bits, Ordering::Relaxed);
    }
}

/// Registers the near writable float cell installed by
/// `apps/larp/src/sunshadow.rs` and applies any value already requested.
pub fn placed(cell: &'static AtomicU32) {
    let _ = CELL.set(cell);
    cell.store(ASKED_BITS.load(Ordering::Acquire), Ordering::Relaxed);
}

/// Human-readable status line for the layer's menu.
pub fn status() -> String {
    let pct = f32::from_bits(ASKED_PERCENT.load(Ordering::Relaxed));
    if CELL.get().is_none() {
        return if pct > 0.0 {
            "not active on this build".to_owned()
        } else {
            String::new()
        };
    }
    if pct <= 0.0 {
        "stock (1.0x)".to_owned()
    } else {
        let divisor = divisor_for_percent(Some(f64::from(pct)));
        format!("{pct:.0}% ({divisor:.1}x)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_constant_matches_half_degree_in_radians() {
        assert_eq!(TITLE, 0.5_f32.to_radians().to_bits());
    }

    #[test]
    fn exponential_curve_and_clamping() {
        assert_eq!(bits_for_percent(None), TITLE);
        assert_eq!(bits_for_percent(Some(0.0)), TITLE);
        assert_eq!(bits_for_percent(Some(-15.0)), TITLE);
        assert_eq!(bits_for_percent(Some(f64::NAN)), TITLE);
        assert_eq!(bits_for_percent(Some(f64::INFINITY)), TITLE);

        let expected_50 = (f32::from_bits(TITLE) / 10.0_f32).to_bits();
        assert_eq!(bits_for_percent(Some(50.0)), expected_50);

        let expected_100 = (f32::from_bits(TITLE) / 100.0_f32).to_bits();
        assert_eq!(bits_for_percent(Some(100.0)), expected_100);
        // Values past 100% clamp to 100% (100x max, strictly > 0).
        assert_eq!(bits_for_percent(Some(150.0)), expected_100);
        assert!(f32::from_bits(expected_100) > 0.0);

        // Monotonically decreasing angular reach across 0..=100.
        let r0 = f32::from_bits(bits_for_percent(Some(0.0)));
        let r50 = f32::from_bits(bits_for_percent(Some(50.0)));
        let r80 = f32::from_bits(bits_for_percent(Some(80.0)));
        let r100 = f32::from_bits(bits_for_percent(Some(100.0)));
        assert!(r0 > r50 && r50 > r80 && r80 > r100 && r100 > 0.0);
    }

    #[test]
    fn live_cell_receives_initial_and_subsequent_updates() {
        static TEST_CELL: AtomicU32 = AtomicU32::new(TITLE);
        ask_percent(Some(50.0));
        placed(&TEST_CELL);
        assert_eq!(TEST_CELL.load(Ordering::Relaxed), bits_for_percent(Some(50.0)));
        ask_percent(Some(100.0));
        assert_eq!(TEST_CELL.load(Ordering::Relaxed), bits_for_percent(Some(100.0)));
        ask_percent(Some(0.0));
        assert_eq!(TEST_CELL.load(Ordering::Relaxed), TITLE);
    }
}
