//! Pure formatting functions kept window-free for unit testing and to keep readouts, graph labels,
//! and Point-at inspection consistent.

use crate::service_locale as loc;
use seeddesk_app_services::regional;

#[must_use]
pub fn rate(bytes_per_second: f64) -> String {
    // Nothing, less than a byte, and a rate that cannot be measured are all
    // nothing a second: a cast takes every one of them to zero.
    let whole = bytes_per_second as u64;
    format!("{}/s", seeddesk_app_services::files::format_size(whole))
}

/// A link speed. A wired socket states megabits and a radio states kilobits,
/// so each is given the number it really has rather than one converted twice.
#[must_use]
pub fn wired_speed(megabits: u32) -> String {
    match megabits {
        0 => loc::text("Unknown").to_owned(),
        1_000 => "1 Gb/s".to_owned(),
        s if s >= 1_000 && s % 1_000 == 0 => format!("{} Gb/s", regional::integer(s / 1_000)),
        s => format!("{} Mb/s", regional::integer(s)),
    }
}

#[must_use]
pub fn wireless_speed(kilobits: u32) -> String {
    match kilobits {
        0 => loc::text("Unknown").to_owned(),
        r if r >= 1_000 => format!("{} Mb/s", regional::integer(r / 1_000)),
        r => format!("{} kb/s", regional::integer(r)),
    }
}

#[must_use]
pub fn address(address: &str, prefix: u32) -> String {
    if prefix == 0 {
        address.to_owned()
    } else {
        format!("{address}/{prefix}")
    }
}

#[must_use]
pub fn strength(strength: u8) -> &'static str {
    loc::text(match strength {
        0..=24 => "Weak",
        25..=49 => "Fair",
        50..=74 => "Good",
        _ => "Excellent",
    })
}

#[must_use]
pub const fn bars(strength: u8) -> i32 {
    match strength {
        0..=14 => 0,
        15..=39 => 1,
        40..=59 => 2,
        60..=79 => 3,
        _ => 4,
    }
}

#[must_use]
pub fn list(entries: &[String]) -> String {
    if entries.is_empty() {
        "—".to_owned()
    } else {
        entries.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::{address, bars, list, rate, strength, wired_speed, wireless_speed};

    #[test]
    fn a_rate_is_written_in_the_unit_that_makes_it_readable() {
        assert_eq!(rate(0.0), "0 B/s");
        assert_eq!(rate(0.4), "0 B/s");
        assert_eq!(rate(940.0), "940 B/s");
        assert_eq!(rate(1_500.0), "1.5 kB/s");
        assert_eq!(rate(12_345.0), "12 kB/s");
        assert_eq!(rate(456_000.0), "456 kB/s");
        assert_eq!(rate(2_400_000.0), "2.4 MB/s");
        assert_eq!(rate(f64::NAN), "0 B/s");
        assert_eq!(rate(-5.0), "0 B/s");
    }

    #[test]
    fn a_link_speed_is_stated_in_the_unit_its_own_hardware_reports() {
        assert_eq!(wired_speed(0), "Unknown");
        assert_eq!(wired_speed(100), "100 Mb/s");
        assert_eq!(wired_speed(1_000), "1 Gb/s");
        assert_eq!(wired_speed(2_500), "2500 Mb/s");
        assert_eq!(wired_speed(10_000), "10 Gb/s");
        assert_eq!(wireless_speed(0), "Unknown");
        assert_eq!(wireless_speed(585_000), "585 Mb/s");
        assert_eq!(wireless_speed(54_000), "54 Mb/s");
        assert_eq!(wireless_speed(720), "720 kb/s");
    }

    #[test]
    fn an_address_carries_the_size_of_its_network() {
        assert_eq!(address("192.168.1.24", 24), "192.168.1.24/24");
        assert_eq!(address("192.168.1.24", 0), "192.168.1.24");
    }

    #[test]
    fn a_strength_is_a_word_and_a_number_of_bars() {
        assert_eq!(strength(90), "Excellent");
        assert_eq!(strength(60), "Good");
        assert_eq!(strength(30), "Fair");
        assert_eq!(strength(5), "Weak");
        assert_eq!(bars(0), 0);
        assert_eq!(bars(30), 1);
        assert_eq!(bars(50), 2);
        assert_eq!(bars(70), 3);
        assert_eq!(bars(100), 4);
    }

    #[test]
    fn an_empty_list_says_so_rather_than_saying_nothing() {
        assert_eq!(list(&[]), "—");
        assert_eq!(list(&["one".to_owned()]), "one");
        assert_eq!(list(&["a".to_owned(), "b".to_owned()]), "a, b");
    }
}
