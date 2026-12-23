//! Tracks task completion (`<identity>.done-v1`) independently of canonical landing, since large
//! tasks land incrementally; host obstacles block marking, hollow vs filled flags track pending
//! landing, and any new agent message clears the mark (`host/runtime/session/outbox.rs`).

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

pub const TOOL_NAME: &str = "mark_done";

pub const DESCRIPTION: &str = "Mark this chat's task finished (done=true) as the last action after committing and gating, or clear it (done=false). Not finished while your report asks the person something, a requested part is neither delivered nor explicitly declined by them, or a step of yours remains. Work waiting for Try/Merge shows a hollow flag until landed. Refused while uncommitted changes, gates, unanswered cards/questions, open plan items, or active children remain. Every message that reaches this chat takes the mark away. No VM grant needed.";

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "done": {"type": "boolean"}
        },
        "required": ["done"],
        "additionalProperties": false
    })
}

pub fn parse(arguments: &Value) -> Result<bool> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    ensure!(
        object.keys().all(|key| key == "done"),
        "{TOOL_NAME} accepts only done"
    );
    object
        .get("done")
        .context("done is required: true marks the task finished, false takes the mark back")?
        .as_bool()
        .context("done must be true or false")
}

pub use seeddesk_workflow::worktree_storage::completion::{ChatDone, DoneBy};

pub fn fact_text(done: &ChatDone, now_unix_ms: u64) -> String {
    let when = match (
        crate::local_civil_time(done.at_unix_ms),
        crate::local_civil_time(now_unix_ms),
    ) {
        (Some(at), Some(now)) => crate::message_time_label(at, now),
        _ => "an unknown time".to_owned(),
    };
    match (done.by, done.landed) {
        (DoneBy::Person, _) => format!("Done: you marked it finished ({when})"),
        (DoneBy::Agent, true) => {
            format!("Done: its agent says the task is finished ({when})")
        }
        (DoneBy::Agent, false) => {
            format!("Done once its work lands: its agent says the task is finished ({when})")
        }
    }
}

/// What stands between a chat and being done, as its host sees it when the
/// agent asks. Each is a fact the host knows better than the agent's word.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DoneObstacles {
    pub uncommitted: bool,
    /// The chat's gate, Flake Gate or a diagnostic is running.
    pub build_running: bool,
    /// A trusted card the agent raised — a chat to prepare, a raw
    /// diagnostic snapshot, a soak — waits for its press.
    pub pending_card: bool,
    pub open_questions: usize,
    pub subagents: usize,
    pub open_plan_items: usize,
    /// Chats this chat started that are still at work, or whose reported
    /// work it has not merged yet.
    pub unfinished_children: Vec<String>,
    /// Repositories whose chat worktree stands away from the chat's branch,
    /// where nothing measures what it holds.
    pub departed_checkouts: Vec<String>,
    /// Keep Going is on: the chat's goal has no end
    /// (`crate::keep_going`).
    pub keep_going: bool,
}

