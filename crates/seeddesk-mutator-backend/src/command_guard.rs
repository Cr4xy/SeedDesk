//! Claude `PreToolUse` and Gemini (`agy`) hook guard: blocks `/dev/zero` spin waits, unsupported
//! Gemini built-ins, and any tool call during a parked turn. Fails open on unreadable input in
//! ordinary chats so guard errors never stall a chat, but fails closed in Quarantine to allow only
//! reading, searching, listing, and SeedDesk tools.

use seeddesk_workflow::gemini_quarantine_guard;
use serde_json::Value;
use std::io::Read;

pub const COMMAND_GUARD_ARGUMENT: &str = "--seeddesk-mutator-command-guard";

/// Fallback CLI flag in case Claude CLI strips QUARANTINE_GUARD_ENV from the hook env.
pub const QUARANTINE_GUARD_ARGUMENT: &str = "--quarantine";

pub const GEMINI_HOOK_ARGUMENT: &str = "--seeddesk-mutator-gemini-hook";

pub const CLAUDE_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";

pub const GEMINI_DIR_ENV: &str = "ANTIGRAVITY_GEMINI_DIR";

/// File written inside a Claude or Gemini chat's isolated state directory when
/// Mutator accepts a park and waits for that turn to finish its closing reply.
/// Holds the active wait's exact 32-hex-character identity.
pub const PARK_ARM_FILE: &str = "mutator-park-arm";

pub const GEMINI_PARK_ARM_FILE: &str = PARK_ARM_FILE;

/// Written atomically by Gemini's `Stop` hook when a parked turn finishes (`fullyIdle == false`)
/// while background tasks keep `agy` in `session/prompt`; holds the matching wait ID from
/// `PARK_ARM_FILE`.
pub const GEMINI_PARK_YIELDED_FILE: &str = "mutator-park-yielded";

pub fn clear_parked_turn_files(state_root: &std::path::Path) {
    let _ = std::fs::remove_file(state_root.join(PARK_ARM_FILE));
    let _ = std::fs::remove_file(state_root.join(GEMINI_PARK_YIELDED_FILE));
}

pub fn clear_gemini_park_yield_files(gemini_root: &std::path::Path) {
    clear_parked_turn_files(gemini_root);
}

pub fn parked_turn_armed(state_root: Option<&std::path::Path>) -> bool {
    let Some(dir) = state_root else {
        return false;
    };
    std::fs::read_to_string(dir.join(PARK_ARM_FILE))
        .ok()
        .is_some_and(|armed| crate::validate_chat_identity(armed.trim()).is_ok())
}

/// Environment flag passed to a Gemini (`agy`) chat sandbox when Mutator owns
/// the chat's live plan (`mcp_seeddesk_vm_plan_update`) so built-in
/// `update_steps` is refused.
pub const GEMINI_DENY_UPDATE_STEPS_ENV: &str = "SEEDDESK_MUTATOR_GEMINI_DENY_UPDATE_STEPS";

/// Environment flag set inside a Quarantine chat sandbox so Claude and Gemini
/// `PreToolUse` hooks enforce the Quarantine tool allow lists.
pub(crate) const QUARANTINE_GUARD_ENV: &str = "SEEDDESK_MUTATOR_QUARANTINE";

/// Quarantine hooks use this pinned binary path so build-broker portal env vars stay unexposed.
pub(crate) const PINNED_MUTATOR_BIN_ENV: &str = "SEEDDESK_MUTATOR_PINNED_BIN";

const GEMINI_NATIVE_QUESTION_REFUSAL: &str = "SeedDesk Mutator manages question cards through \
mcp_seeddesk_vm_ask_question. Use mcp_seeddesk_vm_ask_question for routed or multi-decision cards, \
or ask a single blocking question directly in your final message.";

const GEMINI_UPDATE_STEPS_REFUSAL: &str = "This chat keeps its live plan in SeedDesk Mutator: \
use mcp_seeddesk_vm_plan_update instead of update_steps.";

const GEMINI_SWARM_REFUSAL: &str = "Swarm mode is not available inside SeedDesk Mutator; \
use Mutator's coordinator tools when this chat is a coordinator.";

/// What a refused Quarantine Claude tool call tells the model; the allowed
/// tools are listed once, in [`seeddesk_workflow::claude_quarantine_tools`].
pub(crate) const CLAUDE_QUARANTINE_TOOL_REFUSAL: &str = "SeedDesk refused this tool: a Quarantine \
review may only read, search and list files (Read, Grep, Glob) and use SeedDesk's own tools. Give \
your findings in your final reply; do not write files.";

pub(crate) const GEMINI_QUARANTINE_TOOL_REFUSAL: &str = gemini_quarantine_guard::TOOL_REFUSAL;

/// Claude Code hook exit code 2 denies the tool call and passes stderr to the model.
const REFUSE: i32 = 2;

