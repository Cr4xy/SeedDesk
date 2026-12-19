//! Supplemental checks against this installation's generated wire schema.
//! The runtime exchange also checks semantics and native storage.
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

fn load(root: &Path, name: &str) -> Result<Value> {
    let file = root.join(format!("{name}.json"));
    ensure!(
        file.metadata()
            .with_context(|| format!("missing {name} schema"))?
            .len()
            <= 16 * 1024 * 1024,
        "oversized schema for {name}"
    );
    serde_json::from_slice(&fs::read(file)?).with_context(|| format!("invalid {name} schema"))
}

fn properties(schema: &Value, name: &str, fields: &str) -> Result<()> {
    for field in fields.split_whitespace() {
        ensure!(
            schema["properties"].get(field).is_some(),
            "missing {name}.{field}"
        );
    }
    Ok(())
}

fn parameters<'a>(root: &'a Value, name: &str) -> Result<&'a Value> {
    let spec = root["oneOf"]
        .as_array()
        .and_then(|methods| {
            methods.iter().find(|m| {
                m["properties"]["method"]["enum"]
                    .as_array()
                    .is_some_and(|values| values.iter().any(|v| v == name))
            })
        })
        .with_context(|| format!("missing method {name}"))?;
    let params = &spec["properties"]["params"];
    let params = match params["$ref"].as_str() {
        Some(reference) => reference
            .strip_prefix('#')
            .and_then(|path| root.pointer(path))
            .with_context(|| format!("invalid {name}.params reference"))?,
        None => params,
    };
    Ok(params)
}

fn method(root: &Value, name: &str, fields: &str) -> Result<()> {
    properties(parameters(root, name)?, name, fields)
}

// A new optional parameter is harmless. A required one that we do not
// send, or a different wire type for an identity, is actionable.
fn client_method(root: &Value, name: &str, fields: &str) -> Result<()> {
    let params = parameters(root, name)?;
    properties(params, name, fields)?;
    if let Some(required) = params["required"].as_array() {
        for key in required {
            let key = key.as_str().context("invalid required field name")?;
            ensure!(
                fields.split_whitespace().any(|field| field == key),
                "unsupported required field {name}.{key}"
            );
        }
    }
    for field in ["threadId", "expectedTurnId"] {
        if fields.split_whitespace().any(|key| key == field) {
            let ty = &params["properties"][field]["type"];
            ensure!(
                *ty == "string"
                    || ty
                        .as_array()
                        .is_some_and(|types| types.iter().any(|v| v == "string")),
                "incompatible {name}.{field} type"
            );
        }
    }
    Ok(())
}

pub(super) fn check(cli: &Path, root: &Path) -> Result<()> {
    let success = Command::new(cli)
        .env(
            "CODEX_HOME",
            root.parent().context("missing schema directory")?,
        )
        .args([
            "app-server",
            "generate-json-schema",
            "--experimental",
            "--out",
        ])
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success();
    ensure!(success, "app-server generate-json-schema failed");
    let requests = load(root, "ClientRequest")?;
    let common = "cwd model sandbox approvalPolicy config developerInstructions serviceTier";
    for (name, fields) in [
        ("initialize", "clientInfo capabilities"),
        ("thread/start", "historyMode daybreakEnabled"),
        ("thread/resume", "threadId excludeTurns"),
        (
            "thread/fork",
            concat!(
                "threadId excludeTurns modelProvider ",
                "runtimeWorkspaceRoots baseInstructions deferGoalContinuation"
            ),
        ),
        (
            "thread/list",
            "cursor archived modelProviders useStateDbOnly limit",
        ),
        (
            "thread/goal/set",
            "threadId objective status tokenBudget origin",
        ),
        ("thread/goal/get", "threadId"),
        ("thread/compact/start", "threadId"),
        (
            "turn/start",
            "threadId input effort model serviceTier cyberAccessProgram",
        ),
        ("turn/steer", "threadId expectedTurnId input"),
    ] {
        if matches!(name, "thread/start" | "thread/fork" | "thread/resume") {
            client_method(&requests, name, &format!("{fields} {common}"))?;
        } else {
            client_method(&requests, name, fields)?;
        }
    }
    let events = load(root, "ServerNotification")?;
    for (name, fields) in [
        ("turn/started", "threadId turn"),
        ("turn/completed", "threadId turn"),
        ("item/completed", "threadId turnId item"),
        ("item/agentMessage/delta", "threadId itemId delta"),
        ("thread/tokenUsage/updated", "threadId tokenUsage"),
        ("serverRequest/resolved", "threadId requestId"),
        ("thread/goal/updated", "threadId goal"),
    ] {
        method(&events, name, fields)?;
    }
    method(
        &load(root, "ServerRequest")?,
        "item/tool/requestUserInput",
        "threadId turnId itemId isBlocking questions",
    )?;
    for (name, fields) in [
        ("ToolRequestUserInputResponse", "answers"),
        ("v2/TurnStartResponse", "turn"),
        ("v2/ThreadListResponse", "data nextCursor"),
        ("v2/ThreadGoalGetResponse", "goal"),
        ("v2/ThreadGoalSetResponse", "goal"),
        ("v2/TurnSteerResponse", "turnId"),
    ] {
        properties(&load(root, name)?, name, fields)?;
    }
    for name in [
        "v2/ThreadStartResponse",
        "v2/ThreadResumeResponse",
        "v2/ThreadForkResponse",
    ] {
        let response = load(root, name)?;
        properties(
            &response,
            name,
            "thread model modelProvider reasoningEffort serviceTier",
        )?;
        properties(
            &response["definitions"]["Thread"],
            "Thread",
            "id path forkedFromId daybreakEnabled environments",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn codex_schema_follows_the_methods_reference_and_ignores_extra_fields() {
        let schema = json!({"oneOf":[{"properties":{"method":{"enum":["thread/fork"]},"params":{"$ref":"#/definitions/Fork"}}}],"definitions":{"Fork":{"properties":{"threadId":{"type":"string"},"extra":{"type":"boolean"}}},"Unrelated":{"properties":{"missing":{}}}}});
        client_method(&schema, "thread/fork", "threadId").unwrap();
        assert!(method(&schema, "thread/fork", "threadId missing")
            .unwrap_err()
            .to_string()
            .contains("thread/fork.missing"));
        assert!(method(&schema, "thread/start", "threadId").is_err());
        let mut changed = schema;
        changed["definitions"]["Fork"]["required"] = json!(["threadId", "extra"]);
        assert!(client_method(&changed, "thread/fork", "threadId").is_err());
        changed["definitions"]["Fork"]["properties"]["threadId"]["type"] = json!("integer");
        assert!(client_method(&changed, "thread/fork", "threadId extra").is_err());
    }
}
