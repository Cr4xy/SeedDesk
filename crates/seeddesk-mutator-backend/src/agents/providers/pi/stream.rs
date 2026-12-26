//! Turns Pi's session events into Mutator transcript updates. The wire
//! records are delta-only: a live display buffers the deltas, and the
//! completed block content replaces them when an `*_end` or `message_end`
//! arrives.

use crate::ConversationCore;
use anyhow::{Context, Result};
use serde_json::Value;

pub enum PiUpdate {
    None,
    Ready,
    Delta {
        bytes: usize,
    },
    /// The agent produced something other than a delta of answer text: a
    /// completed block, or a progress line it wrote while working.
    Output,
    TurnCompleted,
    TurnFailed {
        detail: String,
    },
}

#[derive(Default)]
pub struct PiStream;

impl PiStream {
    pub fn apply(&mut self, record: &Value, chat: &mut ConversationCore) -> Result<PiUpdate> {
        let kind = record.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "message_update" => self.message_update(record, chat),
            "tool_execution_start" => {
                let name = record
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let id = record
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("call");
                chat.show_progress_line(&format!("pi-tool-{id}"), &format!("Running {name}"))
                    .then_some(())
                    .context("Pi output could not be committed to the durable transcript")?;
                Ok(PiUpdate::Output)
            }
            "agent_settled" => {
                if record
                    .get("aborted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    Ok(PiUpdate::TurnFailed {
                        detail: "the Pi run ended before finishing".to_owned(),
                    })
                } else {
                    Ok(PiUpdate::TurnCompleted)
                }
            }
            _ => Ok(PiUpdate::None),
        }
    }

    fn message_update(&self, record: &Value, chat: &mut ConversationCore) -> Result<PiUpdate> {
        let event = record.get("assistantMessageEvent");
        let index = event
            .and_then(|event| event.get("contentIndex"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        match event
            .and_then(|event| event.get("type"))
            .and_then(Value::as_str)
        {
            Some("text_delta") => {
                let delta = event
                    .and_then(|event| event.get("delta"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                chat.append_assistant_delta(&format!("pi-text-{index}"), delta)
                    .then_some(())
                    .context("Pi output could not be committed to the durable transcript")?;
                Ok(PiUpdate::Delta { bytes: delta.len() })
            }
            Some("text_end") | Some("thinking_end") => {
                let prefix = if event
                    .and_then(|event| event.get("type"))
                    .and_then(Value::as_str)
                    == Some("thinking_end")
                {
                    "pi-thinking"
                } else {
                    "pi-text"
                };
                let content = event
                    .and_then(|event| event.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                chat.complete_assistant_item(&format!("{prefix}-{index}"), content)
                    .then_some(())
                    .context("Pi output could not be committed to the durable transcript")?;
                Ok(PiUpdate::Output)
            }
            Some("error") => {
                let detail = event
                    .and_then(|event| event.get("error"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        event
                            .and_then(|event| event.get("reason"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("the Pi model service ended the stream with an error")
                    .to_owned();
                Ok(PiUpdate::TurnFailed { detail })
            }
            _ => Ok(PiUpdate::None),
        }
    }
}
