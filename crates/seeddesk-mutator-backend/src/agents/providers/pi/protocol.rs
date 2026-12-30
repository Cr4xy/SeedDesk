//! The records Pi's RPC mode exchanges. Pi speaks strict JSONL on stdin and
//! stdout: one JSON object per line, LF-terminated, and a client correlates
//! each response with the command that asked for it by its `id`.

use serde::Serialize;
use serde_json::Value;

/// The endpoint provider name older Pi configurations seeded for Mutator
/// chats. Pi's own `models.json` is copied as the person wrote it, so this
/// name seeds no configuration.
pub const PI_PROVIDER_NAME: &str = "seeddesk-local";

/// The environment variable older endpoint configurations interpolated the
/// endpoint key from inside `models.json`.
pub const PI_API_KEY_ENV: &str = "SEEDDESK_PI_API_KEY";

/// One command record sent to Pi on stdin.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PiCommand {
    /// A user message. `streaming_behavior` joins the turn already running
    /// (`"steer"`); it is absent only when no turn runs, where Pi starts a
    /// new one.
    Prompt {
        id: String,
        message: String,
        #[serde(rename = "streamingBehavior", skip_serializing_if = "Option::is_none")]
        streaming_behavior: Option<String>,
    },
    /// Ends the run under way.
    Abort { id: String },
    /// The current session state, including its identity.
    GetState { id: String },
    /// Every model the configured endpoints offer.
    GetAvailableModels { id: String },
    /// Switches the running session to one model named by provider and ID.
    SetModel {
        id: String,
        provider: String,
        #[serde(rename = "modelId")]
        model_id: String,
    },
}

/// One model Pi offers, as its RPC names it. Names are display text and never
/// identities: switching and matching use `provider` and `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiModel {
    pub provider: String,
    pub id: String,
    pub name: String,
}

impl PiModel {
    const MAX_FIELD_BYTES: usize = 512;

    pub fn from_value(value: &Value) -> Option<Self> {
        let provider = bounded_model_field(value.get("provider")?.as_str()?)?;
        let id = bounded_model_field(value.get("id")?.as_str()?)?;
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .and_then(bounded_model_field)
            .unwrap_or(id);
        Some(Self {
            provider: provider.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
        })
    }

    pub fn label(&self) -> String {
        if self.name == self.id {
            format!("{} · {}", self.id, self.provider)
        } else {
            format!("{} · {}", self.name, self.provider)
        }
    }
}

fn bounded_model_field(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= PiModel::MAX_FIELD_BYTES {
        return Some(trimmed);
    }
    let mut end = PiModel::MAX_FIELD_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    (end > 0).then_some(&trimmed[..end])
}

/// The chat models a `get_available_models` answer offers, in Pi's order and
/// without duplicates. Image and classifier entries cannot answer a chat.
pub fn pi_available_models(data: &Value) -> Vec<PiModel> {
    const MAX_MODELS: usize = 128;
    let Some(entries) = data.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut models: Vec<PiModel> = Vec::new();
    for entry in entries {
        if entry
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "chat")
        {
            continue;
        }
        let Some(model) = PiModel::from_value(entry) else {
            continue;
        };
        if !models
            .iter()
            .any(|known| known.provider == model.provider && known.id == model.id)
        {
            models.push(model);
        }
        if models.len() >= MAX_MODELS {
            break;
        }
    }
    models
}

/// Chat models from `pi --list-models`, whose table names a provider and
/// model on each row. The CLI has no display names, so each model's name is
/// its ID; the RPC `get_available_models` answer supplies names once a session
/// runs.
pub fn pi_models_from_list(stdout: &str) -> Vec<PiModel> {
    const MAX_MODELS: usize = 128;
    let mut models: Vec<PiModel> = Vec::new();
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        let (Some(provider), Some(id)) = (fields.next(), fields.next()) else {
            continue;
        };
        if provider.eq_ignore_ascii_case("provider") && id == "model" {
            continue;
        }
        let Some(provider) = bounded_model_field(provider) else {
            continue;
        };
        let Some(id) = bounded_model_field(id) else {
            continue;
        };
        if models
            .iter()
            .any(|known| known.provider == provider && known.id == id)
        {
            continue;
        }
        models.push(PiModel {
            provider: provider.to_owned(),
            id: id.to_owned(),
            name: id.to_owned(),
        });
        if models.len() >= MAX_MODELS {
            break;
        }
    }
    models
}

