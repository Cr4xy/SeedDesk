use crate::agents::{launch::AgentLaunch, model::AgentModel};
use crate::{message_with_send_time, vm_bridge};
use serde_json::{json, Value};

pub const CLAUDE_INITIALIZE_REQUEST_ID: &str = "seeddesk-mutator-initialize";

/// Passed explicitly on every launch so interactive CLI effortLevel writes in settings.json do not
/// leak into chats.
pub const CLAUDE_EFFORT: &str = "high";

/// Compacts at 85% (vs CLI default ~10k below limit) because compaction check ignores newly
/// attached instruction files on resume.
pub const CLAUDE_AUTOCOMPACT_PERCENT: &str = "85";

/// The variable Claude Code reads its concurrent subagent limit from. A chat
/// process is started with it only when its person chose a limit; without
/// it, Claude Code keeps its own default.
pub const CLAUDE_SUBAGENT_LIMIT_ENV: &str = "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS";

/// The environment every Claude chat process is started with, beside its
/// [`claude_arguments`]. Like the effort, it is set on every launch rather
/// than left to whatever the account's own environment or settings say.
pub fn claude_environment() -> [(&'static str, &'static str); 1] {
    [(
        "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE",
        CLAUDE_AUTOCOMPACT_PERCENT,
    )]
}

/// First Claude Code version where command hooks block on failure (onFailure: "block") and --tools
/// covers late built-ins.
pub(in crate::agents) const CLAUDE_QUARANTINE_MINIMUM_VERSION: [u32; 3] = [2, 1, 295];

/// Check the `claude_code_version` field of a Quarantine Claude `system` `init`
/// message against [`CLAUDE_QUARANTINE_MINIMUM_VERSION`]. Returns what to tell
/// the person when the CLI is too old or did not report a readable version.
pub(in crate::agents) fn quarantine_version_refusal(init: &Value) -> Option<String> {
    let [min_major, min_minor, min_patch] = CLAUDE_QUARANTINE_MINIMUM_VERSION;
    let parsed = init
        .get("claude_code_version")
        .and_then(Value::as_str)
        .and_then(crate::claude_release_numbers);
    match parsed {
        Some(release) if release >= CLAUDE_QUARANTINE_MINIMUM_VERSION => None,
        Some([major, minor, patch]) => Some(format!(
            "SeedDesk stopped this Quarantine chat: a Quarantine review needs Claude Code \
             {min_major}.{min_minor}.{min_patch} or newer, and this one is \
             {major}.{minor}.{patch}. Update it with claude update, then start the review again."
        )),
        None => Some(format!(
            "SeedDesk stopped this Quarantine chat: Claude did not say its version, so SeedDesk \
             could not confirm it is {min_major}.{min_minor}.{min_patch} or newer. Update it with \
             claude update, then start the review again."
        )),
    }
}

/// ANTHROPIC_BASE_URL keeps saved claude.ai OAuth active while routing traffic through SeedDesk's
/// Quarantine gateway.
pub(crate) fn claude_quarantine_environment() -> [(&'static str, &'static str); 6] {
    [
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("DISABLE_TELEMETRY", "1"),
        ("DISABLE_ERROR_REPORTING", "1"),
        ("DISABLE_AUTOUPDATER", "1"),
        (crate::command_guard::QUARANTINE_GUARD_ENV, "1"),
        ("ANTHROPIC_BASE_URL", "http://127.0.0.1:3128"),
    ]
}

/// Request-ID prefix (followed by a per-process serial) for host stop_task control requests so the
/// stream decoder distinguishes their answers from unsolicited responses.
pub const CLAUDE_STOP_TASK_REQUEST_PREFIX: &str = "seeddesk-mutator-stop-task-";
/// Must set uuid so the CLI echoes command_lifecycle events; unnamed frames emit no lifecycle ack.
pub fn claude_user_message(text: &str, sent_unix_ms: u64, command_uuid: &str) -> Value {
    json!({
        "type": "user",
        "uuid": command_uuid,
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": message_with_send_time(text, sent_unix_ms)}]
        }
    })
}

pub fn claude_command_uuid() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string()
}

/// Claude's own todo tools: what a chat that keeps its plan through the plan
/// tools is denied. `TaskOutput` and `TaskStop` belong to background work and
/// stay.
pub const CLAUDE_TODO_TOOLS: [&str; 5] = [
    "TodoWrite",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskUpdate",
];

