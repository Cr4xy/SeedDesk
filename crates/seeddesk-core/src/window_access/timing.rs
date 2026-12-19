//! Content-free timing shared by window control and the continuous recorder.
//! CLOCK_MONOTONIC timestamps are comparable only within the same boot.
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Status,
    Snapshot,
    Input,
    TypeText,
    Release,
    AppCall,
}

impl From<&super::WindowOperation> for Operation {
    fn from(value: &super::WindowOperation) -> Self {
        match value {
            super::WindowOperation::Status => Self::Status,
            super::WindowOperation::Snapshot { .. } => Self::Snapshot,
            super::WindowOperation::Input { .. } => Self::Input,
            super::WindowOperation::TypeText { .. } => Self::TypeText,
            super::WindowOperation::Release => Self::Release,
            super::WindowOperation::AppCall { .. } => Self::AppCall,
        }
    }
}

/// No string, target identity, input, image, or image digest can enter this record.
/// Null means the boundary was not observed, never zero elapsed time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    pub operation: Option<Operation>,
    pub request_received_ns: Option<u64>,
    pub reply_ready_ns: Option<u64>,
    pub dispatch_started_ns: Option<u64>,
    pub dispatch_finished_ns: Option<u64>,
    pub capture_started_ns: Option<u64>,
    pub capture_finished_ns: Option<u64>,
    pub png_started_ns: Option<u64>,
    pub png_finished_ns: Option<u64>,
    pub base64_started_ns: Option<u64>,
    pub base64_finished_ns: Option<u64>,
    pub png_bytes: Option<u64>,
    pub base64_bytes: Option<u64>,
    pub dispatch_complete: Option<bool>,
    pub succeeded: bool,
    // Capturing the current surface is not evidence that an action updated it.
    pub target_update_ns: Option<u64>,
    pub application_visible_success_ns: Option<u64>,
}

/// A timing record's moment: measurement time on `CLOCK_MONOTONIC`, which
/// only the record's reader compares and nothing decides on.
pub fn now_ns() -> Option<u64> {
    u64::try_from(crate::clock::measurement_monotonic().as_nanos())
        .ok()
        .filter(|nanoseconds| *nanoseconds != 0)
}

pub const MAX_TIMINGS: usize = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trace {
    pub records: Vec<Timing>,
    pub dropped: u64,
}

impl Trace {
    fn push(&mut self, timing: Timing) {
        if self.records.len() == MAX_TIMINGS {
            self.records.remove(0);
            self.dropped = self.dropped.saturating_add(1);
        }
        self.records.push(timing);
    }
}

fn recorder() -> &'static Mutex<Trace> {
    static TRACE: OnceLock<Mutex<Trace>> = OnceLock::new();
    TRACE.get_or_init(Mutex::default)
}

pub fn record(timing: Timing) {
    if let Ok(mut trace) = recorder().lock() {
        trace.push(timing);
    }
}

pub fn take() -> Trace {
    recorder()
        .lock()
        .map(|mut trace| std::mem::take(&mut *trace))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_is_bounded_and_loss_and_unavailable_boundaries_are_explicit() {
        let mut trace = Trace::default();
        for index in 0..MAX_TIMINGS + 3 {
            trace.push(Timing {
                request_received_ns: Some(index as u64),
                ..Timing::default()
            });
        }
        assert_eq!(trace.records.len(), MAX_TIMINGS);
        assert_eq!(trace.dropped, 3);
        assert_eq!(trace.records[0].request_received_ns, Some(3));
        let value = serde_json::to_value(&trace).unwrap();
        assert!(value["records"][0]["target_update_ns"].is_null());
        let mut polluted = serde_json::to_value(Timing::default()).unwrap();
        polluted["title"] = "private".into();
        assert!(serde_json::from_value::<Timing>(polluted).is_err());
        assert!(now_ns().unwrap() <= now_ns().unwrap());
    }
}
