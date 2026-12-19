use super::*;
use crate::frontend::chat_state::AuthoritativeGateProgress;

fn accepted_copies_for(
    request_id: &str,
    starts: usize,
) -> (PendingSharedSubmission, Option<AcceptedOpeningCopies>) {
    let pending = accepted_opening_test_pending(request_id, starts);
    let accepted = advance_accepted_shared_submission(
        &pending,
        "11111111-2222-4333-8444-555555555555".to_owned(),
    );
    let copies = accepted_opening_copies(request_id.to_owned(), &accepted);
    (pending, copies)
}

fn claude_flag_value<'a>(arguments: &'a [String], flag: &str) -> Option<&'a str> {
    arguments
        .iter()
        .position(|argument| argument == flag)
        .and_then(|index| arguments.get(index + 1))
        .map(String::as_str)
}

fn projected_gate_status(progress: &AuthoritativeGateProgress, at: Instant) -> String {
    authoritative_gate_status_text(
        progress.elapsed(at),
        progress.authoritative,
        progress.jobs.as_ref(),
        None,
        progress.failures,
        None,
    )
}

#[test]
fn asynchronous_shared_openings_chain_every_piece_and_preserve_copy_count() {
    let pieces = vec![
        "first constraint".to_owned(),
        "second constraint".to_owned(),
    ];
    let (copy_first, copy_opening) = begin_pending_shared_opening(
        pieces.clone(),
        true,
        &PreparedFleet::default(),
        ChatAgent::Mixed,
    )
    .unwrap();
    assert_eq!(copy_first, pieces[0]);
    assert_eq!(copy_opening.prepared, pieces);
    assert_eq!(
        copy_opening.fleet(),
        PreparedFleet::default(),
        "a generated copy cannot fan out again"
    );
    let mixed = PendingSharedSubmission {
        personal_takeover: None,
        after_explicit_stop: None,
        request_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned(),
        text: pieces[0].clone(),
        opening: Some(PendingSharedOpening {
            child_start: None,
            prepared: pieces.clone(),
            mixed: true,
            sent: 0,
            origin: Some(ChatAgent::Mixed),
            starts: 3,
            also: vec![FleetEntry {
                agent: ChatAgent::chosen(AgentModel::CodexSol),
                chats: 2,
            }],
        }),
    };
    let AcceptedSharedSubmission::OpeningNext(next) = advance_accepted_shared_submission(
        &mixed,
        "11111111-2222-4333-8444-555555555555".to_owned(),
    ) else {
        panic!("a mixed opening must checkpoint its next piece")
    };
    assert_eq!(next.text, pieces[1]);
    assert_eq!(next.opening.as_ref().unwrap().sent, 1);
    assert_eq!(
        next.opening.as_ref().unwrap().fleet(),
        PreparedFleet {
            own: 3,
            also: vec![FleetEntry {
                agent: ChatAgent::chosen(AgentModel::CodexSol),
                chats: 2,
            }],
        },
        "every model the opening was set to start chats on survives each piece"
    );
    let refused = next.opening.as_ref().unwrap();
    assert_eq!(
        returned_opening(&refused.prepared, refused.mixed, refused.sent),
        ["second constraint"],
        "a later terminal refusal returns only the unaccepted mixed suffix"
    );
    assert_eq!(
        advance_accepted_shared_submission(
            &next,
            "22222222-3333-4444-8555-666666666666".to_owned(),
        ),
        AcceptedSharedSubmission::OpeningComplete {
            prepared: pieces.clone(),
            origin: Some(ChatAgent::Mixed),
            fleet: PreparedFleet {
                own: 3,
                also: vec![FleetEntry {
                    agent: ChatAgent::chosen(AgentModel::CodexSol),
                    chats: 2,
                }],
            },
        },
        "only the final durable acknowledgement spends the opening and its fleet"
    );

    let joined = opening_messages(&pieces, false).remove(0);
    let single = PendingSharedSubmission {
        personal_takeover: None,
        after_explicit_stop: None,
        request_id: "33333333-4444-4555-8666-777777777777".to_owned(),
        text: joined,
        opening: Some(PendingSharedOpening {
            child_start: None,
            prepared: pieces.clone(),
            mixed: false,
            sent: 0,
            origin: Some(ChatAgent::chosen(AgentModel::ClaudeOpus)),
            starts: 2,
            also: Vec::new(),
        }),
    };
    assert_eq!(
        advance_accepted_shared_submission(
            &single,
            "44444444-5555-4666-8777-888888888888".to_owned(),
        ),
        AcceptedSharedSubmission::OpeningComplete {
            prepared: pieces,
            origin: Some(ChatAgent::chosen(AgentModel::ClaudeOpus)),
            fleet: PreparedFleet {
                own: 2,
                also: Vec::new(),
            },
        },
        "a single-agent opening remains one joined provider turn"
    );
}

