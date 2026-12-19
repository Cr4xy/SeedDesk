use crate::vm_bridge;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::path::Path;

pub const GEMINI_ACP_PROTOCOL_VERSION: u64 = 1;
pub const GEMINI_INITIALIZE_REQUEST_ID: u64 = 1;
pub const GEMINI_SESSION_REQUEST_ID: u64 = 2;
pub const GEMINI_SET_MODEL_REQUEST_ID: u64 = 3;
pub const GEMINI_FIRST_DYNAMIC_REQUEST_ID: u64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeminiPhase {
    Initialize,
    Session,
    SetModel,
    Ready,
}

/// Pass absolute --gemini-dir to avoid agy's relative-path startup error; keep --app-data-dir
/// relative.
pub fn gemini_arguments(gemini_dir: Option<&Path>) -> Vec<String> {
    let mut args = vec![
        "acp".to_owned(),
        "--stdio".to_owned(),
        "--dangerously-skip-permissions".to_owned(),
        "--disable-telemetry".to_owned(),
    ];
    if let Some(dir) = gemini_dir {
        args.push("--gemini-dir".to_owned());
        args.push(dir.to_string_lossy().into_owned());
    }
    args
}

/// Check the ACP initialize handshake evidence independently of `agy`'s release.
pub fn verify_gemini_initialize(result: &Value, resuming: bool) -> Result<()> {
    ensure!(
        result.get("protocolVersion").and_then(Value::as_u64) == Some(GEMINI_ACP_PROTOCOL_VERSION),
        "Gemini does not support the chat protocol SeedDesk needs (ACP version {GEMINI_ACP_PROTOCOL_VERSION}). Update Antigravity CLI (agy), then check it again in Settings → Providers."
    );
    if resuming {
        let can_resume = result
            .pointer("/agentCapabilities/sessionCapabilities/resume")
            .is_some_and(Value::is_object)
            || result
                .pointer("/agentCapabilities/loadSession")
                .and_then(Value::as_bool)
                == Some(true);
        ensure!(
            can_resume,
            "Gemini cannot resume the chat's recorded session."
        );
    }
    ensure!(
        result
            .get("authMethods")
            .and_then(Value::as_array)
            .is_some_and(|methods| !methods.is_empty()),
        "Gemini does not advertise an authentication method SeedDesk can use. Update Antigravity CLI (agy), then check it again in Settings → Providers."
    );
    Ok(())
}

pub fn gemini_initialize_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": GEMINI_INITIALIZE_REQUEST_ID,
        "method": "initialize",
        "params": {
            "protocolVersion": GEMINI_ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {
                    "readTextFile": false,
                    "writeTextFile": false
                },
                "terminal": false
            },
            "clientInfo": {
                "name": "seeddesk-mutator",
                "title": "SeedDesk Mutator",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    })
}

pub fn gemini_session_request(
    project_root: &Path,
    session_id: Option<&str>,
    bridge: &vm_bridge::McpBridgeDeclaration,
    developer_instructions: &str,
    prefer_load: bool,
) -> Value {
    let servers = json!([{
        "name": vm_bridge::VM_MCP_SERVER_NAME,
        "command": bridge.command,
        "args": bridge.arguments,
        "env": bridge
            .environment
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect::<Vec<_>>(),
    }]);
    let meta = json!({
        "antigravity": {
            "systemPrompt": {
                "append": developer_instructions
            }
        }
    });
    match session_id {
        None => json!({
            "jsonrpc": "2.0",
            "id": GEMINI_SESSION_REQUEST_ID,
            "method": "session/new",
            "params": {
                "cwd": project_root,
                "mcpServers": servers,
                "_meta": meta
            }
        }),
        Some(session_id) => json!({
            "jsonrpc": "2.0",
            "id": GEMINI_SESSION_REQUEST_ID,
            "method": if prefer_load { "session/load" } else { "session/resume" },
            "params": {
                "sessionId": session_id,
                "cwd": project_root,
                "mcpServers": servers,
                "_meta": meta
            }
        }),
    }
}

pub fn gemini_set_model_request(session_id: &str, model_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": GEMINI_SET_MODEL_REQUEST_ID,
        "method": "session/set_model",
        "params": {
            "sessionId": session_id,
            "modelId": model_id
        }
    })
}

pub fn gemini_jsonrpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn gemini_jsonrpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
}

pub fn gemini_response_id(message: &Value) -> Option<u64> {
    if message.get("method").is_some() {
        return None;
    }
    message.get("id").and_then(Value::as_u64)
}
