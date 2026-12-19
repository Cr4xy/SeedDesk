use super::codex_fork::*;
use super::model::{AgentModel, Backend};
use serde_json::{json, Value};
use std::fs;
use tempfile::TempDir;

pub use super::codex_fork::test_fixtures::*;

const TEST_CHAT: &str = "0123456789abcdef0123456789abcdef";

fn first_codex() -> AgentModel {
    AgentModel::first_offered(Backend::Codex)
}

fn snapshot_for(home: &std::path::Path, thread: &str, bytes: Vec<u8>) -> anyhow::Result<Snapshot> {
    snapshot(home, thread, &home.join(path(thread)), bytes)
}

#[track_caller]
fn stage_into_temp(model: AgentModel, snap: &Snapshot) -> (TempDir, std::path::PathBuf) {
    let private = TempDir::new().unwrap();
    stage(private.path(), TEST_CHAT, model, snap).unwrap();
    let root = private
        .path()
        .join(format!("seeddesk/mutator-provider-state/{TEST_CHAT}"))
        .join(model.context_key());
    (private, root)
}

#[test]
fn codex_fork_of_fork_copies_only_bounded_ancestry_without_changing_the_source() {
    let home = TempDir::new().unwrap();
    let leaf = lineage(home.path());
    let before: Vec<_> = [ROOT, CHILD, LEAF, OTHER]
        .map(|id| fs::read(home.path().join(path(id))).unwrap())
        .into();
    let selected = first_codex();
    let (path_found, selected_model, prefix) = discover(home.path(), LEAF).unwrap();
    assert_eq!(
        (path_found, selected_model),
        (home.path().join(path(LEAF)), selected)
    );
    prefix.verify(&leaf).unwrap();
    let snapshot = snapshot_for(home.path(), LEAF, leaf).unwrap();
    prefix.verify_snapshot(&snapshot).unwrap();
    assert_eq!(snapshot.files.len(), 3);
    let bytes = snapshot
        .files
        .iter()
        .flat_map(|(_, bytes)| bytes.clone())
        .collect::<Vec<_>>();
    let text = String::from_utf8(bytes).unwrap();
    for inherited in ["ROOT_INHERITED", "CHILD_INHERITED", "LEAF_INHERITED"] {
        assert!(text.contains(inherited));
    }
    for later in ["LATER_ROOT", "LATER_CHILD", "UNRELATED"] {
        assert!(!text.contains(later));
    }
    assert_eq!(snapshot.fork.effort, "high");
    assert_eq!(snapshot.fork.service_tier.as_deref(), Some("priority"));
    for (id, bytes) in [ROOT, CHILD, LEAF, OTHER].into_iter().zip(before) {
        assert_eq!(fs::read(home.path().join(path(id))).unwrap(), bytes);
    }
    let (_private, root) = stage_into_temp(selected, &snapshot);
    assert_eq!(staged(&root).unwrap().unwrap(), snapshot.fork);
    assert_eq!(index(&root).unwrap().len(), 3);
    assert!(!root.join("state_5.sqlite").exists());
    assert!(recover_created(&root, &snapshot.fork).unwrap().is_none());
}

#[test]
fn codex_fork_rejects_missing_ambiguous_cyclic_and_inconsistent_lineage() {
    let home = TempDir::new().unwrap();
    let leaf = lineage(home.path());
    fs::remove_file(home.path().join(path(ROOT))).unwrap();
    assert!(snapshot_for(home.path(), LEAF, leaf).is_err());
    let leaf = lineage(home.path());
    let duplicate = home
        .path()
        .join(format!("archived_sessions/rollout-{ROOT}.jsonl"));
    fs::create_dir_all(duplicate.parent().unwrap()).unwrap();
    fs::copy(home.path().join(path(ROOT)), &duplicate).unwrap();
    assert!(index(home.path()).is_err());
    fs::remove_file(duplicate).unwrap();
    for field in [
        "end_byte_offset",
        "end_ordinal_exclusive",
        "startByteOffset",
        "parent_id",
    ] {
        let text = String::from_utf8(leaf.clone()).unwrap();
        let mut lines = text.lines();
        let mut meta: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        meta["payload"]["history_base"][field] = json!(1);
        let malformed = format!("{meta}\n{}\n", lines.collect::<Vec<_>>().join("\n")).into_bytes();
        assert!(snapshot_for(home.path(), LEAF, malformed).is_err());
    }
    let cyclic = history(ROOT, Some((ROOT, b"ignored", 3)), "CYCLE");
    put(home.path(), ROOT, &cyclic);
    assert!(snapshot_for(home.path(), LEAF, leaf).is_err());
}