#[test]
fn accepted_async_opening_fanout_waits_for_exact_checkpoint_retirement() {
    let frontend = "550e8400-e29b-41d4-a716-446655440000";
    let identity = "51515151515151515151515151515151";
    let request_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let (pending, mut copies) = accepted_copies_for(request_id, 3);
    let stale = checkpoint_with_pending_submission(frontend, identity, Some(pending));
    assert_eq!(
        request_opening_copies_fence(&mut copies, &stale, identity),
        None,
        "an acknowledged checkpoint containing the accepted UUID can replay it"
    );
    assert!(copies.is_some());

    let newer = checkpoint_with_pending_submission(
        frontend,
        identity,
        Some(accepted_opening_test_pending(
            "22222222-3333-4444-8555-666666666666",
            1,
        )),
    );
    let fence_request = request_opening_copies_fence(&mut copies, &newer, identity).unwrap();
    assert_eq!(fence_request, request_id);
    assert!(finish_opening_copies_fence(
        &mut copies,
        &fence_request,
        true
    ));
    let released = take_fenced_opening_copies(&mut copies, &newer, identity).unwrap();
    assert_eq!(released.request_id, request_id);
    assert_eq!(owed_opening_copies(&released), 2);
    assert_eq!(
        request_opening_copies_fence(&mut copies, &newer, identity),
        None
    );
    assert_eq!(
        take_fenced_opening_copies(&mut copies, &newer, identity),
        None
    );
}

#[test]
fn stale_or_unqueued_opening_fences_cannot_release_or_strand_the_current_job() {
    let frontend = "550e8400-e29b-41d4-a716-446655440006";
    let identity = "58585858585858585858585858585858";
    let request_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let (_, mut copies) = accepted_copies_for(request_id, 2);
    let checkpoint = checkpoint_with_pending_submission(frontend, identity, None);
    let queued = request_opening_copies_fence(&mut copies, &checkpoint, identity).unwrap();
    assert!(!finish_opening_copies_fence(
        &mut copies,
        "22222222-3333-4444-8555-666666666666",
        true,
    ));
    assert!(take_fenced_opening_copies(&mut copies, &checkpoint, identity).is_none());
    assert_eq!(
        request_opening_copies_fence(&mut copies, &checkpoint, identity),
        None,
        "an in-flight job cannot be queued a second time"
    );

    assert!(finish_opening_copies_fence(&mut copies, &queued, false,));
    let retried = request_opening_copies_fence(&mut copies, &checkpoint, identity).unwrap();
    assert_eq!(
        retried, queued,
        "queue-full/disconnect retry preserves UUID"
    );
    assert!(finish_opening_copies_fence(&mut copies, &retried, true,));
    assert!(take_fenced_opening_copies(&mut copies, &checkpoint, identity).is_some());
    assert!(
        !finish_opening_copies_fence(&mut copies, &retried, true),
        "a late duplicate result cannot reconstruct a spent job"
    );
}

#[test]
fn frontend_restart_before_retirement_replays_one_fanout_job() {
    let (_temporary, store) = test_chat_store();
    let frontend = "550e8400-e29b-41d4-a716-446655440001";
    let identity = "52525252525252525252525252525252";
    let request_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    seeddesk_atomic_file::write(store.log_path(identity), b"").unwrap();
    let (pending, first_transient) = accepted_copies_for(request_id, 4);
    let mut checkpoint =
        checkpoint_with_pending_submission(frontend, identity, Some(pending.clone()));
    checkpoint.revision = 1;
    replace_frontend_draft_file(&store, 0, &checkpoint).unwrap();

    drop(first_transient.unwrap());

    let restored =
        restore_frontend_drafts(&store, frontend, &test_font(), video_thumbnail).unwrap();
    let replayed_pending = restored
        .chats
        .get(identity)
        .and_then(|draft| draft.pending_submit.clone())
        .unwrap();
    assert_eq!(replayed_pending, pending);
    let replayed_acceptance = advance_accepted_shared_submission(
        &replayed_pending,
        "22222222-3333-4444-8555-666666666666".to_owned(),
    );
    let mut replayed = accepted_opening_copies(request_id.to_owned(), &replayed_acceptance);
    assert!(
        request_opening_copies_fence(&mut replayed, &restored.checkpoint, identity).is_none(),
        "replayed acceptance cannot fan out before retiring its restored UUID"
    );

    let retired = checkpoint_with_pending_submission(frontend, identity, None);
    let fence_request = request_opening_copies_fence(&mut replayed, &retired, identity).unwrap();
    assert!(finish_opening_copies_fence(
        &mut replayed,
        &fence_request,
        true
    ));
    let released = take_fenced_opening_copies(&mut replayed, &retired, identity).unwrap();
    assert_eq!(owed_opening_copies(&released), 3);
    assert!(replayed.is_none(), "the reconstructed job executes once");
}

