//! Match a receipt issued after discovery to one outstanding native tool call.
//! Command text is neither evidence of execution nor required for a wrapper.
use crate::agents::codex_fork::Prefix;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Handoff {
    pub prefix: Prefix,
    pub execution: Option<String>,
    pub nonce: String,
}

impl Handoff {
    pub fn new(prefix: Prefix) -> Self {
        Self {
            prefix,
            execution: std::env::var("CODEX_TOOL_CALL_ID")
                .ok()
                .filter(|id| !id.is_empty()),
            nonce: uuid::Uuid::new_v4().simple().to_string(),
        }
    }
    pub fn marker(&self, identity: &str) -> String {
        format!("SeedDesk Mutator fork: {identity} [{}]", self.nonce)
    }
}

// Decode only terminal envelopes; never search arbitrary JSON, arguments, metadata, or nested text.
fn receipt(text: &str, identity: &str, marker: &str) -> bool {
    let text = text.trim_start_matches(['\r', '\n']);
    let payload = if text.starts_with("Script completed\n")
        || text.starts_with("Chunk ID: ")
        || text.starts_with("Process exited with code 0\n")
    {
        let Some((header, output)) = text.split_once("\nOutput:\n") else {
            return false;
        };
        if !header.lines().all(|line| {
            line == "Script completed"
                || line == "Process exited with code 0"
                || [
                    "Chunk ID: ",
                    "Wall time: ",
                    "Wall time ",
                    "Original token count: ",
                ]
                .iter()
                .any(|prefix| line.starts_with(prefix))
        }) {
            return false;
        }
        output
    } else {
        text
    };
    let mut lines = payload.lines();
    match lines.next() {
        Some(first) if first == identity => lines.next() == Some(marker),
        // Captured stderr can precede stdout even when printed second.
        Some(first) if first == marker => lines.any(|line| line == identity),
        _ => false,
    }
}

fn matches_output(output: &Value, identity: &str, marker: &str) -> bool {
    let matches_text = |text: &str| {
        if receipt(text, identity, marker) {
            return true;
        }
        if !text.starts_with('{') {
            return false;
        }
        let Ok(envelope) = serde_json::from_str::<Value>(text) else {
            return false;
        };
        envelope["exit_code"] == 0
            && envelope["output"]
                .as_str()
                .is_some_and(|out| receipt(out, identity, marker))
    };
    if let Some(text) = output.as_str() {
        return matches_text(text);
    }
    output.as_array().is_some_and(|blocks| {
        blocks.iter().any(|block| {
            block["type"] == "input_text" && block["text"].as_str().is_some_and(matches_text)
        })
    })
}

#[derive(Default)]
pub(super) struct Calls {
    pending: BTreeMap<String, &'static str>,
    command: Option<String>,
    single_at_discovery: Option<String>,
    closed: bool,
    line: usize,
}

impl Calls {
    pub fn observe(
        &mut self,
        line: &[u8],
        end: usize,
        identity: &str,
        proof: &Handoff,
    ) -> Result<bool> {
        if self.closed {
            return Ok(false);
        }
        self.line += 1;
        let record: Value = serde_json::from_slice(line)
            .with_context(|| format!("malformed Codex handoff record at line {}", self.line))?;
        let item = &record["payload"];
        let after = end > proof.prefix.length;
        if end - line.len() - 1 == proof.prefix.length && self.pending.len() == 1 {
            self.single_at_discovery = self.pending.keys().next().cloned();
        }
        if record["type"] == "event_msg" {
            match item["type"].as_str() {
                Some("task_started" | "task_complete" | "turn_aborted") => {
                    self.pending.clear();
                    self.command = None;
                    self.closed = after;
                }
                Some("item_completed") if after => {
                    // In code mode CODEX_TOOL_CALL_ID names the inner shell
                    // command. Its completed event precedes the outer result.
                    let cmd = &item["item"];
                    if cmd["type"] == "CommandExecution"
                        && cmd["id"]
                            .as_str()
                            .is_some_and(|id| Some(id) == proof.execution.as_deref())
                        && cmd["status"] == "completed"
                        && cmd["exit_code"] == 0
                        && cmd["aggregated_output"]
                            .as_str()
                            .is_some_and(|out| receipt(out, identity, &proof.marker(identity)))
                    {
                        let mut outer = self
                            .pending
                            .iter()
                            .filter(|(_, kind)| **kind == "custom_tool_call_output");
                        if let Some((id, _)) = outer.next().filter(|_| outer.next().is_none()) {
                            self.command = Some(id.clone());
                        }
                    }
                }
                _ => {}
            }
            return Ok(false);
        }
        if record["type"] != "response_item" {
            return Ok(false);
        }
        let Some(id) = item["call_id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 512)
        else {
            return Ok(false);
        };
        let kind = item["type"].as_str();
        match kind {
            Some("function_call" | "custom_tool_call") => {
                // A delayed flush may include the call itself after discovery.
                // In that case require the execution identity too.
                if !after || proof.execution.is_some() {
                    let expected = if kind == Some("function_call") {
                        "function_call_output"
                    } else {
                        "custom_tool_call_output"
                    };
                    self.pending
                        .entry(id.to_owned())
                        .and_modify(|v| *v = "duplicate")
                        .or_insert(expected);
                }
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                let expected = self.pending.remove(id);
                let bound = match proof.execution.as_deref() {
                    Some(execution) => execution == id || self.command.as_deref() == Some(id),
                    None => self.single_at_discovery.as_deref() == Some(id),
                };
                // A completed call cannot acquire a second result. This
                // also excludes a stale receipt replayed under a reused ID.
                if bound && expected.is_some() {
                    self.closed = true;
                    return Ok(after
                        && expected == kind
                        && matches_output(&item["output"], identity, &proof.marker(identity)));
                }
            }
            _ => {}
        }
        Ok(false)
    }
}

pub(super) fn version() -> String {
    std::env::var("CODEX_VERSION")
        .ok()
        .filter(|s| {
            s.len() <= 80
                && s.starts_with(|c: char| c.is_ascii_digit())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        })
        .unwrap_or_else(|| "CLI".into())
}
