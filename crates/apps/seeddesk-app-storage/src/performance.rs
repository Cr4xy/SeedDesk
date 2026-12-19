//! Opt-in measurement support for a repository application's own workloads.
//!
//! `crates/seeddesk-performance-support/` is the same thing for SeedDesk's
//! own packages, and `docs/agents/reference/PERFORMANCE_HARNESS.md` explains what a measurement
//! taken this way does and does not mean. This copy lives in the crate every
//! app already depends on, so measuring an app's internals needs no new
//! dependency, no new lockfile entry, and no `unsafe` inside an app that
//! forbids it.
//!
//! An application workload is an `#[ignore]`d `#[test]` inside that app's own
//! source, so it can reach the production type it is about. The app's own
//! `perf-build` goal compiles those tests in release, wherever the app lies, and
//! `scripts/performance.py` selects one by exact name and reads the single
//! line this module prints. The ordinary app gate compiles them and runs
//! none: nothing here is a threshold, and no latency is a pass or a fail.
//!
//! ```no_run
//! # mod screen { pub struct Screen; impl Screen {
//! #     pub fn new(_: usize, _: usize) -> Self { Self }
//! #     pub fn feed(&mut self, _: &[u8]) {}
//! #     pub fn total_rows(&self) -> usize { 0 } } }
//! use seeddesk_app_storage::performance;
//!
//! #[test]
//! #[ignore = "opt-in performance workload"]
//! fn feed_program_output() {
//!     let chunk = vec![b'x'; 4096 * performance::scale()];
//!     let mut screen = screen::Screen::new(120, 40);
//!     performance::measure(
//!         || {
//!             screen.feed(&chunk);
//!             screen.total_rows() as u64
//!         },
//!         chunk.len(),
//!     );
//! }
//! ```

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use rustix::time::{clock_gettime, ClockId};

/// Reads a bounded integer tuning parameter from the runner environment.
/// Panics rather than clamping when out of range so measurements never run under an unrequested
/// size.
#[must_use]
pub fn setting(name: &str, default: usize, maximum: usize) -> usize {
    setting_value(std::env::var(name).ok().as_deref(), default, maximum)
}

fn setting_value(value: Option<&str>, default: usize, maximum: usize) -> usize {
    value.map_or(default, |value| {
        let value: usize = value
            .parse()
            .expect("performance setting must be an integer");
        assert!(
            (1..=maximum).contains(&value),
            "performance setting out of bounds"
        );
        value
    })
}

/// Scale multiplier (1..=64, default 1) from SEEDDESK_PERF_SCALE; workloads multiply their base
/// dimension by it while the runner sweeps the value.
#[must_use]
pub fn scale() -> usize {
    setting("SEEDDESK_PERF_SCALE", 1, 64)
}

/// Returns whole-process CPU nanoseconds via ClockId::ProcessCPUTime so multi-threaded workloads
/// account for all CPU time; wall time far above this indicates waiting.
fn cpu_ns() -> u64 {
    let reading = clock_gettime(ClockId::ProcessCPUTime);
    reading.tv_sec as u64 * 1_000_000_000 + reading.tv_nsec as u64
}

/// Calibrates and measures amortized CPU cost per operation (operation's return value prevents DCE;
/// units are reported, not divided out; setup belongs outside).
/// Measures amortized batch cost rather than per-event latency.
pub fn measure(operation: impl FnMut() -> u64, units: usize) {
    let samples = setting("SEEDDESK_PERF_SAMPLES", 31, 200);
    let seconds: u64 = std::env::var("SEEDDESK_PERF_SECONDS")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .expect("duration must be an integer");
    assert!(seconds <= 600, "duration is bounded at ten minutes");
    let sample_duration = Duration::from_secs_f64(seconds as f64 / samples as f64);
    let report = measure_samples(operation, units, samples, sample_duration);
    println!("SEEDDESK_PERF {report}");
}

fn measure_samples(
    mut operation: impl FnMut() -> u64,
    units: usize,
    samples: usize,
    sample_duration: Duration,
) -> serde_json::Value {
    let mut batch = 1;
    loop {
        let start = Instant::now();
        for _ in 0..batch {
            black_box(operation());
        }
        if start.elapsed().as_millis() >= 2 || batch == 4096 {
            break;
        }
        batch *= 2;
    }
    let mut wall = Vec::new();
    let mut cpu = Vec::new();
    let mut operations = Vec::new();
    for _ in 0..samples {
        let before_cpu = cpu_ns();
        let start = Instant::now();
        let mut count = 0_u64;
        loop {
            for _ in 0..batch {
                black_box(operation());
            }
            count += batch;
            if start.elapsed() >= sample_duration {
                break;
            }
        }
        wall.push(start.elapsed().as_nanos() as f64 / count as f64);
        cpu.push(cpu_ns().saturating_sub(before_cpu) as f64 / count as f64);
        operations.push(count);
    }
    serde_json::json!({
        "schema": 1,
        "units_per_operation": units,
        "operations_per_sample": operations,
        "wall_ns_per_operation": wall,
        "cpu_ns_per_operation": cpu,
        "warmup": "adaptive batch calibration, 2 ms target, 4096 operation cap",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_defaults_until_the_runner_names_a_size() {
        assert_eq!(setting_value(None, 7, 64), 7);
        assert_eq!(setting_value(Some("4"), 7, 64), 4);
        assert_eq!(setting_value(Some("64"), 7, 64), 64);
        for invalid in ["0", "65", "-1", "no number"] {
            assert!(std::panic::catch_unwind(|| setting_value(Some(invalid), 7, 64)).is_err());
        }
    }

    #[test]
    fn process_cpu_time_advances_while_the_process_works() {
        let before = cpu_ns();
        let mut total = 0_u64;
        // Work always runs, even if another test used a millisecond of this
        // process's CPU between our first reading and our next instruction.
        for _ in 0..100_000 {
            total = total.wrapping_add(black_box(1));
        }
        assert_eq!(total, 100_000);
        assert!(cpu_ns() > before);
    }

    #[test]
    fn a_measurement_is_one_parsable_line_the_runner_can_read() {
        // The runner reads exactly this shape, so the shape is what is
        // checked here rather than any duration it happens to report.
        let mut calls = 0_u64;
        let report = measure_samples(
            || {
                calls += 1;
                calls
            },
            4,
            2,
            Duration::ZERO,
        );
        let parsed: serde_json::Value = serde_json::from_str(&report.to_string()).unwrap();
        assert_eq!(parsed["schema"], 1);
        assert_eq!(parsed["units_per_operation"], 4);
        let operations = parsed["operations_per_sample"].as_array().unwrap();
        assert_eq!(operations.len(), 2);
        assert!(operations.iter().all(|count| count.as_u64().unwrap() > 0));
        assert!(calls > operations.iter().map(|count| count.as_u64().unwrap()).sum());
        for metric in ["wall_ns_per_operation", "cpu_ns_per_operation"] {
            let samples = parsed[metric].as_array().unwrap();
            assert_eq!(samples.len(), 2);
            assert!(samples.iter().all(|sample| {
                let value = sample.as_f64().unwrap();
                value.is_finite() && value >= 0.0
            }));
        }
    }
}