#[test]
fn frontend_restart_after_retirement_cannot_repeat_started_fanout() {
    let (_temporary, store) = test_chat_store();
    let frontend = "550e8400-e29b-41d4-a716-446655440002";
    let identity = "53535353535353535353535353535353";
    let request_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    seeddesk_atomic_file::write(store.log_path(identity), b"").unwrap();
    let (_, mut copies) = accepted_copies_for(request_id, 3);

    let mut durable_retirement = checkpoint_with_pending_submission(frontend, identity, None);
    durable_retirement.revision = 1;
    replace_frontend_draft_file(&store, 0, &durable_retirement).unwrap();
    let fence_request =
        request_opening_copies_fence(&mut copies, &durable_retirement, identity).unwrap();
    store.ensure_sidecars_durable().unwrap();
    assert!(finish_opening_copies_fence(
        &mut copies,
        &fence_request,
        true
    ));
    let started = take_fenced_opening_copies(&mut copies, &durable_retirement, identity).unwrap();
    assert_eq!(owed_opening_copies(&started), 2);
    drop(started); // Simulate death after starting only part of the old synchronous loop.

    let restored =
        restore_frontend_drafts(&store, frontend, &test_font(), video_thumbnail).unwrap();
    assert!(restored
        .chats
        .get(identity)
        .and_then(|draft| draft.pending_submit.as_ref())
        .is_none());
    assert!(
        accepted_opening_copies(request_id.to_owned(), &AcceptedSharedSubmission::Ordinary,)
            .is_none(),
        "without the retired UUID there is no replay that can reconstruct fan-out"
    );
}

#[test]
fn accepted_opening_fanouts_retire_independently() {
    let frontend = "550e8400-e29b-41d4-a716-446655440003";
    let first_identity = "54545454545454545454545454545454";
    let second_identity = "55555555555555555555555555555555";
    let first_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let second_id = "11111111-2222-4333-8444-555555555555";
    let first_pending = accepted_opening_test_pending(first_id, 2);
    let second_pending = accepted_opening_test_pending(second_id, 2);
    let mut checkpoint =
        checkpoint_with_pending_submission(frontend, first_identity, Some(first_pending.clone()));
    checkpoint
        .chats
        .insert(second_identity.to_owned(), durable_test_draft("", 0, 0));
    let mut first = accepted_opening_copies(
        first_id.to_owned(),
        &advance_accepted_shared_submission(
            &first_pending,
            "22222222-3333-4444-8555-666666666666".to_owned(),
        ),
    );
    let mut second = accepted_opening_copies(
        second_id.to_owned(),
        &advance_accepted_shared_submission(
            &second_pending,
            "33333333-4444-4555-8666-777777777777".to_owned(),
        ),
    );
    assert!(request_opening_copies_fence(&mut first, &checkpoint, first_identity).is_none());
    let second_fence =
        request_opening_copies_fence(&mut second, &checkpoint, second_identity).unwrap();
    assert!(finish_opening_copies_fence(
        &mut second,
        &second_fence,
        true
    ));
    assert!(take_fenced_opening_copies(&mut second, &checkpoint, second_identity).is_some());
    checkpoint
        .chats
        .get_mut(first_identity)
        .unwrap()
        .pending_submit = None;
    let first_fence =
        request_opening_copies_fence(&mut first, &checkpoint, first_identity).unwrap();
    assert!(finish_opening_copies_fence(&mut first, &first_fence, true));
    assert!(take_fenced_opening_copies(&mut first, &checkpoint, first_identity).is_some());
}

#[test]
fn accepted_opening_fanout_waits_while_directory_fence_fails() {
    let (_temporary, store) = test_chat_store();
    let frontend = "550e8400-e29b-41d4-a716-446655440004";
    let identity = "56565656565656565656565656565656";
    let request_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let (_, mut copies) = accepted_copies_for(request_id, 2);
    let checkpoint = checkpoint_with_pending_submission(frontend, identity, None);
    let path = store.name_path(identity);
    store
        .replace_sidecar_observed(&path, b"visible but not fenced", |_| {
            Err(anyhow::anyhow!("injected rename fence failure"))
        })
        .unwrap();
    let fence_request = request_opening_copies_fence(&mut copies, &checkpoint, identity).unwrap();
    let error = store
        .ensure_sidecars_durable_observed(|_| Err(anyhow::anyhow!("injected retry fence failure")))
        .unwrap_err();
    assert!(finish_opening_copies_fence(
        &mut copies,
        &fence_request,
        false
    ));
    assert!(format!("{error:#}").contains("injected retry fence failure"));
    assert!(
        take_fenced_opening_copies(&mut copies, &checkpoint, identity).is_none(),
        "no child may be created before the retirement fence succeeds"
    );
    let retry = request_opening_copies_fence(&mut copies, &checkpoint, identity).unwrap();
    store.ensure_sidecars_durable().unwrap();
    assert!(finish_opening_copies_fence(&mut copies, &retry, true));
    assert!(take_fenced_opening_copies(&mut copies, &checkpoint, identity).is_some());
    assert!(store.sidecar_durability.lock().unwrap().pending.is_none());
}

