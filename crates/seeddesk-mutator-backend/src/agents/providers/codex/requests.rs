use crate::agents::{
    model::AgentModel,
    transport::{response_error, response_has_non_null_error},
};
use crate::{message_with_send_time, CodexTokenTotals};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

pub const INITIALIZE_REQUEST_ID: u64 = 1;
pub const THREAD_START_REQUEST_ID: u64 = 2;
pub const THREAD_RESUME_REQUEST_ID: u64 = 3;
pub const THREAD_FORK_REQUEST_ID: u64 = 4;
pub const FORK_INDEX_REQUEST_ID: u64 = 5;
pub const FORK_GOAL_REQUEST_ID: u64 = 6;
pub const VERIFY_GOAL_REQUEST_ID: u64 = 7;
pub fn codex_initialize_request(experimental_api: bool) -> Value {
    let mut request = json!({
        "method": "initialize", "id": INITIALIZE_REQUEST_ID,
        "params": {"clientInfo": {"name": "seeddesk_mutator", "title": "SeedDesk Mutator", "version": env!("CARGO_PKG_VERSION")}}
    });
    if experimental_api {
        // Explicit rollout-path resume and the environment list reported on a
        // Quarantine thread are both gated by this capability in the installed
        // Codex protocol. Ordinary single-login sessions need no opt-in.
        request["params"]["capabilities"] = json!({"experimentalApi": true});
    }
    request
}

#[cfg(any(test, feature = "test-support"))]
pub fn thread_start_request(project_root: &Path, model: AgentModel, instructions: &str) -> Value {
    thread_start_request_with_sandbox(project_root, model, instructions, "danger-full-access")
}

pub fn thread_start_request_with_sandbox(
    project_root: &Path,
    model: AgentModel,
    instructions: &str,
    sandbox_mode: &str,
) -> Value {
    let mut request = json!({
        "method": "thread/start",
        "id": THREAD_START_REQUEST_ID,
        "params": {
            "cwd": project_root,
            "model": model.id(),
            // Bubblewrap is the actual Mutator authority. Ordinary chats use
            // `danger-full-access`; Quarantine chats pass `read-only` as defense in depth.
            "sandbox": sandbox_mode,
            "approvalPolicy": "never",
            "developerInstructions": instructions
        }
    });
    pin_reasoning_effort(&mut request, model);
    if model.codex_access_program().is_some() {
        request["params"]["daybreakEnabled"] = json!(true);
    }
    request
}

/// Declare the reasoning effort a model is pinned to, overriding whatever the
/// host's Codex configuration says. A model with no pinned effort leaves that
/// configuration in charge, as it always has.
fn pin_reasoning_effort(request: &mut Value, model: AgentModel) {
    if let Some(effort) = model.codex_reasoning_effort() {
        request["params"]["config"] = json!({"model_reasoning_effort": effort});
    }
}

/// Resume a recorded thread while redeclaring the exact same parameters as `thread_start_request`
/// so resuming cannot quietly alter workspace, model, sandbox, or approval.
pub fn thread_resume_request(
    project_root: &Path,
    thread_id: &str,
    model: AgentModel,
    instructions: &str,
) -> Value {
    thread_resume_request_with_sandbox(
        project_root,
        thread_id,
        model,
        instructions,
        "danger-full-access",
    )
}

pub(crate) fn thread_resume_request_with_sandbox(
    project_root: &Path,
    thread_id: &str,
    model: AgentModel,
    instructions: &str,
    sandbox_mode: &str,
) -> Value {
    let mut request = json!({
        "method": "thread/resume",
        "id": THREAD_RESUME_REQUEST_ID,
        "params": {
            "threadId": thread_id,
            // Mutator restores its own transcript. Returning Codex's entire
            // history here can exceed the bounded stream frame even when
            // every individual turn fits. This only omits reply history;
            // Codex still resumes the complete saved conversation.
            "excludeTurns": true,
            "cwd": project_root,
            "model": model.id(),
            "sandbox": sandbox_mode,
            "approvalPolicy": "never",
            "developerInstructions": instructions
        }
    });
    pin_reasoning_effort(&mut request, model);
    // Daybreak is a creation setting. Resumed and forked threads inherit
    // the choice. Access is selected separately on every turn.
    request
}

