//! Centralizes number formatting so the storage page, memory page, and status bar round shared
//! measurements consistently.

use seeddesk_app_services::files::{format_binary_size, format_size};
use seeddesk_app_services::regional;

/// One amount of memory, in the binary units it is really counted in:
/// `/proc/meminfo` counts in kibibytes and a `sysfs` size is counted in
/// 512-byte sectors, so every number here really is a power of two.
pub use seeddesk_app_services::files::format_binary_size as bytes;
/// Formats whole percents and digit-grouped counts; never group numeric identifiers like PCI device
/// numbers.
pub use seeddesk_app_services::files::{format_percent as percent, format_thousands as thousands};

/// Shows both decimal vendor capacity and binary units (matching the rest of the page) so sizes
/// like 2 TB alongside 1.8 TiB remain recognizable.
pub fn disk_capacity(amount: u64) -> String {
    if amount < 1000 {
        return format_binary_size(amount);
    }
    format!("{} ({})", format_size(amount), format_binary_size(amount))
}

/// A clock rate, from the kilohertz `cpufreq` counts in.
pub fn kilohertz(khz: u64) -> String {
    if khz >= 1_000_000 {
        format!("{} GHz", regional::decimal(khz as f64 / 1_000_000.0, 2))
    } else if khz >= 1000 {
        format!("{} MHz", regional::decimal(khz as f64 / 1000.0, 0))
    } else {
        format!("{} kHz", regional::integer(khz))
    }
}

/// A clock rate, from the megahertz `/proc/cpuinfo` counts in.
pub fn megahertz(mhz: f64) -> String {
    if !mhz.is_finite() || mhz <= 0.0 {
        return "\u{2014}".to_owned();
    }
    if mhz >= 1000.0 {
        format!("{} GHz", regional::decimal(mhz / 1000.0, 2))
    } else {
        format!("{mhz} MHz", mhz = regional::decimal(mhz, 0))
    }
}

pub fn duration(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3600;
    let minutes = (seconds % 3600) / 60;
    let seconds = seconds % 60;
    if days > 0 {
        crate::locale::message(
            "{days} d {hours} h {minutes} min",
            &[
                ("days", &(days).to_string()),
                ("hours", &(hours).to_string()),
                ("minutes", &(minutes).to_string()),
            ],
        )
    } else if hours > 0 {
        format!(
            "{hours} h {minutes} min",
            hours = regional::integer(hours),
            minutes = regional::integer(minutes)
        )
    } else if minutes > 0 {
        format!(
            "{minutes} min {seconds} s",
            minutes = regional::integer(minutes),
            seconds = regional::integer(seconds)
        )
    } else {
        format!("{seconds} s", seconds = regional::integer(seconds))
    }
}

/// One temperature, from the thousandths of a degree `hwmon` counts in.
pub fn millidegrees(value: i64) -> String {
    format!("{} \u{b0}C", regional::decimal(value as f64 / 1000.0, 1))
}

/// One voltage, from the millivolts `hwmon` and the power supplies count in.
pub fn millivolts(value: i64) -> String {
    format!("{} V", regional::decimal(value as f64 / 1000.0, 3))
}

pub fn microamperes(value: i64) -> String {
    format!("{} A", regional::decimal(value as f64 / 1_000_000.0, 3))
}

pub fn microwatts(value: i64) -> String {
    format!("{} W", regional::decimal(value as f64 / 1_000_000.0, 2))
}

pub fn microwatt_hours(value: i64) -> String {
    format!("{} Wh", regional::decimal(value as f64 / 1_000_000.0, 2))
}

pub fn hex16(value: u32) -> String {
    format!("{:04x}", value & 0xffff)
}

/// Sanitizes untrusted device strings against terminal control injection and bidi spoofing: maps
/// newlines/tabs to spaces, drops other control chars and bidi overrides, and preserves NBSP and
/// ordinary RTL text.
pub fn inert(value: &str) -> String {
    value
        .chars()
        .filter_map(|c| {
            if c.is_control() {
                c.is_whitespace().then_some(' ')
            } else if direction_override(c) {
                None
            } else {
                Some(c)
            }
        })
        .collect()
}

