//! Hook beneath core and toolkit so SeedDesk processes (desktop, Mutator) can install the core's
//! harness clock via [`install`] for headless tests without making the toolkit depend on core.
//! Standalone apps fall back to the machine monotonic clock; reexported as
//! `seeddesk_interaction::clock`.

use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy)]
pub struct Source {
    /// Behaviour time: the settling guard of a changed layout.
    pub behaviour: fn() -> Instant,
    /// Measurement time: application phase spans and frame diagnostics,
    /// only ever reported.
    pub measurement: fn() -> Instant,
    /// When a measurement record was made, which only its reader uses.
    pub measurement_wall: fn() -> SystemTime,
}

static SOURCE: OnceLock<Source> = OnceLock::new();

/// Makes the toolkit read `source` for the rest of this process. The first
/// installation stands.
pub fn install(source: Source) {
    let _ = SOURCE.set(source);
}

#[allow(clippy::disallowed_methods)] // An app's reading, where nothing was installed.
fn machine() -> Instant {
    Instant::now()
}

#[allow(clippy::disallowed_methods)] // An app's reading, where nothing was installed.
fn machine_wall() -> SystemTime {
    SystemTime::now()
}

pub fn behaviour() -> Instant {
    SOURCE
        .get()
        .map_or_else(machine, |source| (source.behaviour)())
}

pub fn measurement() -> Instant {
    SOURCE
        .get()
        .map_or_else(machine, |source| (source.measurement)())
}

pub fn measurement_wall() -> SystemTime {
    SOURCE
        .get()
        .map_or_else(machine_wall, |source| (source.measurement_wall)())
}

pub fn measured_since(earlier: Instant) -> Duration {
    measurement().saturating_duration_since(earlier)
}
