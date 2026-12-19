//! Keep Going reminds an open-ended chat of its goal whenever it truly comes to rest (not parked,
//! awaiting a card/message, or running a gate; host/runtime/keep_going.rs), unless user-stopped
//! (until next user message), archived (store/keep_going.rs), left via [`LEAVE_TOOL_NAME`], or
//! auto-braked after [`QUICK_REMINDERS_LIMIT`] no-op stops.
//! Because the worktree keeps advancing, [`SUBMIT_TOOL_NAME`] sends each gate-accepted commit
//! immediately to the Merge Manager (auto-merging if enabled, or holding a replaceable **Merge
//! submitted work** offer).

use crate::{KeptApproval, KeptSubmission};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

pub const LEAVE_TOOL_NAME: &str = "leave_keep_going";
pub const SUBMIT_TOOL_NAME: &str = "submit_accepted_work";

pub const MAX_LEAVE_REASON_CHARS: usize = 500;

pub const LEAVE_DESCRIPTION: &str = "Only while Keep Going is on for this chat: switch it off because something truly blocks all further progress towards its goal. reason says what blocks you; the person reads it. Keep Going then no longer reminds you; end your turn with your report. Never use it merely because the work could stop. No VM grant needed.";

pub const SUBMIT_DESCRIPTION: &str = "Only while Keep Going is on, and not in a coordinator's child: right after make check accepted this clean commit, hand that exact accepted work to the Merge Manager and continue working. With Auto merge on it merges automatically; otherwise it waits for the person's Merge press, a newer submission replacing it. Refused for uncommitted changes or a commit the gate has not accepted. No VM grant needed.";

/// How soon after a reminder an agent that comes to rest again, with the
/// worktree's commits unchanged, counts as having done nothing with it.
pub const QUICK_REMINDER: Duration = Duration::from_secs(120);

/// Consecutive no-op stops within [`QUICK_REMINDER`] before Keep Going switches itself off,
/// preventing infinite reminder loops from burning user usage.
pub const QUICK_REMINDERS_LIMIT: u32 = 3;

pub fn leave_schema() -> Value {
    json!({"type": "object", "properties": {
        "reason": {"type": "string", "minLength": 1, "maxLength": MAX_LEAVE_REASON_CHARS}
    }, "required": ["reason"], "additionalProperties": false})
}

pub fn submit_schema() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

/// The reason one `leave_keep_going` call gives, as one plain line.
pub fn parse_leave(arguments: &Value) -> Result<String> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    ensure!(
        object.keys().all(|key| key == "reason"),
        "{LEAVE_TOOL_NAME} accepts only reason"
    );
    normalized_leave_reason(
        object
            .get("reason")
            .and_then(Value::as_str)
            .context("reason must say what blocks all further progress")?,
    )
}

pub fn normalized_leave_reason(raw: &str) -> Result<String> {
    let reason = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(
        !reason.is_empty(),
        "reason must say what blocks all further progress"
    );
    ensure!(
        reason.chars().count() <= MAX_LEAVE_REASON_CHARS,
        "reason must be at most {MAX_LEAVE_REASON_CHARS} characters"
    );
    Ok(reason)
}

pub fn parse_submit(arguments: &Value) -> Result<()> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    ensure!(object.is_empty(), "{SUBMIT_TOOL_NAME} takes no arguments");
    Ok(())
}

fn how_to_keep_going() -> String {
    format!(
        "You are normally meant to keep working towards this goal indefinitely: there is always a next improvement. \
Commit each improvement and run make check on the clean commit; once it is accepted, call {SUBMIT_TOOL_NAME} so the work can reach canonical while you continue. \
Parking to wait for something is fine, and the person may still write to you; answer them and carry on. \
If something truly blocks all further progress, call {LEAVE_TOOL_NAME} with the reason: that switches Keep Going off and shows your reason to the person. \
mark_done is refused while Keep Going is on."
    )
}

pub fn reminder_text(goal: &str, open_questions: usize) -> String {
    let questions = match open_questions {
        0 => String::new(),
        1 => " A question you asked is still waiting for an answer; carry on with whatever does not depend on it meanwhile.".to_owned(),
        count => format!(
            " {count} questions you asked are still waiting for answers; carry on with whatever does not depend on them meanwhile."
        ),
    };
    format!(
        "Keep Going is on for this chat, and your turn ended, so continue working towards its goal.{questions}\n\nThe goal, as the person wrote it:\n{goal}\n\n{}",
        how_to_keep_going()
    )
}

pub fn left_notice(reason: &str) -> String {
    format!("The agent switched Keep Going off because something blocks it: {reason}")
}

pub fn brake_notice() -> String {
    format!(
        "Keep Going switched itself off: the agent stopped within {} minutes of each of the last {QUICK_REMINDERS_LIMIT} reminders without committing anything. Write to this chat, or switch Keep Going on again in its Settings, to continue.",
        QUICK_REMINDER.as_secs() / 60
    )
}

/// The person's press on **Merge submitted work**, which only a window
/// carries to a chat's host, because only a window reaches the Merge
/// Manager: approve the kept submission this proposal names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeepGoingMergeStep {
    ApproveKept { proposal_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptSubmissionWire {
    pub proposal_id: String,
    pub commit: String,
    pub approval: KeptApproval,
}

impl KeptSubmissionWire {
    pub fn of(kept: &KeptSubmission) -> Self {
        Self {
            proposal_id: kept.proposal_id.clone(),
            commit: kept.submission.commit.clone(),
            approval: kept.approval,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leave_takes_one_bounded_reason_and_submit_takes_nothing() {
        assert_eq!(
            parse_leave(&json!({"reason": "  The build\nmachine is gone. "})).unwrap(),
            "The build machine is gone."
        );
        assert!(parse_leave(&json!({"reason": "   "})).is_err());
        assert!(parse_leave(&json!({})).is_err());
        assert!(parse_leave(&json!({"reason": "x", "extra": 1})).is_err());
        assert!(parse_leave(&json!({"reason": "x".repeat(MAX_LEAVE_REASON_CHARS + 1)})).is_err());
        parse_submit(&json!({})).unwrap();
        assert!(parse_submit(&json!({"commit": "a"})).is_err());
    }

    #[test]
    fn the_reminder_quotes_the_goal_and_names_the_way_out() {
        let text = reminder_text("Make the app faster.", 0);
        assert!(text.contains("Make the app faster."), "{text}");
        assert!(text.contains(LEAVE_TOOL_NAME), "{text}");
        assert!(text.contains(SUBMIT_TOOL_NAME), "{text}");
        assert!(!text.contains("waiting for an answer"), "{text}");
        assert!(reminder_text("Goal.", 1).contains("A question you asked"));
        assert!(reminder_text("Goal.", 2).contains("2 questions you asked"));
    }
}