impl DoneObstacles {
    pub fn reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.uncommitted {
            reasons.push("a worktree of this chat holds uncommitted changes".to_owned());
        }
        if self.build_running {
            reasons
                .push("this chat's gate, Flake Gate or a diagnostic is still running".to_owned());
        }
        if self.pending_card {
            reasons
                .push("a card this chat raised is still waiting for the person's press".to_owned());
        }
        match self.open_questions {
            0 => {}
            1 => reasons.push("a question this chat asked is still unanswered".to_owned()),
            count => reasons.push(format!(
                "{count} questions this chat asked are still unanswered"
            )),
        }
        if self.subagents > 0 {
            reasons.push("subagents of this turn are still at work".to_owned());
        }
        match self.open_plan_items {
            0 => {}
            1 => reasons.push("one item of this chat's plan is still open".to_owned()),
            count => reasons.push(format!("{count} items of this chat's plan are still open")),
        }
        match self.unfinished_children.as_slice() {
            [] => {}
            [child] => reasons.push(format!(
                "the chat it started, [chat {child}](chat:{child}), has not finished or its work is not merged yet"
            )),
            children => reasons.push(format!(
                "{} chats it started have not finished or their work is not merged yet: {}",
                children.len(),
                children
                    .iter()
                    .map(|child| format!("[chat {child}](chat:{child})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
        if !self.departed_checkouts.is_empty() {
            reasons.push(format!(
                "this chat's {} worktree is not on the chat's branch, so nothing measures what \
                 it holds; switch it back and bring the work onto the chat's branch",
                self.departed_checkouts.join(" and ")
            ));
        }
        if self.keep_going {
            reasons.push(format!(
                "Keep Going is on for this chat, so its goal is never finished: continue working towards it, or call {} with the reason if something truly blocks all further progress",
                crate::keep_going::LEAVE_TOOL_NAME
            ));
        }
        reasons
    }
}

pub fn marked_text(done: &ChatDone) -> &'static str {
    if done.landed {
        "This chat is marked done. Its row shows the filled flag: the task is finished and nothing of it is waiting to land. Every message that reaches this chat takes the mark away; mark done again at the end of a later turn once that work is finished as well."
    } else {
        "This chat is marked done. Its row shows a hollow flag until everything it committed has landed, and the filled flag from then on, so the person's Try, Merge or Approve press is still what finishes it. Every message that reaches this chat takes the mark away; mark done again at the end of a later turn once that work is finished as well."
    }
}

pub const UNMARKED_TEXT: &str =
    "This chat is no longer marked done. Mark it done again once its task is finished.";

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_call_names_done_and_nothing_else() {
        assert!(parse(&json!({"done": true})).unwrap());
        assert!(!parse(&json!({"done": false})).unwrap());
        for refused in [
            json!({}),
            json!({"done": "yes"}),
            json!({"done": true, "chat": "x"}),
            json!([true]),
        ] {
            assert!(parse(&refused).is_err(), "{refused} must be refused");
        }
    }

    #[test]
    fn an_agents_mark_fills_once_its_work_has_landed_and_a_persons_at_once() {
        let nothing = ChatDone::by_agent(1, true, COMMIT);
        assert!(nothing.finished() && !nothing.awaits_landing());
        assert_eq!(nothing.revision, None, "nothing to land binds no commit");
        let waiting = ChatDone::by_agent(1, false, COMMIT);
        assert!(!waiting.finished() && waiting.awaits_landing());
        assert_eq!(waiting.revision.as_deref(), Some(COMMIT));
        assert!(waiting.with_work_landed().finished());
        let person = ChatDone::by_person(1);
        assert!(person.finished() && !person.awaits_landing());
        for mark in [&nothing, &waiting, &person] {
            mark.validate().unwrap();
            let stored = serde_json::to_string(mark).unwrap();
            assert_eq!(serde_json::from_str::<ChatDone>(&stored).unwrap(), *mark);
        }
    }

    #[test]
    fn a_mark_no_writer_produces_is_refused() {
        let mut foreign = ChatDone::by_agent(1, false, COMMIT);
        foreign.revision = Some("HEAD".to_owned());
        assert!(foreign.validate().is_err());
        let mut person = ChatDone::by_person(1);
        person.landed = true;
        assert!(person.validate().is_err());
        assert!(serde_json::from_value::<ChatDone>(json!({
            "by": "agent", "at_unix_ms": 1, "extra": true
        }))
        .is_err());
    }

    #[test]
    fn every_obstacle_is_named_and_none_means_done() {
        assert!(DoneObstacles::default().reasons().is_empty());
        let child = "0123456789abcdef0123456789abcdef";
        let reasons = DoneObstacles {
            uncommitted: true,
            build_running: true,
            pending_card: true,
            open_questions: 2,
            subagents: 1,
            open_plan_items: 3,
            unfinished_children: vec![child.to_owned()],
            departed_checkouts: vec!["SeedDesk".to_owned()],
            keep_going: true,
        }
        .reasons();
        assert_eq!(reasons.len(), 9, "{reasons:?}");
        assert!(reasons[0].contains("uncommitted"));
        assert!(reasons[3].contains("2 questions"));
        assert!(reasons[5].contains("3 items"));
        assert!(reasons[6].contains(&format!("(chat:{child})")));
        assert!(reasons[7].contains("SeedDesk worktree is not on the chat's branch"));
        assert!(reasons[8].contains("Keep Going is on") && reasons[8].contains("leave_keep_going"));
    }
}