/// The embedding, override and isolate marks that make text run in a
/// direction other than its letters' own.
fn direction_override(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Sanitizes and collapses whitespace (e.g., 40-byte space-padded sysfs disk models) so trailing or
/// internal padding does not make identical device names differ.
pub fn tidy(value: &str) -> Option<String> {
    let tidied = inert(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!tidied.is_empty()).then_some(tidied)
}

#[cfg(test)]
mod tests {
    use super::{
        bytes, disk_capacity, duration, hex16, inert, kilohertz, megahertz, microamperes,
        microwatt_hours, microwatts, millidegrees, millivolts, tidy,
    };

    #[test]
    fn memory_is_written_in_the_units_it_is_really_counted_in() {
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(45 * 1024 * 1024), "45 MiB");
    }

    #[test]
    fn a_disk_is_written_both_the_way_it_was_sold_and_the_way_it_is_counted() {
        assert_eq!(
            disk_capacity(2_000_398_934_016),
            "2.0 TB (1.8 TiB)",
            "a two-terabyte disk has to read as two terabytes"
        );
        assert_eq!(disk_capacity(512), "512 B", "and a tiny one is just bytes");
        assert!(disk_capacity(1_000_204_886_016).starts_with("1.0 TB"));
        assert!(disk_capacity(64_000_000_000).starts_with("64 GB"));
    }

    #[test]
    fn a_clock_reads_in_the_unit_it_is_quoted_in() {
        assert_eq!(kilohertz(400_000), "400 MHz");
        assert_eq!(kilohertz(5_100_000), "5.10 GHz");
        assert_eq!(kilohertz(800), "800 kHz");
        assert_eq!(megahertz(4715.847), "4.72 GHz");
        assert_eq!(megahertz(800.0), "800 MHz");
        assert_eq!(
            megahertz(0.0),
            "\u{2014}",
            "a processor that did not answer says nothing"
        );
        assert_eq!(megahertz(f64::NAN), "\u{2014}");
    }

    #[test]
    fn a_length_of_time_reads_in_the_units_worth_reading() {
        assert_eq!(duration(0), "0 s");
        assert_eq!(duration(42), "42 s");
        assert_eq!(duration(3599), "59 min 59 s");
        assert_eq!(duration(11_647), "3 h 14 min");
        assert_eq!(duration(86_400 * 14 + 11_647), "14 d 3 h 14 min");
    }

    #[test]
    fn a_sensor_reads_in_the_unit_a_person_would_quote_it_in() {
        assert_eq!(millidegrees(48_750), "48.8 \u{b0}C");
        assert_eq!(millidegrees(-2000), "-2.0 \u{b0}C");
        assert_eq!(millivolts(1_337), "1.337 V");
        assert_eq!(microamperes(1_500_000), "1.500 A");
        assert_eq!(microwatts(65_500_000), "65.50 W");
        assert_eq!(microwatt_hours(52_000_000), "52.00 Wh");
    }

    #[test]
    fn a_bus_identity_is_four_digits_however_it_was_read() {
        assert_eq!(hex16(0x1002), "1002");
        assert_eq!(hex16(0x8086), "8086");
        assert_eq!(hex16(0x0a), "000a");
        assert_eq!(hex16(0x1_2345), "2345", "and never more than four");
    }

    #[test]
    fn a_padded_kernel_field_reads_as_the_name_it_holds() {
        assert_eq!(
            tidy("Acme SSD Rapid 9000 2TB                 ").as_deref(),
            Some("Acme SSD Rapid 9000 2TB")
        );
        assert_eq!(tidy("ATA     ").as_deref(), Some("ATA"));
        assert_eq!(tidy("  two   spaces  ").as_deref(), Some("two spaces"));
        assert_eq!(tidy("     "), None, "a field of blanks is no answer");
        assert_eq!(tidy(""), None);
    }

    #[test]
    fn a_name_a_device_chose_keeps_nothing_that_acts_instead_of_reads() {
        assert_eq!(
            tidy("Evil\u{1b}[2J Keyboard\r\nI: Bus=0003").as_deref(),
            Some("Evil[2J Keyboard I: Bus=0003"),
            "an escape is dropped and a line break is a space"
        );
        assert_eq!(
            tidy("Mouse \u{202e}exe.txt\u{202c} \u{2067}x\u{2069}").as_deref(),
            Some("Mouse exe.txt x"),
            "no override can reorder the name on screen"
        );
        assert_eq!(tidy("\u{1b}\u{202e}"), None, "and nothing else is no name");
        assert_eq!(
            tidy("لوحة المفاتيح").as_deref(),
            Some("لوحة المفاتيح"),
            "while a right-to-left name reads exactly as written"
        );
        assert_eq!(
            inert("1\u{202f}024\u{a0}MiB\nnext\u{9b}"),
            "1\u{202f}024\u{a0}MiB next",
            "a regional number keeps its non-breaking spaces"
        );
    }
}