pub fn thread_fork_request(
    project_root: &Path,
    model: AgentModel,
    instructions: &str,
    fork: &crate::agents::codex_fork::Fork,
) -> Value {
    let mut request = thread_resume_request(project_root, &fork.thread, model, instructions);
    request["method"] = json!("thread/fork");
    request["id"] = json!(THREAD_FORK_REQUEST_ID);
    // A private profile contains exactly the staged lineage. Identify the
    // source by ID. The unstable path override would ignore that ID.
    apply_fork_settings(&mut request, fork);
    request["params"]["modelProvider"] = json!("openai");
    request["params"]["runtimeWorkspaceRoots"] = json!([project_root]);
    request["params"]["baseInstructions"] = json!("You are the coding agent for this Mutator chat. Follow its current developer instructions.");
    request["params"]["deferGoalContinuation"] = json!(true);
    request
}

pub(super) fn apply_fork_settings(request: &mut Value, fork: &crate::agents::codex_fork::Fork) {
    request["params"]["config"]["model_reasoning_effort"] = json!(fork.effort);
    request["params"]["serviceTier"] = json!(fork.service_tier);
}

pub(super) fn verify_settings(
    result: &Value,
    model: AgentModel,
    fork: &crate::agents::codex_fork::Fork,
) -> anyhow::Result<()> {
    let access = &result["thread"]["daybreakEnabled"];
    for (field, matches) in [
        ("model", result["model"] == model.id()),
        ("modelProvider", result["modelProvider"] == "openai"),
        ("reasoningEffort", result["reasoningEffort"] == fork.effort),
        (
            "serviceTier",
            result["serviceTier"] == json!(fork.service_tier),
        ),
        (
            "thread.daybreakEnabled",
            (access.is_null() || access.is_boolean())
                && access.as_bool().unwrap_or(false) == model.codex_access_program().is_some(),
        ),
        (
            "thread.forkedFromId",
            result["thread"]["forkedFromId"] == fork.thread,
        ),
    ] {
        anyhow::ensure!(matches,"Codex did not keep this fork's exact model or settings ({field}). Check for Codex and Mutator updates.");
    }
    Ok(())
}

pub(super) fn verify_goal(goal: &Value, expected: &Value) -> anyhow::Result<()> {
    for field in ["threadId", "objective", "status", "tokenBudget"] {
        anyhow::ensure!(
            goal[field] == expected[field],
            "Codex did not restore the fork's recorded goal {field}"
        );
    }
    anyhow::ensure!(
        goal["tokensUsed"] == 0,
        "Codex changed the restored goal's tokensUsed"
    );
    Ok(())
}

pub fn fork_index_request(cursor: Option<&str>, archived: bool) -> Value {
    json!({"id": FORK_INDEX_REQUEST_ID, "method": "thread/list", "params": {
        "modelProviders": [], "useStateDbOnly": false, "limit": 100, "cursor": cursor, "archived": archived
    }})
}

pub fn turn_start_request(
    request_id: u64,
    thread_id: &str,
    text: &str,
    sent_unix_ms: u64,
    model: AgentModel,
    fork: Option<&crate::agents::codex_fork::Fork>,
) -> Value {
    let mut request = json!({
        "method": "turn/start",
        "id": request_id,
        "params": {
            "threadId": thread_id,
            "input": [{"type": "text", "text": message_with_send_time(text, sent_unix_ms)}]
        }
    });
    if let Some(fork) = fork {
        request["params"]["effort"] = json!(fork.effort);
        request["params"]["serviceTier"] = json!(fork.service_tier);
    }
    let explicit_standard = fork.is_some_and(|fork| fork.explicit_standard);
    let program = model
        .codex_access_program()
        .or(explicit_standard.then_some("standard"));
    if let Some(program) = program {
        request["params"]["cyberAccessProgram"] = json!(program);
        request["params"]["model"] = json!(model.id());
    }
    request
}

