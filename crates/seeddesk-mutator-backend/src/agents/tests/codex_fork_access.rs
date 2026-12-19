use super::helpers::*;
use super::*;
use crate::agents::codex_fork_tests::{history, path, put, record, CHILD, ROOT};

#[test]
fn codex_fork_matches_the_exact_model_effort_and_access_program() {
    // The same provider ID is offered both with and without Daybreak Blue.
    let select = |name: &str, effort: &str, access: Value| {
        codex_fork::model(&record(
            0,
            "turn_context",
            json!({
                "model":name, "effort":effort, "cyber_access_program":access
            }),
        ))
        .map(|(model, _)| model)
    };
    let name = AgentModel::CodexSol61.id();
    assert_eq!(
        select(name, "xhigh", json!("standard")).unwrap(),
        AgentModel::CodexSol61
    );
    assert_eq!(
        select(name, "xhigh", json!("daybreakBlue")).unwrap(),
        AgentModel::CodexSol61Blue
    );
    assert!(select(name, "low", json!("standard")).is_err());
    assert!(select("unknown", "xhigh", json!("standard")).is_err());
    assert!(select(AgentModel::CodexSol6Blue.id(), "xhigh", json!("standard")).is_err());
    assert!(select(
        AgentModel::CodexAstra63.id(),
        "xhigh",
        json!("daybreakBlue")
    )
    .is_err());
    for access in [
        json!("daybreakRed"),
        json!("future"),
        json!(""),
        json!(true),
        json!({}),
    ] {
        assert!(select(name, "xhigh", access).is_err());
    }
}

#[test]
fn codex_fork_keeps_automatic_access_for_missing_and_null_programs() {
    let profile = TempDir::new().unwrap();
    let model = AgentModel::CodexAstra63;
    for context in [
        json!({"model":model.id(), "effort":"xhigh"}),
        json!({"model":model.id(), "effort":"xhigh", "cyber_access_program":null}),
    ] {
        let bytes = [
            history(ROOT, None, "inherited"),
            record(
                3,
                "turn_context",
                json!({
                    "model":model.id(), "effort":"xhigh", "cyber_access_program":"standard"
                }),
            ),
            record(4, "turn_context", context),
        ]
        .concat();
        put(profile.path(), ROOT, &bytes);
        let (source, selected, _) = codex_fork::discover(profile.path(), ROOT).unwrap();
        assert_eq!(selected, model);
        let fork = codex_fork::snapshot(profile.path(), ROOT, &source, bytes)
            .unwrap()
            .fork;
        let legacy: codex_fork::Fork = serde_json::from_value(json!({
            "thread":ROOT, "path":path(ROOT), "effort":"xhigh", "service_tier":null
        }))
        .unwrap();
        assert_eq!(fork, legacy);
        let turn = turn_start_request(7, CHILD, "Continue", 42, selected, Some(&fork));
        assert!(turn["params"].get("cyberAccessProgram").is_none());
        assert!(turn["params"].get("model").is_none());
    }
}

#[test]
fn codex_fork_sends_explicit_standard_on_opening_resume_and_question_reply() {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 75).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    let profile = temporary.path().join("terminal");
    let bytes = [
        history(ROOT, None, "inherited"),
        record(
            3,
            "turn_context",
            json!({
                "model":"gpt-6.3-astra", "effort":"xhigh", "cyber_access_program":"standard"
            }),
        ),
    ]
    .concat();
    put(&profile, ROOT, &bytes);
    let (source, model, _) = codex_fork::discover(&profile, ROOT).unwrap();
    assert_eq!(model, AgentModel::CodexAstra63);
    let mut snapshot = codex_fork::snapshot(&profile, ROOT, &source, bytes).unwrap();
    assert!(snapshot.fork.explicit_standard);
    let stage = |snapshot: &codex_fork::Snapshot| {
        codex_fork::stage(
            &workspace.common_git_directory,
            &workspace.identity,
            model,
            snapshot,
        )
    };
    snapshot.fork.explicit_standard = false;
    assert!(stage(&snapshot).is_err());
    snapshot.fork.explicit_standard = true;
    stage(&snapshot).unwrap();
    CodexSessionContext::stage_terminal_fork(&store, &workspace.identity, model, &snapshot.fork)
        .unwrap();
    let mut chat = chosen_chat(model);
    let session = AgentSession {
        schema: CHAT_SIDECAR_SCHEMA,
        backend: RecordedBackend::Codex,
        id: CHILD.into(),
    };
    let check_turn = |turn: Value| {
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["threadId"], CHILD);
        assert_eq!(turn["params"]["model"], model.id());
        assert_eq!(turn["params"]["effort"], "xhigh");
        assert_eq!(turn["params"]["cyberAccessProgram"], "standard");
    };
    for (launch, method) in [
        (AgentLaunch::Start, "thread/fork"),
        (AgentLaunch::Resume(&session), "thread/resume"),
    ] {
        let mut account = CodexSessionContext::prepare(&workspace, model, launch).unwrap();
        assert_eq!(account.binding.terminal_fork.as_ref(), Some(&snapshot.fork));
        let state =
            ProviderState::prepare_at(&workspace, model, &account.home, &account.history_home)
                .unwrap();
        account.isolate_native_state(&state).unwrap();
        let child_path = account.history_home.join(path(CHILD));
        let mut client = CodexClient::account_test_client(account);
        client.model = model;
        let request = codex_init_and_next_frame(&mut client, &mut chat);
        assert_eq!(request["method"], method);
        assert_eq!(request["params"]["model"], model.id());
        assert_eq!(
            request["params"]["config"]["model_reasoning_effort"],
            "xhigh"
        );
        assert!(request["params"].get("daybreakEnabled").is_none());
        assert!(request["params"].get("cyberAccessProgram").is_none());
        codex_handle(
            &mut client,
            &mut chat,
            json!({"id":request["id"],"result":{
                "model":model.id(),"modelProvider":"openai","reasoningEffort":"xhigh",
                "thread":{"forkedFromId":ROOT,"id":CHILD,"path":child_path,"daybreakEnabled":false}
            }}),
        );
        client.submit("Continue", 1).unwrap();
        check_turn(codex_next_frame(&client));
        if method == "thread/resume" {
            codex_handle(&mut client, &mut chat, codex_turn_started(CHILD, "turn"));
            codex_handle(
                &mut client,
                &mut chat,
                super::codex_questions::asynchronous(CHILD),
            );
            codex_handle(
                &mut client,
                &mut chat,
                codex_turn_completed(CHILD, Some("turn"), "completed", None),
            );
            let key = chat.questions.cards[0].key.clone();
            client
                .answer_question(&mut chat, &key, Some(vec!["Left".into()]), 1)
                .unwrap();
            check_turn(codex_next_frame(&client));
        }
    }
}
