//! Fixed host deadlines. The root executable has no desktop clock or toolkit.
use std::time::{Duration, Instant, SystemTime};

#[allow(clippy::disallowed_methods)] // The isolated controller's one real wall-clock reading.
pub fn wall() -> SystemTime {
    SystemTime::now()
}

#[allow(clippy::disallowed_methods)] // The isolated controller's one real monotonic reading.
fn real_instant() -> Instant {
    Instant::now()
}

#[derive(Clone, Copy)]
pub struct Watchdog;
impl Watchdog {
    pub const fn named(_name: &'static str) -> Self {
        Self
    }
    pub fn now(self) -> Instant {
        real_instant()
    }
    pub fn deadline(self, after: Duration) -> Instant {
        self.now() + after
    }
    pub fn expired(self, deadline: Instant) -> bool {
        self.now() >= deadline
    }
    pub fn until(self, deadline: Instant) -> Until {
        Until(deadline)
    }
    pub fn within(self, after: Duration) -> Until {
        self.until(self.deadline(after))
    }
}

pub struct Until(Instant);
impl seeddesk_root_wait::Bound for Until {
    fn remaining(&self) -> Option<Duration> {
        remaining_at(self.0, real_instant())
    }
}

fn remaining_at(deadline: Instant, now: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(now)
        .filter(|remaining| !remaining.is_zero())
}

#[cfg(test)]
#[path = "clock_tests.rs"]
mod tests;