/// The read-only file in a Claude chat's sandbox holding the instructions its
/// system prompt ends with. The command line names only this path.
pub const CLAUDE_INSTRUCTIONS_PATH: &str = "/run/seeddesk-mutator-instructions";

pub fn claude_arguments(
    session_id: &str,
    model: AgentModel,
    launch: AgentLaunch,
    bridge: &vm_bridge::McpBridgeDeclaration,
) -> Vec<String> {
    let roles = bridge.tool_roles();
    let quarantine = roles.quarantine.is_some();
    let session_flag = match launch {
        AgentLaunch::Start => "--session-id",
        AgentLaunch::Resume(_) => "--resume",
    };
    let mut arguments: Vec<String> = [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--strict-mcp-config",
        "--permission-mode",
        "bypassPermissions",
        session_flag,
        session_id,
        "--append-system-prompt-file",
        CLAUDE_INSTRUCTIONS_PATH,
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect();
    if quarantine {
        arguments.push("--setting-sources".to_owned());
        arguments.push("user".to_owned());
        arguments.push("--disable-slash-commands".to_owned());
        // Only the reading tools are offered, besides SeedDesk's MCP server;
        // a CLI that cannot restrict its tools this way refuses to start.
        arguments.extend(seeddesk_workflow::claude_quarantine_tools::launch_arguments());
    }
    let mut disallowed = Vec::new();
    if roles.keeps_a_plan() {
        // Disallows Claude's older and newer todo tools so coordinator chats don't maintain a
        // hidden second plan alongside SeedDesk's plan tools.
        // Joined into one token so --disallowedTools doesn't consume the following flag.
        disallowed.extend(CLAUDE_TODO_TOOLS);
    }
    if !disallowed.is_empty() {
        arguments.push("--disallowedTools".to_owned());
        arguments.push(disallowed.join(","));
    }
    // Ordinary chats check shell commands for spin waits; a Quarantine chat's
    // guard allows only its reading tools and SeedDesk's own MCP tools, and
    // fails closed on unreadable calls or hook errors.
    arguments.push("--settings".to_owned());
    arguments.push(if quarantine {
        crate::command_guard::claude_quarantine_hook_settings()
    } else {
        crate::command_guard::claude_hook_settings()
    });
    arguments.push("--model".to_owned());
    arguments.push(model.id().to_owned());
    arguments.push("--effort".to_owned());
    arguments.push(CLAUDE_EFFORT.to_owned());
    // With --strict-mcp-config above, restricts this process for its whole life to SeedDesk's
    // single MCP server (ignoring account configs).
    // Keeps Prepare-chat and VM tools registered permanently so VM grant/revocation needs no
    // restart or tool refresh (tools answer unavailable/revoked).
    arguments.push("--mcp-config".to_owned());
    arguments.push(bridge.claude_configuration());
    arguments
}
/// Forks terminal conversation source into this chat's --session-id while leaving source untouched.
/// Fails unless --session-id is present (only the initial process declares a new session).
pub fn fork_claude_start(arguments: &mut Vec<String>, source: &str) -> anyhow::Result<()> {
    let declared = arguments
        .iter()
        .position(|argument| argument == "--session-id")
        .ok_or_else(|| anyhow::anyhow!("only a chat's first process can fork a conversation"))?;
    arguments.splice(
        declared..declared,
        [
            "--resume".to_owned(),
            source.to_owned(),
            "--fork-session".to_owned(),
        ],
    );
    Ok(())
}

/// Opening handshake requesting optional prompt_suggestion predictions after user-initiated turns.
/// Nothing depends on arrival: the CLI skips non-user turns or predictions it could not produce.
pub fn claude_initialize_request() -> Value {
    json!({
        "type": "control_request",
        "request_id": CLAUDE_INITIALIZE_REQUEST_ID,
        "request": {"subtype": "initialize", "promptSuggestions": true}
    })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaudeCommandLifecycle<'a> {
    pub(in crate::agents) command: &'a str,
    pub(in crate::agents) state: &'a str,
}

/// Read a `command_lifecycle` message, or `None` for anything else — including
/// a malformed one, which names no frame and therefore acknowledges none.
pub fn claude_command_lifecycle(message: &Value) -> Option<ClaudeCommandLifecycle<'_>> {
    if message.get("type").and_then(Value::as_str) != Some("command_lifecycle") {
        return None;
    }
    Some(ClaudeCommandLifecycle {
        command: message.get("command_uuid").and_then(Value::as_str)?,
        state: message.get("state").and_then(Value::as_str)?,
    })
}