#[test]
fn draft_worker_orders_opening_retirement_before_its_directory_fence() {
    let (_temporary, store) = test_chat_store();
    let frontend = "550e8400-e29b-41d4-a716-446655440005";
    let identity = "57575757575757575757575757575757";
    let request_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let mut checkpoint = checkpoint_with_pending_submission(frontend, identity, None);
    checkpoint.revision = 1;
    let (requests, request_receiver) = mpsc::sync_channel(2);
    let (results, result_receiver) = mpsc::sync_channel(2);
    requests
        .send(FrontendDraftOperation::Checkpoint {
            expected_revision: 0,
            checkpoint: Box::new(checkpoint.clone()),
            prepared: None,
        })
        .unwrap();
    requests
        .send(FrontendDraftOperation::FenceOpeningCopies {
            chat_identity: identity.to_owned(),
            request_id: request_id.to_owned(),
        })
        .unwrap();

    drop(requests);
    super::super::state::run_frontend_draft_worker_loop(
        store.clone(),
        request_receiver,
        results,
        VIDEO_THUMBNAIL_TIMEOUT,
        None,
    );
    assert!(matches!(
        result_receiver.try_recv().unwrap(),
        FrontendDraftOperationResult::Checkpointed {
            checkpoint: result,
            publication: None,
        } if result == checkpoint
    ));
    assert!(matches!(
        result_receiver.try_recv().unwrap(),
        FrontendDraftOperationResult::OpeningCopiesFenced {
            chat_identity,
            request_id: result_request_id,
            error: None,
        } if chat_identity == identity && result_request_id == request_id
    ));
    assert!(result_receiver.try_recv().is_err());
    assert_eq!(
        read_frontend_draft_file(&store, frontend).unwrap(),
        checkpoint,
        "the fence result is emitted only after the worker published the retirement"
    );
}

/// Removing the original model changes which selected model owns the
/// existing chat; it must not add a hidden chat or alter any count the
/// steppers showed.
#[test]
fn the_first_added_model_replaces_an_original_model_with_zero_chats() {
    let original = ChatAgent::chosen(AgentModel::ClaudeOpus);
    let codex = ChatAgent::chosen(AgentModel::CodexSol);
    let gemini = ChatAgent::chosen(AgentModel::GeminiNeon);
    let selected = PreparedFleet {
        own: 0,
        also: vec![
            FleetEntry {
                agent: codex,
                chats: 3,
            },
            FleetEntry {
                agent: gemini,
                chats: 2,
            },
        ],
    };
    let (origin, normalized) = selected.with_origin(original).unwrap();
    assert_eq!(origin, codex);
    assert_eq!(normalized.total(), selected.total());
    assert_eq!(
        normalized,
        PreparedFleet {
            own: 3,
            also: vec![FleetEntry {
                agent: gemini,
                chats: 2,
            }],
        }
    );
    assert_eq!(
        PreparedFleet {
            own: 0,
            also: Vec::new()
        }
        .with_origin(original),
        None
    );
    assert!(PREPARED_WITHOUT_MODEL.contains("cannot be started without a model"));
}

/// A chat in a coordinator tree keeps its plan through the plan tools the
/// person watches, so Claude is denied both families of its own todo tools,
/// and the flag after the list ends it; every other chat keeps them.
#[test]
fn claude_in_a_coordinator_tree_is_denied_its_own_todo_tools() {
    let launch = |bridge: &crate::vm_bridge::McpBridgeDeclaration| {
        claude_arguments(
            "00000000-0000-4000-8000-000000000001",
            AgentModel::ClaudeOpus,
            AgentLaunch::Start,
            bridge,
        )
    };
    assert!(!launch(&test_mcp_bridge())
        .iter()
        .any(|argument| argument == "--disallowedTools"));
    let bridge = crate::vm_bridge::McpBridgeDeclaration::new(
        Path::new("/w/.git/b-client"),
        Path::new("/w/.git/v.sock"),
        "0123456789abcdef0123456789abcdef",
        Path::new("/w/.git/p.sock"),
        "abcdef0123456789abcdef0123456789",
        AgentModel::ClaudeOpus,
        crate::ToolRoles {
            quarantine: None,
            coordinator: false,
            child: true,
            maintainer: false,
        },
    );
    let arguments = launch(&bridge);
    let at = arguments
        .iter()
        .position(|argument| argument == "--disallowedTools")
        .expect("a coordinator's child is denied Claude's own todo tools");
    assert_eq!(
        arguments[at + 1],
        "TodoWrite,TaskCreate,TaskGet,TaskList,TaskUpdate"
    );
    assert!(arguments[at + 2].starts_with("--"), "{arguments:?}");
}

