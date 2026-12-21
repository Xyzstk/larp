//! Limits default DXC fan-out to the deliberate Cargo job budget.

/// Selects worker count. An explicit DXC override takes precedence.
pub(super) fn count(cores: usize, cargo_jobs: Option<&str>, override_jobs: Option<&str>) -> usize {
    let parse = |value: &str| value.trim().parse::<usize>().ok();
    if let Some(requested) = override_jobs.and_then(parse) {
        return requested.clamp(1, 16);
    }
    let cargo = cargo_jobs
        .and_then(parse)
        .filter(|&n| n != 0)
        .unwrap_or(usize::MAX);
    cores.clamp(1, 4).min(cargo)
}

#[cfg(test)]
mod tests {
    use super::count;

    #[test]
    fn cargo_serial_and_constrained_builds_limit_the_default_pool() {
        for (cores, jobs, expected) in [(16, "1", 1), (12, "2", 2), (2, "10", 2), (18, "32", 4)] {
            assert_eq!(count(cores, Some(jobs), None), expected);
        }
    }

    #[test]
    fn absent_or_invalid_budget_keeps_the_existing_default() {
        for invalid in [None, Some("0"), Some("bad")] {
            assert_eq!(count(8, invalid, None), 4);
        }
        assert_eq!(count(2, Some(" 1 "), Some("bad")), 1);
    }

    #[test]
    fn explicit_dxc_setting_keeps_its_documented_precedence_and_bounds() {
        assert_eq!(count(16, Some("1"), Some(" 8 ")), 8);
        assert_eq!(count(16, Some("1"), Some("0")), 1);
        assert_eq!(count(16, Some("1"), Some("128")), 16);
    }
}
