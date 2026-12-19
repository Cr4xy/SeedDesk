//! Discovery must state the byte budgets that parsing and durable storage enforce.

use super::*;
use crate::{ChildReport, ChildRepositoryCommit};

const FIELD_LIMITS: [(&str, usize); 3] = [
    ("summary", MAX_CHILD_REPORT_SUMMARY_BYTES),
    ("verified", MAX_CHILD_REPORT_NOTE_BYTES),
    ("open_risks", MAX_CHILD_REPORT_NOTE_BYTES),
];

fn report_field_mut<'a>(report: &'a mut ChildReport, field: &str) -> &'a mut String {
    match field {
        "summary" => &mut report.summary,
        "verified" => &mut report.verified,
        "open_risks" => &mut report.open_risks,
        _ => unreachable!(),
    }
}

fn parse_report(args: &Value) -> Result<Option<CoordinatorToolCall>> {
    parse_tool_call(REPORT_TOOL, args)
}

fn report() -> ChildReport {
    ChildReport {
        evidence_manifest: None,
        mode: crate::ChildReportMode::Implementation,
        interim: false,
        reviewed_revision: None,
        commit: Some("a".repeat(40)),
        repositories: Vec::new(),
        summary: "Done.".to_owned(),
        verified: String::new(),
        open_risks: String::new(),
        accepted: false,
        reported_unix_ms: u64::MAX,
    }
}

fn arguments(report: &ChildReport) -> Value {
    json!({
        "commit": report.commit,
        "repositories": report.repositories,
        "summary": report.summary,
        "verified": report.verified,
        "open_risks": report.open_risks,
    })
}

#[test]
fn diagnostic_evidence_custody_is_discoverable_and_declarations_are_bounded() {
    let schema = report_schema();
    assert_eq!(
        schema["properties"]["diagnostics"]["maxItems"],
        crate::MAX_HANDOFF_DIAGNOSTICS
    );
    assert!(REPORT_DESCRIPTION.contains("evidence_manifest"));
    let mut input = arguments(&report());
    input["diagnostics"] =
        json!([{"attempt": "a".repeat(32), "measurements": [".artifacts/measurement.json"]}]);
    assert!(parse_report(&input).is_ok());
    for diagnostics in [
        json!([{"attempt": "bad"}]),
        json!([{"attempt": "a".repeat(32), "measurements": ["../outside.json"]}]),
        json!([{"attempt": "a".repeat(32)}, {"attempt": "a".repeat(32)}]),
        json!([{"attempt": "a".repeat(32), "unknown": true}]),
    ] {
        input["diagnostics"] = diagnostics;
        assert!(parse_report(&input).is_err(), "{input}");
    }
}

#[test]
fn interim_reports_are_explicit_boolean_checkpoints_and_older_reports_remain_final() {
    let legacy = report();
    let saved = serde_json::to_value(&legacy).unwrap();
    assert!(saved.get("interim").is_none());
    assert!(
        !serde_json::from_value::<ChildReport>(saved)
            .unwrap()
            .interim
    );
    let args = arguments(&legacy);
    for value in [None, Some(json!(false)), Some(json!(true))] {
        let mut args = args.clone();
        if let Some(value) = &value {
            args["interim"] = value.clone();
        }
        let parsed = parse_report(&args).unwrap().unwrap();
        let CoordinatorToolCall::Report { interim, .. } = parsed else {
            panic!("report call");
        };
        assert_eq!(interim, value == Some(json!(true)));
    }
    for value in [json!(null), json!("true"), json!(1)] {
        let mut args = args.clone();
        args["interim"] = value;
        assert!(parse_report(&args).is_err());
    }
    let checkpoint = ChildReport {
        interim: true,
        ..legacy
    };
    checkpoint.validate().unwrap();
    assert_eq!(
        serde_json::from_slice::<ChildReport>(&serde_json::to_vec(&checkpoint).unwrap()).unwrap(),
        checkpoint
    );
    assert!(report_schema()["properties"]["interim"]["description"]
        .as_str()
        .unwrap()
        .contains("automatically archive"));
}