#[test]
fn claude_is_launched_as_a_persistent_streaming_session_with_the_same_preamble() {
    let arguments = claude_arguments(
        "00000000-0000-4000-8000-000000000001",
        AgentModel::ClaudeOpus,
        AgentLaunch::Start,
        &test_mcp_bridge(),
    );
    let preamble = claude_flag_value(&arguments, "--append-system-prompt-file")
        .expect("Claude must receive the Mutator preamble");
    assert_eq!(
        preamble, "/run/seeddesk-mutator-instructions",
        "Claude must read the same complete contract as the other providers from its file"
    );
    assert!(
        arguments
            .iter()
            .all(|argument| argument != crate::agents::MUTATOR_DEVELOPER_INSTRUCTIONS),
        "the instructions themselves stay off the command line"
    );
    for required in [
        "--print",
        "--input-format",
        "--output-format",
        "--include-partial-messages",
        "--verbose",
        // A chat may only reach the MCP servers SeedDesk declares, never
        // the ones the signed-in account happens to carry.
        "--strict-mcp-config",
    ] {
        assert!(
            arguments.iter().any(|argument| argument == required),
            "the Claude invocation must declare {required}"
        );
    }
    let declared = claude_flag_value(&arguments, "--mcp-config")
        .expect("Claude must receive SeedDesk's one declared MCP server");
    let declared: Value = serde_json::from_str(declared).unwrap();
    let servers = declared["mcpServers"].as_object().unwrap();
    assert_eq!(servers.len(), 1);
    assert!(servers.contains_key(vm_bridge::VM_MCP_SERVER_NAME));
    assert_eq!(
        arguments
            .iter()
            .filter(|argument| argument.as_str() == "--mcp-config")
            .count(),
        1,
        "a second declaration would let one server hide another"
    );
    assert_eq!(
        arguments
            .iter()
            .filter(|argument| argument.as_str() == "stream-json")
            .count(),
        2,
        "both Claude directions must be streaming JSON"
    );
    assert_eq!(
        claude_flag_value(&arguments, "--permission-mode"),
        Some("bypassPermissions"),
        "a Mutator chat must be able to change the repository without a terminal"
    );
}

#[test]
fn every_claude_chat_runs_at_high_effort_whatever_its_account_settings_say() {
    let session_id = "00000000-0000-4000-8000-000000000001";
    let session = test_agent_session(Backend::Claude, session_id);
    let claude_models = AgentModel::ALL
        .into_iter()
        .filter(|model| model.backend() == Some(Backend::Claude))
        .collect::<Vec<_>>();
    assert!(!claude_models.is_empty());
    for model in claude_models {
        for launch in [AgentLaunch::Start, AgentLaunch::Resume(&session)] {
            let arguments = claude_arguments(session_id, model, launch, &test_mcp_bridge());
            let efforts = arguments
                .iter()
                .enumerate()
                .filter(|(_, argument)| argument.as_str() == "--effort")
                .map(|(index, _)| arguments.get(index + 1).map(String::as_str))
                .collect::<Vec<_>>();
            assert_eq!(
                efforts,
                [Some("high")],
                "{model:?} must be told its effort once, so no account's effortLevel decides it"
            );
        }
    }
}

#[test]
fn authoritative_gate_status_advances_from_the_brokers_monotonic_observation() {
    let observed_at = seeddesk_core::clock::behaviour();
    let mut progress = None;
    project_authoritative_gate_progress(
        &mut progress,
        ObservedGate {
            running: true,
            elapsed_millis: Some(65_400),
            failures: Some(0),
            ..ObservedGate::default()
        },
        observed_at,
    );
    let progress = progress.expect("the running gate has a frontend timer");
    assert_eq!(
        projected_gate_status(&progress, observed_at + Duration::from_secs(6)),
        "Build (failed 0 times) running for 1m 11s",
        "a diagnostic build or an attempt not yet classified is not called a gate, \
         and still says what the turn has cost"
    );
    assert_eq!(
        authoritative_gate_status_text(Duration::from_secs(3_723), false, None, None, None, None),
        "Build running for 1h 02m 03s",
        "a host that publishes neither a standing nor a count says only that a build runs"
    );

    let mut projected = Some(progress);
    project_authoritative_gate_progress(
        &mut projected,
        ObservedGate {
            running: true,
            ..ObservedGate::default()
        },
        observed_at + Duration::from_secs(10),
    );
    assert_eq!(
        authoritative_gate_status_text(
            projected
                .as_ref()
                .expect("a legacy snapshot preserves the running timer")
                .elapsed(observed_at + Duration::from_secs(11)),
            false,
            None,
            None,
            None,
            None,
        ),
        "Build running for 1m 16s"
    );
    project_authoritative_gate_progress(
        &mut projected,
        ObservedGate {
            running: false,
            ..ObservedGate::default()
        },
        observed_at + Duration::from_secs(12),
    );
    assert!(
        projected.is_none(),
        "the first idle snapshot clears the timer"
    );
    assert_eq!(shared_snapshot_since_revision(41, false), Some(41));
    assert_eq!(
        shared_snapshot_since_revision(41, true),
        None,
        "a frontend that needs state outside the conversation revision must fetch an unconditional snapshot"
    );
}

fn attempt_showing(jobs: serde_json::Value) -> seeddesk_workflow::live_gate::LiveGateState {
    let record: seeddesk_workflow::sdscheduler_ipc::AttemptStatus =
        serde_json::from_value(serde_json::json!({ "attempt_id": "a", "jobs": jobs })).unwrap();
    seeddesk_workflow::live_gate::LiveGateState::of_attempt(&record)
}