#[test]
fn codex_fork_resolves_access_and_effort_from_the_registry_without_substitution() {
    for selected in AgentModel::ALL
        .into_iter()
        .filter(|model| model.backend() == Some(Backend::Codex))
    {
        let effort = selected.codex_reasoning_effort().unwrap_or("high");
        let bytes = record(0, "turn_context", context(selected, effort));
        assert_eq!(model(&bytes).unwrap().0, selected);
        if selected.codex_reasoning_effort().is_some() {
            assert!(model(&record(0, "turn_context", context(selected, "low"))).is_err());
        }
    }
    assert!(model(&record(
        0,
        "turn_context",
        json!({"model":"unknown","effort":"high"})
    ))
    .is_err());
    assert!(model(&record(
        0,
        "turn_context",
        json!({"model": first_codex().id()})
    ))
    .is_err());
}

#[test]
fn codex_fork_legacy_history_is_self_contained_and_partial_records_are_not_imported() {
    let home = TempDir::new().unwrap();
    let bytes = [
        format!("{}\n", json!({"type":"session_meta","payload":{"id":ROOT}})).into_bytes(),
        record(1, "turn_context", context(first_codex(), "high")),
        record(
            2,
            "compacted",
            json!({"message":"A native compaction", "replacement_history":[]}),
        ),
        record(3, "world_state", json!({})),
    ]
    .concat();
    put(
        home.path(),
        ROOT,
        &[bytes.clone(), b"{partial".to_vec()].concat(),
    );
    assert!(discover(home.path(), ROOT).is_ok());
    assert_eq!(
        snapshot_for(home.path(), ROOT, bytes.clone())
            .unwrap()
            .files[0]
            .1,
        bytes
    );
    let unsupported = [bytes, record(4, "future_history_pointer", json!({}))].concat();
    put(home.path(), ROOT, &unsupported);
    assert!(discover(home.path(), ROOT).is_err());
}

#[test]
fn codex_fork_refuses_symlinks_and_recovers_one_committed_child() {
    let home = TempDir::new().unwrap();
    let bytes = history(ROOT, None, "ROOT");
    put(home.path(), ROOT, &bytes);
    let snapshot = snapshot_for(home.path(), ROOT, bytes).unwrap();
    let child = record(3, "session_meta", json!({"id":CHILD,"forked_from_id":ROOT}));
    put(home.path(), CHILD, &child);
    assert_eq!(
        recover_created(home.path(), &snapshot.fork).unwrap(),
        Some((CHILD.into(), home.path().join(path(CHILD))))
    );
    put(
        home.path(),
        OTHER,
        &record(3, "session_meta", json!({"id":OTHER,"forked_from_id":ROOT})),
    );
    assert!(recover_created(home.path(), &snapshot.fork).is_err());
    fs::remove_file(home.path().join(path(ROOT))).unwrap();
    std::os::unix::fs::symlink(home.path().join(path(CHILD)), home.path().join(path(ROOT)))
        .unwrap();
    assert!(index(home.path()).is_err());
    assert!(open_rollout(home.path(), &path(ROOT)).is_err());
}

#[test]
fn codex_fork_validates_attachments_and_the_exact_precommand_prefix() {
    let home = TempDir::new().unwrap();
    let before = history(ROOT, None, "the current task");
    let prefix = Prefix::of(&before);
    assert!(prefix.verify(&before[..before.len() - 1]).is_err());
    let changed = history(ROOT, None, "a different task");
    assert!(prefix.verify(&changed).is_err());
    for attachment in [
        json!({"type":"input_image","image_url":"data:image/png;base64,YQ=="}),
        json!({"type":"input_file","file_data":"data:text/plain;base64,YQ=="}),
    ] {
        let bytes = [
            before.clone(),
            record(
                3,
                "response_item",
                json!({"type":"message","role":"user","content":[attachment]}),
            ),
        ]
        .concat();
        put(home.path(), ROOT, &bytes);
        prefix.verify(&bytes).unwrap();
        assert!(discover(home.path(), ROOT).is_ok());
    }
    for attachment in [
        json!({"type":"input_image","image_url":"file:///terminal/image.png"}),
        json!({"type":"input_file","file_id":"account-owned-file"}),
    ] {
        put(
            home.path(),
            ROOT,
            &[
                before.clone(),
                record(3, "response_item", json!({"content":[attachment]})),
            ]
            .concat(),
        );
        assert!(discover(home.path(), ROOT).is_err());
    }
}

