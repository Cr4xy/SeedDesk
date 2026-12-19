use crate::agents::transport::required_json_string;
use crate::ConversationCore;
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::BTreeSet;

fn gemini_chunk_message_id(update: &Value) -> Option<&str> {
    update
        .get("messageId")
        .and_then(Value::as_str)
        .filter(|message_id| !message_id.is_empty())
}

fn gemini_tool_call_id(update: &Value) -> Option<&str> {
    update
        .get("toolCallId")
        .or_else(|| update.get("tool_call_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

fn gemini_tool_status_is_terminal(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("completed" | "done" | "success" | "failed" | "error" | "cancelled" | "rejected")
    )
}

/// agy acp emits turn-ending provider errors as "\n⚠ <detail>\n" chunks before end_turn instead of
/// JSON-RPC errors.
pub(in crate::agents) fn gemini_warning_banner_detail(text: &str) -> Option<&str> {
    let inner = text.strip_prefix("\n⚠ ")?.strip_suffix('\n')?;
    let detail = inner.trim();
    (!detail.is_empty()).then_some(detail)
}

/// Recognize synthetic `agy acp` warning banners that map to automatic waits (usage, capacity,
/// transient error, credential refusal) or cross-account fallback rather than assistant prose.
pub(in crate::agents) fn gemini_synthetic_error_banner_detail(text: &str) -> Option<&str> {
    let detail = gemini_warning_banner_detail(text)?;
    let classified = crate::agents::usage::gemini_credential_refusal(detail)
        || crate::agents::usage::usage_limit_window_from_detail(detail).is_some()
        || crate::agents::usage::model_capacity_refusal(detail)
        || crate::agents::usage::transient_provider_error(detail)
        || crate::native_gemini_resume_rejection(detail);
    classified.then_some(detail)
}

/// Whether a JSON-RPC `session/update` carries a synthetic `agy acp` provider
/// error banner that must not count as turn/recovery activity.
pub(in crate::agents) fn gemini_update_is_synthetic_error_banner(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("session/update")
        && message
            .pointer("/params/update/sessionUpdate")
            .and_then(Value::as_str)
            == Some("agent_message_chunk")
        && message
            .pointer("/params/update/content/type")
            .and_then(Value::as_str)
            == Some("text")
        && message
            .pointer("/params/update/content/text")
            .and_then(Value::as_str)
            .is_some_and(|text| gemini_synthetic_error_banner_detail(text).is_some())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::agents) struct PendingGeminiErrorBanner {
    pub(in crate::agents) raw_text: String,
    pub(in crate::agents) message_id: Option<String>,
    pub(in crate::agents) detail: String,
}

/// The Gemini (`agy acp`) stream decoder, kept free of process and diagnostic
/// I/O so the streaming contract is directly testable.
#[derive(Debug, Default)]
pub(in crate::agents) struct GeminiStream {
    current_item_id: Option<String>,
    current_thought: Option<(String, String)>,
    active_tool_calls: BTreeSet<String>,
    /// A candidate synthetic `agy acp` error banner held back until either the
    /// turn ends (`end_turn` converts it into the structured provider wait or
    /// recovery) or another substantive update proves it was ordinary prose.
    pending_error_banner: Option<PendingGeminiErrorBanner>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::agents) enum GeminiStreamUpdate {
    None,
    Delta {
        text: String,
    },
    /// Non-text model progress (a thinking update or tool call) proving the
    /// provider accepted this turn and is actively working.
    Output,
}

impl GeminiStream {
    pub(in crate::agents) fn apply(
        &mut self,
        update: &Value,
        chat: &mut ConversationCore,
    ) -> Result<GeminiStreamUpdate> {
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                // agy acp leaves background run_command tool_calls in_progress while streaming
                // text.
                self.current_thought = None;
                self.apply_agent_message_chunk(update, chat)
            }
            Some("agent_thought_chunk") => {
                let flushed = self.flush_pending_error_banner(chat)?;
                self.current_item_id = None;
                let shown = self.apply_agent_thought_chunk(update, chat)?;
                Ok(match flushed {
                    Some(text) => GeminiStreamUpdate::Delta { text },
                    None if shown => GeminiStreamUpdate::Output,
                    None => GeminiStreamUpdate::None,
                })
            }
            Some("tool_call") => {
                let flushed = self.flush_pending_error_banner(chat)?;
                self.current_item_id = None;
                self.current_thought = None;
                if let Some(id) = gemini_tool_call_id(update) {
                    if gemini_tool_status_is_terminal(update.get("status").and_then(Value::as_str))
                    {
                        self.active_tool_calls.remove(id);
                    } else {
                        self.active_tool_calls.insert(id.to_owned());
                    }
                }
                Ok(match flushed {
                    Some(text) => GeminiStreamUpdate::Delta { text },
                    None => GeminiStreamUpdate::Output,
                })
            }
            Some("tool_call_update") => {
                let flushed = self.flush_pending_error_banner(chat)?;
                if let Some(id) = gemini_tool_call_id(update) {
                    if gemini_tool_status_is_terminal(update.get("status").and_then(Value::as_str))
                    {
                        self.active_tool_calls.remove(id);
                    } else {
                        self.active_tool_calls.insert(id.to_owned());
                    }
                }
                Ok(match flushed {
                    Some(text) => GeminiStreamUpdate::Delta { text },
                    None => GeminiStreamUpdate::None,
                })
            }
            Some(
                "usage_update"
                | "available_commands_update"
                | "config_option_update"
                | "session_info_update"
                | "current_mode_update",
            ) => {
                // Bookkeeping/metadata updates interleaved mid-response must
                // not split one assistant reply into separate speech bubbles or
                // prematurely flush a trailing synthetic error banner.
                Ok(GeminiStreamUpdate::None)
            }
            Some(_) => {
                let flushed = self.flush_pending_error_banner(chat)?;
                self.current_item_id = None;
                self.current_thought = None;
                Ok(match flushed {
                    Some(text) => GeminiStreamUpdate::Delta { text },
                    None => GeminiStreamUpdate::None,
                })
            }
            None => Ok(GeminiStreamUpdate::None),
        }
    }

    fn apply_agent_thought_chunk(
        &mut self,
        update: &Value,
        chat: &mut ConversationCore,
    ) -> Result<bool> {
        if update.pointer("/content/type").and_then(Value::as_str) != Some("text") {
            return Ok(false);
        }
        let Some(delta) = update
            .pointer("/content/text")
            .and_then(Value::as_str)
            .filter(|delta| !delta.is_empty())
        else {
            return Ok(false);
        };
        let (item_id, text) = self.current_thought.get_or_insert_with(|| {
            (
                format!("gemini-thought:{}", uuid::Uuid::new_v4()),
                String::new(),
            )
        });
        text.push_str(delta);
        let shown = text.trim();
        if !shown.is_empty() {
            ensure!(
                chat.show_progress_line(item_id, shown),
                "Gemini thinking output could not be committed to the durable transcript"
            );
            return Ok(true);
        }
        Ok(false)
    }

    pub(in crate::agents) fn awaits_tool_results(&self) -> bool {
        !self.active_tool_calls.is_empty()
    }

    pub(in crate::agents) fn forget_tool_results(&mut self) {
        self.active_tool_calls.clear();
    }

    pub(in crate::agents) fn take_pending_error_banner(
        &mut self,
    ) -> Option<PendingGeminiErrorBanner> {
        self.pending_error_banner.take()
    }

    pub(in crate::agents) fn flush_pending_error_banner(
        &mut self,
        chat: &mut ConversationCore,
    ) -> Result<Option<String>> {
        let Some(banner) = self.pending_error_banner.take() else {
            return Ok(None);
        };
        self.append_agent_text(banner.message_id.as_deref(), &banner.raw_text, chat)?;
        Ok(Some(banner.raw_text))
    }

    fn append_agent_text(
        &mut self,
        message_id: Option<&str>,
        delta: &str,
        chat: &mut ConversationCore,
    ) -> Result<()> {
        let item_id = match message_id {
            Some(message_id) => {
                let item_id = format!("gemini-message:{message_id}");
                self.current_item_id = Some(item_id.clone());
                item_id
            }
            None => self
                .current_item_id
                .get_or_insert_with(|| format!("gemini-message:{}", uuid::Uuid::new_v4()))
                .clone(),
        };
        ensure!(
            chat.append_assistant_delta(&item_id, delta),
            "Gemini output could not be committed to the durable transcript"
        );
        Ok(())
    }

    fn apply_agent_message_chunk(
        &mut self,
        update: &Value,
        chat: &mut ConversationCore,
    ) -> Result<GeminiStreamUpdate> {
        if update.pointer("/content/type").and_then(Value::as_str) != Some("text") {
            return Ok(GeminiStreamUpdate::None);
        }
        let delta = required_json_string(update, "/content/text")?;
        if delta.is_empty() {
            return Ok(GeminiStreamUpdate::None);
        }
        let flushed = self.flush_pending_error_banner(chat)?;
        let message_id = gemini_chunk_message_id(update);
        if let Some(detail) = gemini_synthetic_error_banner_detail(delta) {
            self.pending_error_banner = Some(PendingGeminiErrorBanner {
                raw_text: delta.to_owned(),
                message_id: message_id.map(str::to_owned),
                detail: detail.to_owned(),
            });
            return Ok(match flushed {
                Some(text) => GeminiStreamUpdate::Delta { text },
                None => GeminiStreamUpdate::None,
            });
        }
        self.append_agent_text(message_id, delta, chat)?;
        let text = match flushed {
            Some(mut previous) => {
                previous.push_str(delta);
                previous
            }
            None => delta.to_owned(),
        };
        Ok(GeminiStreamUpdate::Delta { text })
    }

    pub(in crate::agents) fn reset(&mut self) {
        self.current_item_id = None;
        self.current_thought = None;
        self.pending_error_banner = None;
    }
}