/// A command response: whether Pi accepted the command and its payload. A
/// failure here happened before acceptance; failures after acceptance arrive
/// through the session event stream instead.
#[derive(serde::Deserialize)]
pub struct PiResponse {
    pub id: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub success: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub error: Option<String>,
}

/// Provider-reported usage carried by session events. A local endpoint often
/// reports nothing until the response completes.
#[derive(Default, serde::Deserialize)]
pub struct PiUsage {
    #[serde(default, rename = "totalTokens")]
    pub total_tokens: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_serializes_with_only_the_fields_the_wire_names() {
        let command = PiCommand::Prompt {
            id: "seeddesk-1".to_owned(),
            message: "hello".to_owned(),
            streaming_behavior: None,
        };
        let value = serde_json::to_value(&command).expect("serialize the prompt");
        assert_eq!(value["type"], "prompt");
        assert_eq!(value["id"], "seeddesk-1");
        assert_eq!(value["message"], "hello");
        assert!(value.get("streamingBehavior").is_none());
    }

    #[test]
    fn a_steered_prompt_names_its_streaming_behavior() {
        let command = PiCommand::Prompt {
            id: "seeddesk-2".to_owned(),
            message: "wait".to_owned(),
            streaming_behavior: Some("steer".to_owned()),
        };
        let value = serde_json::to_value(&command).expect("serialize the steered prompt");
        assert_eq!(value["streamingBehavior"], "steer");
    }

    #[test]
    fn set_model_names_the_target_by_provider_and_id() {
        let command = PiCommand::SetModel {
            id: "seeddesk-3".to_owned(),
            provider: "strix-2".to_owned(),
            model_id: "gufo/qwen4-35b-a3b".to_owned(),
        };
        let value = serde_json::to_value(&command).expect("serialize the model switch");
        assert_eq!(value["type"], "set_model");
        assert_eq!(value["provider"], "strix-2");
        assert_eq!(value["modelId"], "gufo/qwen4-35b-a3b");
    }

    #[test]
    fn a_model_list_table_names_models_by_provider_and_id() {
        let models = pi_models_from_list(
            "provider  model                    context  max-out  thinking  images\n\
             strix-2   gufo/qwen4-35b-a3b     1.0M     32.8K    yes       yes\n\
             strix-2   gufo/qwen4-35b-a3b     1.0M     32.8K    yes       yes\n\n",
        );
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].provider, "strix-2");
        assert_eq!(models[0].id, "gufo/qwen4-35b-a3b");
        assert_eq!(models[0].label(), "gufo/qwen4-35b-a3b · strix-2");
        assert!(pi_models_from_list("provider model\n").is_empty());
    }

    #[test]
    fn available_models_keep_chat_models_and_skip_duplicates() {
        let models = pi_available_models(&serde_json::json!({
            "models": [
                {"id": "one", "provider": "local", "name": "One"},
                {"id": "one", "provider": "local", "name": "One again"},
                {"id": "image", "provider": "local", "type": "image"},
                {"id": "two", "provider": "other"}
            ]
        }));
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].label(), "One · local");
        assert_eq!(models[1].label(), "two · other");
    }

    #[test]
    fn a_response_reads_the_command_it_answers() {
        let response: PiResponse = serde_json::from_value(serde_json::json!({
            "id": "seeddesk-1",
            "type": "response",
            "command": "get_state",
            "success": true,
            "data": {"sessionId": "abc"},
        }))
        .expect("deserialize the response");
        assert_eq!(response.command, "get_state");
        assert!(response.success);
        assert_eq!(response.data["sessionId"], "abc");
    }
}