#[test]
fn discovery_preserves_report_argument_byte_limits() {
    for coordinator in [false, true] {
        let input =
            crate::encode_content_json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
                .unwrap();
        let mut output = Vec::new();
        crate::vm_bridge::serve_mcp_bridge_for(
            ToolRoles {
                quarantine: None,
                coordinator,
                child: true,
                maintainer: false,
            },
            &mut std::io::Cursor::new(input),
            &mut output,
            crate::ChatAgent::chosen(crate::AgentModel::ALL[0]),
            &mut |_| panic!("discovery must not dispatch a tool"),
            &mut |_| panic!("discovery must not prepare a chat"),
        )
        .unwrap();
        let reply: Value = serde_json::from_slice(&output).unwrap();
        let tool = reply["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == REPORT_TOOL)
            .unwrap();
        assert_eq!(tool["inputSchema"], report_schema());
        for (field, limit) in FIELD_LIMITS {
            let property = &tool["inputSchema"]["properties"][field];
            assert_eq!(property["maxLength"], json!(limit));
            let description = property["description"].as_str().unwrap();
            assert!(description.contains(&format!("{limit} UTF-8 bytes")));
            assert!(description.contains("not characters"));
        }
        let summary = tool["inputSchema"]["properties"]["summary"]["description"]
            .as_str()
            .unwrap();
        assert!(summary.contains(&format!("{MAX_CHILD_REPORT_RECORD_BYTES} UTF-8 bytes")));
        for detail in [
            "JSON escaping",
            "repository commits",
            "host metadata",
            "message_chat",
        ] {
            assert!(summary.contains(detail), "{detail}: {summary}");
        }
    }
}

#[test]
fn advertised_field_limits_match_utf8_validation() {
    for (field, limit) in FIELD_LIMITS {
        for character in ["a", "é", "界", "🌱"] {
            let mut report = report();
            let text = format!(
                "{}{}",
                character.repeat(limit / character.len()),
                "a".repeat(limit % character.len())
            );
            let value = report_field_mut(&mut report, field);
            *value = text;
            assert_eq!(value.len(), limit);
            parse_report(&arguments(&report)).unwrap();
            report.validate().unwrap();

            report_field_mut(&mut report, field).push('a');
            assert!(parse_report(&arguments(&report)).is_err());
            assert!(report.validate().is_err(), "{field}, {character}");
        }
    }
}

#[test]
fn saved_report_budget_includes_repository_commits_and_metadata() {
    let mut report = report();
    report.repositories.push(ChildRepositoryCommit {
        repository: "our-apps".to_owned(),
        commit: "b".repeat(40),
    });
    report.summary = "é".repeat(MAX_CHILD_REPORT_SUMMARY_BYTES / 2);
    report.verified = "a".repeat(MAX_CHILD_REPORT_NOTE_BYTES);
    let remaining = MAX_CHILD_REPORT_RECORD_BYTES - serde_json::to_vec(&report).unwrap().len();
    assert!(remaining < MAX_CHILD_REPORT_NOTE_BYTES);
    report.open_risks = "a".repeat(remaining);
    assert_eq!(
        serde_json::to_vec(&report).unwrap().len(),
        MAX_CHILD_REPORT_RECORD_BYTES
    );
    parse_report(&arguments(&report)).unwrap();
    report.validate().unwrap();

    report.open_risks.push('a');
    parse_report(&arguments(&report)).unwrap();
    let error = report.validate().unwrap_err().to_string();
    assert!(error.contains(&format!("{MAX_CHILD_REPORT_RECORD_BYTES} UTF-8 bytes")));
}

#[test]
fn json_escaping_can_exhaust_the_saved_report_budget() {
    for escaped in ["\n", "\"", "\\"] {
        let mut report = report();
        report.summary = format!("x{}x", escaped.repeat(MAX_CHILD_REPORT_SUMMARY_BYTES - 2));
        assert_eq!(report.summary.len(), MAX_CHILD_REPORT_SUMMARY_BYTES);
        let call = parse_report(&arguments(&report)).unwrap().unwrap();
        let CoordinatorToolCall::Report { summary, .. } = call else {
            unreachable!();
        };
        assert_eq!(summary, report.summary);
        assert!(serde_json::to_vec(&report).unwrap().len() > MAX_CHILD_REPORT_RECORD_BYTES);
        assert!(report.validate().is_err());
    }
}

#[test]
fn findings_only_is_explicit_and_cannot_offer_a_commit_or_acceptance() {
    let args = json!({"mode": "findings_only", "summary": "Reviewed ownership.",
        "verified": "Static review only.", "open_risks": "No runtime evidence."});
    let parsed = parse_report(&args).unwrap().unwrap();
    assert!(matches!(
        parsed,
        CoordinatorToolCall::Report {
            mode: crate::ChildReportMode::FindingsOnly,
            commit: None,
            reviewed_revision: None,
            ..
        }
    ));
    for extra in [
        json!({"interim": true}),
        json!({"commit": "a".repeat(40)}),
        json!({"repositories": [{"repository": "our-apps", "commit": "a".repeat(40)}]}),
        json!({"reviewed_revision": "HEAD"}),
        json!({"mode": "unknown"}),
        json!({"summary": " "}),
        json!({"verified": "é".repeat(MAX_CHILD_REPORT_NOTE_BYTES)}),
    ] {
        let mut invalid = args.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(parse_report(&invalid).is_err(), "{invalid}");
    }
    assert!(parse_report(&json!({"summary":"Missing implementation commit"})).is_err());
    let mut saved = report();
    // Legacy implementation reports remain readable and retain their old wire shape.
    let legacy = serde_json::to_value(&saved).unwrap();
    assert!(legacy.get("mode").is_none());
    assert_eq!(
        serde_json::from_value::<ChildReport>(legacy).unwrap(),
        saved
    );
    saved.mode = crate::ChildReportMode::FindingsOnly;
    saved.commit = None;
    saved.reviewed_revision = Some("b".repeat(40));
    saved.validate().unwrap();
    assert!(serde_json::to_value(&saved)
        .unwrap()
        .get("commit")
        .is_none());
    saved.accepted = true;
    assert!(saved.validate().is_err());
}
