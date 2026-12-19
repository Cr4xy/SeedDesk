//! The tool guard of a Quarantine Gemini (`agy`) chat.
//!
//! A Quarantine reviewer reads untrusted content while holding the provider's
//! sign-in, so only its read, search and file-listing tools over the review
//! bundle remain, with the listed tools of SeedDesk's own MCP server
//! ([`BRIDGE_TOOLS`]) and the end of a turn: no shell, no web, no editing, no orchestration, no foreign MCP
//! server, and no tool a later `agy` adds. `agy` runs every tool call past a
//! `PreToolUse` command hook declared in its `config/hooks.json`
//! ([`hooks_json`]); the hook program answers with [`refusal`], which allows
//! only the listed tools, and refuses every call it cannot read.

use crate::quarantine_review_tools::BRIDGE_TOOLS;
use serde_json::{json, Value};

pub const TOOL_REFUSAL: &str = "SeedDesk refused this tool: a Quarantine review may only read \
files (read_file), use review_read_file, review_list_folder and review_search_text of SeedDesk's \
tool server, and call mark_done. Give your findings in your final reply; do not write files.";

pub const HOOKS_SECTION: &str = "seeddesk-mutator-guard";

/// Seconds `agy` waits for one hook answer.
const HOOK_TIMEOUT_SECONDS: u64 = 10;

/// The Gemini (`agy`) tools a Quarantine chat may use, by exact name: reading,
/// searching and listing files, and the end of a turn. Every other tool is refused,
/// including tools a later `agy` adds.
pub const ALLOWED_TOOLS: [&str; 13] = [
    "view_file",
    "read_file",
    "list_dir",
    "list_directory",
    "grep_search",
    "search_directory",
    "search_in_file",
    "find_by_name",
    "find_file",
    "codebase_search",
    "view_file_outline",
    "view_code_item",
    "finish",
];

/// Whether a Quarantine Gemini chat may use the tool called `name`: a listed tool,
/// or one of [`BRIDGE_TOOLS`] of SeedDesk's own MCP server
/// (`mcp_<mcp_server>_<tool>`). Names match exactly, case included.
pub fn allows(name: &str, mcp_server: &str) -> bool {
    if ALLOWED_TOOLS.contains(&name) {
        return true;
    }
    name.strip_prefix("mcp_")
        .and_then(|rest| rest.strip_prefix(mcp_server))
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|tool| BRIDGE_TOOLS.contains(&tool))
}

/// The `PreToolUse` matcher: every tool name, so each tool call reaches the
/// guard, which allows only [`ALLOWED_TOOLS`] and [`BRIDGE_TOOLS`].
/// `.*` matches every name whether or not `agy` anchors the pattern.
pub fn matcher() -> String {
    ".*".to_owned()
}

/// The `hooks.json` document a Quarantine Gemini chat's `config/` directory
/// holds: `command` (a shell command line) runs as the `PreToolUse` guard and
/// as the `Stop` hook.
pub fn hooks_json(command: &str) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&json!({
        HOOKS_SECTION: {
            "PreToolUse": [{
                "matcher": matcher(),
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "timeout": HOOK_TIMEOUT_SECONDS
                }]
            }],
            "Stop": [{
                "type": "command",
                "command": command,
                "timeout": HOOK_TIMEOUT_SECONDS
            }]
        }
    }))
}

