//! Numbers, written the way a person reads them.
//!
//! Every figure this window shows passes through here, which is what keeps the
//! table, the status bar, the Performance tab, and the end-task question from
//! each rounding the same measurement differently.

pub use seeddesk_app_services::files::{
    format_binary_size as bytes, format_percent as percent, format_thousands as thousands,
};
use seeddesk_app_services::regional;

pub fn rate(amount: u64) -> String {
    format!("{}/s", bytes(amount))
}

pub fn mebibytes(amount: u64) -> String {
    thousands(amount / (1024 * 1024))
}

/// Formats to 0.1% precision so small per-process shares (e.g. 1/40 of a core on many-core
/// machines) do not round to 0%.
pub fn fine_percent(fraction: f64) -> String {
    let percent = if fraction.is_nan() {
        0.0
    } else {
        (fraction * 100.0).clamp(0.0, 100.0)
    };
    if percent >= 10.0 {
        format!("{percent}%", percent = regional::decimal(percent, 0))
    } else {
        format!("{percent}%", percent = regional::decimal(percent, 1))
    }
}

pub fn duration(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3600;
    let minutes = (seconds % 3600) / 60;
    let seconds = seconds % 60;
    if days > 0 {
        format!(
            "{days}:{hours:02}:{minutes:02}:{seconds:02}",
            days = regional::integer(days)
        )
    } else {
        format!(
            "{hours}:{minutes:02}:{seconds:02}",
            hours = regional::integer(hours)
        )
    }
}

pub fn ago(taken: u64, now: u64) -> String {
    let elapsed = now.saturating_sub(taken);
    match elapsed {
        0 => "just now".to_owned(),
        1 => "1 second ago".to_owned(),
        2..=59 => format!(
            "{elapsed} seconds ago",
            elapsed = regional::integer(elapsed)
        ),
        60..=119 => "1 minute ago".to_owned(),
        _ => format!("{} minutes ago", regional::integer(elapsed / 60)),
    }
}

#[cfg(test)]
mod tests {
    use super::{ago, duration, fine_percent, mebibytes, rate};

    #[test]
    fn traffic_is_written_as_a_rate_without_changing_its_units() {
        assert_eq!(rate(0), "0 B/s");
        assert_eq!(rate(1536), "2 KiB/s");
        assert_eq!(rate(12 * 1024 * 1024), "12 MiB/s");
    }

    #[test]
    fn a_column_of_memory_figures_is_whole_mebibytes() {
        assert_eq!(mebibytes(0), "0");
        assert_eq!(mebibytes(1024 * 1024 - 1), "0");
        assert_eq!(mebibytes(1500 * 1024 * 1024), "1,500");
        assert_eq!(mebibytes(32 * 1024 * 1024 * 1024), "32,768");
    }

    #[test]
    fn a_process_that_is_barely_working_is_not_written_as_idle() {
        assert_eq!(fine_percent(0.0), "0.0%");
        assert_eq!(fine_percent(0.0004), "0.0%");
        assert_eq!(fine_percent(0.024), "2.4%");
        assert_eq!(fine_percent(0.099), "9.9%");
        assert_eq!(fine_percent(0.1), "10%", "past ten the tenth says nothing");
        assert_eq!(fine_percent(1.0), "100%");
        assert_eq!(fine_percent(f64::NAN), "0.0%");
        assert_eq!(fine_percent(f64::INFINITY), "100%");
    }

    #[test]
    fn a_length_of_time_reads_as_a_clock_and_counts_its_days() {
        assert_eq!(duration(0), "0:00:00");
        assert_eq!(duration(7), "0:00:07");
        assert_eq!(duration(11_647), "3:14:07");
        assert_eq!(duration(86_400), "1:00:00:00");
        assert_eq!(duration(86_400 * 14 + 11_647), "14:03:14:07");
    }

    #[test]
    fn a_historical_sample_says_how_long_ago_it_was_taken() {
        assert_eq!(ago(100, 100), "just now");
        assert_eq!(ago(99, 100), "1 second ago");
        assert_eq!(ago(58, 100), "42 seconds ago");
        assert_eq!(ago(40, 100), "1 minute ago");
        assert_eq!(ago(0, 1024), "17 minutes ago");
        assert_eq!(ago(101, 100), "just now", "a clock step is not an age");
    }
}
