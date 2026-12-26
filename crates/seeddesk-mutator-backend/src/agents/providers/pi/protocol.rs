//! The records Pi's RPC mode exchanges. Pi speaks strict JSONL on stdin and
//! stdout: one JSON object per line, LF-terminated, and a client correlates
//! each response with the command that asked for it by its `id`.

use serde::Serialize;
use serde_json::Value;

/// The provider name SeedDesk registers in the private agent directory's
/// `models.json`, pointing at the person's own OpenAI-compatible endpoint.
pub const PI_PROVIDER_NAME: &str = "seeddesk-local";

/// The environment variable the endpoint key is interpolated from inside
/// `models.json`, so the key itself never sits in the config file.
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