/// The largest tool call this reads; a larger one passes unread in an ordinary
/// chat and is refused in a Quarantine chat.
const INPUT_LIMIT: u64 = 1 << 20;

pub const SPIN_WAIT_REFUSAL: &str = "SeedDesk refused this command: reading /dev/zero \
to wait keeps a whole CPU busy for as long as it waits. Wait for the event itself: \
`python3 scripts/wait_until.py --exists PATH | --changes PATH | --gone PATH | --pid PID --timeout SECONDS` \
blocks without using a CPU. A gate or another chat has its own wait in the Mutator's park \
tools, and a background command you started wakes you when it ends.";

/// What a refused `PreToolUse` call tells a Claude or Gemini agent after its
/// park has been accepted and before its turn is reaped.
pub const PARKED_TURN_TOOL_REFUSAL: &str = "SeedDesk refused this tool call: this turn has \
already parked. Call no other tool; write what the person should read as your answer and end your turn.";

/// The `PreToolUse` hook settings every Claude chat starts with (`--settings`).
/// Uses `"*"` so every tool call reaches the guard and can be refused once a
/// park has been accepted in the current turn.
pub fn claude_hook_settings() -> String {
    let command = format!(
        "\"${}\" {COMMAND_GUARD_ARGUMENT}",
        crate::workspace::BUILD_BROKER_CLIENT_ENV
    );
    serde_json::json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{"type": "command", "command": command}]
            }]
        }
    })
    .to_string()
}

/// Quarantine Claude `PreToolUse` settings: uses `PINNED_MUTATOR_BIN_ENV` instead of build-broker
/// vars, passes `QUARANTINE_GUARD_ARGUMENT` so CLI env omission cannot bypass it, and sets
/// `onFailure: "block"` to fail closed.
pub(crate) fn claude_quarantine_hook_settings() -> String {
    let command = format!(
        "\"${PINNED_MUTATOR_BIN_ENV}\" {COMMAND_GUARD_ARGUMENT} {QUARANTINE_GUARD_ARGUMENT}"
    );
    serde_json::json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{"type": "command", "command": command, "onFailure": "block"}]
            }]
        }
    })
    .to_string()
}

/// Writes Gemini `hooks.json`: `PreToolUse` uses `.*` so any tool can be refused after park
/// acceptance, and `Stop` signals Mutator when a parked turn replies while background tasks keep
/// `agy` `session/prompt` open (`fullyIdle == false`).
pub fn gemini_hooks_json() -> Result<Vec<u8>, serde_json::Error> {
    let command = format!(
        "\"${}\" {GEMINI_HOOK_ARGUMENT}",
        crate::workspace::BUILD_BROKER_CLIENT_ENV
    );
    serde_json::to_vec(&serde_json::json!({
        "seeddesk-mutator-guard": {
            "PreToolUse": [{
                "matcher": ".*",
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "timeout": 10
                }]
            }],
            "Stop": [{
                "type": "command",
                "command": command,
                "timeout": 10
            }]
        }
    }))
}

/// The `hooks.json` document written into a Quarantine Gemini (`agy`) chat's
/// isolated `config/` directory. Every tool call passes the guard, which allows
/// only reading, searching and listing tools and SeedDesk's own tools.
pub(crate) fn gemini_quarantine_hooks_json() -> Result<Vec<u8>, serde_json::Error> {
    let command = format!("\"${PINNED_MUTATOR_BIN_ENV}\" {GEMINI_HOOK_ARGUMENT}");
    gemini_quarantine_guard::hooks_json(&command)
}

pub fn run_gemini_hook(input: impl Read) -> Value {
    let deny_update_steps =
        std::env::var_os(GEMINI_DENY_UPDATE_STEPS_ENV).is_some_and(|value| value == "1");
    let quarantine = std::env::var_os(QUARANTINE_GUARD_ENV).is_some_and(|value| value == "1");
    let gemini_dir = std::env::var_os(GEMINI_DIR_ENV).map(std::path::PathBuf::from);
    run_gemini_hook_with_policy_and_dir_and_quarantine(
        input,
        deny_update_steps,
        gemini_dir.as_deref(),
        quarantine,
    )
}

#[cfg(test)]
fn run_gemini_hook_with_policy(input: impl Read, deny_update_steps: bool) -> Value {
    run_gemini_hook_with_policy_and_dir_and_quarantine(input, deny_update_steps, None, false)
}

pub fn run_gemini_hook_with_policy_and_dir(
    input: impl Read,
    deny_update_steps: bool,
    gemini_dir: Option<&std::path::Path>,
) -> Value {
    run_gemini_hook_with_policy_and_dir_and_quarantine(input, deny_update_steps, gemini_dir, false)
}