#[test]
fn codex_fork_preserves_the_latest_goal_privately_with_only_its_remaining_budget() {
    let home = TempDir::new().unwrap();
    let bytes = [
        lineage(home.path()),
        record(
            9,
            "event_msg",
            json!({"type":"thread_goal_updated","threadId":LEAF,"goal":goal(LEAF)}),
        ),
    ]
    .concat();
    put(home.path(), LEAF, &bytes);
    let snapshot = snapshot_for(home.path(), LEAF, bytes.clone()).unwrap();
    let restored = snapshot.goal.as_ref().unwrap().restore_params(LEAF);
    assert_eq!(restored["tokenBudget"], 600);
    assert_eq!(restored["status"], "active");
    assert_eq!(restored["origin"], "automatic");
    let (_private, root) = stage_into_temp(first_codex(), &snapshot);
    assert_eq!(staged_goal(&root).unwrap(), snapshot.goal);
    let cleared = [
        bytes,
        record(
            10,
            "event_msg",
            json!({"type":"thread_goal_cleared","threadId":LEAF}),
        ),
    ]
    .concat();
    assert!(snapshot_for(home.path(), LEAF, cleared)
        .unwrap()
        .goal
        .is_none());
}

#[test]
fn codex_fork_transports_native_metadata_and_additive_fields_byte_for_byte() {
    let home = TempDir::new().unwrap();
    let mut bytes = history(ROOT, None, "root");
    let mut updated = goal(ROOT);
    updated["futureDisplay"] = json!({"visible":true});
    bytes.extend(record(
        3,
        "event_msg",
        json!({"type":"thread_goal_updated","threadId":ROOT,"goal":updated}),
    ));
    for n in 4..16 {
        bytes.extend(record(
            n,
            "event_msg",
            json!({"type":"token_count","extra":n}),
        ));
    }
    bytes.extend(record(16,"token_usage_record",json!({"thread_id":ROOT,"usage":{"input_tokens":101,"cached_input_tokens":60,"output_tokens":7,"unknown":42}})));
    bytes.extend(record(
        17,
        "retained_context",
        json!({"type":"verified_answer","questions":[]}),
    ));
    bytes.extend(b" { \"ordinal\":18,\"type\":\"future_latency_metadata\",\"payload\":{\"values\":[2.00,0.50]},\"newField\":true }\r\n");
    bytes.extend(record(19, "security_risk_score", json!({"score":1})));
    bytes.extend(record(
        20,
        "future_metrics_record",
        json!({"thread_id":ROOT,"latency":4}),
    ));
    put(home.path(), ROOT, &bytes);
    let snap = snapshot_for(home.path(), ROOT, bytes.clone()).unwrap();
    let (private, root) = stage_into_temp(first_codex(), &snap);
    assert_eq!(fs::read(root.join(path(ROOT))).unwrap(), bytes);
    assert_eq!(
        staged_goal(&root).unwrap().unwrap().restore_params(CHILD)["tokenBudget"],
        552
    );
    drop(private);
}

