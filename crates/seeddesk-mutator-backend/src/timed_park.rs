//! Fixed-time provider park piggybacking on restart wait's saved record, host lifecycle, and early
//! wakes.
//! Uses a wall-clock deadline so it survives restarts and expires on the next start if the deadline
//! passed while Mutator was down.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const TOOL_NAME: &str = "park_for";

/// Cap at 24h (1440m) to cover overnight/daily schedules without stranding forgotten parked chats;
/// longer waits must re-park on wake.
pub const MAX_MINUTES: u64 = 24 * 60;
pub const MAX_REASON_CHARS: usize = 200;

pub const DESCRIPTION: &str = "Park for 1–1440 minutes (time waits only; prefer event waits: inspect_gate park=true, park_until_landed, park_until_restarted, park_until_release_check, scripts/wait_until.py). End your turn after parked=true; survives restarts; wakes on deadline, person input, or interrupt. Refused while a gate runs; never hide an accepted Merge offer. Accepts nothing. No VM grant needed.";

pub fn schema() -> Value {
    json!({"type": "object", "properties": {
        "minutes": {"type": "integer", "minimum": 1, "maximum": MAX_MINUTES},
        "reason": {"type": "string", "minLength": 1, "maxLength": MAX_REASON_CHARS}
    }, "required": ["minutes", "reason"], "additionalProperties": false})
}

/// The duration and reason one call asked for, already within bounds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedParkRequest {
    pub minutes: u32,
    pub reason: String,
}

pub fn parse(arguments: &Value) -> Result<TimedParkRequest> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    ensure!(
        object.keys().all(|key| key == "minutes" || key == "reason"),
        "{TOOL_NAME} accepts only minutes and reason"
    );
    let minutes = object
        .get("minutes")
        .and_then(Value::as_u64)
        .context("minutes must be a whole number of minutes")?;
    ensure!(
        (1..=MAX_MINUTES).contains(&minutes),
        "minutes must be from 1 to {MAX_MINUTES}, a day; park again on waking if more time is truly needed"
    );
    let reason = normalized_reason(
        object
            .get("reason")
            .and_then(Value::as_str)
            .context("reason must say what you will do when you wake")?,
    )?;
    Ok(TimedParkRequest {
        minutes: u32::try_from(minutes)?,
        reason,
    })
}

pub fn normalized_reason(raw: &str) -> Result<String> {
    ensure!(
        !raw.chars().any(char::is_control),
        "reason must be one line of text"
    );
    let reason = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(
        !reason.is_empty(),
        "reason must say what you will do when you wake"
    );
    ensure!(
        reason.chars().count() <= MAX_REASON_CHARS,
        "reason must be at most {MAX_REASON_CHARS} characters"
    );
    Ok(reason)
}

/// The saved timer of a timed park. Wall-clock milliseconds, because the
/// deadline must outlive this boot's monotonic clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timer {
    pub minutes: u32,
    pub reason: String,
    pub started_unix_ms: u64,
    pub deadline_unix_ms: u64,
    /// When the deadline was seen to pass; absent for an early wake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_unix_ms: Option<u64>,
}