#[test]
fn a_running_gates_status_names_how_far_its_jobs_have_got() {
    let observed_at = seeddesk_core::clock::behaviour();
    let named = |authoritative: bool, jobs: Option<serde_json::Value>| {
        let mut progress = None;
        project_authoritative_gate_progress(
            &mut progress,
            ObservedGate {
                running: true,
                elapsed_millis: Some(9_000),
                authoritative,
                attempt_id: Some("a".to_owned()),
                failures: Some(0),
                diagnostic: None,
            },
            observed_at,
        );
        let mut progress = progress.expect("a running gate has a timer");
        assert_eq!(
            progress.jobs, None,
            "nothing is counted before the record says so"
        );
        if let Some(jobs) = jobs {
            progress.show_attempt(Some(&attempt_showing(jobs)));
        }
        assert_eq!(
            progress.eta_unix_ms, None,
            "a record without an estimate names no finish"
        );
        projected_gate_status(&progress, observed_at)
    };
    let running = serde_json::json!({"pending": 3, "running": 1, "passed": 4, "proven": 10});
    assert_eq!(
        named(true, Some(running.clone())),
        "Authoritative gate (4 of 8 jobs passed, 1 running, 10 proven earlier, \
         failed 0 times) running for 9s"
    );
    let mut failing = running.clone();
    failing["failed"] = serde_json::json!(1);
    assert_eq!(
        named(true, Some(failing)),
        "Authoritative gate (4 of 9 jobs passed, 1 running, 1 failed, 10 proven earlier, \
         failed 0 times) running for 9s"
    );
    assert_eq!(
        named(true, Some(serde_json::json!({"proven": 12}))),
        "Authoritative gate (no jobs to run, 12 proven earlier, failed 0 times) running for 9s",
        "a gate every changed job of which another gate already proved says so"
    );
    assert_eq!(
        named(true, None),
        "Authoritative gate (failed 0 times) running for 9s",
        "a gate that has not planned its jobs yet names no count"
    );
    assert_eq!(
        named(false, Some(running.clone())),
        "Build (4 of 8 jobs passed, 1 running, 10 proven earlier, failed 0 times) running for 9s",
        "a run no acceptance classified is not called a gate, whatever it counts"
    );
    // A count no gate could have reached is no count rather than one
    // rendered as it came.
    let mut wild = running;
    wild["pending"] = serde_json::json!(u64::MAX);
    assert_eq!(
        named(true, Some(wild)),
        "Authoritative gate (failed 0 times) running for 9s"
    );
}

/// A gate's standing and counts belong to the one attempt they describe. A
/// second attempt's clock must never be read beside the first one's.
#[test]
fn one_attempts_standing_never_reaches_another_attempt() {
    let observed_at = seeddesk_core::clock::behaviour();
    let mut progress = None;
    project_authoritative_gate_progress(
        &mut progress,
        ObservedGate {
            running: true,
            elapsed_millis: Some(120_000),
            authoritative: true,
            attempt_id: Some("first".to_owned()),
            failures: Some(0),
            diagnostic: None,
        },
        observed_at,
    );
    progress
        .as_mut()
        .unwrap()
        .show_attempt(Some(&attempt_showing(
            serde_json::json!({"pending": 2, "running": 1, "passed": 6}),
        )));
    let first = progress.as_ref().unwrap();
    assert!(first.authoritative);
    assert_eq!(first.jobs.map(|jobs| jobs.passed), Some(6));

    project_authoritative_gate_progress(
        &mut progress,
        ObservedGate {
            running: true,
            elapsed_millis: Some(121_000),
            authoritative: true,
            attempt_id: Some("first".to_owned()),
            failures: Some(0),
            diagnostic: None,
        },
        observed_at + Duration::from_secs(1),
    );
    assert_eq!(
        progress.as_ref().unwrap().jobs.map(|jobs| jobs.passed),
        Some(6)
    );

    // The next attempt begins before its own classification answers: its
    // shorter clock arrives with neither standing nor count, and the older
    // ones go with the attempt they belonged to.
    project_authoritative_gate_progress(
        &mut progress,
        ObservedGate {
            running: true,
            elapsed_millis: Some(400),
            attempt_id: Some("second".to_owned()),
            failures: Some(1),
            ..ObservedGate::default()
        },
        observed_at + Duration::from_secs(130),
    );
    let progress = progress.expect("the newer attempt has its own timer");
    assert!(!progress.authoritative);
    assert_eq!(progress.jobs, None);
    assert_eq!(progress.eta_unix_ms, None);
    assert_eq!(
        projected_gate_status(&progress, observed_at + Duration::from_secs(130)),
        "Build (failed 1 time) running for 0s",
        "the newer attempt carries what the older one cost, and nothing else of it"
    );
}