#[test]
fn codex_fork_rejects_new_references_and_semantics_without_printing_contents() {
    let home = TempDir::new().unwrap();
    let header = record(
        0,
        "session_meta",
        json!({"id":ROOT,"history_mode":"paginated","cli_version":"0.177.4"}),
    );
    let context = record(1, "turn_context", context(first_codex(), "high"));
    for (kind, payload) in [
        ("future_history_pointer", json!({})),
        (
            "future_metrics_record",
            json!({"thread_id":CHILD,"latency":4}),
        ),
        ("future_history_replace", json!({"text":"PRIVATE"})),
        (
            "future_metadata",
            json!({"nested":[{"history_ref":"PRIVATE"}]}),
        ),
        ("future_metadata", json!({"nested":["file:///PRIVATE"]})),
        ("future_metrics", json!({"historyPointer":"PRIVATE"})),
        ("future_metadata", json!({"ancestorId":"PRIVATE"})),
        ("token_usage_record", json!({"history_pointer":"PRIVATE"})),
        ("event_msg", json!({"historyPointer":"PRIVATE"})),
        (
            "retained_context",
            json!({"attachment":{"type":"input_file","file_id":"PRIVATE"}}),
        ),
        ("session_meta", json!({"id":ROOT})),
        (
            "event_msg",
            json!({"type":"thread_goal_updated","threadId":CHILD,"goal":goal(CHILD)}),
        ),
        (
            "event_msg",
            json!({"type":"thread_goal_new_action","threadId":ROOT}),
        ),
        (
            "event_msg",
            json!({"type":"thread_goal_updated","threadId":ROOT,"goal":{"objective":"PRIVATE"}}),
        ),
    ] {
        let bytes = [header.clone(), context.clone(), record(2, kind, payload)].concat();
        put(home.path(), ROOT, &bytes);
        let error = format!("{:#}", snapshot_for(home.path(), ROOT, bytes).unwrap_err());
        assert!(
            error.contains("0.177.4") && error.contains("line 3") && error.contains(kind),
            "{error}"
        );
        assert!(!error.contains("PRIVATE"));
    }
}

#[test]
fn codex_fork_checks_the_ancestor_bytes_again_after_the_command_returns() {
    let home = TempDir::new().unwrap();
    let leaf = lineage(home.path());
    let (_, _, prefix) = discover(home.path(), LEAF).unwrap();
    let first = history(ROOT, None, "ROOT_INHERITED");
    let changed = history(ROOT, None, "ROOT_DIFFERENT");
    assert_eq!(first.len(), changed.len());
    put(home.path(), ROOT, &changed);
    let snap = snapshot_for(home.path(), LEAF, leaf).unwrap();
    assert!(prefix.verify_snapshot(&snap).is_err());
}

#[test]
fn codex_fork_uses_applied_tier_and_open_effort_but_rejects_conflicting_settings() {
    let home = TempDir::new().unwrap();
    let model = first_codex();
    let before = history(ROOT, None, "root");
    let applied = record(
        3,
        "event_msg",
        json!({"type":"thread_settings_applied","thread_id":ROOT,"thread_settings":{"model_provider_id":"openai","service_tier":"priority","extra":true}}),
    );
    for (tier, accepted) in [
        (None, true),
        (Some("priority"), true),
        (Some("other"), false),
    ] {
        let mut context =
            json!({"model":model.id(),"effort":"future-effort","cyber_access_program":"standard"});
        if let Some(tier) = tier {
            context["service_tier"] = json!(tier);
        }
        let bytes = [
            before.clone(),
            applied.clone(),
            record(4, "turn_context", context),
        ]
        .concat();
        put(home.path(), ROOT, &bytes);
        let result = snapshot_for(home.path(), ROOT, bytes);
        assert_eq!(result.is_ok(), accepted);
        if let Ok(snap) = result {
            assert_eq!(snap.fork.effort, "future-effort");
            assert_eq!(snap.fork.service_tier.as_deref(), Some("priority"));
            assert!(snap.fork.explicit_standard);
        }
    }
}

#[test]
fn codex_fork_rejects_exhausted_or_unverifiable_budgets_and_unknown_continuations() {
    let home = TempDir::new().unwrap();
    let source = history(ROOT, None, "ROOT");
    let updated = record(
        3,
        "event_msg",
        json!({"type":"thread_goal_updated","threadId":ROOT,"goal":goal(ROOT)}),
    );
    for usage in [
        json!({"input_tokens":600,"cached_input_tokens":0,"output_tokens":0}),
        json!({"input_tokens":1,"cached_input_tokens":2,"output_tokens":0}),
        json!({"total_tokens":4}),
    ] {
        let bytes = [
            source.clone(),
            updated.clone(),
            record(
                4,
                "token_usage_record",
                json!({"thread_id":ROOT,"usage":usage}),
            ),
        ]
        .concat();
        put(home.path(), ROOT, &bytes);
        assert!(snapshot_for(home.path(), ROOT, bytes).is_err());
    }
    put(home.path(), ROOT, &source);
    let snap = snapshot_for(home.path(), ROOT, source).unwrap();
    put(home.path(), CHILD, &history(CHILD, None, "unidentified"));
    assert!(recover_created(home.path(), &snap.fork).is_err());
}