pub(crate) fn run_gemini_hook_with_policy_and_dir_and_quarantine(
    input: impl Read,
    deny_update_steps: bool,
    gemini_dir: Option<&std::path::Path>,
    quarantine: bool,
) -> Value {
    // An ordinary chat's guard fails open; a Quarantine chat's refuses what it
    // cannot read.
    let unreadable = || {
        if quarantine {
            serde_json::json!({"decision": "deny", "reason": GEMINI_QUARANTINE_TOOL_REFUSAL})
        } else {
            serde_json::json!({"decision": "allow"})
        }
    };
    let mut text = String::new();
    if input.take(INPUT_LIMIT).read_to_string(&mut text).is_err() {
        return unreadable();
    }
    let Ok(payload) = serde_json::from_str::<Value>(&text) else {
        return unreadable();
    };
    if payload.get("hookEventName").and_then(Value::as_str) == Some("Stop") {
        // When fullyIdle is false, background tasks keep agy acp's session/prompt open, so Mutator
        // needs the yield signal to reap early.
        if payload.get("fullyIdle").and_then(Value::as_bool) == Some(false) {
            if let Some(dir) = gemini_dir {
                if let Ok(armed) = std::fs::read_to_string(dir.join(GEMINI_PARK_ARM_FILE)) {
                    let wait_id = armed.trim();
                    if crate::validate_chat_identity(wait_id).is_ok() {
                        let _ = seeddesk_atomic_file::write(
                            dir.join(GEMINI_PARK_YIELDED_FILE),
                            wait_id.as_bytes(),
                        );
                    }
                }
            }
        }
        return serde_json::json!({"decision": "allow"});
    }
    if parked_turn_armed(gemini_dir) {
        return serde_json::json!({"decision": "deny", "reason": PARKED_TURN_TOOL_REFUSAL});
    }
    if quarantine {
        // The allowed tools decide alone; the ordinary chats' rules below
        // never apply to a Quarantine call.
        return gemini_quarantine_guard::refusal(&payload, crate::vm_bridge::VM_MCP_SERVER_NAME)
            .unwrap_or_else(|| serde_json::json!({"decision": "allow"}));
    }
    let tool_name = payload
        .pointer("/toolCall/name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let refusal = match tool_name {
        "run_command" => {
            let command = payload
                .pointer("/toolCall/args/CommandLine")
                .or_else(|| payload.pointer("/toolCall/args/command"))
                .and_then(Value::as_str);
            command.and_then(|cmd| spin_wait(cmd).then_some(SPIN_WAIT_REFUSAL))
        }
        // `GeminiClient` does not implement a native-question RPC handler;
        // every Gemini chat routes question cards through
        // `mcp_seeddesk_vm_ask_question`.
        "ask_question" => Some(GEMINI_NATIVE_QUESTION_REFUSAL),
        "update_steps" if deny_update_steps => Some(GEMINI_UPDATE_STEPS_REFUSAL),
        "swarm" => Some(GEMINI_SWARM_REFUSAL),
        _ => None,
    };
    match refusal {
        Some(reason) => serde_json::json!({"decision": "deny", "reason": reason}),
        None => serde_json::json!({"decision": "allow"}),
    }
}

/// Runs Claude's hook for `COMMAND_GUARD_ARGUMENT`; enforces Quarantine if either
/// `QUARANTINE_GUARD_ARGUMENT` or `QUARANTINE_GUARD_ENV` is present so a CLI dropping hook env vars
/// cannot fall back to fail-open.
pub fn try_run_arguments(
    arguments: &[String],
    input: impl Read,
) -> Option<(i32, Option<&'static str>)> {
    let quarantine_arg = if arguments == [COMMAND_GUARD_ARGUMENT] {
        false
    } else if arguments == [COMMAND_GUARD_ARGUMENT, QUARANTINE_GUARD_ARGUMENT] {
        true
    } else {
        return None;
    };
    Some(run_with_quarantine_arg(input, quarantine_arg))
}

pub fn run(input: impl Read) -> (i32, Option<&'static str>) {
    run_with_quarantine_arg(input, false)
}

fn run_with_quarantine_arg(input: impl Read, quarantine_arg: bool) -> (i32, Option<&'static str>) {
    let quarantine =
        quarantine_arg || std::env::var_os(QUARANTINE_GUARD_ENV).is_some_and(|value| value == "1");
    let claude_dir = std::env::var_os(CLAUDE_DIR_ENV).map(std::path::PathBuf::from);
    run_with_quarantine_and_dir(input, quarantine, claude_dir.as_deref())
}

pub fn run_with_quarantine(input: impl Read, quarantine: bool) -> (i32, Option<&'static str>) {
    run_with_quarantine_and_dir(input, quarantine, None)
}

