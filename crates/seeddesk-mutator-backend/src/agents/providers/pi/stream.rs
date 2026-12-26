//! Turns Pi's session events into Mutator transcript updates. The wire
//! records are delta-only: a live display buffers the deltas, and completed
//! content replaces them when an `*_end` or `message_end` arrives. Text
//! content blocks in one turn share one answer item; thinking stays separate.

use crate::ConversationCore;
use anyhow::Result;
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

pub struct PiStream {
    /// Descriptions captured when a tool starts, so end events that omit
    /// `args` still name the bash command or file path.
    tools: std::collections::BTreeMap<String, String>,
    /// Distinguishes transcript items from earlier provider processes.
    session: String,
    /// Text content blocks for the current turn, keyed by Pi's content index.
    text_turn: Option<u64>,
    text_blocks: std::collections::BTreeMap<u64, String>,
}

impl Default for PiStream {
    fn default() -> Self {
        Self {
            tools: std::collections::BTreeMap::new(),
            session: uuid::Uuid::new_v4().simple().to_string(),
            text_turn: None,
            text_blocks: std::collections::BTreeMap::new(),
        }
    }
}

impl PiStream {
    fn item_id(&self, kind: &str, turn_epoch: u64, suffix: &str) -> String {
        format!("pi-{}-{}-{}-{}", self.session, kind, turn_epoch, suffix)
    }

    fn ensure_text_turn(&mut self, turn_epoch: u64) {
        if self.text_turn != Some(turn_epoch) {
            self.text_turn = Some(turn_epoch);
            self.text_blocks.clear();
        }
    }

    pub fn apply(
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        let kind = record.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            // Pi announces an unprompted turn before its first content delta. Mutator assigns
            // the turn epoch when it first observes activity, so these events must arrive before
            // that delta to keep all transcript items in the same turn.
            "agent_start" | "turn_start" | "text_start" | "thinking_start" => Ok(PiUpdate::Output),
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
                chat.show_progress_line(&self.item_id("tool", turn_epoch, id), &text);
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
        &mut self,
        record: &Value,
        chat: &mut ConversationCore,
        turn_epoch: u64,
    ) -> Result<PiUpdate> {
        self.ensure_text_turn(turn_epoch);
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
                chat.append_assistant_delta(
                    &self.item_id("thinking", turn_epoch, &index.to_string()),
                    delta,
                );
                Ok(PiUpdate::Delta { bytes: delta.len() })
            }
            Some("text_delta") => {
                let delta = event
                    .and_then(|event| event.get("delta"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                self.text_blocks.entry(index).or_default().push_str(delta);
                chat.append_assistant_delta(&self.item_id("text", turn_epoch, "0"), delta);
                Ok(PiUpdate::Delta { bytes: delta.len() })
            }
            Some("text_end") => {
                let content = event
                    .and_then(|event| event.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                self.text_blocks.insert(index, content.to_owned());
                let text = self.text_blocks.values().cloned().collect::<String>();
                chat.complete_assistant_item(&self.item_id("text", turn_epoch, "0"), &text);
                Ok(PiUpdate::Output)
            }
            Some("thinking_end") => {
                let content = event
                    .and_then(|event| event.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                chat.complete_assistant_item(
                    &self.item_id("thinking", turn_epoch, &index.to_string()),
                    content,
                );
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
    use super::{tool_description, PiStream, PiUpdate};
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

    #[test]
    fn separate_turns_create_separate_transcript_items() {
        use crate::{agents::model::ChatAgent, ConversationCore};
        use serde_json::json;

        let model = crate::agents::model::AgentModel::ALL
            .into_iter()
            .find(|model| model.context_key() == "pi:seeddesk-local")
            .expect("Pi model is catalogued");
        let mut chat = ConversationCore::new(ChatAgent::chosen(model));
        let mut stream = PiStream::default();
        let delta = |text: &str| {
            json!({
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_delta",
                    "contentIndex": 0,
                    "delta": text,
                },
            })
        };
        stream.apply(&delta("first"), &mut chat, 1).unwrap();
        stream.apply(&delta("second"), &mut chat, 2).unwrap();

        assert_eq!(chat.messages.len(), 2);
        let first = chat.messages[0].item_id.as_deref().unwrap_or("");
        let second = chat.messages[1].item_id.as_deref().unwrap_or("");
        assert!(first.ends_with("-text-1-0"), "{first}");
        assert!(second.ends_with("-text-2-0"), "{second}");
        assert_ne!(first, second);
    }

    #[test]
    fn multiple_text_blocks_form_one_response_item() {
        use crate::{agents::model::ChatAgent, ConversationCore};
        use serde_json::json;

        let model = crate::agents::model::AgentModel::ALL
            .into_iter()
            .find(|model| model.context_key() == "pi:seeddesk-local")
            .expect("Pi model is catalogued");
        let mut chat = ConversationCore::new(ChatAgent::chosen(model));
        let mut stream = PiStream::default();
        let delta = |index: u64, text: &str| {
            json!({
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_delta",
                    "contentIndex": index,
                    "delta": text,
                },
            })
        };
        let end = |index: u64, text: &str| {
            json!({
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_end",
                    "contentIndex": index,
                    "content": text,
                },
            })
        };

        stream.apply(&delta(0, "No"), &mut chat, 1).unwrap();
        stream.apply(&end(0, "No"), &mut chat, 1).unwrap();
        stream
            .apply(&delta(1, " flake for arch_guest."), &mut chat, 1)
            .unwrap();
        stream
            .apply(&end(1, " flake for arch_guest."), &mut chat, 1)
            .unwrap();

        assert_eq!(chat.messages.len(), 1);
        assert_eq!(chat.messages[0].text, "No flake for arch_guest.");
        assert!(chat.messages[0]
            .item_id
            .as_deref()
            .is_some_and(|item| item.ends_with("-text-1-0")));
    }

    #[test]
    fn agent_start_marks_turn_activity_before_the_first_delta() {
        use crate::ConversationCore;
        use serde_json::json;

        let mut chat = ConversationCore::new(crate::ChatAgent::Mixed);
        let mut stream = PiStream::default();
        for kind in ["agent_start", "turn_start", "text_start", "thinking_start"] {
            let update = stream.apply(&json!({"type": kind}), &mut chat, 0).unwrap();
            assert!(
                matches!(update, PiUpdate::Output),
                "{kind} must mark turn activity"
            );
        }
    }

    #[test]
    fn restarted_providers_do_not_reuse_transcript_items() {
        use crate::{agents::model::ChatAgent, ConversationCore};
        use serde_json::json;

        let model = crate::agents::model::AgentModel::ALL
            .into_iter()
            .find(|model| model.context_key() == "pi:seeddesk-local")
            .expect("Pi model is catalogued");
        let mut chat = ConversationCore::new(ChatAgent::chosen(model));
        let delta = |text: &str| {
            json!({
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_delta",
                    "contentIndex": 0,
                    "delta": text,
                },
            })
        };

        PiStream::default()
            .apply(&delta("first"), &mut chat, 1)
            .unwrap();
        PiStream::default()
            .apply(&delta("second"), &mut chat, 1)
            .unwrap();

        assert_eq!(chat.messages.len(), 2);
        assert_ne!(chat.messages[0].item_id, chat.messages[1].item_id);
    }
}