impl Timer {
    pub fn starting_now(request: TimedParkRequest) -> Self {
        let started_unix_ms = seeddesk_core::clock::wall_unix_millis();
        Self {
            deadline_unix_ms: started_unix_ms
                .saturating_add(u64::from(request.minutes).saturating_mul(60_000)),
            minutes: request.minutes,
            reason: request.reason,
            started_unix_ms,
            ended_unix_ms: None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_MINUTES).contains(&u64::from(self.minutes)),
            "invalid timed park duration"
        );
        ensure!(
            normalized_reason(&self.reason).is_ok_and(|reason| reason == self.reason),
            "invalid timed park reason"
        );
        ensure!(
            self.started_unix_ms
                .checked_add(u64::from(self.minutes) * 60_000)
                == Some(self.deadline_unix_ms),
            "the timed park's deadline does not match its duration"
        );
        Ok(())
    }

    pub fn due(&self, now_unix_ms: u64) -> bool {
        now_unix_ms >= self.deadline_unix_ms
    }

    pub fn wire(&self) -> TimerWire {
        TimerWire {
            deadline_unix_ms: self.deadline_unix_ms,
            reason: self.reason.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimerWire {
    pub deadline_unix_ms: u64,
    pub reason: String,
}

impl TimerWire {
    pub fn bounded(&self) -> bool {
        normalized_reason(&self.reason).is_ok_and(|reason| reason == self.reason)
    }
}

pub fn duration_text(minutes: u32) -> String {
    let (hours, minutes) = (minutes / 60, minutes % 60);
    let unit =
        |count: u32, one: &str| format!("{count} {one}{}", if count == 1 { "" } else { "s" });
    match (hours, minutes) {
        (0, minutes) => unit(minutes, "minute"),
        (hours, 0) => unit(hours, "hour"),
        (hours, minutes) => format!("{} {}", unit(hours, "hour"), unit(minutes, "minute")),
    }
}

pub fn notice(timer: &Timer) -> String {
    format!(
        "Agent parked for {} until {}: {}. It resumes on its own then. Write to this chat to wake it earlier.",
        duration_text(timer.minutes),
        crate::manager::send_time_label(timer.deadline_unix_ms),
        timer.reason
    )
}

pub fn continuation(timer: &Timer, woke: Option<crate::restart_wait::RestartWake>) -> String {
    use crate::restart_wait::RestartWake;
    let cause = match woke {
        Some(RestartWake::TimeUp) => "The time you parked for is up.",
        Some(RestartWake::Mutator) => "The Mutator wrote to you, which ended the wait early.",
        _ => "The person sent new input, which ended the wait early.",
    };
    let ended = crate::manager::send_time_label(
        timer
            .ended_unix_ms
            .unwrap_or_else(seeddesk_core::clock::wall_unix_millis),
    );
    format!(
        "Mutator resumed this conversation from its timed wait.\n{cause}\nRequested: {} (until {}).\nReason you gave: {}\nThe wait started at {} and ended at {ended}.\nThe wait has ended. Prefer an event wait if one now fits; call {TOOL_NAME} again only to keep waiting on time itself. Waiting accepted nothing; every gate and acceptance rule still applies.",
        duration_text(timer.minutes),
        crate::manager::send_time_label(timer.deadline_unix_ms),
        timer.reason,
        crate::manager::send_time_label(timer.started_unix_ms),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_duration_is_bounded_to_a_day_and_the_reason_to_one_short_line() {
        let parse = |minutes: Value, reason: &str| {
            super::parse(&json!({"minutes": minutes, "reason": reason}))
        };
        assert_eq!(
            parse(json!(1440), "  Measure   overnight timings ").unwrap(),
            TimedParkRequest {
                minutes: 1440,
                reason: "Measure overnight timings".to_owned()
            }
        );
        assert_eq!(parse(json!(1), "Check").unwrap().minutes, 1);
        for minutes in [json!(0), json!(1441), json!(-5), json!(1.5), json!("60")] {
            assert!(parse(minutes.clone(), "Check").is_err(), "{minutes}");
        }
        assert!(parse(json!(60), "").is_err());
        assert!(parse(json!(60), "   ").is_err());
        assert!(parse(json!(60), "two\nlines").is_err());
        assert!(parse(json!(60), &"x".repeat(MAX_REASON_CHARS + 1)).is_err());
        assert!(parse(json!(60), &"x".repeat(MAX_REASON_CHARS)).is_ok());
        assert!(super::parse(&json!({"minutes": 60})).is_err());
        assert!(super::parse(&json!({"reason": "Check"})).is_err());
        assert!(super::parse(&json!({"minutes": 60, "reason": "Check", "seconds": 1})).is_err());
        assert_eq!(schema()["properties"]["minutes"]["maximum"], MAX_MINUTES);
    }

    #[test]
    fn a_timer_is_due_at_its_deadline_and_not_a_millisecond_before() {
        let timer = Timer {
            minutes: 90,
            reason: "Measure".to_owned(),
            started_unix_ms: 1_000,
            deadline_unix_ms: 1_000 + 90 * 60_000,
            ended_unix_ms: None,
        };
        timer.validate().unwrap();
        assert!(!timer.due(timer.deadline_unix_ms - 1));
        assert!(timer.due(timer.deadline_unix_ms));
        assert!(timer.due(timer.deadline_unix_ms + 1));
        let mut forged = timer.clone();
        forged.deadline_unix_ms += 1;
        assert!(forged.validate().is_err());
        let mut long = timer;
        long.minutes = 1441;
        long.deadline_unix_ms = long.started_unix_ms + 1441 * 60_000;
        assert!(long.validate().is_err());
    }

    #[test]
    fn durations_read_in_hours_and_minutes() {
        assert_eq!(duration_text(1), "1 minute");
        assert_eq!(duration_text(45), "45 minutes");
        assert_eq!(duration_text(60), "1 hour");
        assert_eq!(duration_text(1440), "24 hours");
        assert_eq!(duration_text(61), "1 hour 1 minute");
        assert_eq!(duration_text(150), "2 hours 30 minutes");
    }
}
