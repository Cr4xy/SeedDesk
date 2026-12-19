//! Opt-in measurement support, shared by ignored workload tests in any package.
//! The outer runner owns deadlines and process cleanup. No latency is a gate.

use seeddesk_core::clock::{measured_since, measurement, measurement_cpu, CpuClock};
use std::hint::black_box;

pub fn setting(name: &str, default: usize, maximum: usize) -> usize {
    std::env::var(name).map_or(default, |value| {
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

pub fn scale() -> usize {
    setting("SEEDDESK_PERF_SCALE", 1, 64)
}

fn cpu_ns() -> u64 {
    let value = measurement_cpu(CpuClock::Process).expect("read the process CPU clock");
    value.as_secs() * 1_000_000_000 + u64::from(value.subsec_nanos())
}

pub fn measure(mut operation: impl FnMut() -> u64, units: usize) {
    // Calibration warms the exact fixture, with a bounded batch. Each sample
    // times a batch, so clock overhead does not dominate sub-microsecond work.
    let mut batch = 1;
    loop {
        let start = measurement();
        for _ in 0..batch {
            black_box(operation());
        }
        if measured_since(start).as_millis() >= 2 || batch == 4096 {
            break;
        }
        batch *= 2;
    }
    let mut wall = Vec::new();
    let mut cpu = Vec::new();
    let samples = setting("SEEDDESK_PERF_SAMPLES", 31, 200);
    let seconds: u64 = std::env::var("SEEDDESK_PERF_SECONDS")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .expect("duration must be an integer");
    assert!(seconds <= 600, "duration is bounded at ten minutes");
    let sample_duration = std::time::Duration::from_secs_f64(seconds as f64 / samples as f64);
    let mut operations = Vec::new();
    for _ in 0..samples {
        let before_cpu = cpu_ns();
        let start = measurement();
        let mut count = 0_u64;
        loop {
            for _ in 0..batch {
                black_box(operation());
            }
            count += batch;
            if measured_since(start) >= sample_duration {
                break;
            }
        }
        wall.push(measured_since(start).as_nanos() as f64 / count as f64);
        cpu.push(cpu_ns().saturating_sub(before_cpu) as f64 / count as f64);
        operations.push(count);
    }
    println!(
        "SEEDDESK_PERF {}",
        serde_json::json!({
            "schema": 1,
            "units_per_operation": units,
            "operations_per_sample": operations,
            "wall_ns_per_operation": wall,
            "cpu_ns_per_operation": cpu,
            "warmup": "adaptive batch calibration, 2 ms target, 4096 operation cap",
        })
    );
}
