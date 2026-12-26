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
pub struct PiStream {
    /// Descriptions captured when a tool starts, so end events that omit
    /// `args` still name the bash command or file path.
    tools: std::collections::BTreeMap<String, String>,
}

impl PiStream {
    pub fn apply(
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let kind = record.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "message_update" => self.message_update(record, chat, turn_epoch),
            "tool_execution_start" | "tool_execution_update" | "tool_execution_end" => {
                let id = record
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or("call");
                let description = if kind == "tool_execution_end" {
                    self.tools
                        .remove(id)
                        .unwrap_or_else(|| tool_description(record))
                } else {
                    let description = tool_description(record);
                    self.tools.insert(id.to_owned(), description.clone());
                    description
                };
                let text = match kind {
                    "tool_execution_start" => format!("Running {description}"),
                    "tool_execution_update" => format!("Updating {description}"),
                    _ => {
                        let failed = record
                            .get("isError")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if failed {
                            format!("{description} failed")
                        } else {
                            format!("{description} done")
                        }
                    }
                };
                chat.show_progress_line(&format!("pi-tool-{turn_epoch}-{id}"), &text)
                    .then_some(())
                    .context("Pi output could not be committed to the durable transcript")?;
                Ok(PiUpdate::Output)
            }
            "turn_end" | "agent_settled" => {
                if kind == "agent_settled"
                    && record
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

    fn message_update(
        &self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let event = record.get("assistantMessageEvent");
        let index = event
            .and_then(|event| event.get("contentIndex"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        match event
            .and_then(|event| event.get("type"))
            .and_then(Value::as_str)
        {
            Some("thinking_delta") => {
                let delta = event
                    .and_then(|event| event.get("delta"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                chat.append_assistant_delta(&format!("pi-thinking-{turn_epoch}-{index}"), delta)
                    .then_some(())
                    .context("Pi output could not be committed to the durable transcript")?;
                Ok(PiUpdate::Delta { bytes: delta.len() })
            }
            Some("text_delta") => {
                let delta = event
                    .and_then(|event| event.get("delta"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                chat.append_assistant_delta(&format!("pi-text-{turn_epoch}-{index}"), delta)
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
                chat.complete_assistant_item(&format!("{prefix}-{turn_epoch}-{index}"), content)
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

/// A short, human-readable description of a Pi tool call, including the
/// bash command or file path instead of only the tool's name.
fn tool_description(record: &Value) -> String {
    let name = record
        .get("toolName")
        .and_then(Value::as_str)
        .unwrap_or("tool");
    let args = record.get("args").cloned().unwrap_or(Value::Null);
    let path = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .or_else(|| args.get("filePath"))
        .and_then(Value::as_str);
    let detail = match name {
        "bash" => args
            .get("command")
            .and_then(Value::as_str)
            .map(|command| format!("bash: {command}")),
        "read" => path.map(|path| format!("read {path}")),
        "edit" => path.map(|path| format!("edit {path}")),
        _ => None,
    };
    let detail = detail.unwrap_or_else(|| {
        let rendered = args.to_string();
        format!("{name}: {rendered}")
    });
    let detail = detail.replace(['\n', '\r'], " ");
    const MAX_DETAILS: usize = 300;
    if detail.len() > MAX_DETAILS {
        let mut end = MAX_DETAILS - 3;
        while !detail.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &detail[..end])
    } else {
        detail
    }
}

#[cfg(test)]
mod tests {
    use super::tool_description;
    use serde_json::json;

    #[test]
    fn bash_details_include_the_command() {
        let record = json!({
            "toolName": "bash",
            "args": {"command": "ls -la && cat Cargo.toml"},
        });
        assert_eq!(tool_description(&record), "bash: ls -la && cat Cargo.toml");
    }

    #[test]
    fn file_tools_include_the_path() {
        let read = json!({"toolName": "read", "args": {"path": "src/main.rs"}});
        assert_eq!(tool_description(&read), "read src/main.rs");
        let edit = json!({"toolName": "edit", "args": {"file_path": "src/lib.rs"}});
        assert_eq!(tool_description(&edit), "edit src/lib.rs");
    }

    #[test]
    fn other_tools_and_long_details_are_bounded() {
        let other = json!({"toolName": "web", "args": {"query": "x"}});
        assert_eq!(tool_description(&other), "web: {\"query\":\"x\"}");
        let long = json!({"toolName": "bash", "args": {"command": "x".repeat(400)}});
        assert!(tool_description(&long).len() <= 301);
    }
}