#[test]
fn a_running_gate_names_the_finish_its_own_jobs_estimate() {
    let started_unix_ms = 1_725_000_000_000;
    let finish = started_unix_ms + 600_000;
    let jobs = GateJobCounts {
        pending: 3,
        running: 2,
        passed: 5,
        proven: 0,
        failed: 0,
    };
    assert_eq!(
        authoritative_gate_status_text(
            Duration::from_secs(9),
            true,
            Some(&jobs),
            Some(GateEta {
                finish_unix_ms: finish,
                now_unix_ms: started_unix_ms + 9_000,
            }),
            Some(0),
            None,
        ),
        format!(
            "Authoritative gate (5 of 10 jobs passed, 2 running, ETA: {}, failed 0 times) \
             running for 9s",
            clock_of(finish)
        )
    );

    // Once that instant has gone by, the estimate has been answered.
    assert_eq!(
        authoritative_gate_status_text(
            Duration::from_secs(700),
            true,
            Some(&jobs),
            Some(GateEta {
                finish_unix_ms: finish,
                now_unix_ms: finish + 100_000,
            }),
            Some(0),
            None,
        ),
        format!(
            "Authoritative gate (5 of 10 jobs passed, 2 running, ETA: past {}, failed 0 times) \
             running for 11m 40s",
            clock_of(finish)
        ),
        "a clock time already gone by must not be presented as an arrival"
    );
}

/// Running gate progress and ETA come from SDScheduler's attempt record (both hidden while waiting
/// for the Test Worker Pool).
/// The chat host only names the attempt; record updates reach the status line independently.
#[test]
fn a_running_gates_record_reaches_the_chats_status_line_without_its_host() {
    seeddesk_test_seal::seal_test!();
    use crate::frontend::headless::HeadlessMutator;

    const CHAT: &str = "0123456789abcdef0123456789abcdef";
    const ATTEMPT: &str = "fedcba9876543210fedcba9876543210";
    let finish = now_unix_ms() + 3_600_000;
    let jobs = serde_json::json!({"pending": 4, "running": 2, "passed": 6, "proven": 9});
    let status = |record: serde_json::Value| {
        let mut record = record;
        record["attempt_id"] = serde_json::json!(ATTEMPT);
        serde_json::from_value::<seeddesk_workflow::sdscheduler_ipc::OverallStatus>(
            serde_json::json!({ "attempts": [record] }),
        )
        .unwrap()
    };

    let mut window = HeadlessMutator::open();
    let index = window.store_chat(CHAT);
    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;

    window
        .mutator
        .scheduler_feed
        .show_for_test(status(serde_json::json!({
            "queued": true, "phase": "queued", "eta_unix_ms": finish, "jobs": {"pending": 12},
        })));
    probe_and_answer_snapshot(&mut window, index, "answer", |snapshot| {
        snapshot.status = "building".to_owned();
        snapshot.build_in_progress = true;
        snapshot.build_elapsed_millis = Some(9_000);
        snapshot.build_authoritative = true;
        snapshot.build_attempt_id = Some(ATTEMPT.to_owned());
        snapshot.build_failures = Some(0);
    });
    assert!(
        window.mutator.scheduler_feed_wanted(),
        "a running gate on screen holds the feed"
    );
    let (queued, _) = window.mutator.chats[index].status_line(now_unix_ms());
    assert!(
        queued.starts_with("Authoritative gate (failed 0 times) queued for "),
        "a gate waiting for the pool has begun nothing to count or estimate: {queued}"
    );

    let mut forecast = serde_json::json!({
        "updating": true, "phase": "updating_canonical", "eta_unix_ms": finish,
        "jobs": {"pending": 12, "proven": 9},
    });
    window
        .mutator
        .scheduler_feed
        .show_for_test(status(forecast.take()));
    window.mutator.show_scheduler_status();
    let (updating, _) = window.mutator.chats[index].status_line(now_unix_ms());
    assert!(updating.starts_with(&format!(
        "Authoritative gate (Updating to newer code, 12 jobs required, 9 proven earlier, ETA: {}, failed 0 times) running for ",
        clock_of(finish)
    )), "{updating}");

    window
        .mutator
        .scheduler_feed
        .show_for_test(status(serde_json::json!({
            "phase": "running", "eta_unix_ms": finish, "jobs": jobs,
        })));
    window.mutator.show_scheduler_status();
    let (running, _) = window.mutator.chats[index].status_line(now_unix_ms());
    assert!(
        running.starts_with(&format!(
            "Authoritative gate (6 of 12 jobs passed, 2 running, 9 proven earlier, ETA: {}, \
             failed 0 times) running for ",
            clock_of(finish)
        )),
        "{running}"
    );

    // The record of another attempt is no word on this one: what the window
    // knows of this gate is gone with the record.
    window.mutator.scheduler_feed.show_for_test(
        serde_json::from_value(serde_json::json!({"attempts": [{"attempt_id": "other"}]})).unwrap(),
    );
    window.mutator.show_scheduler_status();
    let (unknown, _) = window.mutator.chats[index].status_line(now_unix_ms());
    assert!(
        unknown.starts_with("Authoritative gate (failed 0 times) running for "),
        "{unknown}"
    );
    window.draw();
}

