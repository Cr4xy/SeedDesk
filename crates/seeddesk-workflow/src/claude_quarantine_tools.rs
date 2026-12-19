//! The tools of a Quarantine Claude chat.
//!
//! A Quarantine reviewer reads untrusted content while holding the provider's
//! sign-in, so it gets only its read, search and file-listing tools over what
//! its sandbox shows, besides the one SeedDesk MCP server its launch declares.
//! The set is an allow list: `--tools` names the only built-in tools the CLI
//! offers, so a tool a newer CLI adds is absent until it is named here. A
//! CLI that does not know `--tools` refuses to start.
//!
//! The CLI reports the tools it offers in its `system` `init` message.
//! [`init_tools_refusal`] checks that list, so a CLI that accepted the flag
//! but offers more is stopped as soon as it says so. Claude's Quarantine
//! `PreToolUse` hook enforces the same [`is_allowed_tool`] list on every tool
//! call and fails closed on unreadable input.

use serde_json::Value;

pub const ALLOWED_BUILTIN_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];

#[must_use]
pub fn launch_arguments() -> [String; 2] {
    ["--tools".to_owned(), ALLOWED_BUILTIN_TOOLS.join(",")]
}

/// Whether `tool` is one a Quarantine chat whose launch declared the MCP
/// server `mcp_server` may use. The CLI names a server's tools
/// `mcp__<server>__<tool>`.
#[must_use]
pub fn is_allowed_tool(tool: &str, mcp_server: Option<&str>) -> bool {
    if ALLOWED_BUILTIN_TOOLS.contains(&tool) {
        return true;
    }
    mcp_server.is_some_and(|server| {
        tool.strip_prefix("mcp__")
            .and_then(|rest| rest.strip_prefix(server))
            .and_then(|rest| rest.strip_prefix("__"))
            .is_some_and(|name| !name.is_empty())
    })
}

/// Checks the `system` `init` tool list for a Quarantine chat's allowed tools and optional
/// `mcp_server`, returning a user-facing refusal if unlisted tools appear or the list is absent.
#[must_use]
pub fn init_tools_refusal(init: &Value, mcp_server: Option<&str>) -> Option<String> {
    let Some(tools) = init.get("tools").and_then(Value::as_array) else {
        return Some(
            "SeedDesk stopped this Quarantine chat: Claude did not say which tools it offers, \
             so SeedDesk could not confirm it can only read files."
                .to_owned(),
        );
    };
    let extra: Vec<&str> = tools
        .iter()
        .map(|tool| tool.as_str().unwrap_or("(unnamed tool)"))
        .filter(|tool| !is_allowed_tool(tool, mcp_server))
        .collect();
    if extra.is_empty() {
        return None;
    }
    Some(format!(
        "SeedDesk stopped this Quarantine chat: Claude offered tools a Quarantine chat may not \
         use ({}). A Quarantine chat may only read, search and list files.",
        extra.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn launch_arguments_name_only_the_reading_tools() {
        assert_eq!(launch_arguments(), ["--tools", "Read,Grep,Glob"]);
    }

    #[test]
    fn an_init_with_only_reading_tools_and_the_declared_server_passes() {
        let init = json!({
            "type": "system",
            "subtype": "init",
            "tools": ["Glob", "Grep", "Read", "mcp__seeddesk_vm__report_findings"],
        });
        assert_eq!(init_tools_refusal(&init, Some("seeddesk_vm")), None);
    }

    #[test]
    fn any_other_tool_is_refused() {
        // What claude 2.1.333 still offered under the former deny list.
        for tool in [
            "Task",
            "CronCreate",
            "RemoteTrigger",
            "PushNotification",
            "Workflow",
            "SendMessage",
            "Bash",
            "mcp__other__tool",
            "mcp__seeddesk_vm__",
            "mcp__seeddesk_vmx__tool",
        ] {
            let init = json!({"tools": ["Read", tool]});
            let refusal = init_tools_refusal(&init, Some("seeddesk_vm"))
                .unwrap_or_else(|| panic!("{tool} must be refused"));
            assert!(refusal.contains(tool), "{refusal}");
        }
    }

    #[test]
    fn server_tools_are_refused_when_no_server_was_declared() {
        let init = json!({"tools": ["Read", "mcp__seeddesk_vm__report_findings"]});
        assert!(init_tools_refusal(&init, None).is_some());
    }

    #[test]
    fn an_init_without_a_tool_list_is_refused() {
        assert!(init_tools_refusal(&json!({"subtype": "init"}), None).is_some());
        assert!(init_tools_refusal(&json!({"tools": [7]}), None).is_some());
    }
}
