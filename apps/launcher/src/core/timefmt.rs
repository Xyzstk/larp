// SPDX-License-Identifier: GPL-3.0-or-later
//! Small date and duration helpers (UTC, no time-zone database).

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Days since 1970-01-01 to (year, month, day). Howard Hinnant's civil_from_days.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `2026-12-21 14:05` (UTC).
pub fn date_time(unix: u64) -> String {
    let (y, m, d) = civil((unix / 86_400) as i64);
    let s = unix % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        s / 3600,
        s % 3600 / 60
    )
}

/// `20261221-140501`, for file names.
pub fn stamp(unix: u64) -> String {
    let (y, m, d) = civil((unix / 86_400) as i64);
    let s = unix % 86_400;
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

/// Parses the start of an RFC 3339 time (`2026-12-21T05:29:44.93Z`) to Unix seconds with fraction.
pub fn parse_rfc3339(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || (b[10] != b'T' && b[10] != b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<u32>().ok();
    let (y, mo, d, h, mi, se) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut frac = 0.0;
    if b.get(19) == Some(&b'.') {
        let end = 20
            + b[20..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
        if end > 20 {
            frac = s[19..end].parse().unwrap_or(0.0);
        }
    }
    let days = days_from_civil(y as i64, mo, d);
    Some(days as f64 * 86_400.0 + (h * 3600 + mi * 60 + se) as f64 + frac)
}

/// `1 h 05 min`, `12 min`, `0 min`.
pub fn duration(seconds: u64) -> String {
    let (h, m) = (seconds / 3600, seconds % 3600 / 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else {
        format!("{m} min")
    }
}

/// How long something lasted, in a sentence: `less than a minute`, `12 min`, `1 h 05 min`.
pub fn span(seconds: u64) -> String {
    if seconds < 60 {
        "less than a minute".into()
    } else {
        duration(seconds)
    }
}

/// `Today`, `Yesterday`, `5 days ago`, or the date.
pub fn relative_day(unix: u64, now: u64) -> String {
    if unix == 0 {
        return "Never".into();
    }
    match (now / 86_400).saturating_sub(unix / 86_400) {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        n if n < 30 => format!("{n} days ago"),
        _ => date_time(unix)[..10].to_string(),
    }
}

pub fn size(n: u64) -> String {
    const U: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < 3 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    /// Run with `cargo test --manifest-path apps/launcher/Cargo.toml --release --lib bench_parse_rfc3339_fractional -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual microbenchmark"]
    fn bench_parse_rfc3339_fractional() {
        let line = "2026-12-21T05:29:44.932527Z  INFO larp_gpu::host: 58.0 fps, 17.2 ms/frame, 2400 draws/frame";
        for sample in 0..5 {
            let start = Instant::now();
            let mut sum = 0.0;
            for _ in 0..500_000 {
                sum += black_box(parse_rfc3339(black_box(line)).unwrap());
            }
            let elapsed = start.elapsed();
            black_box(sum);
            eprintln!(
                "sample={} ns_per_parse={:.1} total_ms={:.3}",
                sample + 1,
                elapsed.as_nanos() as f64 / 500_000.0,
                elapsed.as_secs_f64() * 1000.0
            );
        }
    }

    #[test]
    fn formats_and_parses_dates() {
        assert_eq!(date_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(date_time(1_797_225_583), "2026-12-14 05:19 UTC");
        assert_eq!(stamp(1_797_225_583), "20261214-051943");
        let t = parse_rfc3339("2026-12-14T05:19:43.500000Z  INFO x").unwrap();
        assert!((t - 1_797_225_583.5).abs() < 1e-6);
        assert!(parse_rfc3339("larp           build").is_none());
        assert!(parse_rfc3339("2026-13-01T00:00:00Z").is_none());
    }

    #[test]
    fn parses_fractional_seconds_with_log_suffix() {
        let prefix = "2026-12-14T05:19:43.";
        for (digits, expected) in [
            ("500000", 1_797_225_583.5),
            ("932527", 1_797_225_583.932527),
            ("000001", 1_797_225_583.000001),
        ] {
            let line = format!("{prefix}{digits}Z  INFO");
            assert_eq!(parse_rfc3339(&line), Some(expected), "{digits}");
        }
        assert_eq!(
            parse_rfc3339(&format!("{prefix}Z")),
            Some(1_797_225_583.0),
            "a decimal point without digits keeps the zero fraction"
        );
    }

    #[test]
    fn formats_durations_and_sizes() {
        assert_eq!(duration(0), "0 min");
        assert_eq!(duration(3900), "1 h 05 min");
        assert_eq!(relative_day(0, 100), "Never");
        assert_eq!(relative_day(86_400 * 10 + 5, 86_400 * 11 + 1), "Yesterday");
        assert_eq!(size(512), "512 B");
        assert_eq!(size(141_559_351), "135.0 MB");
    }
}