#[test]
fn a_dormant_chat_reports_its_silence_once_rather_than_every_probe() {
    let refused = "connect isolated chat host /run/chat.sock: Connection refused (os error 111)";
    let mut reported = None;
    assert!(
        host_silence_is_new(&mut reported, refused),
        "the probe that finds the host gone is the one that says so"
    );
    for _ in 0..500 {
        assert!(
            !host_silence_is_new(&mut reported, refused),
            "a chat that stays dormant refuses every probe for the same reason and has nothing to add"
        );
    }
    assert!(
        host_silence_is_new(
            &mut reported,
            "connect isolated chat host /run/chat.sock: Permission denied (os error 13)"
        ),
        "silence that begins to say something else is a different fact"
    );
    // What the caller does when the host answers again: the next silence
    // is news once more, however long the previous one lasted.
    reported = None;
    assert!(host_silence_is_new(&mut reported, refused));
}

#[test]
fn an_unchanged_guardian_attachment_is_recorded_once() {
    let mut reported = None;
    assert!(
        guardian_attachment_is_new(&mut reported, 4321, "i-1-AbC.sock"),
        "attaching to a host is what the record is for"
    );
    for _ in 0..500 {
        assert!(
            !guardian_attachment_is_new(&mut reported, 4321, "i-1-AbC.sock"),
            "the health check re-proving the same attachment reports nothing new"
        );
    }
    assert!(
        guardian_attachment_is_new(&mut reported, 4322, "i-1-AbC.sock"),
        "a restarted host is a different process and is recorded"
    );
    assert!(
        guardian_attachment_is_new(&mut reported, 4322, "i-1-DeF.sock"),
        "the same process reached at another endpoint is recorded too"
    );
    // What the caller does when an attempt fails or comes back stale: the
    // reattachment that follows is recorded even though nothing about the
    // host it names has changed.
    reported = None;
    assert!(guardian_attachment_is_new(
        &mut reported,
        4322,
        "i-1-DeF.sock"
    ));
}

#[test]
fn the_band_of_the_initial_window_is_the_one_the_conversation_is_drawn_in() {
    assert_eq!(
        transcript_band(
            i32::try_from(INITIAL_HEIGHT).unwrap(),
            content_top(),
            false,
            1,
        ),
        band()
    );
    let font = test_font();
    let width = i32::try_from(INITIAL_WIDTH).unwrap();
    assert_eq!(
        conversation_top(
            &font,
            Some("Could not start a chat"),
            DEFAULT_SIDEBAR_WIDTH,
            width
        ),
        content_top() + NOTICE_MIN_HEIGHT,
        "a notice must push the conversation below it"
    );
}

#[test]
fn restored_duplicate_origin_fleet_starts_exactly_eight_chats_after_enter() {
    seeddesk_test_seal::seal_test!();
    use crate::frontend::headless::HeadlessMutator;
    let mut window = HeadlessMutator::open_hosted_with_providers();
    let repository = window.mutator.project_root.clone();
    window.report_idle_merge_manager();
    let workspace = ChatWorkspace::create(&repository, 1431).unwrap();
    let identity = workspace.identity.clone();
    let created = created_record_for_workspace(&workspace, 1431, 1);
    let store = window.mutator.chat_store.clone();
    store
        .write_chat_prepared(&identity, &["Smoke fleet opening".to_owned()])
        .unwrap();
    let agent = ChatAgent::chosen(AgentModel::CodexSol);
    store
        .write_chat_fleet(
            &identity,
            &PreparedFleet {
                own: 8,
                also: vec![FleetEntry { agent, chats: 8 }],
            },
        )
        .unwrap();
    let index = window.store_recorded_chat(&created, &[]);
    window.mutator.select_chat(index);
    window.focus();
    window.press_key(Keysym::Return, None);
    window.run_until_time_passes(
        "the eight admitted fleet chats",
        Duration::from_millis(250),
        |window| {
            let group: Vec<_> = window
                .mutator
                .chats
                .iter()
                .filter(|entry| {
                    entry.identity() == identity || entry.chat.group.as_deref() == Some(&identity)
                })
                .collect();
            group.len() == 8
                && group.iter().all(|entry| {
                    entry.chat.has_agent_input_ever && entry.shared.pending_submission.is_none()
                })
        },
    );
    let group: Vec<_> = window
        .mutator
        .chats
        .iter()
        .filter(|entry| {
            entry.identity() == identity || entry.chat.group.as_deref() == Some(&identity)
        })
        .collect();
    assert_eq!(group.len(), 8);
    for entry in group {
        assert_eq!(entry.chat.agent, agent);
        assert_eq!(
            open_chat_log(&store.log_path(entry.identity()))
                .unwrap()
                .unwrap()
                .messages
                .iter()
                .filter(|message| message.speaker == Speaker::User
                    && message.text == "Smoke fleet opening")
                .count(),
            1
        );
    }
}