/// Steer a running turn by explicit `turn_id`; if that turn ended first, the server refuses
/// rather than silently applying to the next turn, and the chat resends it as a new turn.
pub fn turn_steer_request(
    request_id: u64,
    thread_id: &str,
    turn_id: &str,
    text: &str,
    sent_unix_ms: u64,
) -> Value {
    json!({
        "method": "turn/steer",
        "id": request_id,
        "params": {
            "threadId": thread_id,
            "expectedTurnId": turn_id,
            "input": [{"type": "text", "text": message_with_send_time(text, sent_unix_ms)}]
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodexSteerAnswer {
    Accepted,
    /// It would not, because the named turn is no longer the one running. The
    /// message comes back so the chat can send it as the next turn.
    Refused {
        text: String,
        detail: String,
    },
}

/// Server-initiated requests collide with client IDs; only messages without a method are steer
/// answers.
pub fn codex_steer_answer(
    outstanding: &mut BTreeMap<u64, String>,
    message: &Value,
) -> Option<CodexSteerAnswer> {
    if message.get("method").is_some() {
        return None;
    }
    let id = message.get("id").and_then(Value::as_u64)?;
    let answer = if response_has_non_null_error(message) {
        let detail = response_error(message)
            .unwrap_or_else(|| "Codex returned a malformed error response".to_owned());
        let text = outstanding.remove(&id)?;
        CodexSteerAnswer::Refused { text, detail }
    } else if message.get("result").is_some_and(Value::is_object) {
        outstanding.remove(&id)?;
        CodexSteerAnswer::Accepted
    } else {
        // An identifier alone, a null result, or another malformed success
        // shape proves no provider consumption. Retain the exact outstanding
        // operation and its durable Unknown state.
        return None;
    };
    Some(answer)
}

/// Reads total only; reading last across resumes would double-count resumed conversations.
pub fn codex_token_totals(message: &Value) -> Option<CodexTokenTotals> {
    let total = message.pointer("/params/tokenUsage/total")?;
    let count = |name: &str| total.get(name).and_then(Value::as_u64);
    Some(CodexTokenTotals {
        input: count("inputTokens")?,
        cached_input: count("cachedInputTokens")?,
        output: count("outputTokens")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_unlimited_goal_allows_an_omitted_optional_budget_only() {
        let mut expected = json!({"threadId":"source","objective":"continue","status":"active","tokenBudget":null});
        let actual =
            json!({"threadId":"source","objective":"continue","status":"active","tokensUsed":0});
        verify_goal(&actual, &expected).unwrap();
        expected["tokenBudget"] = json!(10);
        assert!(verify_goal(&actual, &expected).is_err());
    }

    #[test]
    fn codex_daybreak_is_set_at_creation_and_selected_on_every_turn() {
        let daybreak = AgentModel::ALL
            .into_iter()
            .find(|model| model.codex_access_program().is_some())
            .expect("catalog declares a Daybreak Blue Codex model");
        let ordinary = AgentModel::first_offered(crate::Backend::Codex);
        let root = Path::new("/tmp/project");
        let fork = crate::agents::codex_fork::Fork {
            thread: "01931ab7-7a90-7ee0-8000-000000000001".to_owned(),
            path: std::path::PathBuf::from("sessions/rollout.jsonl"),
            effort: "high".to_owned(),
            service_tier: None,
            explicit_standard: false,
        };

        assert_eq!(
            thread_start_request(root, daybreak, "inst")["params"]["daybreakEnabled"],
            json!(true)
        );
        for request in [
            thread_resume_request(root, &fork.thread, daybreak, "inst"),
            thread_fork_request(root, daybreak, "inst", &fork),
        ] {
            assert!(request["params"].get("daybreakEnabled").is_none());
            assert_eq!(request["params"]["threadId"], fork.thread);
        }
        let turn = turn_start_request(7, "child", "Continue", 42, daybreak, Some(&fork));
        assert_eq!(turn["params"]["cyberAccessProgram"], "daybreakBlue");
        assert_eq!(turn["params"]["model"], daybreak.id());
        assert!(
            thread_resume_request(root, &fork.thread, ordinary, "inst")["params"]
                .get("daybreakEnabled")
                .is_none()
        );
        assert!(thread_fork_request(root, ordinary, "inst", &fork)["params"]
            .get("daybreakEnabled")
            .is_none());
    }
}