pub fn run_with_quarantine_and_dir(
    input: impl Read,
    quarantine: bool,
    claude_dir: Option<&std::path::Path>,
) -> (i32, Option<&'static str>) {
    let mut text = String::new();
    let read_ok = input.take(INPUT_LIMIT).read_to_string(&mut text).is_ok();
    if parked_turn_armed(claude_dir) {
        return (REFUSE, Some(PARKED_TURN_TOOL_REFUSAL));
    }
    if quarantine {
        let allowed = read_ok
            && serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|call| {
                    call.get("tool_name")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .is_some_and(|name| {
                    seeddesk_workflow::claude_quarantine_tools::is_allowed_tool(
                        &name,
                        Some(crate::vm_bridge::VM_MCP_SERVER_NAME),
                    )
                });
        return if allowed {
            (0, None)
        } else {
            (REFUSE, Some(CLAUDE_QUARANTINE_TOOL_REFUSAL))
        };
    }
    if !read_ok {
        return (0, None);
    }
    let parsed = serde_json::from_str::<Value>(&text).ok();
    let tool_name = parsed
        .as_ref()
        .and_then(|call| call.get("tool_name"))
        .and_then(Value::as_str);
    let command = parsed.as_ref().and_then(|call| {
        // Inspect only Bash (or omitted tool_name); other tools like guest_exec also carry
        // tool_input.command.
        if tool_name.is_some_and(|name| name != "Bash") {
            return None;
        }
        call.pointer("/tool_input/command")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    match command {
        Some(command) if spin_wait(&command) => (REFUSE, Some(SPIN_WAIT_REFUSAL)),
        _ => (0, None),
    }
}

/// Whether one simple command in `command` is `read` taking its input from
/// `/dev/zero`, the spin a chat used as a pause.
pub fn spin_wait(command: &str) -> bool {
    command
        .split(['\n', ';', '&', '|', '(', ')', '{', '}'])
        .any(|simple| {
            let words: Vec<&str> = simple.split_whitespace().collect();
            let reads = words
                .iter()
                .any(|word| *word == "read" || word.ends_with("/read"));
            reads && reads_zero(simple)
        })
}

/// Whether `simple` redirects its standard input from `/dev/zero`, with or
/// without a space after `<` and with any descriptor number before it.
fn reads_zero(simple: &str) -> bool {
    simple.match_indices('<').any(|(at, _)| {
        let rest = simple[at + 1..].trim_start();
        let rest = rest.trim_start_matches(['"', '\'']);
        rest.starts_with("/dev/zero")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(command: &str) -> String {
        serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}}).to_string()
    }

    #[test]
    fn a_read_from_dev_zero_is_refused_with_the_helper_named() {
        for command in [
            "read -t 300 < /dev/zero",
            "read -r -t 60 _ </dev/zero || true",
            "cd /tmp && read -t 5 line 0< \"/dev/zero\"",
            "for i in 1 2 3; do read -t 10 < /dev/zero; ls; done",
            "( read -t 120 <'/dev/zero' )",
        ] {
            assert!(spin_wait(command), "{command}");
            assert_eq!(
                run(call(command).as_bytes()),
                (REFUSE, Some(SPIN_WAIT_REFUSAL)),
                "{command}"
            );
        }
        assert!(SPIN_WAIT_REFUSAL.contains("scripts/wait_until.py"));
    }

    #[test]
    fn ordinary_commands_and_unreadable_calls_pass() {
        for command in [
            "head -c 1024 /dev/zero | sha256sum",
            "read -r line < input.txt",
            "dd if=/dev/zero of=disk.img bs=1M count=1",
            "grep -n 'read' notes < /dev/null",
            "make check",
        ] {
            assert!(!spin_wait(command), "{command}");
            assert_eq!(run(call(command).as_bytes()), (0, None), "{command}");
        }
        assert_eq!(run("not json".as_bytes()), (0, None));
        assert_eq!(run(r#"{"tool_input": {}}"#.as_bytes()), (0, None));
    }

    #[test]
    fn the_hook_runs_this_program_from_the_chat_s_environment() {
        let settings: Value = serde_json::from_str(&claude_hook_settings()).unwrap();
        let hook = &settings["hooks"]["PreToolUse"][0];
        assert_eq!(hook["matcher"], "*");
        assert_eq!(
            hook["hooks"][0]["command"],
            format!("\"$SEEDDESK_MUTATOR_BUILD_CLIENT\" {COMMAND_GUARD_ARGUMENT}")
        );
    }

    #[test]
    fn gemini_hook_enforces_command_guard_and_mutator_tool_policies() {
        let hooks: Value = serde_json::from_slice(&gemini_hooks_json().unwrap()).unwrap();
        let entry = &hooks["seeddesk-mutator-guard"]["PreToolUse"][0];
        assert_eq!(entry["matcher"], ".*");
        assert_eq!(
            entry["hooks"][0]["command"],
            format!("\"$SEEDDESK_MUTATOR_BUILD_CLIENT\" {GEMINI_HOOK_ARGUMENT}")
        );
        let stop_entry = &hooks["seeddesk-mutator-guard"]["Stop"][0];
        assert_eq!(
            stop_entry["command"],
            format!("\"$SEEDDESK_MUTATOR_BUILD_CLIENT\" {GEMINI_HOOK_ARGUMENT}")
        );

        let spin = serde_json::json!({
            "toolCall": {"name": "run_command", "args": {"CommandLine": "read -t 30 < /dev/zero"}}
        })
        .to_string();
        let denied = run_gemini_hook_with_policy(spin.as_bytes(), false);
        assert_eq!(denied["decision"], "deny");
        assert!(denied["reason"]
            .as_str()
            .unwrap()
            .contains("scripts/wait_until.py"));

        let ok_cmd = serde_json::json!({
            "toolCall": {"name": "run_command", "args": {"CommandLine": "make check"}}
        })
        .to_string();
        assert_eq!(
            run_gemini_hook_with_policy(ok_cmd.as_bytes(), true)["decision"],
            "allow"
        );

        // Built-in `ask_question` is unconditionally denied for Gemini; the
        // Mutator MCP question card tool stays allowed.
        let ask = serde_json::json!({"toolCall": {"name": "ask_question", "args": {}}}).to_string();
        assert_eq!(
            run_gemini_hook_with_policy(ask.as_bytes(), false)["decision"],
            "deny"
        );
        let mcp_ask = serde_json::json!({
            "toolCall": {"name": "mcp_seeddesk_vm_ask_question", "args": {}}
        })
        .to_string();
        assert_eq!(
            run_gemini_hook_with_policy(mcp_ask.as_bytes(), true)["decision"],
            "allow"
        );

        let steps =
            serde_json::json!({"toolCall": {"name": "update_steps", "args": {}}}).to_string();
        assert_eq!(
            run_gemini_hook_with_policy(steps.as_bytes(), true)["decision"],
            "deny"
        );
        assert_eq!(
            run_gemini_hook_with_policy(steps.as_bytes(), false)["decision"],
            "allow"
        );

        let swarm = serde_json::json!({"toolCall": {"name": "swarm", "args": {}}}).to_string();
        assert_eq!(
            run_gemini_hook_with_policy(swarm.as_bytes(), false)["decision"],
            "deny"
        );

        assert_eq!(
            run_gemini_hook_with_policy("not json".as_bytes(), true)["decision"],
            "allow"
        );
    }

    #[test]
    fn gemini_stop_hook_records_armed_parked_yield_only_when_not_fully_idle() {
        let dir = tempfile::tempdir().unwrap();
        let wait_id = "0123456789abcdef0123456789abcdef";
        let stop_busy = serde_json::json!({
            "hookEventName": "Stop",
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": false,
            "continuationActive": false
        })
        .to_string();
        let stop_idle = serde_json::json!({
            "hookEventName": "Stop",
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "continuationActive": false
        })
        .to_string();

        assert_eq!(
            run_gemini_hook_with_policy_and_dir(stop_busy.as_bytes(), false, Some(dir.path()))
                ["decision"],
            "allow"
        );
        assert!(!dir.path().join(GEMINI_PARK_YIELDED_FILE).exists());

        seeddesk_atomic_file::write(dir.path().join(GEMINI_PARK_ARM_FILE), b"not-a-wait-id")
            .unwrap();
        assert_eq!(
            run_gemini_hook_with_policy_and_dir(stop_busy.as_bytes(), false, Some(dir.path()))
                ["decision"],
            "allow"
        );
        assert!(!dir.path().join(GEMINI_PARK_YIELDED_FILE).exists());

        // Armed with a valid wait identity: `fullyIdle: true` leaves native
        // ACP completion untouched.
        seeddesk_atomic_file::write(dir.path().join(GEMINI_PARK_ARM_FILE), wait_id.as_bytes())
            .unwrap();
        assert_eq!(
            run_gemini_hook_with_policy_and_dir(stop_idle.as_bytes(), false, Some(dir.path()))
                ["decision"],
            "allow"
        );
        assert!(!dir.path().join(GEMINI_PARK_YIELDED_FILE).exists());

        assert_eq!(
            run_gemini_hook_with_policy_and_dir(stop_busy.as_bytes(), false, Some(dir.path()))
                ["decision"],
            "allow"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(GEMINI_PARK_YIELDED_FILE)).unwrap(),
            wait_id
        );

        clear_gemini_park_yield_files(dir.path());
        assert!(!dir.path().join(GEMINI_PARK_ARM_FILE).exists());
        assert!(!dir.path().join(GEMINI_PARK_YIELDED_FILE).exists());
    }

    #[test]
    fn quarantine_hooks_allow_only_reading_and_seeddesk_tools_and_fail_closed() {
        let claude_ordinary: Value = serde_json::from_str(&claude_hook_settings()).unwrap();
        assert!(
            claude_ordinary["hooks"]["PreToolUse"][0]["hooks"][0]
                .get("onFailure")
                .is_none(),
            "ordinary Claude hook must keep fail-open default"
        );
        let claude_q: Value = serde_json::from_str(&claude_quarantine_hook_settings()).unwrap();
        let claude_q_hook = &claude_q["hooks"]["PreToolUse"][0]["hooks"][0];
        assert_eq!(
            claude_q_hook["command"],
            format!(
                "\"${PINNED_MUTATOR_BIN_ENV}\" {COMMAND_GUARD_ARGUMENT} {QUARANTINE_GUARD_ARGUMENT}"
            )
        );
        assert_eq!(claude_q_hook["onFailure"], "block");

        // Passing `--quarantine` on the command line enforces Quarantine mode
        // even when `SEEDDESK_MUTATOR_QUARANTINE` is absent from the process
        // environment.
        assert!(
            std::env::var_os(QUARANTINE_GUARD_ENV).is_none(),
            "test process must not set {QUARANTINE_GUARD_ENV}"
        );
        let write_payload = serde_json::json!({"tool_name": "Write", "tool_input": {}}).to_string();
        let read_payload = serde_json::json!({"tool_name": "Read", "tool_input": {}}).to_string();
        assert_eq!(
            try_run_arguments(
                &[COMMAND_GUARD_ARGUMENT.to_owned()],
                write_payload.as_bytes()
            ),
            Some((0, None)),
            "ordinary command-guard invocation without Quarantine arg or env allows Write"
        );
        assert_eq!(
            try_run_arguments(
                &[
                    COMMAND_GUARD_ARGUMENT.to_owned(),
                    QUARANTINE_GUARD_ARGUMENT.to_owned(),
                ],
                write_payload.as_bytes(),
            ),
            Some((REFUSE, Some(CLAUDE_QUARANTINE_TOOL_REFUSAL))),
            "Quarantine command-guard argument must refuse Write even when env var is absent"
        );
        assert_eq!(
            try_run_arguments(
                &[
                    COMMAND_GUARD_ARGUMENT.to_owned(),
                    QUARANTINE_GUARD_ARGUMENT.to_owned(),
                ],
                read_payload.as_bytes(),
            ),
            Some((0, None)),
            "Quarantine command-guard argument must allow Read"
        );
        assert_eq!(
            try_run_arguments(
                &[COMMAND_GUARD_ARGUMENT.to_owned(), "--unexpected".to_owned()],
                read_payload.as_bytes(),
            ),
            None,
            "unknown extra arguments must not match the command guard"
        );

        let gemini_q: Value =
            serde_json::from_slice(&gemini_quarantine_hooks_json().unwrap()).unwrap();
        let entry = &gemini_q["seeddesk-mutator-guard"]["PreToolUse"][0];
        assert_eq!(
            entry["hooks"][0]["command"],
            format!("\"${PINNED_MUTATOR_BIN_ENV}\" {GEMINI_HOOK_ARGUMENT}")
        );
        for denied_tool in [
            "run_command",
            "command_status",
            "send_command_input",
            "read_terminal",
            "search_web",
            "google_web_search",
            "web_fetch",
            "read_url_content",
            "view_content_chunk",
            "browser_subagent",
            "write_file",
            "edit_file",
            "run_workflow",
            "schedule",
            "swarm",
            "ask_question",
            "invoke_subagent",
            "define_subagent",
            "update_steps",
            "write_to_file",
            "replace_file_content",
            "multi_replace_file_content",
        ] {
            let payload =
                serde_json::json!({"toolCall": {"name": denied_tool, "args": {}}}).to_string();
            let result = run_gemini_hook_with_policy_and_dir_and_quarantine(
                payload.as_bytes(),
                false,
                None,
                true,
            );
            assert_eq!(
                result["decision"], "deny",
                "Gemini quarantine must deny {denied_tool}"
            );
        }

        let mcp_server = crate::vm_bridge::VM_MCP_SERVER_NAME;
        for unknown in [
            "run_shell_command",
            "fetch_page",
            "open_url",
            "WebSearch",
            "VIEW_FILE",
            "some_future_tool",
            "mcp_seeddesk_vm_ask_question",
        ] {
            assert!(
                !gemini_quarantine_guard::allows(unknown, mcp_server),
                "{unknown}"
            );
            let payload =
                serde_json::json!({"toolCall": {"name": unknown, "args": {}}}).to_string();
            assert_eq!(
                run_gemini_hook_with_policy_and_dir_and_quarantine(
                    payload.as_bytes(),
                    false,
                    None,
                    true
                )["decision"],
                "deny",
                "Gemini quarantine must deny {unknown}"
            );
        }
        for kept in [
            "view_file",
            "list_dir",
            "grep_search",
            "find_by_name",
            "codebase_search",
            "mcp_seeddesk_vm_mark_done",
            "mcp_seeddesk_vm_review_read_file",
        ] {
            assert!(gemini_quarantine_guard::allows(kept, mcp_server), "{kept}");
            let payload = serde_json::json!({"toolCall": {"name": kept, "args": {}}}).to_string();
            assert_eq!(
                run_gemini_hook_with_policy_and_dir_and_quarantine(
                    payload.as_bytes(),
                    false,
                    None,
                    true
                )["decision"],
                "allow",
                "Gemini quarantine must keep {kept}"
            );
        }
        // A Quarantine guard refuses every call it cannot read.
        let padded = |padding: usize| {
            serde_json::json!({
                "toolCall": {"name": "view_file", "args": {"pad": "x".repeat(padding)}}
            })
            .to_string()
        };
        let oversized = padded(INPUT_LIMIT as usize + 1 - padded(0).len());
        assert_eq!(oversized.len() as u64, INPUT_LIMIT + 1);
        let nested = format!(
            "{{\"toolCall\":{{\"name\":\"view_file\",\"args\":{}{}}}}}",
            "[".repeat(200),
            "]".repeat(200)
        );
        for (what, unreadable) in [
            ("not JSON", b"not json".to_vec()),
            ("over the read limit", oversized.into_bytes()),
            ("nested 200 deep", nested.into_bytes()),
            (
                "lone surrogate",
                br#"{"toolCall":{"name":"view_file","args":{"AbsolutePath":"\ud800"}}}"#.to_vec(),
            ),
            ("not UTF-8", vec![0xff, 0xfe]),
            (
                "no tool name",
                serde_json::json!({"toolCall": {"args": {}}})
                    .to_string()
                    .into_bytes(),
            ),
        ] {
            let result = run_gemini_hook_with_policy_and_dir_and_quarantine(
                unreadable.as_slice(),
                false,
                None,
                true,
            );
            assert_eq!(result["decision"], "deny", "{what}");
            assert_eq!(result["reason"], GEMINI_QUARANTINE_TOOL_REFUSAL, "{what}");
        }

        let ordinary = serde_json::json!({
            "toolCall": {"name": "run_command", "args": {"CommandLine": "ls"}}
        })
        .to_string();
        assert_eq!(
            run_gemini_hook_with_policy_and_dir_and_quarantine(
                ordinary.as_bytes(),
                false,
                None,
                false
            )["decision"],
            "allow"
        );

        for command in [
            "cargo build",
            "RUSTFLAGS=-Dwarnings cargo test -p seeddesk-mutator",
            "/home/user/.cargo/bin/rustc main.rs",
            "env FOO=1 cargo check",
            "cd /tmp && rustup show",
            "sh -c 'cargo check'",
            "timeout 10 cargo test",
            "grep -n cargo README.md",
            "cat Cargo.toml",
            "ls -la ./bundle",
            "python3 -c 'print(123)'",
        ] {
            assert_eq!(
                run_with_quarantine(call(command).as_bytes(), true),
                (REFUSE, Some(CLAUDE_QUARANTINE_TOOL_REFUSAL)),
                "Claude quarantine must refuse Bash: {command}"
            );
            assert_eq!(
                run_with_quarantine(call(command).as_bytes(), false),
                (0, None),
                "Non-quarantine Claude must allow: {command}"
            );
            let gemini_cmd = serde_json::json!({
                "toolCall": {"name": "run_command", "args": {"CommandLine": command}}
            })
            .to_string();
            assert_eq!(
                run_gemini_hook_with_policy_and_dir_and_quarantine(
                    gemini_cmd.as_bytes(),
                    false,
                    None,
                    true,
                )["decision"],
                "deny",
                "Gemini quarantine must refuse: {command}"
            );
        }

        for allowed_tool in ["Read", "Grep", "Glob", "mcp__seeddesk_vm__mark_done"] {
            let payload =
                serde_json::json!({"tool_name": allowed_tool, "tool_input": {}}).to_string();
            assert_eq!(
                run_with_quarantine(payload.as_bytes(), true),
                (0, None),
                "Claude quarantine must allow: {allowed_tool}"
            );
        }
        for refused_tool in [
            "Write",
            "WebFetch",
            "Agent",
            "mcp__other__x",
            "mcp__seeddesk_vm__",
            "mcp__seeddesk_vmx__y",
        ] {
            let payload =
                serde_json::json!({"tool_name": refused_tool, "tool_input": {}}).to_string();
            assert_eq!(
                run_with_quarantine(payload.as_bytes(), true),
                (REFUSE, Some(CLAUDE_QUARANTINE_TOOL_REFUSAL)),
                "Claude quarantine must refuse: {refused_tool}"
            );
        }
        let claude_padded = |padding: usize| {
            serde_json::json!({"tool_name": "Read", "tool_input": {"pad": "x".repeat(padding)}})
                .to_string()
        };
        let claude_oversized = claude_padded(INPUT_LIMIT as usize + 1 - claude_padded(0).len());
        assert_eq!(claude_oversized.len() as u64, INPUT_LIMIT + 1);
        for (what, unreadable) in [
            ("empty object", b"{}".to_vec()),
            ("not json", b"not json".to_vec()),
            ("not UTF-8", vec![0xff, 0xfe]),
            ("over INPUT_LIMIT Read", claude_oversized.into_bytes()),
        ] {
            assert_eq!(
                run_with_quarantine(unreadable.as_slice(), true),
                (REFUSE, Some(CLAUDE_QUARANTINE_TOOL_REFUSAL)),
                "Claude quarantine must fail closed on {what}"
            );
        }
    }

    #[test]
    fn parked_turn_pre_tool_use_hooks_refuse_every_claude_and_gemini_tool() {
        let claude_settings: Value = serde_json::from_str(&claude_hook_settings()).unwrap();
        assert_eq!(claude_settings["hooks"]["PreToolUse"][0]["matcher"], "*");
        let claude_q: Value = serde_json::from_str(&claude_quarantine_hook_settings()).unwrap();
        assert_eq!(claude_q["hooks"]["PreToolUse"][0]["matcher"], "*");
        let gemini_hooks: Value = serde_json::from_slice(&gemini_hooks_json().unwrap()).unwrap();
        assert_eq!(
            gemini_hooks["seeddesk-mutator-guard"]["PreToolUse"][0]["matcher"],
            ".*"
        );

        let dir = tempfile::tempdir().unwrap();
        let wait_id = "0123456789abcdef0123456789abcdef";

        // Unarmed: non-Bash Claude tools (even ones carrying a `command` field
        // such as `guest_exec`) pass untouched.
        let guest_exec = serde_json::json!({
            "tool_name": "mcp__seeddesk_vm__guest_exec",
            "tool_input": {"command": "read -t 5 < /dev/zero && cargo check"}
        })
        .to_string();
        assert_eq!(
            run_with_quarantine_and_dir(guest_exec.as_bytes(), true, Some(dir.path())),
            (0, None)
        );

        seeddesk_atomic_file::write(dir.path().join(PARK_ARM_FILE), b"not-a-valid-wait").unwrap();
        assert!(!parked_turn_armed(Some(dir.path())));
        assert_eq!(
            run_with_quarantine_and_dir(call("make check").as_bytes(), false, Some(dir.path())),
            (0, None)
        );

        seeddesk_atomic_file::write(dir.path().join(PARK_ARM_FILE), wait_id.as_bytes()).unwrap();
        assert!(parked_turn_armed(Some(dir.path())));
        for claude_payload in [
            call("make check"),
            serde_json::json!({"tool_name": "Read", "tool_input": {"file_path": "a.rs"}})
                .to_string(),
            serde_json::json!({"tool_name": "Edit", "tool_input": {"file_path": "a.rs"}})
                .to_string(),
            serde_json::json!({"tool_name": "mcp__seeddesk_vm__inspect_gate", "tool_input": {}})
                .to_string(),
            guest_exec.clone(),
        ] {
            assert_eq!(
                run_with_quarantine_and_dir(claude_payload.as_bytes(), false, Some(dir.path())),
                (REFUSE, Some(PARKED_TURN_TOOL_REFUSAL)),
                "{claude_payload}"
            );
        }
        for gemini_tool in [
            "run_command",
            "read_file",
            "edit_file",
            "write_file",
            "view_file",
            "mcp_seeddesk_vm_inspect_gate",
            "mcp_seeddesk_vm_mark_done",
        ] {
            let payload =
                serde_json::json!({"toolCall": {"name": gemini_tool, "args": {}}}).to_string();
            for quarantine in [false, true] {
                let decision = run_gemini_hook_with_policy_and_dir_and_quarantine(
                    payload.as_bytes(),
                    false,
                    Some(dir.path()),
                    quarantine,
                );
                assert_eq!(decision["decision"], "deny", "{gemini_tool} q={quarantine}");
                assert_eq!(
                    decision["reason"], PARKED_TURN_TOOL_REFUSAL,
                    "{gemini_tool} q={quarantine}"
                );
            }
        }
        // `Stop` stays allowed so Gemini can end its parked turn cleanly.
        let stop = serde_json::json!({
            "hookEventName": "Stop",
            "fullyIdle": false
        })
        .to_string();
        assert_eq!(
            run_gemini_hook_with_policy_and_dir(stop.as_bytes(), false, Some(dir.path()))
                ["decision"],
            "allow"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(GEMINI_PARK_YIELDED_FILE)).unwrap(),
            wait_id
        );

        clear_parked_turn_files(dir.path());
        assert!(!parked_turn_armed(Some(dir.path())));
        assert_eq!(
            run_with_quarantine_and_dir(call("make check").as_bytes(), false, Some(dir.path())),
            (0, None)
        );
        let gemini_read =
            serde_json::json!({"toolCall": {"name": "read_file", "args": {}}}).to_string();
        assert_eq!(
            run_gemini_hook_with_policy_and_dir(gemini_read.as_bytes(), false, Some(dir.path()))
                ["decision"],
            "allow"
        );
    }
}
