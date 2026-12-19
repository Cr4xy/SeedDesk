//! What each interface has actually carried, and how fast it is carrying it.
//!
//! The network manager knows what a device *is*; the kernel knows what has
//! gone through it. Those counters are two files per interface below
//! `/sys/class/net`, readable by anybody, so this app reads them directly
//! rather than asking a service to turn its own statistics collection on.
//!
//! A rate is the difference between two readings over the time between them.
//! Nothing here keeps a rate: the readings are kept and the rate is worked out
//! when it is drawn, so a window that was not asking for a second still shows
//! the truth about that second rather than a stale number.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::model::Counters;

const STATISTICS: &str = "/sys/class/net";

/// How many readings one interface's graph is drawn from. At the window's
/// ordinary asking rate this is a little over a minute, which is long enough
/// to see a download start and short enough that the graph is about now.
pub const HISTORY: usize = 64;

/// Readings older than 30s (suspend, window close, or interface reset) clear history so a long gap
/// does not draw a false rate spike.
const STALE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reading {
    at: Instant,
    counters: Counters,
}

/// Bytes a second, each way.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rate {
    pub received: f64,
    pub sent: f64,
}

impl Rate {
    #[must_use]
    pub fn peak(self) -> f64 {
        self.received.max(self.sent)
    }
}

/// Missing or invalid interface names intentionally return zero counters rather than an error,
/// keeping the per-device readout non-fatal.
#[must_use]
pub fn counters(interface: &str) -> Counters {
    if interface.is_empty() || interface.contains('/') || interface.contains("..") {
        return Counters::default();
    }
    Counters {
        received: read_counter(interface, "rx_bytes"),
        sent: read_counter(interface, "tx_bytes"),
    }
}

