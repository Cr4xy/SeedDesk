//! Budgets multiply nominal durations by a flat [`GENEROUS_STALL_FACTOR`] (10x) rather than reading
//! machine load (a prior load-average valve fired on ordinary slowness), so only hard stalls trip
//! them.
//! Setting `SEEDDESK_BUDGET_DILATION` (1..=[`MAXIMUM_DILATION`], invalid ignored) pins the factor
//! for tests.

use std::{env, sync::OnceLock, time::Duration};

/// Must match Python's GENEROUS_STALL_FACTOR.
pub const GENEROUS_STALL_FACTOR: f64 = 10.0;

/// Must match Python's MAXIMUM_DILATION.
pub const MAXIMUM_DILATION: f64 = 16.0;

const PINNED_DILATION_VARIABLE: &str = "SEEDDESK_BUDGET_DILATION";

pub fn dilated(nominal: Duration) -> Duration {
    nominal.mul_f64(dilation())
}

pub fn dilation() -> f64 {
    // The pin belongs to the whole process and is read once, so a caller cannot
    // be handed two different multipliers in one run.
    static PINNED: OnceLock<Option<f64>> = OnceLock::new();
    let pinned =
        *PINNED.get_or_init(|| pinned_dilation(env::var(PINNED_DILATION_VARIABLE).ok().as_deref()));
    pinned.unwrap_or(GENEROUS_STALL_FACTOR)
}

/// Formats a timeout message with a plain leading sentence (what timed out and its total budget)
/// and notes any dilation so readers know exceeding it indicates a hard stall rather than a slow
/// host.
pub fn timeout_report(description: &str, nominal: Duration, budget: Duration) -> String {
    let mut report = format!(
        "{description} timed out after {} second(s)",
        budget.as_secs()
    );
    if let Some(stretch) = stretch(nominal, budget) {
        report.push_str(&format!(
            "; the {} second budget was made {}\u{d7} generous, so running past \
             it is a hard stall, not a slow host",
            nominal.as_secs(),
            rounded(stretch),
        ));
    }
    report
}

fn stretch(nominal: Duration, budget: Duration) -> Option<f64> {
    let nominal = nominal.as_secs_f64();
    let budget = budget.as_secs_f64();
    (nominal > 0.0 && budget > nominal).then(|| budget / nominal)
}

fn pinned_dilation(pinned: Option<&str>) -> Option<f64> {
    let pinned = pinned?.trim().parse::<f64>().ok()?;
    if !pinned.is_finite() {
        return None;
    }
    Some(pinned.clamp(1.0, MAXIMUM_DILATION))
}

fn rounded(value: f64) -> String {
    let rounded = format!("{value:.1}");
    match rounded.strip_suffix(".0") {
        Some(whole) => whole.to_owned(),
        None => rounded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_budget_is_the_written_one_times_the_flat_factor() {
        assert_eq!(GENEROUS_STALL_FACTOR, 10.0);
        assert_eq!(
            dilated_by(Duration::from_secs(3), GENEROUS_STALL_FACTOR),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn a_pinned_factor_is_taken_only_when_it_is_a_number_within_the_bounds() {
        assert_eq!(pinned_dilation(Some("4")), Some(4.0));
        assert_eq!(pinned_dilation(Some(" 2.5 ")), Some(2.5));
        assert_eq!(pinned_dilation(Some("0.25")), Some(1.0));
        assert_eq!(pinned_dilation(Some("1000")), Some(MAXIMUM_DILATION));
        assert_eq!(pinned_dilation(None), None);
        assert_eq!(pinned_dilation(Some("")), None);
        assert_eq!(pinned_dilation(Some("plenty")), None);
        assert_eq!(pinned_dilation(Some("inf")), None);
    }

    #[test]
    fn a_timeout_says_what_ran_out_and_that_it_was_a_hard_stall() {
        let plain = timeout_report(
            "git rev-parse",
            Duration::from_secs(3),
            Duration::from_secs(3),
        );
        assert_eq!(plain, "git rev-parse timed out after 3 second(s)");

        let stretched = timeout_report(
            "git rev-parse",
            Duration::from_secs(3),
            Duration::from_secs(30),
        );
        assert!(
            stretched.starts_with("git rev-parse timed out after 30 second(s)"),
            "{stretched}"
        );
        assert!(
            stretched.contains("the 3 second budget was made 10\u{d7} generous"),
            "{stretched}"
        );
        assert_eq!(
            stretch(Duration::from_secs(3), Duration::from_secs(30)),
            Some(10.0)
        );
        assert_eq!(
            stretch(Duration::from_secs(3), Duration::from_secs(3)),
            None
        );
        assert_eq!(stretch(Duration::ZERO, Duration::from_secs(3)), None);
        for internal in [PINNED_DILATION_VARIABLE, "loadavg", "factor"] {
            assert!(!stretched.contains(internal), "{stretched}");
        }
        assert!(!stretched.contains("load"), "{stretched}");
    }

    #[test]
    fn a_number_in_a_report_reads_the_way_a_person_would_say_it() {
        assert_eq!(rounded(16.0), "16");
        assert_eq!(rounded(2.5), "2.5");
        assert_eq!(rounded(1.25), "1.2");
    }

    #[test]
    fn the_live_factor_is_finite_and_bounded_whatever_this_host_is_doing() {
        let factor = dilation();
        assert!(
            (1.0..=MAXIMUM_DILATION).contains(&factor),
            "the live factor left its bounds: {factor}"
        );
        let budget = dilated(Duration::from_secs(3));
        assert!(budget >= Duration::from_secs(3), "{budget:?}");
    }

    fn dilated_by(nominal: Duration, factor: f64) -> Duration {
        nominal.mul_f64(factor)
    }
}