/// Returns a refusal payload unless `payload` is a `Stop` hook, an allowed tool, or `call_mcp_tool`
/// naming one of [`BRIDGE_TOOLS`] of `mcp_server`. Any other tool call, including one without a tool name, is refused.
pub fn refusal(payload: &Value, mcp_server: &str) -> Option<Value> {
    if payload.get("hookEventName").and_then(Value::as_str) == Some("Stop") {
        return None;
    }
    let tool_name = payload
        .pointer("/toolCall/name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if allows(tool_name, mcp_server) {
        return None;
    }
    if tool_name == "call_mcp_tool"
        && payload
            .pointer("/toolCall/args/ServerName")
            .and_then(Value::as_str)
            == Some(mcp_server)
        && payload
            .pointer("/toolCall/args/ToolName")
            .and_then(Value::as_str)
            .is_some_and(|tool| BRIDGE_TOOLS.contains(&tool))
    {
        return None;
    }
    Some(json!({"decision": "deny", "reason": TOOL_REFUSAL}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MCP_SERVER: &str = "seeddesk_vm";

    fn call(name: &str) -> Value {
        json!({"toolCall": {"name": name, "args": {}}})
    }

    fn server_call(tool: &str) -> Value {
        json!({
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {"ServerName": MCP_SERVER, "ToolName": tool, "Arguments": {}}
            }
        })
    }

    fn assert_refused(payload: &Value, what: &str) {
        let refused = json!({"decision": "deny", "reason": TOOL_REFUSAL});
        assert_eq!(refusal(payload, MCP_SERVER), Some(refused), "{what}");
    }

    #[test]
    fn quarantine_allows_only_reading_searching_listing_and_seeddesk_tools() {
        for allowed in ALLOWED_TOOLS.into_iter().chain([
            "mcp_seeddesk_vm_mark_done",
            "mcp_seeddesk_vm_review_read_file",
            "mcp_seeddesk_vm_review_list_folder",
            "mcp_seeddesk_vm_review_search_text",
        ]) {
            assert!(allows(allowed, MCP_SERVER), "{allowed}");
            assert_eq!(refusal(&call(allowed), MCP_SERVER), None, "{allowed}");
        }
        for tool in BRIDGE_TOOLS {
            assert_eq!(refusal(&server_call(tool), MCP_SERVER), None, "{tool}");
        }
    }

    #[test]
    fn quarantine_refuses_every_other_tool_by_exact_name() {
        for refused in [
            "run_command",
            "write_to_file",
            "replace_file_content",
            "multi_replace_file_content",
            "sed_file",
            "notebook_edit",
            "manage_task",
            "send_message",
            "manage_subagents",
            "invoke_subagent",
            "define_subagent",
            "ask_permission",
            "list_permissions",
            "generate_image",
            "search_web",
            "read_url_content",
            "schedule",
            "ask_question",
            "update_steps",
            "mcp_other_server_tool",
            "mcp_seeddesk_vm_",
            "mcp_seeddesk_vm_ask_question",
            "mcp_seeddesk_vm_review_read_file_x",
            "call_mcp_tool",
            "VIEW_FILE",
            "some_future_tool",
        ] {
            assert!(!allows(refused, MCP_SERVER), "{refused}");
            assert_refused(&call(refused), refused);
        }
        assert_refused(
            &json!({
                "toolCall": {
                    "name": "call_mcp_tool",
                    "args": {"ServerName": "other", "ToolName": "mark_done"}
                }
            }),
            "call_mcp_tool targeting another server",
        );
        for tool in [
            "",
            "ask_question",
            "review_",
            "review_read_fileX",
            "REVIEW_READ_FILE",
        ] {
            assert_refused(&server_call(tool), tool);
        }
        assert_refused(
            &json!({
                "toolCall": {"name": "call_mcp_tool", "args": {"ServerName": MCP_SERVER}}
            }),
            "call_mcp_tool without ToolName",
        );
        assert_refused(
            &json!({
                "toolCall": {
                    "name": "call_mcp_tool",
                    "args": {"ToolName": "mark_done"}
                }
            }),
            "call_mcp_tool without ServerName",
        );
        assert_refused(&json!({"toolCall": {"args": {}}}), "no name");
        assert_refused(&json!({}), "empty payload");
    }

    #[test]
    fn the_end_of_a_turn_passes() {
        let stop = json!({"hookEventName": "Stop", "fullyIdle": true});
        assert_eq!(refusal(&stop, MCP_SERVER), None);
    }

    #[test]
    fn hooks_json_declares_the_guard_for_every_refused_tool_and_turn_end() {
        let document: Value =
            serde_json::from_slice(&hooks_json("\"/bin/guard\" --x").unwrap()).unwrap();
        let section = &document[HOOKS_SECTION];
        let entry = &section["PreToolUse"][0];
        assert_eq!(entry["matcher"], ".*");
        assert_eq!(entry["hooks"][0]["type"], "command");
        assert_eq!(entry["hooks"][0]["command"], "\"/bin/guard\" --x");
        assert_eq!(entry["hooks"][0]["timeout"], HOOK_TIMEOUT_SECONDS);
        assert_eq!(section["Stop"][0]["command"], "\"/bin/guard\" --x");
    }
}