fn read_counter(interface: &str, leaf: &str) -> u64 {
    std::fs::read_to_string(format!("{STATISTICS}/{interface}/statistics/{leaf}"))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

#[derive(Debug, Default)]
pub struct Traffic {
    interfaces: BTreeMap<String, Vec<Reading>>,
}

impl Traffic {
    pub fn record(&mut self, interface: &str, counters: Counters, at: Instant) {
        if interface.is_empty() {
            return;
        }
        let readings = self.interfaces.entry(interface.to_owned()).or_default();
        if let Some(last) = readings.last() {
            // A counter that went backwards is a counter that was reset — the
            // interface went away and came back — and the difference across
            // that is not a rate anybody wants to see.
            let reset =
                counters.received < last.counters.received || counters.sent < last.counters.sent;
            if reset || at.saturating_duration_since(last.at) > STALE {
                readings.clear();
            }
        }
        readings.push(Reading { at, counters });
        if readings.len() > HISTORY {
            let over = readings.len() - HISTORY;
            readings.drain(..over);
        }
    }

    pub fn retain(&mut self, present: &[String]) {
        self.interfaces
            .retain(|interface, _| present.iter().any(|name| name == interface));
    }

    #[must_use]
    pub fn rate(&self, interface: &str) -> Rate {
        let readings = self
            .interfaces
            .get(interface)
            .map_or(&[][..], Vec::as_slice);
        let [.., before, now] = readings else {
            return Rate::default();
        };
        rate_between(before, now)
    }

    #[must_use]
    pub fn history(&self, interface: &str) -> Vec<Rate> {
        let readings = self
            .interfaces
            .get(interface)
            .map_or(&[][..], Vec::as_slice);
        readings
            .windows(2)
            .map(|pair| rate_between(&pair[0], &pair[1]))
            .collect()
    }

    /// The fastest either direction has been over the kept history, which is
    /// what the graph is drawn against so that its shape does not jump about
    /// as the newest reading arrives.
    #[must_use]
    pub fn ceiling(&self, interface: &str) -> f64 {
        self.history(interface)
            .into_iter()
            .map(Rate::peak)
            .fold(0.0, f64::max)
    }
}

fn rate_between(before: &Reading, now: &Reading) -> Rate {
    let seconds = now.at.saturating_duration_since(before.at).as_secs_f64();
    if seconds <= 0.0 {
        return Rate::default();
    }
    Rate {
        received: (now
            .counters
            .received
            .saturating_sub(before.counters.received) as f64)
            / seconds,
        sent: (now.counters.sent.saturating_sub(before.counters.sent) as f64) / seconds,
    }
}

#[cfg(test)]
mod tests {
    use super::{counters, Traffic, HISTORY};
    use crate::model::Counters;
    use std::time::{Duration, Instant};

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn a_rate_is_the_difference_between_two_readings_over_their_own_gap() {
        let start = Instant::now();
        let mut traffic = Traffic::default();
        traffic.record(
            "enp1s0",
            Counters {
                received: 1_000,
                sent: 100,
            },
            start,
        );
        assert_eq!(
            traffic.rate("enp1s0").received,
            0.0,
            "one reading is not a rate"
        );
        traffic.record(
            "enp1s0",
            Counters {
                received: 3_000,
                sent: 600,
            },
            at(start, 2),
        );
        let rate = traffic.rate("enp1s0");
        assert!((rate.received - 1_000.0).abs() < 0.001, "{rate:?}");
        assert!((rate.sent - 250.0).abs() < 0.001, "{rate:?}");
        assert!((rate.peak() - 1_000.0).abs() < 0.001);
    }

    #[test]
    fn an_interface_nobody_has_read_is_carrying_nothing() {
        let traffic = Traffic::default();
        assert_eq!(traffic.rate("nothing0").received, 0.0);
        assert!(traffic.history("nothing0").is_empty());
        assert_eq!(traffic.ceiling("nothing0"), 0.0);
    }

    #[test]
    fn a_counter_that_went_backwards_starts_the_graph_again() {
        let start = Instant::now();
        let mut traffic = Traffic::default();
        for step in 0..4 {
            traffic.record(
                "wlp2s0",
                Counters {
                    received: 1_000 * (step + 1),
                    sent: 0,
                },
                at(start, step),
            );
        }
        assert_eq!(traffic.history("wlp2s0").len(), 3);
        traffic.record(
            "wlp2s0",
            Counters {
                received: 5,
                sent: 0,
            },
            at(start, 4),
        );
        assert!(
            traffic.history("wlp2s0").is_empty(),
            "a reset counter is not an enormous negative second"
        );
    }

    #[test]
    fn a_gap_long_enough_that_the_window_was_shut_starts_the_graph_again() {
        let start = Instant::now();
        let mut traffic = Traffic::default();
        traffic.record(
            "wlp2s0",
            Counters {
                received: 10,
                sent: 0,
            },
            start,
        );
        traffic.record(
            "wlp2s0",
            Counters {
                received: 20,
                sent: 0,
            },
            at(start, 1),
        );
        assert_eq!(traffic.history("wlp2s0").len(), 1);
        traffic.record(
            "wlp2s0",
            Counters {
                received: 9_000_000,
                sent: 0,
            },
            at(start, 600),
        );
        assert!(traffic.history("wlp2s0").is_empty());
    }

    #[test]
    fn only_the_last_minute_or_so_of_readings_is_kept() {
        let start = Instant::now();
        let mut traffic = Traffic::default();
        for step in 0..(HISTORY as u64 + 20) {
            traffic.record(
                "enp1s0",
                Counters {
                    received: 100 * step,
                    sent: 10 * step,
                },
                at(start, step),
            );
        }
        assert_eq!(traffic.history("enp1s0").len(), HISTORY - 1);
        assert!((traffic.ceiling("enp1s0") - 100.0).abs() < 0.001);
    }

    #[test]
    fn a_device_that_has_gone_leaves_no_readings_behind_it() {
        let start = Instant::now();
        let mut traffic = Traffic::default();
        traffic.record("enp1s0", Counters::default(), start);
        traffic.record("wlp2s0", Counters::default(), start);
        traffic.retain(&["wlp2s0".to_owned()]);
        assert!(traffic.interfaces.contains_key("wlp2s0"));
        assert!(!traffic.interfaces.contains_key("enp1s0"));
    }

    #[test]
    fn a_name_that_is_not_an_interface_name_is_never_looked_up() {
        assert_eq!(counters(""), Counters::default());
        assert_eq!(counters("../../etc/passwd"), Counters::default());
        assert_eq!(counters("a/b"), Counters::default());
    }

    #[test]
    fn a_real_interfaces_counters_only_ever_go_up() {
        // Uses loopback `lo` (present on all Linux hosts) and asserts only monotonicity, which also
        // holds when `/sys/class/net/lo` is unreadable and returns zero.
        let first = counters("lo");
        let second = counters("lo");
        assert!(second.received >= first.received);
        assert!(second.sent >= first.sent);
    }
}
