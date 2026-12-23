use super::*;
use crate::host::runtime::test_support::{
    await_provider_exit, claude_client_mut, install_running_claude_with_session, HostTestRig,
};
use crate::tests_prelude::*;
use serde::de::DeserializeOwned;

const TEST_CHAT_ID: &str = "0123456789abcdef0123456789abcdef";
const OTHER_CHAT_ID: &str = "fedcba9876543210fedcba9876543210";

/// The window waits for a host to publish an awaited chat's log on this
/// watchdog; these tests hand `expire_awaited_chats` its readings.
const AWAITED_CHAT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.awaited_chat");

#[track_caller]
fn prepared_repo() -> (TempDir, PathBuf, ChatStore) {
    let (temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    (temporary, repository, store)
}

#[track_caller]
fn prepared_repo_with_common() -> (TempDir, PathBuf, ChatStore, PathBuf) {
    let (temporary, repository, store) = prepared_repo();
    let (_, common) = resolve_canonical_repository(&repository).unwrap();
    (temporary, repository, store, common)
}

#[track_caller]
fn chat_log_count(store: &ChatStore) -> usize {
    store.scan_chat_logs().unwrap().len()
}

#[track_caller]
fn assert_dormant_chat(
    store: &ChatStore,
    identity: &str,
    expected_agent: ChatAgent,
) -> LoadedChatLog {
    let log = open_chat_log(&store.log_path(identity))
        .unwrap()
        .expect("the prepared chat is published");
    assert_eq!(log.header.uuid, identity);
    assert_eq!(log.agent, expected_agent);
    assert!(log.messages.is_empty());
    assert!(!log.has_agent_input_ever);
    assert!(!store.owner_path(identity).exists());
    assert!(!store.session_path(identity).exists());
    log
}

#[track_caller]
fn assert_deferred_workspace_unmaterialized(repository: &Path, store: &ChatStore, identity: &str) {
    let reader = independently_reopened_chat_store(store);
    let published = open_chat_log(&reader.log_path(identity)).unwrap().unwrap();
    assert!(published.header.workspace_deferred);
    assert!(!published.header.worktree.try_exists().unwrap());
    assert!(!reader.read_chat_workspace_materialized(identity).unwrap());
    assert!(!reader.owner_path(identity).try_exists().unwrap());
    assert!(!reader.session_path(identity).try_exists().unwrap());
    let branch = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["show-ref", "--verify", "--quiet"])
        .arg(format!("refs/heads/{}", published.header.branch))
        .status()
        .unwrap();
    assert_eq!(
        branch.code(),
        Some(1),
        "only a missing branch proves absence"
    );
}

fn prepare_cli_chat(
    repository: &Path,
    store: &ChatStore,
    agent: ChatAgent,
    opening: &str,
) -> anyhow::Result<String> {
    prepare_chat_from_command_line(repository, store, agent, opening.to_owned())
}

#[allow(clippy::too_many_arguments)]
fn create_parent_prepared_chat(
    repository: &Path,
    store: &ChatStore,
    chat_id: u64,
    opening: &str,
    identity: &str,
    base_oid: &str,
    base_branch: &str,
    source: &str,
) -> anyhow::Result<String> {
    create_dormant_prepared_chat_idempotent(
        repository,
        store,
        chat_id,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        opening.to_owned(),
        identity,
        base_oid,
        base_branch,
        Some(PreparedChatOrigin::Chat(source)),
    )
}

#[track_caller]
fn safe_feed_now(broker: &[u8], mutator: &[u8]) -> (String, Value) {
    let window = ResolvedDiagnosticWindow::resolve(
        DIAGNOSTIC_SAFE_WINDOW_SECONDS,
        DiagnosticWindowEnd::Now {},
        1_770_000_200_000,
    );
    let projected =
        safe_diagnostic_feed_from_journals(broker, mutator, window, window.start_unix_ms).unwrap();
    let value: Value = serde_json::from_str(&projected).unwrap();
    (projected, value)
}

fn raw_diagnostic_frame(credential: &str, request_json: &str) -> String {
    format!("{DIAGNOSTIC_PORTAL_PROTOCOL_MAGIC}\n{credential}\n{request_json}")
}

#[track_caller]
fn assert_journal_text_filter_refusals(reason: &str, flag: &str) {
    let nine = (0..9)
        .map(|index| format!("{flag}=item_{index}"))
        .collect::<Vec<_>>();
    assert!(
        journal_client_args(reason, &nine.iter().map(String::as_str).collect::<Vec<_>>(),).is_err()
    );
    for value in ["", "   ", "tab\there", "caf\u{e9}", &"x".repeat(129)] {
        let refused = format!("{flag}={value}");
        assert!(
            journal_client_args(reason, &[refused.as_str()]).is_err(),
            "{refused:?} was accepted"
        );
    }
}

#[track_caller]
fn test_validation_log_dir(chat_id: u64) -> (TempDir, ChatWorkspace, PathBuf) {
    let (temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, chat_id).unwrap();
    let shared = shared_seeddesk_state_directory(&workspace.common_git_directory).unwrap();
    let validation = shared.join("merge-manager/validation");
    fs::create_dir_all(&validation).unwrap();
    (temporary, workspace, validation)
}

#[track_caller]
fn write_crash_capsule_dir(directory: &Path, evidence: &[u8]) -> PathBuf {
    fs::create_dir(directory).unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o750)).unwrap();
    let path = directory.join(APPLICATION_CRASH_EVIDENCE_FILE);
    seeddesk_atomic_file::write(&path, evidence).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    path
}

fn capture_capsule_as_self(
    root: &Path,
    incident_id: &str,
    max_bytes: usize,
) -> anyhow::Result<FrozenDiagnosticSnapshot> {
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    capture_application_crash_capsule_at(root, incident_id, max_bytes, gid, |owner| owner == uid)
}

#[track_caller]
fn read_staged_fork_conversation(common: &Path, identity: &str, model: AgentModel) -> Vec<u8> {
    fs::read(staged_provider_dir(common, identity, model).join("terminal-fork/conversation.jsonl"))
        .unwrap()
}

#[track_caller]
fn send_portal_bytes<R: DeserializeOwned>(socket_path: &Path, encoded: &[u8]) -> R {
    let mut stream = UnixStream::connect(socket_path).unwrap();
    stream.write_all(encoded).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    serde_json::from_slice(&response).unwrap()
}

fn prepare_chat_wire_request(
    agent: ChatAgent,
    opening: impl Into<String>,
) -> PrepareChatWireRequest {
    PrepareChatWireRequest {
        version: PREPARE_CHAT_PROTOCOL_VERSION,
        agent,
        fleet: PreparedFleet::default(),
        opening: opening.into(),
        additional_launches: Vec::new(),
        branch_from_requester: false,
    }
}

#[track_caller]
fn run_paused_portal_wait<Req, Resp>(
    drive: impl FnOnce(&mut UnixStream, &seeddesk_wait::Sender<Req>) + Send + 'static,
) -> (Req, Resp)
where
    Req: Send + 'static,
    Resp: DeserializeOwned,
{
    let (mut client, mut portal) = UnixStream::pair().unwrap();
    let (requests, received) = seeddesk_wait::sync_channel(1).unwrap();
    let started = seeddesk_test_seal::hang_guard::now();
    let waiter = thread::spawn(move || drive(&mut portal, &requests));
    let retained = recv_within(&received, test_budget(Duration::from_secs(1)));
    let mut encoded = Vec::new();
    client.read_to_end(&mut encoded).unwrap();
    waiter.join().unwrap();
    assert!(seeddesk_test_seal::hang_guard::since(started) < test_budget(Duration::from_secs(1)));
    (retained, serde_json::from_slice(&encoded).unwrap())
}

fn parse_diagnostic_args(arguments: &[&str]) -> anyhow::Result<DiagnosticSourceRequest> {
    let owned = arguments
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect::<Vec<_>>();
    parse_diagnostic_client_arguments(&owned)
}

fn journal_client_args(reason: &str, options: &[&str]) -> anyhow::Result<DiagnosticSourceRequest> {
    let mut arguments = vec!["journal", "900", "4096", reason];
    arguments.extend_from_slice(options);
    parse_diagnostic_args(&arguments)
}

fn journal_line(message: &str, timestamp: &str) -> String {
    json!({
        "MESSAGE": message,
        "__REALTIME_TIMESTAMP": timestamp,
    })
    .to_string()
}

fn journal_line_with_priority(message: &str, timestamp: &str, priority: &str) -> String {
    json!({
        "MESSAGE": message,
        "__REALTIME_TIMESTAMP": timestamp,
        "PRIORITY": priority,
    })
    .to_string()
}

#[test]
fn a_prepare_chat_client_waits_out_a_requester_wait_that_stands_still() {
    // Fault-injection builds shorten the requester's wait to seconds and headless tests run it on
    // the session clock; deriving the client's real-time hang bound from that shortened wait gave
    // loaded machines under a minute before reporting outcome unknown.
    assert!(
        prepare_chat_response_read_timeout()
            > host_pressure::dilated(PREPARE_CHAT_CONSENT_LIFETIME),
        "the client gives up before a stalled portal could be told from a slow machine"
    );
    assert!(prepare_chat_response_read_timeout() > prepare_chat_consent_lifetime());
}

#[track_caller]
fn prepare_chat_portal_round_trip(
    broker: &ChatBuildBroker,
    request: &PrepareChatWireRequest,
    decide: impl FnOnce(PrepareChatPortalRequest) + Send + 'static,
) -> PrepareChatWireResponse {
    let encoded = prepare_chat_request(&broker.access.prepare_chat_credential, request).unwrap();
    let mut stream = UnixStream::connect(&broker.access.prepare_chat_socket_path).unwrap();
    stream.write_all(&encoded).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let deadline = test_deadline(Duration::from_secs(30));
    let received = broker
        .recv_prepare_chat_within(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
        .expect("the portal stopped")
        .expect("the portal never handed the request to its host");
    decide(received);
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    serde_json::from_slice(&response).unwrap()
}

/// Send one normalized picture the way the trusted client does, then let
/// the serial chat host acknowledge its durable transcript publication.
#[track_caller]
fn picture_portal_round_trip(broker: &ChatBuildBroker, png: &[u8]) -> PicturePortalWireResponse {
    let encoded = picture_portal_request(&broker.access.picture_credential, png).unwrap();
    let mut stream = UnixStream::connect(&broker.access.picture_socket_path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    stream.write_all(&encoded).unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let deadline = test_deadline(Duration::from_secs(30));
    let received = broker
        .recv_picture_within(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
        .expect("the picture portal stopped")
        .expect("the portal never handed the picture to its host");
    assert_eq!(received.png, png);
    received
        .reply
        .try_send(PicturePortalDecision::Sent)
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    serde_json::from_slice(&response).unwrap()
}

#[test]
fn prepare_chat_portal_keeps_the_exact_opening_inert_and_creates_nothing_before_consent() {
    let (_temporary, repository, store) = prepared_repo();
    let workspace = ChatWorkspace::create(&repository, 91).unwrap();
    let before = chat_log_count(&store);
    let broker = ChatBuildBroker::start_fenced(&workspace, 91, &store).unwrap();
    let backtick_marker = repository.join("backtick-ran");
    let substitution_marker = repository.join("substitution-ran");
    let opening = format!(
        "Keep `touch {}` and $(touch {}) literal.\nKeep 'single', \"double\", \\\\slashes, and Grüße 世界 unchanged.\nfor value in one two; do echo \"$value\"; done",
        backtick_marker.display(),
        substitution_marker.display(),
    );
    let expected_opening = opening.clone();

    let response = prepare_chat_portal_round_trip(
        &broker,
        &prepare_chat_wire_request(ChatAgent::chosen(AgentModel::CodexSol), opening),
        move |received| {
            assert_eq!(received.agent, ChatAgent::chosen(AgentModel::CodexSol));
            assert_eq!(received.opening, expected_opening);
            let _ = received.reply.try_send(PrepareChatPortalDecision::Rejected(
                "the user declined to prepare this chat".to_owned(),
            ));
        },
    );

    assert!(matches!(
        response,
        PrepareChatWireResponse::Rejected { reason } if reason.contains("declined")
    ));
    assert_eq!(
        chat_log_count(&store),
        before,
        "a refused request left a chat behind"
    );
    assert!(!backtick_marker.exists());
    assert!(!substitution_marker.exists());
}

#[test]
fn prepare_chat_client_wait_deadline_returns_paused_without_withdrawing_the_request() {
    let opening = "Keep this exact opening after the live caller is gone.".to_owned();
    let expected_opening = opening.clone();
    let (retained, response): (_, PrepareChatWireResponse) =
        run_paused_portal_wait(move |portal, requests| {
            await_prepare_chat_consent_with_lifetime(
                portal,
                requests,
                prepare_chat_wire_request(ChatAgent::chosen(AgentModel::CodexSol), opening),
                Duration::from_millis(20),
            )
            .unwrap();
        });
    assert_eq!(
        response,
        PrepareChatWireResponse::Paused {
            request_id: retained.request_id.clone(),
        }
    );
    assert_eq!(retained.opening, expected_opening);
    assert_eq!(retained.agent, ChatAgent::chosen(AgentModel::CodexSol));
    assert!(
        retained
            .reply
            .try_send(PrepareChatPortalDecision::DecisionRecorded {
                request_id: retained.request_id.clone(),
            })
            .is_err(),
        "the old blocking receiver must be gone while its request remains available to persist"
    );
}

#[test]
fn diagnostic_client_wait_deadline_returns_paused_without_losing_the_snapshot() {
    let snapshot = freeze_diagnostic_snapshot(
        "systemd journal".to_owned(),
        "the exact requested journal window".to_owned(),
        b"one exact private line\n".to_vec(),
        4096,
    )
    .unwrap();
    let expected = snapshot.clone();
    let (retained, response): (_, DiagnosticClientWireResponse) =
        run_paused_portal_wait(move |portal, requests| {
            await_diagnostic_consent_with_lifetime(
                portal,
                requests,
                "settle the display failure".to_owned(),
                snapshot,
                Duration::from_millis(20),
            )
            .unwrap();
        });
    assert_eq!(
        response,
        DiagnosticClientWireResponse::Paused {
            request_id: retained.request_id.clone(),
        }
    );
    assert_eq!(*retained.snapshot, expected);
    assert_eq!(retained.reason, "settle the display failure");
    assert!(!retained.delivered.load(Ordering::Acquire));
    assert!(
        retained
            .reply
            .try_send(DiagnosticPortalDecision::DecisionRecorded {
                request_id: retained.request_id.clone(),
            })
            .is_err(),
        "the old blocking receiver must end without withdrawing the frozen request"
    );
}

#[test]
fn maximum_durable_diagnostic_snapshot_fits_every_provider_transport_exactly() {
    let source_chat = "0123456789abcdef0123456789abcdef";
    let request_id = "8e2d6f81-92a3-4b4c-8d5e-6f708192a3b4";
    let snapshot = freeze_diagnostic_snapshot(
        "systemd journal".to_owned(),
        "the exact maximum-size journal window".to_owned(),
        vec![0; DIAGNOSTIC_RAW_MAX_BYTES],
        DIAGNOSTIC_RAW_MAX_BYTES,
    )
    .unwrap();
    assert_eq!(snapshot.bytes, DIAGNOSTIC_RAW_MAX_BYTES);
    let requested_unix_ms = snapshot.captured_unix_ms;
    let consent = diagnostic_consent_projection(
        request_id.to_owned(),
        "diagnose the maximum-size failure".to_owned(),
        &snapshot,
        RecordedBackend::Claude,
        AgentModel::ClaudeOpus,
        1,
    );
    let request = DurableDiagnosticRequest {
        schema: DIAGNOSTIC_TRANSACTION_SCHEMA,
        request_id: request_id.to_owned(),
        source_chat: source_chat.to_owned(),
        source_agent: ChatAgent::chosen(AgentModel::ClaudeOpus),
        source_model: AgentModel::ClaudeOpus,
        source_session: AgentSession {
            schema: CHAT_SIDECAR_SCHEMA,
            backend: RecordedBackend::Claude,
            id: source_chat.to_owned(),
        },
        source_turn_epoch: 1,
        source_delivery_item: None,
        requested_unix_ms,
        wait_deadline_unix_ms: requested_unix_ms.saturating_add(120_000),
        reason: consent.reason.clone(),
        snapshot,
        consent,
        state: DurableDiagnosticState::Share,
    };
    validate_durable_diagnostic_request(&request, source_chat).unwrap();
    assert!(serde_json::to_vec(&request).unwrap().len() as u64 <= MAX_DIAGNOSTIC_TRANSACTION_BYTES);

    let continuation = diagnostic_continuation_text(&request).unwrap();
    let encoded = continuation
        .split_once("\n\n")
        .expect("the maximum snapshot has no encoded payload")
        .1;
    assert_eq!(
        crate::vm_bridge::decode_base64(encoded).unwrap(),
        request.snapshot.content.as_bytes()
    );
}

#[test]
fn an_approved_request_prepares_one_durable_dormant_opening() {
    let (_temporary, repository, store) = prepared_repo();
    let workspace = ChatWorkspace::create(&repository, 92).unwrap();
    let existing = store
        .scan_chat_logs()
        .unwrap()
        .into_iter()
        .map(|(identity, _)| identity)
        .collect::<Vec<_>>();
    // Use an explicit deadline so real Git worktree I/O does not hit the tiny fault-bundle provider
    // deadline.
    let broker = ChatBuildBroker::start_fenced_with_prepare_chat_lifetime(
        &workspace,
        92,
        &store,
        TEST_LOADED_PROCESS_DEADLINE,
    )
    .unwrap();
    let opening = "Investigate the rendering boundary and report back.\n".to_owned();
    let agent = ChatAgent::chosen(AgentModel::CodexSol);
    let creator = store.clone();
    let created_repository = repository.clone();

    let response = prepare_chat_portal_round_trip(
        &broker,
        &prepare_chat_wire_request(agent, opening.clone()),
        move |received| {
            // Acknowledge DecisionRecorded before Git worktree I/O so slow hosts don't turn a
            // recorded decision into Paused.
            received
                .reply
                .try_send(PrepareChatPortalDecision::DecisionRecorded {
                    request_id: received.request_id,
                })
                .expect("the waiting portal receives the recorded decision");
            // Host state-machine tests below cover the durable transaction and continuation; this
            // low-level portal test still creates the target synchronously before inspecting the
            // product.
            create_dormant_prepared_chat(
                &created_repository,
                &creator,
                7,
                received.agent,
                received.opening,
                None,
            )
            .unwrap();
        },
    );

    assert!(matches!(
        response,
        PrepareChatWireResponse::DecisionRecorded { .. }
    ));
    let prepared = store
        .scan_chat_logs()
        .unwrap()
        .into_iter()
        .find(|(identity, _)| !existing.contains(identity))
        .expect("the approved request prepared no chat");
    let (identity, path) = &prepared;
    let loaded = open_chat_log(path).unwrap().unwrap();
    assert_eq!(loaded.header.uuid, *identity);
    assert_eq!(loaded.header.chat, 7);
    assert_eq!(loaded.agent, agent);
    assert_deferred_workspace_unmaterialized(&repository, &store, identity);
    assert_eq!(
        store.read_chat_prepared_state(identity),
        PreparedMessagesRead::Loaded(vec![opening.trim().to_owned()])
    );
    // Nothing runs in it: the reader still chooses to open the chat and
    // send the opening it holds.
    assert!(store.read_owner_record(identity).unwrap().is_none());
}

#[test]
fn a_portal_connection_gives_its_slot_back_before_it_ends() {
    // Clients send the next request once the previous connection closes; releasing the slot after
    // ending the connection caused the next request to hit the limit, be refused unread, and fail
    // as a connection reset.
    struct SeesTheSlots<'a> {
        slots: &'a PortalSlots,
        in_use_at_end: &'a std::cell::Cell<Option<usize>>,
    }
    impl Drop for SeesTheSlots<'_> {
        fn drop(&mut self) {
            self.in_use_at_end.set(Some(self.slots.in_use()));
        }
    }
    let slots = PortalSlots::new(1);
    let in_use_at_end = std::cell::Cell::new(None);
    let Ok(connection) = slots.admit_holding(SeesTheSlots {
        slots: &slots,
        in_use_at_end: &in_use_at_end,
    }) else {
        panic!("an idle portal refused its first connection");
    };
    assert_eq!(slots.in_use(), 1);
    assert!(slots.admit_holding(()).is_err());
    drop(connection);
    assert_eq!(in_use_at_end.get(), Some(0));
    assert!(slots.admit_holding(()).is_ok());
}

#[test]
fn a_portal_connection_ends_while_a_fork_holds_its_descriptor() {
    // The end of the connection is the client's answer that it has
    // everything; a child another thread forked must not hold it back.
    let (ours, mut client) = UnixStream::pair().unwrap();
    let slots = PortalSlots::new(1);
    let Ok(connection) = slots.admit(ours) else {
        panic!("an idle portal refused its first connection");
    };
    let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    drop(connection);
    assert_eq!(slots.in_use(), 0);
    client.set_nonblocking(true).unwrap();
    assert_eq!(
        client.read(&mut [0_u8; 1]).unwrap(),
        0,
        "the client must read the end of its connection at once"
    );
}

#[test]
fn a_large_prepared_opening_passes_through_the_authenticated_transport_whole() {
    let credential = "a".repeat(32);
    let opening = format!("{}end", "pasted 🦀 全部 ".repeat(180_000));
    assert!(opening.len() > 2 * 1024 * 1024);
    let request = prepare_chat_wire_request(ChatAgent::Mixed, opening.clone());
    let encoded = prepare_chat_request(&credential, &request).unwrap();
    let decoded = parse_authenticated_prepare_chat_request(&encoded, &credential).unwrap();
    assert_eq!(decoded.opening, opening);
}

#[test]
fn prepare_chat_portal_refuses_unauthenticated_and_empty_requests() {
    let (_temporary, repository, store) = prepared_repo();
    let workspace = ChatWorkspace::create(&repository, 93).unwrap();
    let broker = ChatBuildBroker::start_fenced(&workspace, 93, &store).unwrap();
    let valid = prepare_chat_wire_request(ChatAgent::Mixed, "Take the second half of the plan.");

    // A build sandbox reaches this socket without ever receiving the
    // credential. Nothing it sends may reach the person's card.
    let cases = [
        (
            prepare_chat_request(&"0".repeat(32), &valid).unwrap(),
            "authentication",
        ),
        (
            prepare_chat_request(
                &broker.access.prepare_chat_credential,
                &PrepareChatWireRequest {
                    fleet: PreparedFleet {
                        own: 0,
                        also: Vec::new(),
                    },
                    ..valid.clone()
                },
            )
            .unwrap(),
            "1 through",
        ),
        (
            prepare_chat_request(
                &broker.access.prepare_chat_credential,
                &PrepareChatWireRequest {
                    opening: String::new(),
                    ..valid
                },
            )
            .unwrap(),
            "empty",
        ),
    ];
    for (encoded, expected) in cases {
        let response: PrepareChatWireResponse =
            send_portal_bytes(&broker.access.prepare_chat_socket_path, &encoded);
        assert!(
            matches!(response, PrepareChatWireResponse::Rejected { ref reason } if reason.contains(expected)),
            "expected rejection containing {expected:?}, got {response:?}"
        );
    }

    assert!(matches!(
        broker.try_recv_prepare_chat(),
        Err(TryRecvError::Empty)
    ));

    let socket = broker.access.prepare_chat_socket_path.clone();
    drop(broker);
    assert!(!socket.exists());
}

#[test]
fn picture_portal_delivers_only_authenticated_bounded_pngs() {
    let (_temporary, repository) = test_repository();
    let workspace = ChatWorkspace::create(&repository, 94).unwrap();
    let broker = ChatBuildBroker::start(&workspace, 94).unwrap();

    assert_eq!(
        picture_portal_round_trip(&broker, SCREEN_PNG),
        PicturePortalWireResponse::Sent
    );
    let encoded = picture_portal_request(&broker.access.picture_credential, SCREEN_PNG).unwrap();
    assert_eq!(
        parse_authenticated_picture_request(encoded.clone(), &broker.access.picture_credential)
            .unwrap(),
        SCREEN_PNG
    );
    assert!(parse_authenticated_picture_request(encoded, &"0".repeat(32)).is_err());

    // A build sandbox can reach the user-owned socket path, but receives
    // none of its credential. Its bytes must never become a host request.
    let forged = picture_portal_request(&"0".repeat(32), SCREEN_PNG).unwrap();
    let response: PicturePortalWireResponse =
        send_portal_bytes(&broker.access.picture_socket_path, &forged);
    assert!(matches!(
        response,
        PicturePortalWireResponse::Rejected { reason }
            if reason.contains("authentication")
    ));
    assert!(matches!(
        broker.try_recv_picture(),
        Err(TryRecvError::Empty)
    ));

    let mut wrong_length =
        picture_portal_header(&broker.access.picture_credential, SCREEN_PNG.len() + 1)
            .unwrap()
            .into_bytes();
    wrong_length.extend_from_slice(SCREEN_PNG);
    assert!(
        parse_authenticated_picture_request(wrong_length, &broker.access.picture_credential)
            .is_err()
    );
    let not_png = picture_portal_request(
        &broker.access.picture_credential,
        b"this has no PNG signature",
    )
    .unwrap();
    assert!(
        parse_authenticated_picture_request(not_png, &broker.access.picture_credential).is_err()
    );

    // Even a maximally escaped bounded refusal still fits the response
    // envelope, so the client receives the useful failure rather than a
    // second error about the portal that was reporting it.
    let escaped = PicturePortalWireResponse::Rejected {
        reason: "\u{1}".repeat(MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES),
    };
    assert!(serde_json::to_vec(&escaped).unwrap().len() <= PICTURE_PORTAL_RESPONSE_MAX_BYTES);
}

#[test]
fn a_long_opening_is_shown_as_far_as_it_goes_and_counted_beyond_that() {
    let opening = "x".repeat(PREPARE_CHAT_CONSENT_PREVIEW_CHARS + 40);
    let projection = prepared_chat_consent_projection(
        "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".to_owned(),
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        &opening,
        2_000,
    );
    assert_eq!(
        projection.opening_preview.chars().count(),
        PREPARE_CHAT_CONSENT_PREVIEW_CHARS
    );
    assert_eq!(projection.opening_beyond_preview, 40);
    assert_eq!(
        projection.opening_chars,
        PREPARE_CHAT_CONSENT_PREVIEW_CHARS + 40
    );
    assert_eq!(projection.opening_lines, 1);

    let short = prepared_chat_consent_projection(
        "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".to_owned(),
        ChatAgent::Mixed,
        "First line.\nSecond line.",
        2_000,
    );
    assert_eq!(short.opening_preview, "First line.\nSecond line.");
    assert_eq!(short.opening_beyond_preview, 0);
    assert_eq!(short.opening_lines, 2);

    let second = PreparedChatLaunch {
        agent: ChatAgent::chosen(AgentModel::CodexSol),
        fleet: PreparedFleet {
            own: 2,
            also: Vec::new(),
        },
        opening: "b".repeat(PREPARE_CHAT_CONSENT_PREVIEW_CHARS),
    };
    let first = "a".repeat(PREPARE_CHAT_CONSENT_PREVIEW_CHARS);
    let proposal = prepared_chat_consent_projection_for_launches(
        "c0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e".to_owned(),
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        PreparedFleet::default(),
        &first,
        std::slice::from_ref(&second),
        2_000,
    );
    assert_eq!(proposal.launch_count(), 2);
    assert_eq!(proposal.total_chats(), 3);
    assert_eq!(
        proposal.total_opening_chars(),
        first.len() + second.opening.len()
    );
    let launches = proposal.launches();
    assert_eq!(launches[0].opening_preview.chars().count(), 1_000);
    assert_eq!(launches[1].opening_preview.chars().count(), 1_000);
    assert_eq!(launches[0].opening_beyond_preview, 1_000);
    assert_eq!(launches[1].opening_beyond_preview, 1_000);
    let targets = proposal.target_previews();
    assert_eq!(targets.len(), 3);
    assert_eq!(targets[0].group_start_index, None);
    assert_eq!(targets[1].group_start_index, Some(1));
    assert_eq!(targets[2].group_start_index, Some(1));
}

#[test]
fn safe_diagnostics_add_only_coverage_fields_and_a_notice_for_earlier_windows() {
    let broker = journal_line_with_priority(
        &json!({"fields": {"event": "ready", "title": "private"}}).to_string(),
        "1780000123450000",
        "6",
    );
    let mutator = journal_line(
        "mutator_agent_ready elapsed_ms=12 chat=private",
        "1780000123460000",
    );
    let window = ResolvedDiagnosticWindow::resolve(
        DIAGNOSTIC_SAFE_WINDOW_SECONDS,
        DiagnosticWindowEnd::At {
            unix_seconds: 1_780_000_900,
        },
        1_780_003_600_000,
    );
    let original_envelope = json!({
        "schema": 2,
        "source": "seeddesk_safe_diagnostics",
        "window_seconds": 900,
        "window_start_unix_ms": 1_780_000_000_000_u64,
        "window_end_unix_ms": 1_780_000_900_000_u64,
        "content_contract": "allowlisted_event_name_timestamp_level_and_fixed_startup_recovery_and_preview_measurements_and_outcomes_only",
        "omitted_records": 0,
        "events": [
            {"timestamp_unix_ms": 1_780_000_123_450_u64, "level": "info", "event": "ready"},
            {"timestamp_unix_ms": 1_780_000_123_460_u64, "level": "info", "event": "mutator_agent_ready", "metrics": {"elapsed_ms": 12}},
        ],
    });
    // A window entirely inside the session, its exact boundary, and a
    // window crossing the boundary differ only in the additive fields.
    for (coverage_start, starts_before) in [
        (window.start_unix_ms - 1, false),
        (window.start_unix_ms, false),
        (window.start_unix_ms + 1, true),
        (1_780_000_100_000, true),
    ] {
        let feed = safe_diagnostic_feed_from_journals(
            broker.as_bytes(),
            mutator.as_bytes(),
            window,
            coverage_start,
        )
        .unwrap();
        assert!(!feed.contains("private"));
        let mut envelope: Value = serde_json::from_str(&feed).unwrap();
        let fields = envelope.as_object_mut().unwrap();
        assert_eq!(
            fields.remove("coverage_start_unix_ms"),
            Some(json!(coverage_start))
        );
        assert_eq!(
            fields.remove("window_starts_before_coverage"),
            Some(json!(starts_before))
        );
        assert_eq!(
            fields.remove("window_has_uncovered_intervals"),
            Some(json!(starts_before))
        );
        assert_eq!(
            fields.remove("coverage_intervals"),
            Some(json!([[
                coverage_start.max(window.start_unix_ms),
                window.end_unix_ms
            ]]))
        );
        assert_eq!(
            fields.remove("coverage_notice"),
            starts_before.then(|| json!("Parts of the requested window are not covered by this feed; a journal snapshot shared with the person's Share once press can show them.")),
        );
        assert_eq!(envelope, original_envelope);
    }
}

#[test]
fn safe_diagnostics_explain_an_empty_window_entirely_before_the_session() {
    let window = ResolvedDiagnosticWindow::resolve(
        DIAGNOSTIC_SAFE_WINDOW_SECONDS,
        DiagnosticWindowEnd::At {
            unix_seconds: 1_780_000_900,
        },
        1_780_003_600_000,
    );
    let session_start = window.end_unix_ms + 1;
    let feed = safe_diagnostic_feed_from_journals(b"", b"", window, session_start).unwrap();
    let envelope: Value = serde_json::from_str(&feed).unwrap();
    assert_eq!(envelope["coverage_start_unix_ms"], session_start);
    assert_eq!(envelope["window_starts_before_coverage"], true);
    assert_eq!(envelope["coverage_notice"], "Parts of the requested window are not covered by this feed; a journal snapshot shared with the person's Share once press can show them.");
    assert_eq!(envelope["events"], json!([]));
    assert_eq!(envelope["omitted_records"], 0);
}

#[test]
fn safe_usage_wait_diagnostics_discard_chat_and_account_content() {
    for event in [
        "mutator_provider_usage_unavailable",
        "mutator_provider_usage_available",
    ] {
        assert_eq!(
            safe_mutator_journal_message(&format!(
                "{event} chat=private-chat account=private-account reason=secret elapsed_ms=0"
            )),
            Some((format!("{event} elapsed_ms=0"), 6))
        );
    }
    for reason in [
        "manager_unknown",
        "merge_fence",
        "dispatch_unknown",
        "request_pending",
        "provider_turn_active",
        "account_read_failed",
        "resume_failed",
        "dispatch_failed",
        "out_of_usage",
        "waiting_for_provider",
        "dispatch_held",
        "resumed",
    ] {
        let event = "mutator_usage_wait_decision";
        assert_eq!(
            safe_mutator_journal_message(&format!(
                "{event} chat=private-chat account=private-account elapsed_ms=0 outcome={reason}"
            )),
            Some((format!("{event} elapsed_ms=0 outcome={reason}"), 6))
        );
    }
    assert!(safe_mutator_journal_message(
        "mutator_usage_wait_decision elapsed_ms=0 outcome=private-free-form-reason"
    )
    .is_none());
}

#[test]
fn safe_diagnostics_project_only_allowlisted_events_and_fixed_metrics() {
    let sensitive_message = json!({
        "fields": {
            "event": "render_failed",
            "url": "https://private.example/account",
            "window_title": "Private banking — Browser",
            "password": "do-not-copy",
        },
        "target": "seeddesk::compositor",
    })
    .to_string();
    let rejected_message = json!({
        "fields": {
            "event": "browser_url_seen",
            "url": "https://also-private.example/",
        }
    })
    .to_string();
    let crash_message = json!({
        "fields": {
            "event": "application_crash_capsule_completed",
            "incident": TEST_CHAT_ID,
            "application_id": "private-app",
        }
    })
    .to_string();
    let records = [
        json!({
            "MESSAGE": sensitive_message,
            "__REALTIME_TIMESTAMP": "1770000123456000",
            "PRIORITY": "4",
            "_CMDLINE": "browser --password=hunter2",
            "USER_FIELD": "/home/person/secret",
        })
        .to_string(),
        journal_line_with_priority(&rejected_message, "1770000123457000", "3"),
        journal_line_with_priority(&crash_message, "1770000123458000", "6"),
        "not-json".to_owned(),
    ]
    .join("\n");

    let mutator_records = [
        json!({
            "MESSAGE": "mutator_agent_sandbox_catalog_built chat=private-chat elapsed_ms=21034 chat_logs=952 worktree_storages=4 path=/home/person/private",
            "__REALTIME_TIMESTAMP": "1770000123455000",
            "PRIORITY": "3",
            "_CMDLINE": "provider --password=hunter2",
        })
        .to_string(),
        journal_line_with_priority(
            "mutator_canonical_runtime_inheritance_checked chat=private-chat outcome=failed elapsed_ms=5700 reason=private.example",
            "1770000123459000",
            "3",
        ),
        journal_line_with_priority(
            "mutator_chat_startup_completed chat=private-chat elapsed_ms=28300",
            "1770000123460000",
            "3",
        ),
        journal_line_with_priority(
            "mutator_agent_ready chat=private-chat elapsed_ms=6200 provider=private-provider",
            "1770000123460500",
            "3",
        ),
        journal_line(
            "mutator_agent_sandbox_catalog_built elapsed_ms=99 chat_logs=4",
            "1770000123461000",
        ),
        journal_line(
            "mutator_vm_baseline_inheritance_checked outcome=secret elapsed_ms=12",
            "1770000123462000",
        ),
        journal_line(
            "mutator_chat_host_started elapsed_ms=1 elapsed_ms=2",
            "1770000123463000",
        ),
    ]
    .join("\n");

    let (projected, value) = safe_feed_now(records.as_bytes(), mutator_records.as_bytes());
    assert_eq!(value["schema"], 2);
    assert_eq!(value["omitted_records"], 5);
    assert_eq!(value["window_seconds"], DIAGNOSTIC_SAFE_WINDOW_SECONDS);
    assert_eq!(value["window_end_unix_ms"], 1_770_000_200_000_u64);
    assert_eq!(
        value["window_start_unix_ms"],
        1_770_000_200_000_u64 - 900_000
    );
    assert_eq!(
        value["events"],
        json!([
            {
                "timestamp_unix_ms": 1_770_000_123_455_u64,
                "level": "info",
                "event": "mutator_agent_sandbox_catalog_built",
                "metrics": {
                    "elapsed_ms": 21_034,
                    "chat_logs": 952,
                    "worktree_storages": 4,
                },
            },
            {
                "timestamp_unix_ms": 1_770_000_123_456_u64,
                "level": "warn",
                "event": "render_failed",
            },
            {
                "timestamp_unix_ms": 1_770_000_123_458_u64,
                "level": "info",
                "event": "application_crash_capsule_completed",
            },
            {
                "timestamp_unix_ms": 1_770_000_123_459_u64,
                "level": "error",
                "event": "mutator_canonical_runtime_inheritance_checked",
                "metrics": {
                    "elapsed_ms": 5_700,
                    "outcome": "failed",
                },
            },
            {
                "timestamp_unix_ms": 1_770_000_123_460_u64,
                "level": "info",
                "event": "mutator_chat_startup_completed",
                "metrics": {
                    "elapsed_ms": 28_300,
                },
            },
            {
                "timestamp_unix_ms": 1_770_000_123_460_u64,
                "level": "info",
                "event": "mutator_agent_ready",
                "metrics": {
                    "elapsed_ms": 6_200,
                },
            }
        ])
    );
    for secret in [
        "private.example",
        "also-private",
        "Private banking",
        "do-not-copy",
        "hunter2",
        "/home/person",
        "seeddesk::compositor",
        "0123456789abcdef",
        "private-app",
        "private-chat",
        "provider --password",
        "private-provider",
    ] {
        assert!(
            !projected.contains(secret),
            "safe diagnostics leaked discarded text: {secret}"
        );
    }
}

/// Safe diagnostics emit only the wait duration and known failure class for a lost chat
/// host—stripping chat IDs and guardian text, and dropping lines with unknown classes rather than
/// forwarding them.
#[test]
fn safe_diagnostics_keep_only_the_wait_and_class_of_a_lost_chat_host() {
    let mutator_records = [
        journal_line(
            "mutator_guardian_recovery_failed elapsed_ms=2003 outcome=host_missing chat=0123456789abcdef0123456789abcdef retry_ms=1000 authorized=true reason=\"recover chat host: /home/person/private\"",
            "1770000123455000",
        ),
        journal_line(
            "mutator_guardian_recovery_failed elapsed_ms=4 outcome=busy chat=0123456789abcdef0123456789abcdef",
            "1770000123456000",
        ),
        journal_line(
            "mutator_guardian_recovery_failed elapsed_ms=4 chat=0123456789abcdef0123456789abcdef",
            "1770000123457000",
        ),
    ]
    .join("\n");
    let (projected, value) = safe_feed_now(b"", mutator_records.as_bytes());
    assert_eq!(value["omitted_records"], 2);
    assert_eq!(
        value["events"],
        json!([{
            "timestamp_unix_ms": 1_770_000_123_455_u64,
            "level": "error",
            "event": "mutator_guardian_recovery_failed",
            "metrics": {"elapsed_ms": 2003, "outcome": "host_missing"},
        }])
    );
    for secret in ["0123456789abcdef", "/home/person", "recover chat host"] {
        assert!(!projected.contains(secret), "{secret} in {projected}");
    }
}

#[test]
fn an_optional_diagnostic_query_distinguishes_no_matches_from_an_error() {
    use std::os::unix::process::ExitStatusExt;

    // This is the status/output policy, independent of how quickly a
    // subprocess is scheduled inside the production command deadline.
    for (status, stdout, stderr, expected) in [
        (0, "records", "", Some("records")),
        (1, "", "", Some("")),
        (1, "", "journal-unavailable", None),
        (1, "unexpected output", "", None),
        (2, "", "", None),
    ] {
        let output = BoundedCommandOutput {
            status: std::process::ExitStatus::from_raw(status << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        };
        let result = optional_journal_output_for_diagnostics(output, "diagnostic query");
        if let Some(expected) = expected {
            assert_eq!(result.unwrap(), expected.as_bytes());
        } else {
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("diagnostic query"), "{error}");
            if !stderr.is_empty() {
                assert!(error.contains(stderr), "{error}");
            }
        }
    }
}

#[test]
fn a_signalled_diagnostic_query_is_never_an_empty_observation() {
    use std::os::unix::process::ExitStatusExt;

    let output = BoundedCommandOutput {
        status: std::process::ExitStatus::from_raw(libc::SIGTERM),
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    let error = optional_journal_output_for_diagnostics(output, "signalled query").unwrap_err();
    assert!(
        format!("{error:#}").contains("signalled query"),
        "{error:#}"
    );
}

#[test]
fn a_journal_request_can_leave_routine_records_out() {
    let credential = "a".repeat(32);
    let arguments =
        |options: &[&str]| journal_client_args("Find why File Explorer stopped", options);
    // Exclusions keep the order they were written in and may stand on
    // either side of a named end.
    let parsed = arguments(&[
        "--exclude=mutator_pointer_axis",
        "--ending-seconds-ago=600",
        "--exclude=\"event\":\"application_x11_abstract_fallback\"",
    ])
    .unwrap();
    let DiagnosticSourceRequest::Journal {
        exclude,
        window_end: DiagnosticWindowEnd::At { .. },
        ..
    } = &parsed
    else {
        panic!("the exclusions or the end did not reach the request: {parsed:?}");
    };
    assert_eq!(
        exclude,
        &vec![
            "mutator_pointer_axis".to_owned(),
            "\"event\":\"application_x11_abstract_fallback\"".to_owned(),
        ]
    );
    let encoded = diagnostic_portal_request(&credential, &parsed).unwrap();
    assert!(String::from_utf8(encoded.clone())
        .unwrap()
        .contains("\"exclude\":[\"mutator_pointer_axis\","));
    assert_eq!(
        parse_authenticated_diagnostic_request(&encoded, &credential).unwrap(),
        parsed
    );

    // Every exclusion is something a person can read on the card.
    assert_journal_text_filter_refusals("Find why File Explorer stopped", "--exclude");
    assert!(arguments(&[
        "--exclude=a",
        "--exclude=b",
        "--ending-seconds-ago=1",
        "--ending-seconds-ago=2"
    ])
    .is_err());

    assert_eq!(
        journal_filter_pattern(
            &[],
            &["a.b (c)".to_owned(), "mutator_pointer_axis".to_owned()]
        ),
        r"(?s)^(?!.*(?:a\.b \(c\)|mutator_pointer_axis))"
    );

    // Newest-first output comes back in time order, a multi-line entry
    // stays whole, and an entry journalctl let through is still left out
    // if its printed form holds an excluded text.
    let newest_first = b"t3 seeddesk[1]: third\n  continued\n  and continued\n\
t2 seeddesk[1]: mutator_pointer_axis rows=1\nt1 seeddesk[1]: first\n";
    assert_eq!(
        String::from_utf8(journal_entries_kept(
            newest_first,
            &[],
            &["mutator_pointer_axis".to_owned()]
        ))
        .unwrap(),
        "t1 seeddesk[1]: first\nt3 seeddesk[1]: third\n  continued\n  and continued\n"
    );
    assert!(journal_entries_kept(b"", &[], &["x".to_owned()]).is_empty());
    assert!(journal_entries_kept(b"t1 x\n", &[], &["x".to_owned()]).is_empty());

    assert_eq!(diagnostic_exclusions_label(&[]), "");
    assert_eq!(
        diagnostic_exclusions_label(&["a".to_owned()]),
        ", leaving out every line containing \u{201c}a\u{201d}"
    );
    assert_eq!(
        diagnostic_exclusions_label(&["a".to_owned(), "b".to_owned(), "c".to_owned()]),
        ", leaving out every line containing \u{201c}a\u{201d}, \u{201c}b\u{201d} or \u{201c}c\u{201d}"
    );
}

#[test]
fn a_journal_request_can_keep_only_the_lines_it_names() {
    let credential = "a".repeat(32);
    let arguments =
        |options: &[&str]| journal_client_args("Find why the repair chat stalled", options);
    // Kept texts keep their order and mix with exclusions and a named end.
    let parsed = arguments(&[
        "--only=0123abcd",
        "--exclude=could not read archived",
        "--ending-seconds-ago=600",
        "--only=merge_repair",
    ])
    .unwrap();
    let DiagnosticSourceRequest::Journal {
        exclude,
        only,
        window_end: DiagnosticWindowEnd::At { .. },
        ..
    } = &parsed
    else {
        panic!("the kept texts or the end did not reach the request: {parsed:?}");
    };
    assert_eq!(
        only,
        &vec!["0123abcd".to_owned(), "merge_repair".to_owned()]
    );
    assert_eq!(exclude, &vec!["could not read archived".to_owned()]);
    let encoded = diagnostic_portal_request(&credential, &parsed).unwrap();
    assert!(String::from_utf8(encoded.clone())
        .unwrap()
        .contains("\"only\":[\"0123abcd\",\"merge_repair\"]"));
    assert_eq!(
        parse_authenticated_diagnostic_request(&encoded, &credential).unwrap(),
        parsed
    );

    // Every kept text is something a person can read on the card.
    assert_journal_text_filter_refusals("Find why the repair chat stalled", "--only");

    // The largest request a client may make still fits the frame.
    let quotes = "\"".repeat(DIAGNOSTIC_JOURNAL_TEXT_MAX_BYTES);
    let largest = DiagnosticSourceRequest::Journal {
        since_seconds: DIAGNOSTIC_RAW_MAX_WINDOW_SECONDS,
        max_bytes: DIAGNOSTIC_RAW_MAX_BYTES,
        reason: "\u{1f50e}".repeat(DIAGNOSTIC_REASON_MAX_CHARS),
        window_end: DiagnosticWindowEnd::At {
            unix_seconds: u64::MAX,
        },
        exclude: vec![quotes.clone(); DIAGNOSTIC_JOURNAL_MAX_EXCLUSIONS],
        only: vec![quotes; DIAGNOSTIC_JOURNAL_MAX_KEPT_TEXTS],
    };
    assert!(diagnostic_portal_request(&credential, &largest).is_ok());

    assert_eq!(
        journal_filter_pattern(&["a.b".to_owned(), "c".to_owned()], &[]),
        r"(?s)^(?=.*(?:a\.b|c))"
    );
    assert_eq!(
        journal_filter_pattern(&["chat=7".to_owned()], &["noise".to_owned()]),
        r"(?s)^(?=.*(?:chat=7))(?!.*(?:noise))"
    );

    // An entry is kept for a text anywhere in it, continuation lines
    // included, and an exclusion still wins over a kept text.
    let newest_first = b"t4 seeddesk[1]: chat=7 noise\nt3 seeddesk[1]: third\n  for chat=7\n\
t2 seeddesk[1]: unrelated\nt1 seeddesk[1]: chat=7 first\n";
    assert_eq!(
        String::from_utf8(journal_entries_kept(
            newest_first,
            &["chat=7".to_owned()],
            &["noise".to_owned()]
        ))
        .unwrap(),
        "t1 seeddesk[1]: chat=7 first\nt3 seeddesk[1]: third\n  for chat=7\n"
    );
    assert!(journal_entries_kept(b"t1 other\n", &["x".to_owned()], &[]).is_empty());

    assert_eq!(diagnostic_kept_texts_label(&[]), "");
    assert_eq!(
        diagnostic_kept_texts_label(&["a".to_owned(), "b".to_owned()]),
        ", keeping only lines containing \u{201c}a\u{201d} or \u{201c}b\u{201d}"
    );
}

#[test]
fn raw_diagnostic_requests_are_authenticated_bounded_and_strict() {
    let credential = "a".repeat(32);
    let request = DiagnosticSourceRequest::Journal {
        since_seconds: 30,
        max_bytes: 4096,
        reason: "Correlate the last failed reload".to_owned(),
        window_end: DiagnosticWindowEnd::Now {},
        exclude: Vec::new(),
        only: Vec::new(),
    };
    let encoded = diagnostic_portal_request(&credential, &request).unwrap();
    assert_eq!(
        parse_authenticated_diagnostic_request(&encoded, &credential).unwrap(),
        request
    );
    assert!(parse_authenticated_diagnostic_request(&encoded, &"b".repeat(32)).is_err());
    let incident = "0123456789abcdef0123456789abcdef";
    let capsule = DiagnosticSourceRequest::ApplicationCrash {
        incident_id: incident.to_owned(),
        max_bytes: 8192,
        reason: "Inspect this frozen application crash".to_owned(),
    };
    assert_eq!(
        parse_diagnostic_args(&[
            "capsule",
            incident,
            "8192",
            "Inspect this frozen application crash",
        ])
        .unwrap(),
        capsule
    );
    assert_eq!(
        parse_authenticated_diagnostic_request(
            &diagnostic_portal_request(&credential, &capsule).unwrap(),
            &credential,
        )
        .unwrap(),
        capsule
    );

    // The shape this client has always been called with keeps meaning
    // exactly what it did, and a request that says nothing about its end
    // still travels as one that ends at itself.
    assert_eq!(
        parse_diagnostic_args(&["journal", "30", "4096", "Correlate the last failed reload"])
            .unwrap(),
        request
    );
    let without_end = raw_diagnostic_frame(
        &credential,
        r#"{"version":1,"request":{"source":"journal","since_seconds":30,"max_bytes":4096,"reason":"Correlate the last failed reload"}}"#,
    );
    assert_eq!(
        parse_authenticated_diagnostic_request(without_end.as_bytes(), &credential).unwrap(),
        request
    );
    assert_eq!(encoded, without_end.into_bytes());
    assert!(String::from_utf8(
        diagnostic_portal_request(
            &credential,
            &DiagnosticSourceRequest::Journal {
                since_seconds: 30,
                max_bytes: 4096,
                reason: "Correlate the last failed reload".to_owned(),
                window_end: DiagnosticWindowEnd::At {
                    unix_seconds: 1_780_000_000,
                },
                exclude: Vec::new(),
                only: Vec::new(),
            },
        )
        .unwrap()
    )
    .unwrap()
    .contains("\"window_end\":{\"end\":\"at\",\"unix_seconds\":1780000000}"));
    for refused in [
        ["journal", "901", "1", "too broad"],
        ["capsule", "../escape", "8192", "escape"],
        ["build", "../secret", "1024", "escape"],
        [
            "build",
            "unexpected-repair.patch",
            "1024",
            "wrong source kind",
        ],
    ] {
        assert!(
            parse_diagnostic_args(&refused).is_err(),
            "{refused:?} was accepted"
        );
    }
    assert!(validate_diagnostic_reason(&"x".repeat(DIAGNOSTIC_REASON_MAX_CHARS + 1)).is_err());
    assert!(validate_diagnostic_reason("review \u{202e}safe").is_err());

    let unknown = raw_diagnostic_frame(
        &credential,
        r#"{"version":1,"request":{"source":"safe","extra":true}}"#,
    );
    assert!(parse_authenticated_diagnostic_request(unknown.as_bytes(), &credential).is_err());
}

#[test]
fn safe_diagnostics_keep_every_step_of_a_preview_press() {
    let snapshot_prepared = json!({
        "fields": {
            "event": "generation_snapshot_prepared",
            "applications": 36,
            "copy_ms": 412,
            "identity_ms": 96,
            "compare_ms": 3,
        }
    })
    .to_string();
    let broker = journal_line_with_priority(&snapshot_prepared, "1770000123445000", "6");
    let steps = [
        (PreviewStep::Queued, 3, true),
        (PreviewStep::Checked, 41, true),
        (PreviewStep::Validated, 120, true),
        (PreviewStep::Named, 55, true),
        (PreviewStep::Published, 812, true),
        (PreviewStep::Activated, 930, false),
        (PreviewStep::Finished, 1_960, false),
        (PreviewStep::Answered, 1_966, false),
    ];
    let mut mutator = steps
        .iter()
        .enumerate()
        .map(|(index, (step, elapsed_ms, succeeded))| {
            let line = preview_step_line(
                "private-chat",
                *step,
                Duration::from_millis(*elapsed_ms),
                *succeeded,
            );
            journal_line(
                &line,
                &(1_770_000_123_400_000_u64 + index as u64 * 10_000).to_string(),
            )
        })
        .collect::<Vec<_>>();
    // A step's outcome is one of its own words, a step without one never
    // carries one, and a step that needs one never omits it.
    for refused in [
        "mutator_preview_published chat=private-chat elapsed_ms=5 outcome=inherited",
        "mutator_preview_checked chat=private-chat elapsed_ms=5 outcome=failed",
        "mutator_preview_finished chat=private-chat elapsed_ms=5",
    ] {
        mutator.push(journal_line(refused, "1770000123450000"));
    }
    let (projected, value) = safe_feed_now(broker.as_bytes(), mutator.join("\n").as_bytes());
    assert!(!projected.contains("private-chat"), "{projected}");
    assert_eq!(value["omitted_records"], 3);
    let step = |event: &str, at: u64, level: &str, metrics: Value| {
        json!({
            "timestamp_unix_ms": at,
            "level": level,
            "event": event,
            "metrics": metrics,
        })
    };
    assert_eq!(
        value["events"],
        json!([
            step("mutator_preview_queued", 1_770_000_123_400, "info", json!({"elapsed_ms": 3})),
            step("mutator_preview_checked", 1_770_000_123_410, "info", json!({"elapsed_ms": 41})),
            step("mutator_preview_validated", 1_770_000_123_420, "info", json!({"elapsed_ms": 120})),
            step("mutator_preview_named", 1_770_000_123_430, "info", json!({"elapsed_ms": 55})),
            step(
                "mutator_preview_published",
                1_770_000_123_440,
                "info",
                json!({"elapsed_ms": 812, "outcome": "succeeded"}),
            ),
            {
                "timestamp_unix_ms": 1_770_000_123_445_u64,
                "level": "info",
                "event": "generation_snapshot_prepared",
            },
            step(
                "mutator_preview_activated",
                1_770_000_123_450,
                "error",
                json!({"elapsed_ms": 930, "outcome": "failed"}),
            ),
            step(
                "mutator_preview_finished",
                1_770_000_123_460,
                "error",
                json!({"elapsed_ms": 1_960, "outcome": "failed"}),
            ),
            step(
                "mutator_preview_answered",
                1_770_000_123_470,
                "error",
                json!({"elapsed_ms": 1_966, "outcome": "failed"}),
            ),
        ])
    );
}

#[test]
fn the_safe_feed_can_be_aimed_at_an_earlier_window_without_changing_its_old_shape() {
    seeddesk_test_seal::seal_test!();
    let temporary = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    clock.advance(Duration::from_millis(20_900));
    let credential = "a".repeat(32);

    // The one-word request keeps meaning the feed ending at itself, and
    // still travels as the bytes it always has.
    let ending_now = parse_diagnostic_args(&["safe"]).unwrap();
    assert_eq!(
        ending_now,
        DiagnosticSourceRequest::Safe {
            window_end: DiagnosticWindowEnd::Now {},
        }
    );
    let encoded = diagnostic_portal_request(&credential, &ending_now).unwrap();
    let bare = raw_diagnostic_frame(&credential, r#"{"version":1,"request":{"source":"safe"}}"#);
    assert_eq!(encoded, bare.into_bytes());

    clock.advance(Duration::from_millis(200));
    let now_seconds = now_unix_ms() / 1000;
    let hour_ago = format!("{DIAGNOSTIC_WINDOW_END_AGO_ARGUMENT}3600");
    let aimed = parse_diagnostic_args(&["safe", hour_ago.as_str()]).unwrap();
    let DiagnosticSourceRequest::Safe {
        window_end: DiagnosticWindowEnd::At { unix_seconds },
    } = aimed
    else {
        panic!("an aimed safe feed names its end");
    };
    assert_eq!(unix_seconds, now_seconds - 3600);
    assert_eq!(
        parse_authenticated_diagnostic_request(
            &diagnostic_portal_request(&credential, &aimed).unwrap(),
            &credential,
        )
        .unwrap(),
        aimed
    );

    // The same limits the raw journal window has: an end in the past,
    // within the retained month, named at most once.
    let too_old = format!(
        "{DIAGNOSTIC_WINDOW_END_AGO_ARGUMENT}{}",
        DIAGNOSTIC_RAW_MAX_WINDOW_AGE_SECONDS + 60
    );
    let zero_ago = format!("{DIAGNOSTIC_WINDOW_END_AGO_ARGUMENT}0");
    let sixty_ago = format!("{DIAGNOSTIC_WINDOW_END_AGO_ARGUMENT}60");
    let two_min_ago = format!("{DIAGNOSTIC_WINDOW_END_AGO_ARGUMENT}120");
    for refused in [
        &["safe", zero_ago.as_str()][..],
        &["safe", too_old.as_str()],
        &["safe", sixty_ago.as_str(), two_min_ago.as_str()],
        &["safe", "later"],
    ] {
        assert!(
            parse_diagnostic_args(refused).is_err(),
            "{refused:?} was accepted"
        );
    }
    let future = raw_diagnostic_frame(
        &credential,
        &format!(
            "{{\"version\":1,\"request\":{{\"source\":\"safe\",\"window_end\":{{\"end\":\"at\",\"unix_seconds\":{}}}}}}}",
            now_seconds + 3600
        ),
    );
    assert!(parse_authenticated_diagnostic_request(future.as_bytes(), &credential).is_err());

    // The bounds the feed reads are the bounds it reports.
    let window = ResolvedDiagnosticWindow::resolve(
        DIAGNOSTIC_SAFE_WINDOW_SECONDS,
        DiagnosticWindowEnd::At {
            unix_seconds: 1_780_000_000,
        },
        1_780_003_600_000,
    );
    assert_eq!(
        window.bounds_arguments(),
        vec![
            "--since=@1779999100".to_owned(),
            "--until=@1780000000".to_owned()
        ]
    );
    let feed = safe_diagnostic_feed_from_journals(b"", b"", window, window.start_unix_ms).unwrap();
    let value: Value = serde_json::from_str(&feed).unwrap();
    assert_eq!(value["window_start_unix_ms"], 1_779_999_100_000_u64);
    assert_eq!(value["window_end_unix_ms"], 1_780_000_000_000_u64);
    assert_eq!(value["events"], json!([]));

    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("validation.log");
    seeddesk_atomic_file::write(&log, "bounded build output\n").unwrap();
    seeddesk_atomic_file::write(
        directory.path().join("unexpected-repair-newer.patch"),
        "private source diff\n",
    )
    .unwrap();
    assert_eq!(latest_diagnostic_log(directory.path()).unwrap(), log);
}

#[test]
fn historical_diagnostic_logs_are_read_from_a_bounded_tail() {
    let (_temporary, workspace, validation) = test_validation_log_dir(73);
    let path = validation.join("large-validation.log");
    let mut file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.set_len(DIAGNOSTIC_CAPTURE_MAX_BYTES as u64 + 4096)
        .unwrap();
    file.seek(io::SeekFrom::End(-4)).unwrap();
    file.write_all(b"TAIL").unwrap();
    drop(file);

    let snapshot = capture_build_log(&workspace, "large-validation.log", 4).unwrap();
    assert_eq!(snapshot.content, "TAIL");
    assert!(snapshot.truncated);
    assert_eq!(snapshot.bytes, 4);
}

#[test]
fn historical_diagnostic_log_cuts_validate_and_omit_split_utf8_characters() {
    let (_temporary, workspace, validation) = test_validation_log_dir(73);
    let path = validation.join("utf8-validation.log");
    for character in ["é", "€", "😀"] {
        for cut in 1..character.len() {
            let mut bytes = vec![b'a'; DIAGNOSTIC_CAPTURE_MAX_BYTES + 4096];
            let start = 4096 - cut;
            bytes[start..start + character.len()].copy_from_slice(character.as_bytes());
            let end = bytes.len();
            bytes[end - 4..].copy_from_slice(b"TAIL");
            assert!(std::str::from_utf8(&bytes).is_ok());
            seeddesk_atomic_file::write(&path, &bytes).unwrap();
            let snapshot = capture_build_log(&workspace, "utf8-validation.log", 128).unwrap();
            assert!(snapshot.content.ends_with("TAIL"));
            assert!(snapshot.truncated);
            assert!(snapshot.bytes <= 128);
            let tail = diagnostic_tail_at_utf8_boundary(bytes[4093..].to_vec(), 3).unwrap();
            assert_eq!(tail, bytes[start + character.len()..]);
            // An invalid crossing sequence still refuses the source.
            bytes[start] = 0xff;
            seeddesk_atomic_file::write(&path, &bytes).unwrap();
            assert!(capture_build_log(&workspace, "utf8-validation.log", 128).is_err());
        }
    }
}

#[test]
fn application_crash_capsules_require_an_immutable_bounded_file_tree() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o750)).unwrap();
    let incident = root.path().join(TEST_CHAT_ID);
    let evidence = write_crash_capsule_dir(&incident, b"first private line\nlast private line\n");

    let snapshot = capture_capsule_as_self(root.path(), TEST_CHAT_ID, 18).unwrap();
    assert_eq!(snapshot.content, "last private line\n");
    assert!(snapshot.truncated);

    fs::set_permissions(&evidence, fs::Permissions::from_mode(0o660)).unwrap();
    assert!(capture_capsule_as_self(root.path(), TEST_CHAT_ID, 18).is_err());
    fs::set_permissions(&evidence, fs::Permissions::from_mode(0o640)).unwrap();
    fs::remove_file(&evidence).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", &evidence).unwrap();
    assert!(capture_capsule_as_self(root.path(), TEST_CHAT_ID, 18).is_err());
}

/// The broker names an incident before its recorder thread has published
/// the directory, so a capsule asked for at once is waited for rather than
/// refused as missing.
#[test]
fn an_application_crash_capsule_published_a_moment_later_is_waited_for() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o750)).unwrap();
    let incident = root.path().join(TEST_CHAT_ID);
    let clock = seeddesk_core::clock::harness::HarnessClock::install(root.path());
    let reader = {
        let root = root.path().to_owned();
        thread::spawn(move || capture_capsule_as_self(&root, TEST_CHAT_ID, 64))
    };
    // The capsule is published only once the reader is provably waiting
    // for it: a reader that refused the missing incident at once never
    // looks at its deadline again.
    let deadline = test_deadline(Duration::from_secs(30));
    assert!(clock.still_waiting(APPLICATION_CRASH_CAPSULE, &|| {
        seeddesk_test_seal::hang_guard::remaining(deadline)
    }));
    let publisher = {
        let incident = incident.clone();
        thread::spawn(move || {
            let staging = incident.with_extension("staging");
            write_crash_capsule_dir(&staging, b"frozen evidence\n");
            fs::rename(&staging, &incident).unwrap();
        })
    };
    publisher.join().unwrap();
    let snapshot = reader.join().unwrap();
    assert_eq!(snapshot.unwrap().content, "frozen evidence\n");
}

#[test]
fn a_vm_viewer_launch_is_bound_to_one_validated_chat_host() {
    let chat = "0123456789abcdef0123456789abcdef";
    let request = VmScreenWindowRequest {
        chat: chat.to_owned(),
        title: "Show the chat's name on the VM viewer".to_owned(),
        host: test_host_descriptor(chat, "i-42-viewer.sock", 42),
    };
    let encoded = serde_json::to_vec(&request).unwrap();
    assert_eq!(decode_vm_screen_window_request(&encoded).unwrap(), request);

    // The name only titles the window, so it arrives as the one bounded
    // line a chat title always is, whatever the request carried.
    let unruly = VmScreenWindowRequest {
        title: "  two\nlines  ".to_owned(),
        ..request.clone()
    };
    let decoded = decode_vm_screen_window_request(&serde_json::to_vec(&unruly).unwrap()).unwrap();
    assert_eq!(decoded.title, "two lines");

    let mismatched = VmScreenWindowRequest {
        chat: "abcdef0123456789abcdef0123456789".to_owned(),
        ..request
    };
    let error =
        decode_vm_screen_window_request(&serde_json::to_vec(&mismatched).unwrap()).unwrap_err();
    assert!(error.to_string().contains("identity does not match"));
}

#[track_caller]
fn claude_usage_rig(chat_id: u64, turn_active: bool) -> HostTestRig {
    let mut rig = HostTestRig::single(chat_id);
    install_running_claude_with_session(&mut rig.runtime, 1);
    claude_client_mut(&mut rig.runtime).turn_active = turn_active;
    rig
}

#[track_caller]
fn fail_claude_session_limit(runtime: &mut ChatHostRuntime) -> UsageLimitWait {
    runtime.core.fail_turn_for_usage(
        1,
        Backend::Claude,
        UsageLimitWindowKind::Session,
        "You've hit your session limit",
    );
    runtime.core.usage_limit.expect("the exhausted turn waits")
}

#[track_caller]
fn publish_claude_session_room(runtime: &ChatHostRuntime, observed_unix_ms: u64) {
    let mut snapshot = UsageSnapshot::default();
    snapshot.claude.record_reading(
        vec![UsageWindow {
            label: CLAUDE_SESSION_LABEL.to_owned(),
            scope: None,
            used_percent: 0,
            resets_at_unix_ms: None,
        }],
        observed_unix_ms.saturating_add(1),
    );
    runtime.usage_store.publish(&snapshot).unwrap();
}

fn runner_turn_active(runtime: &ChatHostRuntime) -> Option<bool> {
    runtime
        .host
        .session
        .runner
        .as_ref()
        .map(|runner| runner.client.turn_active())
}

#[track_caller]
fn step_transaction_until(
    runtime: &mut ChatHostRuntime,
    provider_pid: u32,
    mut advance: impl FnMut(&mut ChatHostRuntime) -> anyhow::Result<()>,
    done: impl Fn(&ChatHostRuntime) -> bool,
    context: &str,
) {
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_LOADED_PROCESS_DEADLINE);
    while !done(runtime) {
        advance(runtime).unwrap();
        if done(runtime) {
            return;
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "{context}"
        );
        await_provider_exit(provider_pid, deadline);
    }
}

#[track_caller]
fn step_diagnostic_until(
    runtime: &mut ChatHostRuntime,
    provider_pid: u32,
    done: impl Fn(&ChatHostRuntime) -> bool,
    context: &str,
) {
    step_transaction_until(
        runtime,
        provider_pid,
        ChatHostRuntime::advance_diagnostic_transaction,
        done,
        context,
    );
}

#[track_caller]
fn step_prepared_chat_until(
    runtime: &mut ChatHostRuntime,
    provider_pid: u32,
    done: impl Fn(&ChatHostRuntime) -> bool,
    context: &str,
) {
    step_transaction_until(
        runtime,
        provider_pid,
        ChatHostRuntime::advance_prepared_chat_transaction,
        done,
        context,
    );
}

#[track_caller]
fn queued_item_count(rig: &HostTestRig, target_item: &str) -> usize {
    rig.queued()
        .iter()
        .filter(|record| record.item() == Some(target_item))
        .count()
}

#[track_caller]
fn paused_diagnostic_rig(
    chat_id: u64,
    request_id: &str,
    private_bytes: &str,
) -> (
    HostTestRig,
    u32,
    DurableDiagnosticRequest,
    mpsc::Receiver<DiagnosticPortalDecision>,
) {
    let mut rig = HostTestRig::single(chat_id);
    let provider_pid = install_running_claude_with_session(&mut rig.runtime, 7);
    let (reply, answer) = mpsc::sync_channel(1);
    let durable = install_test_diagnostic_request(
        &mut rig.runtime,
        request_id,
        "diagnose the failed launch",
        private_bytes,
        true,
        None,
        reply,
    );
    (rig, provider_pid, durable, answer)
}

#[track_caller]
fn prepared_chat_rig(
    chat_id: u64,
    request_id: &str,
    agent: ChatAgent,
    opening: &str,
    requester_paused: bool,
    wait_deadline_unix_ms: Option<u64>,
) -> (
    HostTestRig,
    DurablePreparedChatRequest,
    mpsc::Receiver<PrepareChatPortalDecision>,
) {
    let mut rig = HostTestRig::single(chat_id);
    let (reply, answer) = mpsc::sync_channel(1);
    let durable = install_test_prepared_chat_request(
        &mut rig.runtime,
        request_id,
        agent,
        opening,
        requester_paused,
        wait_deadline_unix_ms,
        reply,
    );
    (rig, durable, answer)
}

#[track_caller]
fn running_prepared_chat_rig(
    chat_id: u64,
    request_id: &str,
    agent: ChatAgent,
    opening: &str,
    deadline_expired: bool,
) -> (
    HostTestRig,
    u32,
    DurablePreparedChatRequest,
    mpsc::Receiver<PrepareChatPortalDecision>,
) {
    let mut rig = HostTestRig::single(chat_id);
    let provider_pid = install_running_claude_with_session(&mut rig.runtime, 7);
    let (reply, answer) = mpsc::sync_channel(1);
    let wait_deadline_unix_ms = deadline_expired.then(|| now_unix_ms().saturating_sub(1));
    let durable = install_test_prepared_chat_request(
        &mut rig.runtime,
        request_id,
        agent,
        opening,
        false,
        wait_deadline_unix_ms,
        reply,
    );
    (rig, provider_pid, durable, answer)
}

#[track_caller]
fn queued_instructions_for_item(store: &ChatStore, chat: &str, target_item: &str) -> Vec<String> {
    store
        .read_chat_queued(chat)
        .unwrap()
        .into_iter()
        .filter_map(|record| match record {
            QueuedMessageRecord::Instruction { item, text, .. } if item == target_item => {
                Some(text)
            }
            _ => None,
        })
        .collect()
}

fn diagnostic_decision_command(
    request_id: &str,
    digest: String,
    decision: DiagnosticDecisionWire,
) -> ChatHostWireCommand {
    ChatHostWireCommand::DiagnosticDecision {
        diagnostic_request_id: request_id.to_owned(),
        digest,
        decision,
    }
}

fn prepared_chat_decision_command(
    request_id: &str,
    decision: PreparedChatDecisionWire,
) -> ChatHostWireCommand {
    ChatHostWireCommand::PreparedChatDecision {
        prepared_chat_request_id: request_id.to_owned(),
        decision,
    }
}

#[test]
fn usage_wait_does_not_claim_recovery_or_stop_a_provider_that_woke_itself() {
    let mut rig = claude_usage_rig(872, true);
    let runtime = &mut rig.runtime;
    let wait = fail_claude_session_limit(runtime);
    let count = runtime.core.messages.len();
    runtime.merge_indicator_observed = true;
    runtime.merge_indicator = None;
    for _ in 0..10 {
        assert!(!runtime.poll_usage_limit());
        assert_eq!(runtime.core.usage_limit, Some(wait));
        assert_eq!(runtime.core.messages.len(), count);
        let runner = runtime.host.session.runner.as_ref().unwrap();
        assert!(!runner.termination_started());
        assert!(runner.client.turn_active());
        assert_eq!(runtime.host.session.durable_pending_message_count(), 0);
    }
    let reply = runtime.host.apply(
        &mut runtime.core,
        test_host_request(
            "12345678-1234-4234-8234-123456789abc",
            HostCommand::Stop { explicit: true },
        ),
    );
    assert!(matches!(
        reply,
        HostCommandReply::Applied(HostCommandOutcome::Stopped)
    ));
    assert!(runtime.core.usage_limit.is_none());
    assert!(!runtime.poll_usage_limit());
    assert_eq!(runtime.host.session.durable_pending_message_count(), 0);
}

#[test]
fn a_capacity_wait_reaches_the_provider_again_once_its_retry_clock_runs_out() {
    let mut rig = claude_usage_rig(841, false);
    let runtime = &mut rig.runtime;
    let detail = "Selected model is at capacity. Please try a different model.";
    let window = runtime
        .core
        .provider_wait_window(None, detail)
        .expect("a busy provider is a wait");
    runtime
        .core
        .fail_turn_for_usage(1, Backend::Claude, window, detail);
    assert_eq!(runtime.core.status, ChatStatus::CapacityLimited);
    let wait = runtime.core.usage_limit.expect("the refused turn waits");

    // Nothing fences this chat, so only its own clock is left to hold the
    // retry back — and the first step of the ladder has not run out.
    runtime.merge_indicator_observed = true;
    runtime.merge_indicator = None;
    runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
    runtime.poll_usage_limit();
    assert_eq!(runtime.core.usage_limit, Some(wait));
    assert_eq!(runtime.core.status, ChatStatus::CapacityLimited);
    assert_eq!(runtime.host.session.durable_pending_message_count(), 0);

    // Wind the same wait back past its own delay. Nothing else about the
    // chat changes, so the clock is the only thing that let it through.
    runtime.core.usage_limit = Some(UsageLimitWait {
        observed_unix_ms: wait
            .observed_unix_ms
            .saturating_sub(MODEL_CAPACITY_RETRY_STEP.as_millis() as u64 + 1),
        ..wait
    });
    runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
    assert!(runtime.poll_usage_limit());
    assert_eq!(
        runtime.core.usage_limit, None,
        "the turn the retry opened retires the wait"
    );
    assert_eq!(runner_turn_active(runtime), Some(true));
    assert!(
        runtime.core.messages.iter().any(|message| message
            .text
            .contains("This chat is trying the provider again")),
        "the conversation says why it started moving again"
    );
}

/// When resuming after a usage wait on another account, Claude CLI immediately closes a synthetic
/// turn reporting its predecessor's unfinished background task without calling the model; the chat
/// must still auto-continue instead of waiting for user input.
#[test]
fn a_turn_the_resumed_claude_cli_closes_by_itself_leaves_the_continuation_owed() {
    let mut rig = claude_usage_rig(874, false);
    let runtime = &mut rig.runtime;
    let wait = fail_claude_session_limit(runtime);

    // What the resumed process writes for that notice: a successful
    // result with no model call in front of it.
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .client
        .handle_message(
            json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "", "num_turns": 1, "duration_api_ms": 0,
                "total_cost_usd": 0.0}),
            &mut runtime.core,
            874,
            1,
        )
        .unwrap();
    assert_eq!(
        runtime.core.usage_limit,
        Some(wait),
        "a turn the model never saw does not end the wait"
    );
    assert_eq!(runtime.core.status, ChatStatus::UsageLimited);
    assert!(!runtime
        .core
        .messages
        .iter()
        .any(|message| message.text.contains("continued automatically")));

    publish_claude_session_room(runtime, wait.observed_unix_ms);
    runtime.merge_indicator_observed = true;
    runtime.merge_indicator = None;
    runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
    assert!(runtime.poll_usage_limit());
    assert_eq!(runtime.core.usage_limit, None);
    assert_eq!(runner_turn_active(runtime), Some(true));
    assert_eq!(
        continuations(runtime),
        1,
        "the provider receives the continuation the wait owed"
    );
    assert!(runtime.core.messages.iter().any(|message| message
        .text
        .contains("This chat is trying the provider again")));
}

#[test]
fn usage_capacity_restarts_the_exact_turn_only_after_the_merge_fence_allows_it() {
    let (_temporary, mut runtime, wait) = usage_limited_claude_with_room_again(839);

    runtime.merge_indicator = Some(ChatMergeIndicator::Queued);
    assert!(!runtime.poll_usage_limit());
    assert_eq!(runtime.core.usage_limit, Some(wait));
    assert_eq!(runtime.host.session.durable_pending_message_count(), 0);
    assert_eq!(runner_turn_active(&runtime), Some(false));

    runtime.merge_indicator = Some(ChatMergeIndicator::Conflict);
    runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
    assert!(runtime.poll_usage_limit());
    assert_eq!(runtime.core.usage_limit, None);
    assert_eq!(runtime.core.status, ChatStatus::Waiting);
    assert_eq!(runner_turn_active(&runtime), Some(true));
    assert_eq!(
        continuations(&runtime),
        1,
        "the provider receives one durable continuation after the returned conflict"
    );

    claude_client_mut(&mut runtime).turn_active = false;
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .delivery_in_flight = None;
    runtime.core.usage_limit = Some(wait);
    runtime.core.status = ChatStatus::UsageLimited;
    assert!(runtime.poll_usage_limit());
    assert_eq!(runtime.core.usage_limit, None);
    assert!(matches!(
        &runtime.core.status,
        ChatStatus::Failed(detail) if detail.contains("will not be replayed automatically")
    ));
}

#[track_caller]
fn usage_limited_claude_with_room_again(
    chat_id: u64,
) -> (tempfile::TempDir, ChatHostRuntime, UsageLimitWait) {
    let mut rig = claude_usage_rig(chat_id, false);
    let wait = fail_claude_session_limit(&mut rig.runtime);
    publish_claude_session_room(&rig.runtime, wait.observed_unix_ms);
    rig.runtime.merge_indicator_observed = true;
    (rig.temporary, rig.runtime, wait)
}

fn continuations(runtime: &ChatHostRuntime) -> usize {
    runtime
        .core
        .messages
        .iter()
        .filter(|message| {
            message.speaker == Speaker::Instruction && message.text == USAGE_LIMIT_CONTINUATION
        })
        .count()
}

/// When a chat takes new user work after landing earlier commits and hits the session limit, the
/// Canon/Active badge describes that earlier landing and must not block auto-continuation once
/// usage returns.
#[test]
fn a_chat_that_worked_on_after_its_landing_continues_when_usage_returns() {
    for stage in [ChatMergeIndicator::Canon, ChatMergeIndicator::Active] {
        let (_temporary, mut runtime, _wait) = usage_limited_claude_with_room_again(873);
        runtime.merge_indicator = Some(stage);
        assert!(runtime.poll_usage_limit(), "{stage:?}");
        assert_eq!(runtime.core.usage_limit, None, "{stage:?}");
        assert_eq!(runner_turn_active(&runtime), Some(true), "{stage:?}");
        assert_eq!(continuations(&runtime), 1, "{stage:?}");
    }
}

/// While an unapproved preview of this chat's commit is running, auto-continuation is held so the
/// chat cannot move its worktree past what is being judged; approving the preview lifts the hold.
#[test]
fn a_preview_the_person_is_judging_holds_the_usage_continuation() {
    let (_temporary, mut runtime, wait) = usage_limited_claude_with_room_again(875);
    runtime.merge_indicator = Some(ChatMergeIndicator::Active);
    runtime.host.session.candidate = Some(test_candidate(
        &runtime.host.session.workspace,
        Some("preview".to_owned()),
        None,
    ));
    assert!(runtime.previewing_own_commit());
    assert!(!runtime.poll_usage_limit());
    assert_eq!(runtime.core.usage_limit, Some(wait));
    assert_eq!(runtime.core.status, ChatStatus::UsageLimited);
    assert_eq!(continuations(&runtime), 0);

    runtime.host.session.candidate.as_mut().unwrap().approved = true;
    assert!(!runtime.previewing_own_commit());
    runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
    assert!(runtime.poll_usage_limit());
    assert_eq!(runtime.core.usage_limit, None);
    assert_eq!(continuations(&runtime), 1);
}

/// Handing work over for merge during a usage wait accepts it as-is and durably retires the wait,
/// so neither landing nor transcript replay resumes the interrupted turn.
#[test]
fn handing_work_over_during_a_usage_wait_retires_the_wait() {
    let (_temporary, mut runtime, _wait) = usage_limited_claude_with_room_again(876);
    assert_eq!(runtime.core.status, ChatStatus::UsageLimited);
    runtime.retire_provider_wait_for_handover();
    assert_eq!(runtime.core.usage_limit, None);
    assert_eq!(runtime.core.status, ChatStatus::Ready);
    assert!(runtime
        .core
        .messages
        .iter()
        .any(|message| message.text.contains("won't carry on by itself")));
    let store = &runtime.host.session.ownership.store;
    let replayed = crate::open_chat_log(&store.log_path(&runtime.host.session.workspace.identity))
        .unwrap()
        .unwrap();
    assert_eq!(
        replayed.usage_limit, None,
        "the retirement is in the durable log"
    );

    runtime.merge_indicator = Some(ChatMergeIndicator::Canon);
    assert!(!runtime.poll_usage_limit());
    assert_eq!(continuations(&runtime), 0);
    // Retiring again, as a second handover would, records nothing more.
    let count = runtime.core.messages.len();
    runtime.retire_provider_wait_for_handover();
    assert_eq!(runtime.core.messages.len(), count);
}

#[test]
fn provider_ready_cannot_bypass_the_usage_limit_merge_fence() {
    let mut rig = claude_usage_rig(838, false);
    let runtime = &mut rig.runtime;
    let wait = fail_claude_session_limit(runtime);
    let reply = runtime.host.apply(
        &mut runtime.core,
        test_host_request(
            "12345678-1234-4234-8234-123456789abc",
            HostCommand::Instruction {
                text: "Resolve the returned merge conflict.".to_owned(),
            },
        ),
    );
    assert!(matches!(
        reply,
        HostCommandReply::Applied(ref outcome) if outcome.accepted()
    ));
    assert_eq!(runtime.host.session.durable_pending_message_count(), 1);

    runtime.merge_indicator_observed = true;
    runtime.merge_indicator = Some(ChatMergeIndicator::Queued);
    // This is the provider-ready callback racing a frontend snapshot that
    // says the merge journey has moved beyond Conflict.
    runtime.core.status = ChatStatus::Ready;
    runtime.tick();

    assert_eq!(runtime.core.usage_limit, Some(wait));
    assert_eq!(runtime.core.status, ChatStatus::UsageLimited);
    assert_eq!(runtime.host.session.durable_pending_message_count(), 1);
    assert_eq!(runner_turn_active(runtime), Some(false));

    claude_client_mut(runtime).turn_active = true;
    runtime.core.status = ChatStatus::Waiting;
    assert!(runtime.poll_usage_limit());
    assert_eq!(runtime.core.usage_limit, Some(wait));
    assert_eq!(runtime.core.status, ChatStatus::UsageLimited);
    assert!(runtime
        .host
        .session
        .runner
        .as_ref()
        .is_some_and(|runner| runner.stream_ended));
}

#[test]
fn diagnostic_wait_deadline_reaps_provider_but_keeps_private_card_and_bytes() {
    let mut rig = HostTestRig::single(831);
    let provider_pid = install_running_claude_with_session(&mut rig.runtime, 7);
    let request_id = "9e3f7ca2-3b70-4a47-8e2d-6f8192a3b4c5";
    let (reply, answer) = mpsc::sync_channel(1);
    install_test_diagnostic_request(
        &mut rig.runtime,
        request_id,
        "reading the compositor's own record of the failure",
        "mutator_chat_created chat=1\n",
        false,
        None,
        reply,
    );
    let durable = rig
        .runtime
        .pending_diagnostic
        .as_mut()
        .unwrap()
        .durable
        .as_mut()
        .unwrap();
    // A deadline no later than its request has passed by the time
    // anything reads it.
    durable.wait_deadline_unix_ms = durable.requested_unix_ms;
    rig.store
        .write_diagnostic_request(&durable.source_chat, durable)
        .unwrap();
    let expected_snapshot = durable.snapshot.clone();

    step_diagnostic_until(
        &mut rig.runtime,
        provider_pid,
        |runtime| runtime.host.session.runner.is_none(),
        "the diagnostic wait deadline did not reap its provider",
    );

    assert!(matches!(
        answer.try_recv(),
        Ok(DiagnosticPortalDecision::Paused { request_id: paused }) if paused == request_id
    ));
    let retained = rig
        .runtime
        .pending_diagnostic
        .as_ref()
        .and_then(|pending| pending.durable.as_ref())
        .expect("the provider deadline withdrew the durable diagnostic card");
    assert!(retained.requester_paused());
    assert_eq!(retained.snapshot, expected_snapshot);
    assert!(!foreign_process_runs(provider_pid as i32));
    assert_eq!(
        rig.store
            .read_diagnostic_request(&retained.source_chat)
            .unwrap()
            .unwrap(),
        *retained
    );
}

#[test]
fn a_late_share_resumes_the_exact_request_once_with_its_frozen_bytes() {
    let request_id = "bf519ec4-5d92-4c69-804f-8192a3b4c5d6";
    let private_bytes = " exact private journal bytes\r\nwith a\ttab and escape \u{1b}\n";
    let (mut rig, provider_pid, durable, answer) =
        paused_diagnostic_rig(833, request_id, private_bytes);
    let digest = durable.snapshot.digest.clone();

    step_diagnostic_until(
        &mut rig.runtime,
        provider_pid,
        |runtime| runtime.host.session.runner.is_none(),
        "the paused diagnostic requester was not reaped",
    );
    assert!(!foreign_process_runs(provider_pid as i32));
    rig.runtime.provider_queue_recovery_needed = true;
    assert!(
        !rig.runtime.recover_pending_provider_if_due() && rig.runtime.host.session.runner.is_none(),
        "durable provider work restarted before the diagnostic card was answered"
    );

    // Nothing is released before the person's press.
    assert!(rig.runtime.pending_diagnostic.is_some());
    assert!(rig.queued().is_empty());

    let response = rig.answer(
        "d1519ec4-5d92-4c69-804f-8192a3b4c5d6",
        diagnostic_decision_command(
            request_id,
            digest.clone(),
            DiagnosticDecisionWire::ShareOnce,
        ),
    );
    assert!(response.ok, "{response:?}");
    assert!(matches!(
        answer.try_recv(),
        Ok(DiagnosticPortalDecision::DecisionRecorded { request_id: decided })
            if decided == request_id
    ));

    step_diagnostic_until(
        &mut rig.runtime,
        provider_pid,
        |runtime| runtime.pending_diagnostic.is_none(),
        "the late Share once outcome did not reach the durable conversation",
    );
    assert!(rig
        .store
        .read_diagnostic_request(&durable.source_chat)
        .unwrap()
        .is_none());
    let continuation_item = diagnostic_continuation_item(request_id);
    let matching =
        queued_instructions_for_item(&rig.store, &durable.source_chat, &continuation_item);
    assert_eq!(matching.len(), 1);
    assert!(matching[0].contains(&digest));
    let encoded_snapshot = matching[0]
        .split_once("\n\n")
        .expect("the trusted continuation has no encoded snapshot")
        .1;
    assert_eq!(
        String::from_utf8(crate::vm_bridge::decode_base64(encoded_snapshot).unwrap()).unwrap(),
        durable.snapshot.content,
        "the durable outbox altered the exact frozen UTF-8 bytes"
    );

    // The request UUID is spent after that one outcome. Even another
    // press naming it cannot enqueue the bytes a second time.
    let replay = rig.answer(
        "e2519ec4-5d92-4c69-804f-8192a3b4c5d6",
        diagnostic_decision_command(request_id, digest, DiagnosticDecisionWire::ShareOnce),
    );
    assert!(!replay.ok, "a spent diagnostic request was shared again");
    assert_eq!(queued_item_count(&rig, &continuation_item), 1);
}

#[test]
fn a_late_deny_resumes_the_exact_request_without_releasing_frozen_bytes() {
    let request_id = "cf62afd5-6ea3-4d7a-9150-92a3b4c5d6e7";
    let private_bytes = "private bytes that denial must never release\n";
    let (mut rig, provider_pid, durable, answer) =
        paused_diagnostic_rig(834, request_id, private_bytes);

    step_diagnostic_until(
        &mut rig.runtime,
        provider_pid,
        |runtime| runtime.host.session.runner.is_none(),
        "the requester was not reaped",
    );
    let response = rig.answer(
        "d062afd5-6ea3-4d7a-9150-92a3b4c5d6e7",
        diagnostic_decision_command(
            request_id,
            durable.snapshot.digest.clone(),
            DiagnosticDecisionWire::Deny,
        ),
    );
    assert!(response.ok, "{response:?}");
    assert!(
        rig.runtime.denied_diagnostic_turn.is_none(),
        "a denial from the reaped turn fenced unrelated diagnostics in its resumed turn"
    );
    assert!(matches!(
        answer.try_recv(),
        Ok(DiagnosticPortalDecision::DecisionRecorded { request_id: decided })
            if decided == request_id
    ));

    step_diagnostic_until(
        &mut rig.runtime,
        provider_pid,
        |runtime| runtime.pending_diagnostic.is_none(),
        "the late denial did not reach the durable conversation",
    );
    let continuation_item = diagnostic_continuation_item(request_id);
    let matching =
        queued_instructions_for_item(&rig.store, &durable.source_chat, &continuation_item);
    assert_eq!(matching.len(), 1);
    assert!(matching[0].contains("denied this exact snapshot"));
    assert!(!matching[0].contains(private_bytes));
    assert!(rig
        .store
        .read_diagnostic_request(&durable.source_chat)
        .unwrap()
        .is_none());

    let replay = rig.answer(
        "e162afd5-6ea3-4d7a-9150-92a3b4c5d6e7",
        diagnostic_decision_command(
            request_id,
            durable.snapshot.digest,
            DiagnosticDecisionWire::Deny,
        ),
    );
    assert!(!replay.ok, "a spent diagnostic denial was recorded again");
    assert_eq!(queued_item_count(&rig, &continuation_item), 1);
}

/// Proposals on the asking chat's work must name only its own branch and commit (matching its
/// card); validation rejects foreign/unknown branches, invalid commits, cards omitting the start
/// location, and legacy children not created at the card's commit.
#[test]
fn a_proposal_on_a_chats_work_starts_only_on_its_own_chat_where_its_card_said() {
    let (_rig, mut durable, _answer) = prepared_chat_rig(
        824,
        "0b8e0944-0f1e-4a2b-8c3d-4e5f60718293",
        ChatAgent::Mixed,
        "Take one part of my work.",
        false,
        None,
    );
    let source = durable.source_chat.clone();
    let branch_from = PreparedChatBranchFrom {
        branch: format!("mutator/{source}/chat-824"),
        commit: "a".repeat(40),
    };
    durable.branch_from = Some(branch_from.clone());
    durable.consent.branch_from = Some(branch_from.clone());
    validate_durable_prepared_chat_request(&durable, &source).unwrap();

    let mut unshown = durable.clone();
    unshown.consent.branch_from = None;
    let mut foreign = durable.clone();
    let mut no_chat = durable.clone();
    let mut bad_commit = durable.clone();
    for (request, branch, commit) in [
        (
            &mut foreign,
            "mutator/fedcba9876543210fedcba9876543210/chat-1",
            "a".repeat(40),
        ),
        (&mut no_chat, "agent/example-mainbranch", "a".repeat(40)),
        (
            &mut bad_commit,
            branch_from.branch.as_str(),
            "not a commit".to_owned(),
        ),
    ] {
        let named = PreparedChatBranchFrom {
            branch: branch.to_owned(),
            commit,
        };
        request.branch_from = Some(named.clone());
        request.consent.branch_from = Some(named);
    }
    for (what, request) in [
        ("a card that hides it", &unshown),
        ("another chat's branch", &foreign),
        ("no chat's branch", &no_chat),
        ("an invalid commit", &bad_commit),
    ] {
        assert!(
            validate_durable_prepared_chat_request(request, &source).is_err(),
            "{what} was accepted"
        );
    }

    // The press measures the chats from the asking chat's own base; the
    // card's commit, which they start on, stays in the request.
    let created_with_base = |base_oid: &str, base_branch: &str| {
        let mut created = durable.clone();
        created.state = DurablePreparedChatState::Create {
            chat_id: 30,
            target_identity: prepared_chat_target_identity(&source, &created.request_id),
            target_base_oid: base_oid.to_owned(),
            target_base_branch: base_branch.to_owned(),
        };
        created
    };
    validate_durable_prepared_chat_request(
        &created_with_base(&"b".repeat(40), "agent/example-mainbranch"),
        &source,
    )
    .unwrap();
    // A press an earlier Mutator recorded made them children based on
    // the card's branch and commit, and still finishes that way.
    validate_durable_prepared_chat_request(
        &created_with_base(&branch_from.commit, &branch_from.branch),
        &source,
    )
    .unwrap();
    assert!(
        validate_durable_prepared_chat_request(
            &created_with_base(&"b".repeat(40), &branch_from.branch),
            &source,
        )
        .is_err(),
        "children created off the card's commit were accepted"
    );
}

#[test]
fn prepare_chat_deadline_reaps_the_provider_but_keeps_the_durable_card() {
    let request_id = "0b8e0944-0f1e-4a2b-8c3d-4e5f60718292";
    let (mut rig, provider_pid, durable, answer) = running_prepared_chat_rig(
        822,
        request_id,
        ChatAgent::Mixed,
        "Continue the independent investigation.",
        // Already passed: the helper dates its request a second back.
        true,
    );

    step_prepared_chat_until(
        &mut rig.runtime,
        provider_pid,
        |runtime| runtime.host.session.runner.is_none(),
        "the expired Prepare-chat provider was not synchronously reaped",
    );

    assert!(matches!(
        answer.try_recv(),
        Ok(PrepareChatPortalDecision::Paused { request_id: paused }) if paused == request_id
    ));
    let pending = rig
        .runtime
        .pending_prepared_chat
        .as_ref()
        .expect("the deadline withdrew the trusted card");
    assert!(pending.durable.requester_paused());
    assert_eq!(pending.durable.opening, durable.opening);
    assert_eq!(pending.durable.request_id, request_id);
    assert_eq!(rig.runtime.core.status, ChatStatus::Ready);
    assert_eq!(rig.runtime.core.background_tasks, 0);
    assert!(!foreign_process_runs(provider_pid as i32));
    let stored = rig
        .store
        .read_prepared_chat_request(&durable.source_chat)
        .unwrap()
        .expect("the deadline removed the durable transaction");
    assert!(stored.requester_paused());
    assert!(stored.awaiting_wire().is_some());
}

#[test]
fn prepare_chat_deadline_and_decision_race_commits_one_transaction() {
    let request_id = "5ab14e88-4a5f-4e6f-a071-829304152637";
    let (mut rig, provider_pid, durable, answer) = running_prepared_chat_rig(
        826,
        request_id,
        ChatAgent::chosen(AgentModel::CodexSol),
        "Take the exact late-decision work into its own chat.",
        true,
    );

    // The deadline tick wins first and starts reaping the provider. The
    // person's decision arriving before that reap completes remains a
    // valid transition of the same durable UUID.
    rig.runtime.advance_prepared_chat_transaction().unwrap();
    assert!(rig
        .runtime
        .pending_prepared_chat
        .as_ref()
        .is_some_and(|pending| pending.durable.requester_paused()));
    assert!(matches!(
        answer.try_recv(),
        Ok(PrepareChatPortalDecision::Paused { request_id: paused }) if paused == request_id
    ));
    let command = prepared_chat_decision_command(
        request_id,
        PreparedChatDecisionWire::Create { chat_id: 18 },
    );
    assert!(
        rig.answer("6ab14e88-4a5f-4e6f-a071-829304152637", command.clone())
            .ok
    );
    assert!(
        rig.runtime.snapshot(None).pending_prepared_chat.is_none(),
        "a committed decision must clear every frontend's card projection immediately"
    );
    // A second window can retry the exact decision after its first reply
    // is lost; it does not create another chat.
    assert!(
        rig.answer("7ab14e88-4a5f-4e6f-a071-829304152637", command)
            .ok
    );

    step_prepared_chat_until(
        &mut rig.runtime,
        provider_pid,
        |runtime| runtime.pending_prepared_chat.is_none(),
        "the deadline/decision transaction did not finish reaping",
    );
    assert!(!foreign_process_runs(provider_pid as i32));
    let target = prepared_chat_target_identity(&durable.source_chat, request_id);
    let continuation_item = prepared_chat_continuation_item(request_id);
    assert_eq!(
        rig.store
            .scan_chat_logs()
            .unwrap()
            .into_iter()
            .filter(|(identity, _)| identity == &target)
            .count(),
        1
    );
    assert_eq!(
        queued_instructions_for_item(&rig.store, &durable.source_chat, &continuation_item).len(),
        1
    );
}

/// Catalog discovery walks a directory snapshot in bounded slices, taking seconds to wrap around to
/// newly published chats; for a chat this window just pressed to prepare, read_awaited_chats
/// watches for it directly by derived name instead.
#[test]
fn a_chat_this_window_pressed_for_is_read_by_name_rather_than_waited_for() {
    let (_temporary, repository, store) = prepared_repo();
    let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(&repository).unwrap();

    // A catalog the window has not listed yet, large enough that one
    // traversal offers it over several passes.
    let known = BTreeSet::new();
    for index in 0..(MAX_SHARED_CHAT_LOG_OPENS_PER_POLL * 3 + 3) {
        let identity = format!("{index:032x}");
        assert!(is_chat_identity(&identity));
        seeddesk_atomic_file::write(store.log_path(&identity), "").unwrap();
    }

    let source = "0123456789abcdef0123456789abcdef";
    let request_id = "26f3b1d8-9c2a-4f7e-8b51-0a4d6e8f1c39";
    let identity = prepared_chat_target_identity(source, request_id);
    let scan = |store: &ChatStore, known: &BTreeSet<String>| {
        store
            .scan_unknown_chat_logs(
                known,
                &BTreeSet::new(),
                None,
                MAX_SHARED_CHAT_LOG_OPENS_PER_POLL,
            )
            .unwrap()
            .logs
    };
    // The traversal is already offering the store as it was listed
    // before the press.
    assert_eq!(
        scan(&store, &known).len(),
        MAX_SHARED_CHAT_LOG_OPENS_PER_POLL
    );

    create_parent_prepared_chat(
        &repository,
        &store,
        17,
        "Take the second half of the plan and implement it.",
        &identity,
        &base_oid,
        &base_branch,
        source,
    )
    .unwrap();

    // The press knows the exact name the host publishes, so one read
    // answers, and the request stops being watched for once listed.
    let ready = read_awaited_chats(
        &store,
        vec![identity.clone()],
        seeddesk_core::clock::behaviour(),
        load_chat_catalog_entry,
    );
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].identity, identity);
    let AwaitedChatRead::Loaded(loaded) = &ready[0].read else {
        panic!("the awaited chat was not read by its name");
    };
    assert_eq!(loaded.log.header.uuid, identity);

    // Without that read the same chat costs more than one bounded pass,
    // which is the wait this exists to remove.
    let mut passes = 0;
    loop {
        let found = scan(&store, &known);
        passes += 1;
        if found.iter().any(|(candidate, _)| candidate == &identity) {
            break;
        }
        assert!(
            passes < 64,
            "the sliced traversal never reached the prepared chat"
        );
    }
    assert!(
        passes > 1,
        "the traversal saw the new chat on its first pass, so this store never proved the wait"
    );

    // A chat the traversal has already delivered is dropped rather than
    // read again, and one that never arrives is given up on its deadline
    // instead of being probed forever.
    let mut awaited = BTreeMap::from([(
        identity.clone(),
        AWAITED_CHAT.now() + AWAITED_CHAT_PROBE_LIFETIME,
    )]);
    let mut catalogued = BTreeSet::new();
    catalogued.insert(identity.clone());
    expire_awaited_chats(
        &mut awaited,
        |id| catalogued.contains(id),
        AWAITED_CHAT.now(),
    );
    assert!(awaited.is_empty(), "an adopted chat is still being watched");

    let never = prepared_chat_target_identity(source, "26f3b1d8-9c2a-4f7e-8b51-0a4d6e8f1c3a");
    let absent = read_awaited_chats(
        &store,
        vec![never.clone()],
        seeddesk_core::clock::behaviour(),
        load_chat_catalog_entry,
    );
    assert!(matches!(absent[0].read, AwaitedChatRead::Absent));
    let deadline = AWAITED_CHAT.now();
    let mut awaited = BTreeMap::from([(never.clone(), deadline)]);
    expire_awaited_chats(&mut awaited, |id| known.contains(id), deadline);
    assert!(
        awaited.is_empty(),
        "a chat that never arrived is watched for forever"
    );
}

/// Preparing a chat immediately links its transcript and spawned-by marker into the store view
/// mounted by agent sandboxes (rather than waiting for the next launch), and crash-recovery replays
/// that rewrite the marker link the new one.
#[test]
fn a_prepared_chat_is_shown_to_agents_the_moment_it_is_created() {
    let (_temporary, repository, store) = prepared_repo();
    let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(&repository).unwrap();
    let source = TEST_CHAT_ID;
    let identity = prepared_chat_target_identity(source, "7c1d2e3f-4a5b-4c6d-8e7f-90a1b2c3d4e5");
    let prepare = || {
        create_parent_prepared_chat(
            &repository,
            &store,
            18,
            "Read what the chats this one prepared are doing.",
            &identity,
            &base_oid,
            &base_branch,
            source,
        )
        .unwrap()
    };
    let view = store
        .shared_state_directory
        .join(AGENT_CHAT_VIEW_DIRECTORY_NAME);
    let shown = |name: String, stored: PathBuf| {
        let linked = fs::symlink_metadata(view.join(&name))
            .unwrap_or_else(|error| panic!("{name} is not in the agent view: {error}"));
        let stored = fs::symlink_metadata(stored).unwrap();
        assert_eq!(
            (linked.dev(), linked.ino()),
            (stored.dev(), stored.ino()),
            "{name} links something other than the store's file"
        );
    };

    assert_eq!(prepare(), identity);
    shown(
        format!("{identity}{CHAT_LOG_SUFFIX}"),
        store.log_path(&identity),
    );
    shown(
        format!("{identity}{CHAT_SPAWNED_BY_SUFFIX}"),
        store.spawned_by_path(&identity),
    );

    fs::remove_file(store.spawned_by_path(&identity)).unwrap();
    assert_eq!(prepare(), identity);
    shown(
        format!("{identity}{CHAT_SPAWNED_BY_SUFFIX}"),
        store.spawned_by_path(&identity),
    );
}

#[test]
fn deterministic_prepare_chat_creation_recovers_each_crash_boundary_exactly_once() {
    let (_temporary, repository, store) = prepared_repo();
    let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(&repository).unwrap();
    let source = TEST_CHAT_ID;
    let request_id = "4fa03d77-3f4e-4d5e-9f60-718293041526";
    let identity = prepared_chat_target_identity(source, request_id);
    let opening = "Recover this exact dormant opening after a crash.";

    for pass in 0..3 {
        assert_eq!(
            create_parent_prepared_chat(
                &repository,
                &store,
                17,
                opening,
                &identity,
                &base_oid,
                &base_branch,
                source,
            )
            .unwrap(),
            identity
        );
        // Pass 1 deletes the spawned-by marker to simulate a crash between publishing the chat and
        // writing the marker; crash-recovery replay must restore it.
        assert_eq!(
            store.read_chat_spawned_by(&identity).as_deref(),
            Some(source),
            "pass {pass}"
        );
        if pass == 0 {
            fs::remove_file(store.spawned_by_path(&identity)).unwrap();
        }
    }
    assert_eq!(
        store
            .scan_chat_logs()
            .unwrap()
            .into_iter()
            .filter(|(candidate, _)| candidate == &identity)
            .count(),
        1
    );
    assert_eq!(
        store.read_chat_prepared_state(&identity),
        PreparedMessagesRead::Loaded(vec![opening.to_owned()])
    );
    assert!(create_parent_prepared_chat(
        &repository,
        &store,
        17,
        "A conflicting opening must not replace the committed one.",
        &identity,
        &base_oid,
        &base_branch,
        source,
    )
    .is_err());
    // A descent is written once and never rewritten, so a later
    // preparation naming a different parent leaves the recorded one
    // standing rather than moving the chat under another.
    note_chat_descent(
        &store,
        &identity,
        Some(PreparedChatOrigin::Chat(OTHER_CHAT_ID)),
    );
    assert_eq!(
        store.read_chat_spawned_by(&identity).as_deref(),
        Some(source)
    );
}

#[test]
fn the_repository_command_line_client_is_republished_at_its_stable_name() {
    let (_temporary, _repository, store) = prepared_repo();
    let source = _temporary.path().join("mutator-build");
    seeddesk_atomic_file::write(&source, b"first generation").unwrap();
    fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
    let published = publish_repository_command_line_client(&store, &source).unwrap();
    assert_eq!(
        published,
        store
            .shared_state_directory
            .join(REPOSITORY_COMMAND_LINE_CLIENT_NAME)
    );
    assert_eq!(fs::read(&published).unwrap(), b"first generation");
    assert_ne!(
        fs::metadata(&published).unwrap().permissions().mode() & 0o111,
        0
    );
    seeddesk_atomic_file::write(&source, b"second generation").unwrap();
    assert_eq!(
        publish_repository_command_line_client(&store, &source).unwrap(),
        published
    );
    assert_eq!(fs::read(&published).unwrap(), b"second generation");
    let plain = _temporary.path().join("not-a-program");
    seeddesk_atomic_file::write(&plain, b"words").unwrap();
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(publish_repository_command_line_client(&store, &plain).is_err());
}

#[track_caller]
fn fill_command_line_shelf(repository: &Path, store: &ChatStore, opening: &str) -> Vec<String> {
    let first = prepare_cli_chat(
        repository,
        store,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        opening,
    )
    .unwrap();
    let mut shelf = vec![first.clone()];
    for filler in 1..MAX_UNOPENED_COMMAND_LINE_CHATS {
        let identity = format!("{filler:032x}");
        fs::copy(store.log_path(&first), store.log_path(&identity)).unwrap();
        store.write_chat_command_line_origin(&identity).unwrap();
        store
            .write_chat_prepared(&identity, &[opening.to_owned()])
            .unwrap();
        shelf.push(identity);
    }
    shelf
}

fn staged_provider_dir(common: &Path, identity: &str, model: AgentModel) -> PathBuf {
    common
        .join("seeddesk/mutator-provider-state")
        .join(identity)
        .join(model.context_key())
}

#[track_caller]
fn assert_store_leaks_nothing(store: &ChatStore, needle: &[u8], context: &str) {
    for entry in fs::read_dir(&store.directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            assert!(
                !fs::read(&path)
                    .unwrap()
                    .windows(needle.len())
                    .any(|window| window == needle),
                "{} {context}",
                path.display()
            );
        }
    }
}

fn test_terminal_fork_request(
    identity: &str,
    repository: &Path,
    session: String,
    model: AgentModel,
    conversation: PathBuf,
    task: &str,
    start: bool,
) -> TerminalForkRequest {
    TerminalForkRequest {
        identity: identity.to_owned(),
        canonical_root: repository.to_path_buf(),
        directory: PathBuf::from("/home/person/project"),
        session,
        model,
        conversation,
        codex_profile: None,
        codex_prefix: None,
        claude_prefix_len: None,
        gemini_app_data: None,
        task: task.to_owned(),
        start,
    }
}

fn application_crash_request(incident_id: &str, build_id: &str) -> ApplicationCrashChatRequest {
    ApplicationCrashChatRequest {
        incident_id: incident_id.to_owned(),
        application_id: "seedterm".to_owned(),
        build_id: build_id.to_owned(),
        process_role: seeddesk_core::application_crash::ApplicationProcessRole::Window,
        outcome: seeddesk_core::application_crash::ApplicationExitOutcome::Signal { signal: 11 },
        occurred_unix_ms: 1_790_000_000_123,
        lifetime_millis: 412,
    }
}

/// A chat committed by an external process is found by the window's own
/// bounded store scan, with no notice, restart, or other help from the
/// writer — the roster route a command-line preparation appears through.
#[test]
fn an_externally_prepared_chat_is_discovered_by_the_bounded_scan() {
    let (_temporary, repository, store) = prepared_repo();
    let external = independently_reopened_chat_store(&store);
    let identity = prepare_cli_chat(
        &repository,
        &external,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        "Appear on the sidebar without a restart.",
    )
    .unwrap();
    let known = BTreeSet::new();
    let found = store.unknown_chat_logs_to_the_end(
        &known,
        &BTreeSet::new(),
        MAX_SHARED_CHAT_LOG_OPENS_PER_POLL,
    );
    assert!(
        found.iter().any(|(candidate, _)| candidate == &identity),
        "the bounded scan never met the externally prepared chat"
    );
}

/// Runaway guard: a full shelf of unopened CLI chats refuses another until one is opened;
/// fill_command_line_shelf fabricates chats so the bound is tested without building real worktrees.
#[test]
fn a_full_shelf_of_unopened_command_line_chats_refuses_another() {
    let (_temporary, repository, store) = prepared_repo();
    let shelf = fill_command_line_shelf(&repository, &store, "Hold a place on the shelf.");
    let first = &shelf[0];
    let refusal = format!(
        "{:#}",
        prepare_cli_chat(
            &repository,
            &store,
            ChatAgent::chosen(AgentModel::ClaudeOpus),
            "One more than the shelf takes.",
        )
        .unwrap_err()
    );
    assert!(refusal.contains("nobody has opened"), "{refusal}");
    // A chat that was opened spent its prepared opening; it stops
    // counting against the guard, whichever way it left the shelf.
    store.write_chat_prepared(first, &[]).unwrap();
    prepare_cli_chat(
        &repository,
        &store,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        "The freed place takes a new chat.",
    )
    .unwrap();
}

/// Archiving an unopened terminal chat gives its place back, though its
/// opening stays; restoring it takes the place again, from the press on.
#[test]
fn archived_command_line_chats_take_no_place_on_the_shelf() {
    let (_temporary, repository, store) = prepared_repo();
    let prepare = || {
        prepare_cli_chat(
            &repository,
            &store,
            ChatAgent::chosen(AgentModel::ClaudeOpus),
            "Hold a place on the shelf.",
        )
    };
    let shelf = fill_command_line_shelf(&repository, &store, "Hold a place on the shelf.");
    let first = shelf[0].clone();
    let refusal = format!("{:#}", prepare().unwrap_err());
    assert!(
        refusal.contains("open or archive some of them"),
        "{refusal}"
    );

    for identity in &shelf {
        store.write_chat_archived(identity, true).unwrap();
    }
    let next = prepare().unwrap();
    assert_eq!(
        test_chat_number(&store, &next),
        test_chat_number(&store, &first) + 1,
        "archived chats are still numbered past"
    );
    assert_archived_shelf_is_untouched(&store, &shelf, "Hold a place on the shelf.");

    for identity in &shelf[1..] {
        store.write_chat_archived(identity, false).unwrap();
    }
    assert!(prepare().is_err(), "a restored chat counts again");

    // A waiting archive or restore is already the chat's state.
    let removal = store
        .claim_workspace_lifecycle(&shelf[1], CrossProcessLockPurpose::WorkspaceRemoval)
        .unwrap()
        .expect("nothing else holds the chat's workspace");
    store.write_chat_archived(&shelf[1], true).unwrap();
    assert!(!store.archived_path(&shelf[1]).exists());
    let freed = prepare().unwrap();
    store.write_chat_prepared(&freed, &[]).unwrap();
    store.write_chat_archived(&shelf[1], false).unwrap();
    assert!(prepare().is_err(), "a waiting restore counts again");
    drop(removal);

    // An opening nobody can read safely counts only while its chat shows.
    let unreadable = store.prepared_path(&shelf[2]);
    fs::remove_file(&unreadable).unwrap();
    std::os::unix::fs::symlink("/nonexistent", &unreadable).unwrap();
    assert!(prepare().is_err(), "a visible unreadable opening counts");
    store.write_chat_archived(&shelf[2], true).unwrap();
    prepare().unwrap();
}

fn test_chat_number(store: &ChatStore, identity: &str) -> u64 {
    open_chat_log_header(&store.log_path(identity))
        .unwrap()
        .expect("the chat is published")
        .chat
}

fn assert_archived_shelf_is_untouched(store: &ChatStore, shelf: &[String], opening: &str) {
    for identity in shelf {
        assert!(store.log_path(identity).exists());
        assert!(store.read_chat_archived(identity));
        assert_eq!(store.read_chat_prepared(identity), [opening]);
    }
}

#[test]
fn codex_terminal_detection_prefers_the_current_thread_over_inherited_claude() {
    let id = OsStr::new(crate::agents::codex_fork_tests::ROOT);
    assert_eq!(
        terminal_provider(Some(id), Some(id), None).unwrap(),
        crate::Backend::Codex
    );
    assert_eq!(
        terminal_provider(None, Some(id), None).unwrap(),
        crate::Backend::Claude
    );
    assert_eq!(
        terminal_provider(None, None, Some(id)).unwrap(),
        crate::Backend::Gemini
    );
    assert_eq!(
        terminal_provider(None, Some(id), Some(id)).unwrap(),
        crate::Backend::Gemini
    );
    assert!(terminal_provider(Some(OsStr::new("malformed")), Some(id), None).is_err());
    assert!(terminal_provider(None, None, Some(OsStr::new("../escape"))).is_err());
    assert!(terminal_provider(None, None, None).is_err());
}

#[test]
fn codex_fork_boundaries_match_both_tool_kinds_and_their_own_calls() {
    use crate::agents::codex_fork_tests::{history, path, put, record, ROOT};
    let identity = "0123456789abcdef0123456789abcdef";
    for (call_type, output_type) in [
        ("function_call", "function_call_output"),
        ("custom_tool_call", "custom_tool_call_output"),
    ] {
        let home = TempDir::new().unwrap();
        let before = [history(ROOT, None, "the whole current investigation"),
            record(3,"response_item",json!({"type":call_type,"call_id":"fork-call","name":"functions.exec","input":"text(await tools.exec_command({cmd: variable}))","arguments":"{\"cmd\":\"wrapper\"}"}))].concat();
        let proof = codex_handoff::Handoff {
            prefix: crate::agents::codex_fork::Prefix::of(&before),
            execution: Some("fork-call".into()),
            nonce: "once".into(),
        };
        let receipt = format!("{identity}\n{}\n", proof.marker(identity));
        put(home.path(), ROOT, &before);
        let source = home.path().join(path(ROOT));
        let mut reader = RecordedConversation::default();
        assert_eq!(
            reader
                .read_more(
                    &source,
                    identity,
                    crate::Backend::Codex,
                    Some((home.path(), &proof))
                )
                .unwrap(),
            None
        );
        let wrong = record(
            4,
            "response_item",
            json!({"type":output_type,"call_id":"other-call","output":receipt}),
        );
        let answer = record(
            5,
            "response_item",
            json!({"type":"message","role":"assistant","content":receipt}),
        );
        let result = record(
            6,
            "response_item",
            json!({"type":output_type,"call_id":"fork-call","output":format!("Script completed\nOutput:\n{receipt}")}),
        );
        let partial = [&wrong[..], &answer, &result[..result.len() - 1]].concat();
        OpenOptions::new()
            .append(true)
            .open(&source)
            .unwrap()
            .write_all(&partial)
            .unwrap();
        assert_eq!(
            reader
                .read_more(
                    &source,
                    identity,
                    crate::Backend::Codex,
                    Some((home.path(), &proof))
                )
                .unwrap(),
            None,
            "partial output is not a boundary"
        );
        let expected = [&before[..], &wrong, &answer, &result].concat();
        let later = record(
            7,
            "response_item",
            json!({"type":"message","role":"assistant","content":"LATER_WORK"}),
        );
        seeddesk_atomic_file::write(&source, [&expected[..], &later].concat()).unwrap();
        assert_eq!(
            reader
                .read_more(
                    &source,
                    identity,
                    crate::Backend::Codex,
                    Some((home.path(), &proof))
                )
                .unwrap(),
            Some(expected.len()),
            "replacement must reset the associated-call scan"
        );
        let copy = await_terminal_fork_copy_as(
            &source,
            identity,
            crate::Backend::Codex,
            Some((home.path(), &proof)),
            &seeddesk_wait::Now,
        )
        .unwrap();
        assert!(copy.whole);
        assert_eq!(copy.conversation, expected);
    }
}

#[test]
fn codex_terminal_fork_stages_ancestry_and_start_before_roster_publication() {
    use crate::agents::codex_fork_tests::{lineage, path, record, LEAF};
    let (_temporary, repository, store, common) = prepared_repo_with_common();
    let profile = TempDir::new().unwrap();
    let earlier = lineage(profile.path());

    let identity = TEST_CHAT_ID;
    let call = record(
        9,
        "response_item",
        json!({"type":"custom_tool_call","call_id":"handoff","input":"mutator-cli --seeddesk-mutator-prepare-chat-cli --fork --start"}),
    );
    crate::agents::codex_fork_tests::put(
        profile.path(),
        LEAF,
        &[earlier.as_slice(), &call].concat(),
    );
    let prefix = codex_handoff::Handoff {
        prefix: crate::agents::codex_fork::discover(profile.path(), LEAF)
            .unwrap()
            .2,
        execution: None,
        nonce: "nonce".into(),
    };
    let result = record(
        10,
        "response_item",
        json!({"type":"custom_tool_call_output","call_id":"handoff","output":format!("{identity}\n{}\n",prefix.marker(identity))}),
    );
    let source = profile.path().join(path(LEAF));
    seeddesk_atomic_file::write(
        &source,
        [
            earlier.clone(),
            call.clone(),
            result,
            record(11, "event_msg", json!({"text":"LATER_WORK"})),
        ]
        .concat(),
    )
    .unwrap();
    let model = AgentModel::first_offered(crate::Backend::Codex);
    let request = TerminalForkRequest {
        directory: PathBuf::from("/terminal/work"),
        codex_profile: Some(profile.path().to_owned()),
        codex_prefix: Some(prefix),
        ..test_terminal_fork_request(
            identity,
            &repository,
            LEAF.into(),
            model,
            source,
            "Continue the implementation, then run the gate.",
            true,
        )
    };
    request.validate(&store).unwrap();
    assert!(!store.log_path(identity).exists());
    complete_terminal_fork(&request, &seeddesk_wait::Now).unwrap();
    assert!(store.log_path(identity).exists());
    assert!(store.take_chat_command_line_start(identity).unwrap());
    assert!(!store.take_chat_command_line_start(identity).unwrap());
    let root = staged_provider_dir(&common, identity, model);
    let staged = crate::agents::codex_fork::staged(&root).unwrap().unwrap();
    let copied = String::from_utf8(fs::read(root.join(staged.path)).unwrap()).unwrap();
    assert!(copied.contains("LEAF_INHERITED") && copied.contains("handoff"));
    assert!(!copied.contains("LATER_WORK"));
    assert_store_leaks_nothing(&store, b"LEAF_INHERITED", "leaked terminal history");
    assert!(store.read_chat_prepared(identity)[0].contains("Codex CLI conversation"));
    let incomplete = TerminalForkRequest {
        identity: "fedcba9876543210fedcba9876543210".into(),
        start: false,
        ..request
    };
    complete_terminal_fork(&incomplete, &seeddesk_wait::Now).unwrap();
    let root = staged_provider_dir(&common, &incomplete.identity, model);
    assert_eq!(
        fs::read(root.join(path(LEAF))).unwrap(),
        [earlier, call].concat(),
        "a missing result never imports subsequent terminal work"
    );
    assert!(store.read_chat_prepared(&incomplete.identity)[0].contains("bounded wait ended"));
    assert!(!store
        .take_chat_command_line_start(&incomplete.identity)
        .unwrap());
}

#[test]
fn a_terminal_start_needs_a_fork_or_a_named_model() {
    let parse = |arguments: &[&str]| {
        parse_prepare_chat_cli_arguments(
            &arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect::<Vec<_>>(),
        )
    };
    let offered = AgentModel::ALL
        .into_iter()
        .find(|model| model.backend() == Some(crate::Backend::Claude))
        .expect("an offered Claude model");
    let chosen = ChatAgent::chosen(offered);
    let key = offered.context_key();
    assert_eq!(
        parse(&[]).unwrap(),
        PrepareChatCliRequest {
            agent: None,
            fork: false,
            start: false
        }
    );
    assert_eq!(
        parse(&[key, "--start"]).unwrap(),
        PrepareChatCliRequest {
            agent: Some(chosen),
            fork: false,
            start: true
        }
    );
    assert_eq!(
        parse(&["--start", "--fork"]).unwrap(),
        PrepareChatCliRequest {
            agent: None,
            fork: true,
            start: true
        }
    );
    let refusal = format!("{:#}", parse(&["--start"]).unwrap_err());
    assert!(refusal.contains("name the model"), "{refusal}");
    let refusal = format!("{:#}", parse(&["--fork", key]).unwrap_err());
    assert!(refusal.contains("leave the model out"), "{refusal}");
    assert!(parse(&[key, key]).is_err());
    assert!(parse(&["--begin"]).is_err());
}

/// A fork keeps the model the conversation's latest real answer ran on,
/// and refuses one no Mutator chat runs on rather than choosing another.
#[test]
fn a_forked_conversation_keeps_the_model_its_latest_answer_ran_on() {
    let answer = |model: &str| {
        format!(
            "{}\n",
            serde_json::json!({"type": "assistant", "message": {"model": model}})
        )
    };
    let mut offered_claude = AgentModel::ALL
        .into_iter()
        .filter(|model| model.backend() == Some(crate::Backend::Claude));
    let latest = offered_claude.next().expect("an offered Claude model");
    let earlier = offered_claude
        .find(|model| *model != latest)
        .expect("a second offered Claude model");
    let other_backend = AgentModel::ALL
        .into_iter()
        .find(|model| model.backend() == Some(crate::Backend::Codex))
        .expect("an offered Codex model");
    let question = "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n";
    let conversation = format!(
        "{question}{}{question}{}{}",
        answer(earlier.id()),
        answer(latest.id()),
        answer("<synthetic>")
    );
    assert_eq!(
        claude_conversation_model(conversation.as_bytes()).unwrap(),
        latest
    );
    assert!(claude_conversation_model(question.as_bytes()).is_err());
    let refusal = format!(
        "{:#}",
        claude_conversation_model(answer("claude-unknown-1").as_bytes()).unwrap_err()
    );
    assert!(refusal.contains("claude-unknown-1"), "{refusal}");
    assert!(claude_conversation_model(answer(other_backend.id()).as_bytes()).is_err());
}

/// The fork and the start request are both in place before the chat can
/// be discovered, the copy lives only in the chat's private provider
/// state, and a chat nobody asked to start has no request.
#[test]
fn a_terminal_fork_is_staged_privately_before_its_chat_appears() {
    let (_temporary, repository, store, common) = prepared_repo_with_common();
    let session = uuid::Uuid::new_v4().to_string();
    let fork = |session: String, start: bool| TerminalChatRequest {
        fork: Some(TerminalConversation {
            session,
            model: AgentModel::ClaudeOpus55,
            conversation: b"terminal conversation".to_vec(),
            codex: None,
            gemini_app_data: None,
        }),
        start,
        preparer: None,
    };
    let identity = prepare_terminal_chat(
        &repository,
        &store,
        ChatAgent::chosen(AgentModel::ClaudeOpus55),
        "Implement it.".to_owned(),
        &fork(session.clone(), true),
    )
    .unwrap();
    let staged =
        staged_provider_dir(&common, &identity, AgentModel::ClaudeOpus55).join("terminal-fork");
    assert_eq!(
        fs::read(staged.join("session")).unwrap(),
        session.as_bytes()
    );
    assert_eq!(
        read_staged_fork_conversation(&common, &identity, AgentModel::ClaudeOpus55),
        b"terminal conversation"
    );
    assert!(store.read_chat_command_line_origin(&identity));
    assert!(store.take_chat_command_line_start(&identity).unwrap());
    assert!(
        !store.take_chat_command_line_start(&identity).unwrap(),
        "a request is spent once"
    );
    assert_store_leaks_nothing(
        &store,
        b"terminal conversation",
        "holds the terminal conversation other chats could read",
    );

    let mismatched = prepare_terminal_chat(
        &repository,
        &store,
        ChatAgent::chosen(AgentModel::ClaudeSonnet),
        "Implement it.".to_owned(),
        &fork(session, false),
    );
    assert!(mismatched.is_err(), "a fork never changes its model");

    let plain = prepare_cli_chat(
        &repository,
        &store,
        ChatAgent::chosen(AgentModel::ClaudeOpus55),
        "Wait for the person.",
    )
    .unwrap();
    assert!(!store.take_chat_command_line_start(&plain).unwrap());
}

fn claude_record(record: Value) -> String {
    format!("{record}\n")
}

fn fork_result_record(identity: &str) -> String {
    claude_record(json!({
        "type": "user",
        "message": {"role": "user", "content": [{
            "tool_use_id": "toolu_fork",
            "type": "tool_result",
            "content": format!("{identity}\nForking this conversation into a Mutator chat."),
            "is_error": false
        }]}
    }))
}

/// The forking turn as Claude Code has it on disk before the result: the
/// person's message, then the whole message that runs the command, which
/// is recorded only once the command has returned.
fn forking_turn() -> String {
    let model = AgentModel::ClaudeOpus55.id();
    [
        claude_record(json!({
            "type": "user",
            "message": {"role": "user", "content": "Make up a story, then fork yourself."}
        })),
        claude_record(json!({
            "type": "assistant",
            "message": {"model": model, "content": [
                {"type": "text", "text": "The keeper's name is Odile Brask."}
            ]}
        })),
        claude_record(json!({
            "type": "assistant",
            "message": {"model": model, "content": [
                {"type": "tool_use", "id": "toolu_fork", "name": "Bash",
                 "input": {"command": "mutator-cli --seeddesk-mutator-prepare-chat-cli --fork"}}
            ]}
        })),
    ]
    .concat()
}

/// Only the fork command's own result ends the copy: a tool result that
/// names the chat, however Claude Code shaped its content, and never the
/// terminal mentioning the chat in its own words or another chat's result.
#[test]
fn only_the_fork_commands_own_result_ends_the_copy() {
    let identity = "0123456789abcdef0123456789abcdef";
    let line = |record: String| record.trim_end().as_bytes().to_vec();
    assert!(records_fork_result(
        &line(fork_result_record(identity)),
        identity
    ));
    let parts = json!({"type": "user", "message": {"content": [{
        "type": "tool_result",
        "content": [{"type": "text", "text": format!("prepared {identity}")}]
    }]}});
    assert!(records_fork_result(parts.to_string().as_bytes(), identity));
    let answer = json!({"type": "assistant", "message": {"content": [
        {"type": "text", "text": format!("The fork is {identity}.")}
    ]}});
    assert!(!records_fork_result(
        answer.to_string().as_bytes(),
        identity
    ));
    let prompt = json!({"type": "user", "message": {"content": format!("look at {identity}")}});
    assert!(!records_fork_result(
        prompt.to_string().as_bytes(),
        identity
    ));
    assert!(!records_fork_result(
        &line(fork_result_record("fedcba9876543210fedcba9876543210")),
        identity
    ));
    assert!(!records_fork_result(
        format!("not a record {identity}").as_bytes(),
        identity
    ));
}

/// The fork copy waits for the fork command's result and stops right after it (excluding later
/// terminal turns); an in-progress JSONL record is ignored until its line completes.
#[test]
fn a_fork_copy_waits_for_and_ends_with_the_fork_commands_own_result() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("session.jsonl");
    let identity = "0123456789abcdef0123456789abcdef";
    let earlier = forking_turn();
    seeddesk_atomic_file::write(&path, &earlier).unwrap();
    let deadline = test_deadline(Duration::from_secs(30));
    let waiter = {
        let path = path.clone();
        thread::spawn(move || {
            await_terminal_fork_copy(&path, identity, &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            })
        })
    };
    let result = fork_result_record(identity);
    let (head, tail) = result.split_at(result.len() / 2);
    let later = claude_record(json!({"type": "assistant", "message": {"content": [
        {"type": "text", "text": format!("Forked into {identity}.")}
    ]}}));
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(head.as_bytes()).unwrap();
    file.write_all(format!("{tail}{later}").as_bytes()).unwrap();
    assert_eq!(
        waiter.join().unwrap().unwrap(),
        TerminalForkCopy {
            conversation: format!("{earlier}{result}").into_bytes(),
            whole: true,
        }
    );
}

/// If the terminal exits or is interrupted before recording the result, the fork still proceeds at
/// timeout with all complete records (dropping any half-written line); a missing conversation fails
/// with no chat.
#[test]
fn a_fork_whose_result_never_comes_takes_the_complete_records_it_has() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("session.jsonl");
    let identity = "0123456789abcdef0123456789abcdef";
    let earlier = forking_turn();
    seeddesk_atomic_file::write(&path, format!("{earlier}{{\"type\":\"assist")).unwrap();
    assert_eq!(
        await_terminal_fork_copy(&path, identity, &seeddesk_wait::Now).unwrap(),
        TerminalForkCopy {
            conversation: earlier.into_bytes(),
            whole: false,
        }
    );
    let gone = directory.path().join("gone.jsonl");
    assert!(await_terminal_fork_copy(&gone, identity, &seeddesk_wait::Now).is_err());
}

/// The forked chat is published only after its copy settles so no window can start it on partial
/// history: before completion there is no chat, then copy, start request, and opening appear
/// together.
#[test]
fn a_forked_chat_is_made_only_once_its_copy_is_settled() {
    let (_temporary, repository, store, common) = prepared_repo_with_common();
    let conversations = TempDir::new().unwrap();
    let path = conversations.path().join("session.jsonl");
    let request = |identity: &str, start| {
        test_terminal_fork_request(
            identity,
            &repository,
            uuid::Uuid::new_v4().to_string(),
            AgentModel::ClaudeOpus55,
            path.clone(),
            "Implement it.",
            start,
        )
    };
    let staged =
        |identity: &str| read_staged_fork_conversation(&common, identity, AgentModel::ClaudeOpus55);
    let whole = request("0123456789abcdef0123456789abcdef", true);
    whole.validate(&store).unwrap();
    assert_eq!(
        serde_json::from_slice::<TerminalForkRequest>(&serde_json::to_vec(&whole).unwrap())
            .unwrap(),
        whole
    );
    assert!(request("not-a-chat", true).validate(&store).is_err());

    let earlier = forking_turn();
    let result = fork_result_record(&whole.identity);
    seeddesk_atomic_file::write(&path, format!("{earlier}{result}")).unwrap();
    assert!(!store.log_path(&whole.identity).exists());
    let deadline = test_deadline(Duration::from_secs(30));
    let identity = complete_terminal_fork(&whole, &|| {
        seeddesk_test_seal::hang_guard::remaining(deadline)
    })
    .unwrap();
    assert_eq!(identity, whole.identity);
    assert_eq!(staged(&identity), format!("{earlier}{result}").into_bytes());
    assert!(store.take_chat_command_line_start(&identity).unwrap());
    let opening = store.read_chat_prepared(&identity);
    assert_eq!(opening.len(), 1);
    assert!(
        opening[0].contains("ends with the fork command that made this chat")
            && opening[0].ends_with("Implement it."),
        "{opening:?}"
    );

    // The conversation names the first chat, never this one: its result
    // does not come, and the chat takes what is recorded and says so.
    let cut_short = request("fedcba9876543210fedcba9876543210", false);
    let identity = complete_terminal_fork(&cut_short, &seeddesk_wait::Now).unwrap();
    assert_eq!(staged(&identity), format!("{earlier}{result}").into_bytes());
    assert!(!store.take_chat_command_line_start(&identity).unwrap());
    let opening = store.read_chat_prepared(&identity);
    assert!(
        opening[0].contains("the fork command included, is missing above"),
        "{opening:?}"
    );
}

/// Inside a Mutator chat's sandbox the mode refuses before touching
/// anything, whichever of the sandbox's markers is present, and its
/// refusal names the consent-gated typed tool as the intended path.
#[test]
fn inside_a_chat_sandbox_the_command_line_mode_defers_to_the_card() {
    for (socket, chat) in [(false, false), (true, false), (false, true), (true, true)] {
        let socket = socket.then_some(OsStr::new("/private/p.sock"));
        let chat = chat.then_some(OsStr::new("12"));
        assert_eq!(
            prepare_chat_cli_is_inside_chat(socket, chat),
            socket.is_some() || chat.is_some()
        );
    }
    let refusal = prepare_chat_cli_sandbox_refusal();
    assert!(refusal.contains("prepare_mutator_chat"), "{refusal}");
    assert!(refusal.contains(PREPARE_CHAT_CLIENT_ARGUMENT), "{refusal}");
    assert!(refusal.contains("trusted card"), "{refusal}");
}

#[test]
fn the_command_line_mode_refuses_with_plain_messages() {
    let unknown = format!("{:#}", parse_prepared_chat_model("gpt-9000").unwrap_err());
    assert!(unknown.contains("choose one of"), "{unknown}");
    assert!(unknown.contains("mixed"), "{unknown}");
    let empty = format!("{:#}", validate_prepare_chat_opening("").unwrap_err());
    assert!(empty.contains("empty"), "{empty}");
    validate_prepare_chat_opening(&"x".repeat(3 * 1024 * 1024)).unwrap();

    let plain = TempDir::new().unwrap();
    let outside = format!(
        "{:#}",
        canonical_root_for_command_line_preparation(plain.path()).unwrap_err()
    );
    assert!(outside.contains("SeedDesk-managed repository"), "{outside}");

    let (_temporary, repository) = test_repository();
    let unmanaged = format!(
        "{:#}",
        canonical_root_for_command_line_preparation(&repository).unwrap_err()
    );
    assert!(unmanaged.contains("no SeedDesk state"), "{unmanaged}");

    // Opening the store is what marks a repository as SeedDesk-managed;
    // from then on any directory inside it, a chat worktree included,
    // resolves to the canonical checkout.
    let _store = ChatStore::open(&repository).unwrap();
    let canonical = fs::canonicalize(&repository).unwrap();
    assert_eq!(
        canonical_root_for_command_line_preparation(&repository.join("src")).unwrap(),
        canonical
    );
    let linked = _temporary.path().join("linked-worktree");
    run_git(
        &repository,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "command-line-probe",
            linked.to_str().unwrap(),
        ],
    );
    assert_eq!(
        canonical_root_for_command_line_preparation(&linked).unwrap(),
        canonical
    );

    // Starting in a nested repository armed with fsmonitor and clean-filter
    // markers starts no marker program.
    let nested_fixture = AgentGitFixture::new();
    let nested = nested_fixture.worktree.join("nested");
    let _ = crate::portals::canonical_repository_for_working_directory(&nested);
    nested_fixture.assert_no_marker("canonical_repository_for_working_directory in nested repo");

    let refusal = prepare_chat_cli_sandbox_refusal();
    assert!(refusal.contains(PREPARE_CHAT_CLIENT_ARGUMENT), "{refusal}");
    assert!(refusal.contains("trusted card"), "{refusal}");
    let usage = prepare_chat_cli_usage();
    assert!(usage.contains(PREPARE_CHAT_CLI_ARGUMENT), "{usage}");
    assert!(usage.contains("standard input"), "{usage}");
    assert!(usage.contains("never starts an agent"), "{usage}");
    assert!(
        usage.contains(PREPARE_CHAT_CLI_FORK_ARGUMENT)
            && usage.contains(PREPARE_CHAT_CLI_START_ARGUMENT)
            && usage.contains("Fork yourself into a mutator")
            && usage.contains("CODEX_THREAD_ID")
            && usage.contains("CODEX_HOME")
            && usage.contains("Chats in a terminal may start Mutator"),
        "{usage}"
    );
    // What the command prints describes the moment of preparation and
    // names the reader that says what the chat is doing later.
    assert!(
        usage.contains(&format!("{CHAT_STATUS_COMMAND} IDENTITY")) && !usage.contains("dormant"),
        "{usage}"
    );
}

#[test]
fn command_line_preparation_returns_at_the_commit_and_starts_nothing() {
    let (_temporary, repository, store) = prepared_repo();
    let identity = prepare_cli_chat(
        &repository,
        &store,
        ChatAgent::Mixed,
        "Investigate the input latency reports.",
    )
    .unwrap();
    // An independent handle — another process, as far as the store is
    // concerned — reads the committed chat without any further help from
    // the creator: the immediate-return contract.
    let reader = independently_reopened_chat_store(&store);
    assert_dormant_chat(&reader, &identity, ChatAgent::Mixed);
    assert_eq!(
        reader.read_chat_prepared(&identity),
        vec!["Investigate the input latency reports.".to_owned()]
    );
}

#[test]
fn an_application_crash_prepares_one_idempotent_dormant_investigation() {
    let (_temporary, repository, store) = prepared_repo();
    let request =
        application_crash_request(TEST_CHAT_ID, "0123456789abcdef0123456789abcdef01234567");
    let identity = prepare_chat_from_application_crash(&repository, &store, &request).unwrap();
    assert_eq!(
        prepare_chat_from_application_crash(&repository, &store, &request).unwrap(),
        identity
    );
    assert_eq!(chat_log_count(&store), 1);
    assert_dormant_chat(&store, &identity, PickerChoice::ALL[0].agent());
    assert_eq!(
        store
            .read_chat_application_crash_origin(&identity)
            .as_deref(),
        Some(request.incident_id.as_str())
    );
    let opening = store.read_chat_prepared(&identity);
    assert_eq!(opening.len(), 1);
    assert!(opening[0].contains("automatic SeedDesk application crash"));
    assert!(opening[0].contains(&request.build_id));
    assert!(opening[0].contains(&format!("capsule {}", request.incident_id)));
    assert!(opening[0].contains("make check"));

    let assert_unmaterialized = || {
        assert_deferred_workspace_unmaterialized(&repository, &store, &identity);
    };
    assert_unmaterialized();
    // An unopened investigation is retired through the real archive
    // transaction. A delayed duplicate crash preparation must find that
    // same record without reviving it or creating either Git resource.
    store.write_chat_archived(&identity, true).unwrap();
    assert!(independently_reopened_chat_store(&store).read_chat_archived(&identity));
    assert_unmaterialized();
    assert_eq!(
        prepare_chat_from_application_crash(&repository, &store, &request).unwrap(),
        identity
    );
    assert_eq!(chat_log_count(&store), 1);
    assert!(independently_reopened_chat_store(&store).read_chat_archived(&identity));
    assert_eq!(store.read_chat_prepared(&identity), opening);
    assert_unmaterialized();
}

/// Every kind of automatic investigation shares one shelf, on which only
/// chats the person can see take a place: archived ones keep their openings
/// and leave room, and a restored one takes its place again.
#[test]
fn archived_automatic_investigations_take_no_place_on_the_shelf() {
    use crate::asset_repositories::builder::investigations::{self, Investigation, Pair};

    let (_temporary, repository, store) = prepared_repo();
    let crash = |incident: u32| {
        prepare_chat_from_application_crash(
            &repository,
            &store,
            &application_crash_request(
                &format!("{incident:032x}"),
                "0123456789abcdef0123456789abcdef01234567",
            ),
        )
    };
    let appearance = |build: &str| {
        prepare_chat_from_appearance_crash(
            &repository,
            &store,
            &appearance_crash_request("paper", build),
        )
    };
    let app_build = |incident: u32| {
        investigations::prepare(
            &repository,
            &Investigation {
                incident: format!("{incident:032x}"),
                repository: seeddesk_asset_repositories::RepositoryName::parse("our-apps").unwrap(),
                clone: PathBuf::from("/home/someone/clones/our-apps"),
                built: Pair {
                    seeddesk: "a".repeat(40),
                    commit: "c".repeat(40),
                },
                failed: Vec::new(),
                log: PathBuf::from("/srv/builds/logs/our-apps.log"),
            },
        )
    };
    let assert_every_kind_is_refused = |incident: u32, why: &str| {
        for refused in [
            crash(incident),
            appearance(&format!("{incident:016x}")),
            app_build(incident),
        ] {
            let refusal = format!("{:#}", refused.expect_err(why));
            assert!(
                refusal.contains("open or archive some of them"),
                "{refusal}"
            );
        }
    };

    let first = crash(0xc0).unwrap();
    let mut shelf = vec![first.clone()];
    for filler in 1..MAX_UNOPENED_APPLICATION_CRASH_CHATS {
        let identity = format!("{filler:032x}");
        fs::copy(store.log_path(&first), store.log_path(&identity)).unwrap();
        let incident = format!("{:032x}", 0xf00 + filler);
        match filler % 3 {
            0 => store.write_chat_application_crash_origin(&identity, &incident),
            1 => store.write_chat_appearance_crash_origin(&identity, &incident),
            _ => store.write_chat_app_build_failure_origin(&identity, &incident),
        }
        .unwrap();
        shelf.push(identity);
    }
    for identity in &shelf {
        store
            .write_chat_prepared(identity, &["Investigate.".to_owned()])
            .unwrap();
    }
    assert_every_kind_is_refused(0xd0, "a full shelf of visible investigations refuses");

    for identity in &shelf {
        store.write_chat_archived(identity, true).unwrap();
    }
    let next = crash(0xd1).unwrap();
    assert_eq!(
        test_chat_number(&store, &next),
        test_chat_number(&store, &first) + 1,
        "archived chats are still numbered past"
    );
    appearance("00000000000000d1").unwrap();
    app_build(0xd2).unwrap();
    assert_eq!(
        crash(0xc0).unwrap(),
        first,
        "an archived incident still finds its chat"
    );
    assert_archived_shelf_is_untouched(&store, &shelf, "Investigate.");

    // Three new ones wait; restoring all but three archived ones fills the
    // shelf, whatever their kinds.
    for identity in &shelf[3..] {
        store.write_chat_archived(identity, false).unwrap();
    }
    assert_every_kind_is_refused(0xd3, "a restored investigation counts again");
    store.write_chat_archived(&shelf[3], true).unwrap();
    crash(0xd4).unwrap();
}

#[test]
fn the_first_application_crash_initializes_mutator_state() {
    let (_temporary, repository) = test_repository();
    let shared_state = repository.join(".git/seeddesk");
    assert!(!shared_state.exists());
    let request = application_crash_request(
        "abcdef0123456789abcdef0123456789",
        "89abcdef0123456789abcdef0123456789abcdef",
    );

    run_prepare_application_crash_from(&repository, &request.encode().unwrap()).unwrap();

    assert!(shared_state.is_dir());
    let store = ChatStore::open(&repository).unwrap();
    let chats = store.scan_chat_logs().unwrap();
    assert_eq!(chats.len(), 1);
    assert_eq!(
        store
            .read_chat_application_crash_origin(&chats[0].0)
            .as_deref(),
        Some(request.incident_id.as_str())
    );
}

fn appearance_crash_request(theme: &str, build: &str) -> AppearanceCrashRequest {
    AppearanceCrashRequest {
        theme: theme.to_owned(),
        desktop_build_id: build.to_owned(),
        recovered_unix_ms: 1_790_000_000_123,
    }
}

#[test]
fn an_abandoned_appearance_prepares_one_dormant_investigation_per_theme_and_build() {
    let (_temporary, repository, store) = prepared_repo();
    // Recovered an hour ago, so the journal window it suggests is one the
    // diagnostics client accepts today.
    let request = AppearanceCrashRequest {
        recovered_unix_ms: now_unix_ms() - 3_600_000,
        ..appearance_crash_request("conversation-pit", "0123456789abcdef")
    };
    let identity = prepare_chat_from_appearance_crash(&repository, &store, &request).unwrap();
    // The same theme failing again on the same build, later, finds the
    // investigation it already has.
    let again = AppearanceCrashRequest {
        recovered_unix_ms: request.recovered_unix_ms + 60_000,
        ..request.clone()
    };
    assert_eq!(
        prepare_chat_from_appearance_crash(&repository, &store, &again).unwrap(),
        identity
    );
    assert_eq!(chat_log_count(&store), 1);
    assert_dormant_chat(&store, &identity, PickerChoice::ALL[0].agent());
    let incident = appearance_crash_incident(&request);
    assert_eq!(
        store
            .read_chat_appearance_crash_origin(&identity)
            .as_deref(),
        Some(incident.as_str())
    );
    assert_eq!(store.read_chat_application_crash_origin(&identity), None);
    let opening = store.read_chat_prepared(&identity);
    assert_eq!(opening.len(), 1);
    let opening = &opening[0];
    assert!(opening.contains("automatic SeedDesk appearance crash"));
    assert!(opening.contains("Theme: conversation-pit"));
    assert!(opening.contains("Exact desktop build: 0123456789abcdef"));
    assert!(opening.contains("desktop_event_failed"));
    assert!(opening.contains("make check"));
    // The journal request it suggests is one the diagnostics client
    // accepts as written, aimed past the recovery.
    let command = opening
        .split('`')
        .find(|part| part.starts_with("$SEEDDESK_MUTATOR_DIAGNOSTICS_CLIENT"))
        .expect("the opening names the journal request");
    let arguments = command
        .split_whitespace()
        .skip(2)
        .collect::<Vec<_>>()
        .join(" ");
    let (head, end) = arguments.split_once(" --ending-local=").unwrap();
    let (head, reason) = head.split_once(" \"").unwrap();
    let mut arguments = head.split(' ').map(str::to_owned).collect::<Vec<_>>();
    arguments.push(reason.trim_end_matches('"').to_owned());
    arguments.push(format!(
        "{DIAGNOSTIC_WINDOW_END_LOCAL_ARGUMENT}{}",
        end.trim_matches('\'')
    ));
    let DiagnosticSourceRequest::Journal {
        window_end: DiagnosticWindowEnd::At { unix_seconds },
        ..
    } = parse_diagnostic_client_arguments(&arguments).unwrap()
    else {
        panic!("the suggested request is not a journal window with an end");
    };
    // Repeated DST fallback hour makes the parsed civil timestamp ambiguous by 3600s.
    let expected = request.recovered_unix_ms / 1000 + 30;
    assert!(
        unix_seconds == expected || unix_seconds.abs_diff(expected) == 3600,
        "the window ends at {unix_seconds}, not {expected}"
    );

    // Another theme, or the same theme on another build, is another
    // investigation; neither is mistaken for an application crash's.
    for other in [
        appearance_crash_request("paper", "0123456789abcdef"),
        appearance_crash_request("conversation-pit", "fedcba9876543210"),
    ] {
        assert_ne!(
            prepare_chat_from_appearance_crash(&repository, &store, &other).unwrap(),
            identity
        );
    }
    assert_eq!(chat_log_count(&store), 3);
}

#[test]
fn the_helper_mode_refuses_an_appearance_request_it_cannot_trust() {
    let (_temporary, repository) = test_repository();
    for refused in [
        r#"{"theme":"original","desktop_build_id":"b","recovered_unix_ms":1}"#,
        r#"{"theme":"paper","desktop_build_id":"../b","recovered_unix_ms":1}"#,
        r#"{"theme":"paper","desktop_build_id":"b","recovered_unix_ms":1,"more":1}"#,
    ] {
        assert!(run_prepare_appearance_crash_from(&repository, refused).is_err());
    }
    let request = appearance_crash_request("paper", "0123456789abcdef");
    run_prepare_appearance_crash_from(&repository, &request.encode().unwrap()).unwrap();
    let store = ChatStore::open(&repository).unwrap();
    assert_eq!(chat_log_count(&store), 1);
}

/// CLI preparation uses the same creation path as the in-chat flow, producing an identical
/// transcript, deferred workspace plan, and prepared opening—differing only in recorded origin.
#[test]
fn a_command_line_prepared_chat_matches_the_in_chat_flows_product() {
    let (_temporary, repository, store) = prepared_repo();
    let parent = TEST_CHAT_ID;
    let opening = "Plan the next feature on a branch of its own.";
    let from_chat = create_dormant_prepared_chat(
        &repository,
        &store,
        1,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        opening.to_owned(),
        Some(PreparedChatOrigin::Chat(parent)),
    )
    .unwrap();
    let from_command_line = prepare_cli_chat(
        &repository,
        &store,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        opening,
    )
    .unwrap();
    let read = |identity: &str| {
        open_chat_log(&store.log_path(identity))
            .unwrap()
            .expect("the prepared chat's log is whole")
    };
    let chat_product = read(&from_chat);
    let command_line_product = read(&from_command_line);
    assert_eq!(chat_product.header.agent, command_line_product.header.agent);
    assert_eq!(
        chat_product.header.base_oid,
        command_line_product.header.base_oid
    );
    assert_eq!(
        chat_product.header.base_branch,
        command_line_product.header.base_branch
    );
    // The survey saw the in-chat product labelled 1, so the command line
    // labelled its chat with the next number, in the shared naming.
    assert_eq!(command_line_product.header.chat, 2);
    assert_eq!(
        command_line_product.header.branch,
        format!("mutator/{from_command_line}/chat-2")
    );
    assert!(command_line_product.header.workspace_deferred);
    assert!(!command_line_product.header.worktree.exists());
    assert!(!store
        .read_chat_workspace_materialized(&from_command_line)
        .unwrap());
    assert!(!store.read_chat_workspace_materialized(&from_chat).unwrap());
    assert_eq!(
        store.read_chat_prepared(&from_command_line),
        vec![opening.to_owned()]
    );
    assert_eq!(
        store.read_chat_prepared(&from_chat),
        store.read_chat_prepared(&from_command_line)
    );
    assert_eq!(
        store.read_chat_spawned_by(&from_chat).as_deref(),
        Some(parent)
    );
    assert!(store.read_chat_spawned_by(&from_command_line).is_none());
    assert!(store.read_chat_command_line_origin(&from_command_line));
    assert!(!store.read_chat_command_line_origin(&from_chat));
}

/// The press on Prepare chat is the only thing that creates a chat. Its
/// result is committed to the source conversation's durable outbox even
/// after the original blocking call and provider process are gone.
#[test]
fn only_the_answered_card_prepares_the_chat_its_agent_asked_for() {
    let opening = "Take the second half of the plan and implement it.";
    let request_id = "1c9f0a44-0f1e-4a2b-8c3d-4e5f60718293";
    let (mut rig, durable, answer) = prepared_chat_rig(
        823,
        request_id,
        ChatAgent::chosen(AgentModel::CodexSol),
        opening,
        true,
        None,
    );
    let existing = chat_log_count(&rig.store);

    // A decision naming a request this chat is not showing changes
    // nothing: a card the person answered may already have been replaced.
    let stale = rig.answer(
        "3a3a3a3a-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        prepared_chat_decision_command(
            "00000000-0000-4000-8000-000000000000",
            PreparedChatDecisionWire::Create { chat_id: 9 },
        ),
    );
    assert!(!stale.ok, "{stale:?}");
    assert_eq!(chat_log_count(&rig.store), existing);
    assert!(rig.runtime.pending_prepared_chat.is_some());

    assert!(matches!(
        rig.runtime
            .pending_prepared_chat
            .as_ref()
            .map(|pending| &pending.durable.state),
        Some(DurablePreparedChatState::Awaiting { .. })
    ));

    let create =
        prepared_chat_decision_command(request_id, PreparedChatDecisionWire::Create { chat_id: 9 });
    let response = rig.answer("4b4b4b4b-1b1b-4c4c-8d8d-5e5e5e5e5e5e", create.clone());
    assert!(response.ok, "{response:?}");
    let Some(ChatHostWirePayload::Command { outcome, accepted }) = response.payload else {
        panic!("the decision returned no command outcome");
    };
    assert!(accepted);
    assert!(outcome.contains("decision was recorded"));
    assert!(matches!(
        answer.try_recv(),
        Ok(PrepareChatPortalDecision::DecisionRecorded { request_id: decided }) if decided == request_id
    ));
    assert!(rig.runtime.pending_prepared_chat.is_some());
    let decided = rig
        .runtime
        .pending_prepared_chat
        .as_ref()
        .unwrap()
        .durable
        .clone();
    let replay = rig.answer("4c4c4c4c-1b1b-4c4c-8d8d-5e5e5e5e5e5e", create);
    assert!(
        replay.ok,
        "a second frontend could not replay the exact decision"
    );
    rig.runtime.advance_prepared_chat_transaction().unwrap();
    let identity = prepared_chat_target_identity(&durable.source_chat, request_id);
    assert!(rig.runtime.pending_prepared_chat.is_none());
    assert_eq!(
        chat_log_count(&rig.store),
        existing + 1,
        "queued outcome: {:?}",
        rig.queued()
    );
    assert_eq!(
        rig.store.read_chat_prepared_state(&identity),
        PreparedMessagesRead::Loaded(vec![opening.to_owned()])
    );

    // The request is spent. A repeat of the same decision — a reply this
    // window never saw, pressed again — must not prepare a second chat.
    let repeat = rig.answer(
        "5c5c5c5c-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        prepared_chat_decision_command(
            request_id,
            PreparedChatDecisionWire::Create { chat_id: 10 },
        ),
    );
    assert!(!repeat.ok, "{repeat:?}");
    assert_eq!(chat_log_count(&rig.store), existing + 1);
    let continuation = ChatHostRuntime::prepared_chat_continuation_text(&decided).unwrap();
    // The outcome says what is true at this moment only, and names the
    // reader that says what is true when the agent next speaks of the
    // chat: the person usually opens it right away.
    assert!(
        continuation.contains("the requested chat was prepared exactly once")
            && continuation.contains("Nobody has opened it yet at this moment")
            && continuation.contains(&format!(
                "`python3 scripts/chat_transcript.py --status {identity}`"
            ))
            && !continuation.contains("dormant"),
        "{continuation}"
    );
    rig.runtime
        .queue_prepared_chat_continuation(&decided, &continuation)
        .unwrap();
    rig.runtime
        .queue_prepared_chat_continuation(&decided, &continuation)
        .unwrap();
    let continuation_item = prepared_chat_continuation_item(request_id);
    assert_eq!(
        queued_instructions_for_item(&rig.store, &durable.source_chat, &continuation_item).len(),
        1,
        "approval queues exactly one trusted source-chat continuation"
    );
}

#[test]
fn one_prepare_chat_card_prepares_distinct_openings_and_their_fleets_exactly_once() {
    let mut rig = HostTestRig::single(940);
    let existing = chat_log_count(&rig.store);
    let request_id = "98ad76cb-54e3-4210-8fed-cba987654321";
    let launches = vec![
        PreparedChatLaunch {
            agent: ChatAgent::chosen(AgentModel::ClaudeOpus),
            fleet: PreparedFleet {
                own: 2,
                also: vec![FleetEntry {
                    agent: ChatAgent::chosen(AgentModel::CodexSol),
                    chats: 1,
                }],
            },
            opening: "Give the storage design several independent reviews.".to_owned(),
        },
        PreparedChatLaunch {
            agent: ChatAgent::chosen(AgentModel::GeminiNeon),
            fleet: PreparedFleet {
                own: 1,
                also: vec![FleetEntry {
                    agent: ChatAgent::Mixed,
                    chats: 1,
                }],
            },
            opening: "Prototype the compact consent-card layout.".to_owned(),
        },
    ];
    let expected_targets = prepared_chat_targets(&launches);
    let (reply, answer) = mpsc::sync_channel(1);
    let durable = install_test_prepared_chat_request_with_launches(
        &mut rig.runtime,
        request_id,
        launches.clone(),
        true,
        None,
        reply,
    );

    let response = rig.answer(
        "6d6d6d6d-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        prepared_chat_decision_command(
            request_id,
            PreparedChatDecisionWire::Create { chat_id: 30 },
        ),
    );
    assert!(response.ok, "{response:?}");
    assert!(matches!(
        answer.try_recv(),
        Ok(PrepareChatPortalDecision::DecisionRecorded {
            request_id: decided
        }) if decided == request_id
    ));
    let decided = rig
        .runtime
        .pending_prepared_chat
        .as_ref()
        .unwrap()
        .durable
        .clone();
    let outcome = ChatHostRuntime::prepared_chat_continuation_text(&decided).unwrap();
    assert!(
        outcome.contains("whose 2 openings began")
            && outcome.contains("the 5 requested chats were prepared exactly once")
            && outcome.contains("`python3 scripts/chat_transcript.py --status --prepared-by`")
            && outcome.contains("2 × Claude Opus 5")
            && outcome.contains("1 × Codex gpt-5.6-sol")
            && outcome.contains("1 × Gemini 4 Neon")
            && outcome.contains("1 × Mixed")
            && outcome.contains("Give the storage design")
            && outcome.contains("Prototype the compact consent-card"),
        "{outcome}"
    );

    rig.runtime.advance_prepared_chat_transaction().unwrap();
    assert!(rig.runtime.pending_prepared_chat.is_none());
    assert_eq!(chat_log_count(&rig.store), existing + 5);
    assert_eq!(
        rig.store.read_chat_group(&durable.source_chat),
        None,
        "the requesting chat is the batch parent, not one of its competing attempts"
    );
    let first_group = prepared_chat_target_identity_at(&durable.source_chat, request_id, 0);
    let second_group = prepared_chat_target_identity_at(&durable.source_chat, request_id, 3);
    for (index, expected) in expected_targets.into_iter().enumerate() {
        let identity = prepared_chat_target_identity_at(&durable.source_chat, request_id, index);
        let loaded = open_chat_log(&rig.store.log_path(&identity))
            .unwrap()
            .expect("one approved batch member is missing");
        assert_eq!(loaded.agent, expected.agent, "member {index}");
        assert_eq!(
            loaded.header.chat,
            30 + u64::try_from(index).unwrap(),
            "member {index}"
        );
        assert_eq!(
            rig.store.read_chat_prepared_state(&identity),
            PreparedMessagesRead::Loaded(vec![expected.opening]),
            "member {index}"
        );
        assert_eq!(
            rig.store.read_chat_spawned_by(&identity).as_deref(),
            Some(durable.source_chat.as_str()),
            "member {index}"
        );
        assert_eq!(
            rig.store.read_chat_group(&identity).as_deref(),
            Some(if index < 3 {
                first_group.as_str()
            } else {
                second_group.as_str()
            }),
            "member {index}"
        );
        assert!(rig.store.read_owner_record(&identity).unwrap().is_none());
    }

    // Replaying the already-finished host transaction cannot create a
    // second copy of any member, even though every target has its own
    // worktree publication boundary.
    rig.runtime.advance_prepared_chat_transaction().unwrap();
    assert_eq!(chat_log_count(&rig.store), existing + 5);
}

#[test]
fn declining_a_requested_chat_creates_nothing_and_says_so() {
    let request_id = "2d8e1b55-1f2e-4b3c-9d4e-5f6071829304";
    let (mut rig, mut durable, answer) = prepared_chat_rig(
        824,
        request_id,
        ChatAgent::Mixed,
        "Take the second half of the plan.",
        true,
        None,
    );
    let existing = chat_log_count(&rig.store);
    let source_item = "host-command:8d8d8d8d-1b1b-4c4c-8d8d-5e5e5e5e5e5e:source".to_owned();
    let source_text = "PrepareChat Take the second half of the plan.";
    assert!(rig
        .runtime
        .core
        .push_user_message_with_item(Some(&source_item), source_text));
    rig.store
        .write_chat_queued(
            &durable.source_chat,
            &[QueuedMessageRecord::User {
                item: source_item.clone(),
                text: source_text.to_owned(),
                recorded: true,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::Unknown,
                carried: Vec::new(),
            }],
        )
        .unwrap();
    durable.source_delivery_item = Some(source_item.clone());
    rig.store
        .write_prepared_chat_request(&durable.source_chat, &durable)
        .unwrap();
    rig.store.ensure_sidecars_durable().unwrap();
    rig.runtime.pending_prepared_chat.as_mut().unwrap().durable = durable.clone();

    let response = rig.answer(
        "6d6d6d6d-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        prepared_chat_decision_command(request_id, PreparedChatDecisionWire::Cancel),
    );

    assert!(response.ok, "{response:?}");
    assert!(matches!(
        response.payload,
        Some(ChatHostWirePayload::Command { accepted: true, .. })
    ));
    assert!(matches!(
        answer.try_recv(),
        Ok(PrepareChatPortalDecision::DecisionRecorded { request_id: decided }) if decided == request_id
    ));
    assert!(rig.runtime.pending_prepared_chat.is_some());
    rig.runtime.advance_prepared_chat_transaction().unwrap();
    assert!(rig.runtime.pending_prepared_chat.is_none());
    assert!(
        rig.runtime.provider_queue_recovery_needed,
        "reaping the requester hid its durable continuation from provider recovery"
    );
    assert!(
        !rig.runtime.ready_to_exit().unwrap(),
        "the source host exited before loading its durable continuation"
    );
    assert!(rig.runtime.recover_pending_provider_if_due());
    assert!(!rig.runtime.provider_queue_recovery_needed);
    assert!(rig.runtime.host.session.runner.is_some());
    assert_eq!(rig.runtime.host.session.durable_pending_message_count(), 1);
    assert_eq!(chat_log_count(&rig.store), existing);
    assert!(rig.runtime.snapshot(None).pending_prepared_chat.is_none());
    let continuation_item = prepared_chat_continuation_item(request_id);
    assert_eq!(
        queued_item_count(&rig, &source_item),
        0,
        "the portal-proved source input remained ahead of its trusted outcome"
    );
    let matching =
        queued_instructions_for_item(&rig.store, &durable.source_chat, &continuation_item);
    assert_eq!(
        matching
            .iter()
            .filter(|text| text.contains("declined"))
            .count(),
        1,
        "decline queues exactly one trusted source-chat continuation"
    );
}

/// A press arriving while the requesting call is still waiting must answer into that call: reaping
/// and resuming replays from before the call, so the agent loses both its request and the outcome
/// and asks for the same chat again.
#[test]
fn a_decision_inside_the_wait_answers_the_turn_that_asked() {
    let request_id = "7c1e5a90-6b2d-4f3e-8a1b-2c3d4e5f6071";
    let opening = "Extract the chooser into its own crate.\n\nStages 4 and 5 are a later chat.";
    let (mut rig, provider_pid, durable, answer) = running_prepared_chat_rig(
        828,
        request_id,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        opening,
        false,
    );
    let existing = chat_log_count(&rig.store);
    let delivered = Arc::clone(
        &rig.runtime
            .pending_prepared_chat
            .as_ref()
            .expect("the request was not installed")
            .delivered,
    );
    let assert_provider_running = |runtime: &ChatHostRuntime, msg: &str| {
        assert!(
            foreign_process_runs(provider_pid as i32) && runtime.host.session.runner.is_some(),
            "{msg}"
        );
    };

    let response = rig.answer(
        "7a7a7a7a-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
        prepared_chat_decision_command(
            request_id,
            PreparedChatDecisionWire::Create { chat_id: 11 },
        ),
    );
    assert!(response.ok, "{response:?}");
    assert_provider_running(
        &rig.runtime,
        "the press reaped the very turn it was answering",
    );
    // The host exit rule normally reaps the provider once a transaction is answered so the durable
    // route can resume, but it must exempt a call awaiting live hand-over—otherwise a tick between
    // press and hand-over kills the turn the outcome is meant for.
    assert!(!rig.runtime.ready_to_exit().unwrap());
    assert_provider_running(
        &rig.runtime,
        "a host tick between the press and the hand-over reaped the waiting turn",
    );

    rig.runtime.advance_prepared_chat_transaction().unwrap();
    let Ok(PrepareChatPortalDecision::Decided { decision, outcome }) = answer.try_recv() else {
        panic!("the waiting call was not handed its own outcome");
    };
    assert!(matches!(
        decision,
        PreparedChatRequestOutcome::Prepared {
            request_id: decided,
            chat_id: 11,
            ..
        } if decided == request_id
    ));
    assert!(outcome.contains("was prepared exactly once"), "{outcome}");
    assert!(
        outcome.contains("Extract the chooser into its own crate."),
        "the outcome does not name the opening it answers: {outcome}"
    );
    assert!(
        rig.runtime.pending_prepared_chat.is_some(),
        "the transaction was retired before the outcome was proved delivered"
    );
    assert!(!rig.runtime.ready_to_exit().unwrap());
    assert_provider_running(
        &rig.runtime,
        "the turn was reaped before it could read the outcome handed to it",
    );

    // Only the connection thread's proof retires it, and nothing is left
    // behind for a resumed provider to be fed.
    delivered.store(true, Ordering::Release);
    rig.runtime.advance_prepared_chat_transaction().unwrap();
    assert!(rig.runtime.pending_prepared_chat.is_none());
    assert_provider_running(&rig.runtime, "the answered turn was reaped after the fact");
    assert!(!rig.runtime.provider_queue_recovery_needed);
    assert_eq!(chat_log_count(&rig.store), existing + 1);
    let continuation_item = prepared_chat_continuation_item(request_id);
    assert_eq!(
        queued_item_count(&rig, &continuation_item),
        0,
        "the answered call was also fed the durable continuation"
    );
    assert!(rig
        .store
        .read_prepared_chat_request(&durable.source_chat)
        .unwrap()
        .is_none());
    // The agent read that outcome as its own tool result, which the
    // transcript never shows, so the press has to leave its own line.
    assert!(
        rig.runtime
            .core
            .messages
            .iter()
            .any(|message| message.speaker == Speaker::System
                && message.text.contains("Prepared chat 11")
                && message
                    .text
                    .contains("Extract the chooser into its own crate.")),
        "the press left no trace in the conversation the reader is looking at: {:?}",
        rig.runtime.core.messages
    );
}

/// The waiting call is a socket, and a socket can be gone. When the
/// outcome cannot be written back to it, the same outcome must still
/// arrive — through the reaped-and-resumed route, exactly once.
#[test]
fn an_outcome_that_never_reached_its_call_falls_back_to_the_durable_route() {
    let request_id = "8d2f6ba1-7c3e-4a4f-9b2c-3d4e5f607182";
    let (mut rig, provider_pid, durable, answer) = running_prepared_chat_rig(
        829,
        request_id,
        ChatAgent::chosen(AgentModel::ClaudeOpus),
        "Take the second half of the plan into its own chat.",
        false,
    );
    assert!(
        rig.answer(
            "8a8a8a8a-1b1b-4c4c-8d8d-5e5e5e5e5e5e",
            prepared_chat_decision_command(request_id, PreparedChatDecisionWire::Cancel),
        )
        .ok
    );
    rig.runtime.advance_prepared_chat_transaction().unwrap();
    assert!(matches!(
        answer.try_recv(),
        Ok(PrepareChatPortalDecision::Decided {
            decision: PreparedChatRequestOutcome::Declined { .. },
            ..
        })
    ));

    // The connection thread never proved the write. Age the hand-over
    // past its grace rather than spending it.
    let aged = seeddesk_core::clock::behaviour()
        .checked_sub(PREPARE_CHAT_LIVE_OUTCOME_GRACE + Duration::from_secs(1))
        .expect("this host has been up for longer than one grace period");
    rig.runtime
        .pending_prepared_chat
        .as_mut()
        .expect("the undelivered transaction was retired")
        .live_outcome_sent_at = Some(aged);

    step_prepared_chat_until(
        &mut rig.runtime,
        provider_pid,
        |runtime| runtime.pending_prepared_chat.is_none(),
        "the undelivered outcome never fell back to the durable route",
    );
    assert!(
        !foreign_process_runs(provider_pid as i32),
        "the fallback left the provider that never read its outcome running"
    );
    let continuation_item = prepared_chat_continuation_item(request_id);
    let matching =
        queued_instructions_for_item(&rig.store, &durable.source_chat, &continuation_item);
    assert_eq!(
        matching
            .iter()
            .filter(|text| text.contains("declined"))
            .count(),
        1,
        "the fallback did not deliver exactly one trusted outcome"
    );
}

/// A permission card keeps the destination it captured at admission.
/// Quiet, transport trouble, and even the old provider turn ending only
/// change how the exact outcome reaches that conversation.
#[test]
fn a_durable_diagnostic_card_keeps_its_exact_conversation_binding() {
    let mut rig = HostTestRig::single(821);
    install_running_claude_with_session(&mut rig.runtime, 7);
    let request_id = "7f3f9b0c-1c4d-4a67-9f4b-2f0a1d5c6e70";
    let (reply, answer) = mpsc::sync_channel(1);
    let durable = install_test_diagnostic_request(
        &mut rig.runtime,
        request_id,
        "reading the compositor's own record of the failure",
        "mutator_chat_created chat=1\n",
        false,
        None,
        reply,
    );
    let digest = durable.consent.digest;
    let delivered = Arc::clone(&rig.runtime.pending_diagnostic.as_ref().unwrap().delivered);

    rig.runtime.core.status = ChatStatus::Stalled;
    assert!(
        rig.runtime
            .diagnostic_binding_is_current(rig.runtime.pending_diagnostic.as_ref().unwrap()),
        "a turn that went quiet waiting on its own card is still that turn"
    );
    rig.runtime.core.status = ChatStatus::TransportProblem("connection reset".to_owned());
    assert!(
        rig.runtime
            .diagnostic_binding_is_current(rig.runtime.pending_diagnostic.as_ref().unwrap()),
        "a network problem does not replace the turn the snapshot is bound to"
    );
    rig.runtime.core.status = ChatStatus::Ready;
    rig.runtime.core.background_tasks = 0;
    assert!(
        rig.runtime
            .diagnostic_binding_is_current(rig.runtime.pending_diagnostic.as_ref().unwrap()),
        "ending the old wait must not expire its durable exact-conversation card"
    );

    rig.runtime.core.status = ChatStatus::Stalled;
    let request = rig.wire_request(
        "b4b6d3c1-0f5a-4f7c-9d21-6a4c0f2b8d31",
        diagnostic_decision_command(request_id, digest.clone(), DiagnosticDecisionWire::Deny),
    );
    let response = rig.runtime.answer_diagnostic_decision(
        &request,
        request_id,
        &digest,
        DiagnosticDecisionWire::Deny,
    );
    assert!(
        response.ok && !response.retryable,
        "the quiet turn's card was answered: {:?}",
        response.error
    );
    assert!(matches!(
        answer.try_recv(),
        Ok(DiagnosticPortalDecision::Deny(_))
    ));
    delivered.store(true, Ordering::Release);
    rig.runtime.advance_diagnostic_transaction().unwrap();
    assert!(rig.runtime.pending_diagnostic.is_none());
}

#[test]
fn claude_terminal_fork_rejects_ambiguous_duplicates_and_truncates_on_timeout() {
    let (_temporary, repository, store, common) = prepared_repo_with_common();
    let session = uuid::Uuid::new_v4().to_string();

    // Duplicate session UUID across two project directories must be rejected as ambiguous.
    let projects = TempDir::new().unwrap();
    let first = projects.path().join("project-a");
    let second = projects.path().join("project-b");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    seeddesk_atomic_file::write(first.join(format!("{session}.jsonl")), b"{}\n").unwrap();
    seeddesk_atomic_file::write(second.join(format!("{session}.jsonl")), b"{}\n").unwrap();
    let error = find_claude_conversation(projects.path(), &session).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("more than one Claude project directory"),
        "{error:#}"
    );

    // On wait timeout (!whole), Claude fork truncates to the pre-command prefix length
    // rather than importing later live writes.
    let conversations = TempDir::new().unwrap();
    let path = conversations.path().join("session.jsonl");
    let earlier = forking_turn();
    let later = claude_record(json!({
        "type": "assistant",
        "message": {"model": AgentModel::ClaudeOpus55.id(), "content": [{"type": "text", "text": "LATER_WRITE"}]}
    }));
    seeddesk_atomic_file::write(&path, format!("{earlier}{later}")).unwrap();
    let identity = "0123456789abcdef0123456789abcde0";
    let request = TerminalForkRequest {
        claude_prefix_len: Some(earlier.len()),
        ..test_terminal_fork_request(
            identity,
            &repository,
            session,
            AgentModel::ClaudeOpus55,
            path,
            "Finish cleanly.",
            false,
        )
    };
    request.validate(&store).unwrap();
    complete_terminal_fork(&request, &seeddesk_wait::Now).unwrap();
    let staged = read_staged_fork_conversation(&common, identity, AgentModel::ClaudeOpus55);
    assert_eq!(staged, earlier.as_bytes());
    assert!(!String::from_utf8_lossy(&staged).contains("LATER_WRITE"));
}

#[test]
fn gemini_terminal_fork_snapshots_live_wal_db_annotations_and_brain_privately() {
    let (_temporary, repository, store, common) = prepared_repo_with_common();
    let app_data = TempDir::new().unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let identity = "abcdef0123456789abcdef0123456789";

    fs::create_dir_all(app_data.path().join("conversations")).unwrap();
    fs::create_dir_all(app_data.path().join("annotations")).unwrap();
    let brain = app_data.path().join("brain").join(&session);
    let logs = brain.join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();

    let db_path = app_data
        .path()
        .join("conversations")
        .join(format!("{session}.db"));
    let status = Command::new("/usr/bin/python3")
        .args([
            "-c",
            "import sqlite3, sys; c = sqlite3.connect(sys.argv[1]); c.execute('PRAGMA journal_mode=WAL'); c.execute('PRAGMA wal_autocheckpoint=0'); c.execute('CREATE TABLE steps (id INTEGER PRIMARY KEY, body TEXT)'); c.execute(\"INSERT INTO steps(body) VALUES ('wal-step-1')\"); c.commit()",
        ])
        .arg(&db_path)
        .status()
        .unwrap();
    assert!(status.success());

    seeddesk_atomic_file::write(
        app_data
            .path()
            .join("annotations")
            .join(format!("{session}.pbtxt")),
        b"title: \"Forked Neon\"\n",
    )
    .unwrap();
    seeddesk_atomic_file::write(brain.join("plan.md"), b"PRIVATE_BRAIN_NOTE\n").unwrap();

    let transcript = logs.join("transcript.jsonl");
    let transcript_body = format!(
        "{}\n{}\n",
        json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "model": AgentModel::GeminiNeon.id(),
        }),
        json!({
            "step_index": 2,
            "type": "GENERIC",
            "status": "DONE",
            "content": format!("{identity}\nSeedDesk Mutator fork: {identity}\n"),
        }),
    );
    seeddesk_atomic_file::write(&transcript, &transcript_body).unwrap();

    let (discovered_path, discovered_model) =
        crate::agents::gemini_fork::discover(app_data.path(), &session).unwrap();
    assert_eq!(discovered_path, transcript);
    assert_eq!(discovered_model, AgentModel::GeminiNeon);

    let request = TerminalForkRequest {
        gemini_app_data: Some(app_data.path().to_path_buf()),
        ..test_terminal_fork_request(
            identity,
            &repository,
            session.clone(),
            discovered_model,
            discovered_path,
            "Continue in Mutator.",
            true,
        )
    };
    request.validate(&store).unwrap();
    complete_terminal_fork(&request, &seeddesk_wait::Now).unwrap();

    assert!(store.log_path(identity).exists());
    assert!(store.take_chat_command_line_start(identity).unwrap());
    assert!(store.read_chat_prepared(identity)[0].contains("Antigravity CLI conversation"));

    let staged =
        staged_provider_dir(&common, identity, AgentModel::GeminiNeon).join("terminal-fork");
    assert_eq!(
        fs::read(staged.join("session")).unwrap(),
        session.as_bytes()
    );
    assert_eq!(
        fs::read(staged.join("annotations.pbtxt")).unwrap(),
        b"title: \"Forked Neon\"\n"
    );
    assert_eq!(
        fs::read(staged.join("brain/plan.md")).unwrap(),
        b"PRIVATE_BRAIN_NOTE\n"
    );
    let check = Command::new("/usr/bin/python3")
        .args([
            "-c",
            "import sqlite3, sys; c = sqlite3.connect(sys.argv[1]); rows = [r[0] for r in c.execute('SELECT body FROM steps')]; assert rows == ['wal-step-1'], rows",
        ])
        .arg(staged.join("conversation.db"))
        .status()
        .unwrap();
    assert!(check.success(), "SQLite snapshot must contain WAL step");

    // Shared chat store must never contain private terminal brain/annotations data.
    assert_store_leaks_nothing(
        &store,
        b"PRIVATE_BRAIN_NOTE",
        "leaked private Antigravity brain data",
    );
}

#[test]
fn stored_cursor_diagnostic_transaction_remains_readable_and_valid() {
    let source_chat = "0123456789abcdef0123456789abcdef";
    let request_id = "d0ffb3c2-5e6a-4b7c-8d9e-0f1a2b3c4d5e";
    let content = "line one\nline two\n".to_owned();
    let digest = seeddesk_core::digest::hex(Sha256::digest(content.as_bytes()));
    let risks = diagnostic_risk_summary(&content);
    let raw = json!({
        "schema": DIAGNOSTIC_TRANSACTION_SCHEMA,
        "request_id": request_id,
        "source_chat": source_chat,
        "source_agent": {"kind": "single", "model": "cursor-sol"},
        "source_model": "cursor-sol",
        "source_session": {
            "schema": CHAT_SIDECAR_SCHEMA,
            "backend": "cursor",
            "id": "cursor-session-1"
        },
        "source_turn_epoch": 1,
        "source_delivery_item": null,
        "requested_unix_ms": 2_000,
        "wait_deadline_unix_ms": 62_000,
        "reason": "Inspect startup timing",
        "snapshot": {
            "source": "Session journal",
            "scope": "Last 15 minutes",
            "digest": digest,
            "bytes": content.len(),
            "lines": 2,
            "truncated": false,
            "risks": risks,
            "captured_unix_ms": 1_500,
            "content": content,
        },
        "consent": {
            "request_id": request_id,
            "source": "Session journal",
            "scope": "Last 15 minutes",
            "reason": "Inspect startup timing",
            "digest": digest,
            "bytes": content.len(),
            "lines": 2,
            "truncated": false,
            "risks": risks,
            "captured_unix_ms": 1_500,
            "requester_paused": true,
            "backend": "cursor",
            "model": "cursor-sol",
            "turn_epoch": 1,
            "destination": format!(
                "Cursor · {} · this exact conversation",
                AgentModel::CursorSol.label()
            ),
            "retention": DIAGNOSTIC_BACKEND_RETENTION_NOTICE,
        },
        "state": {"state": "awaiting", "requester_paused": true}
    });
    let parsed: DurableDiagnosticRequest = serde_json::from_value(raw).unwrap();
    assert_eq!(
        parsed.source_session.backend,
        RecordedBackend::RetiredCursor
    );
    assert_eq!(parsed.consent.backend, RecordedBackend::RetiredCursor);
    validate_durable_diagnostic_request(&parsed, source_chat).unwrap();
}

#[test]
fn codex_wrapper_receipt_requires_both_the_inner_execution_and_outer_result() {
    use crate::agents::codex_fork_tests::{history, path, put, record, ROOT};
    let home = TempDir::new().unwrap();
    let source = home.path().join(path(ROOT));
    let id = TEST_CHAT_ID;
    let before=[history(ROOT,None,"current turn"),
        record(3,"response_item",json!({"type":"custom_tool_call","call_id":"outer","input":"text(await tools.exec_command({cmd:variable}))"})),
        record(4,"response_item",json!({"type":"function_call","call_id":"parallel","arguments":"{}"}))].concat();
    let proof = codex_handoff::Handoff {
        prefix: crate::agents::codex_fork::Prefix::of(&before),
        nonce: "one-time".into(),
        execution: Some("exec-inner".into()),
    };
    let output = format!("{id}\n{}\n", proof.marker(id));
    let command = |execution: &str| {
        record(
            5,
            "event_msg",
            json!({"type":"item_completed","item":{"type":"CommandExecution","id":execution,"status":"completed","exit_code":0,"aggregated_output":output}}),
        )
    };
    let result = |kind: &str, call: &str, text: &str| {
        record(
            6,
            "response_item",
            json!({"type":kind,"call_id":call,"output":[{"type":"input_text","text":"Script completed\nOutput:\n"},{"type":"input_text","text":json!({"exit_code":0,"output":text}).to_string()}]}),
        )
    };
    let later = record(7, "event_msg", json!({"text":"not part of fork"}));
    let copy = |command: Vec<u8>, result: Vec<u8>| {
        let expected = [before.clone(), command, result].concat();
        put(
            home.path(),
            ROOT,
            &[expected.clone(), later.clone()].concat(),
        );
        let copy = await_terminal_fork_copy_as(
            &source,
            id,
            crate::Backend::Codex,
            Some((home.path(), &proof)),
            &seeddesk_wait::Now,
        )
        .unwrap();
        if copy.whole {
            assert_eq!(copy.conversation, expected);
        }
        copy.whole
    };
    let valid = |text: &str| result("custom_tool_call_output", "outer", text);
    assert!(copy(command("exec-inner"), valid(&output)));
    let replay = record(
        7,
        "response_item",
        json!({"type":"custom_tool_call","call_id":"outer"}),
    );
    assert!(!copy(
        command("exec-inner"),
        [
            valid("incomplete"),
            replay.clone(),
            command("exec-inner"),
            valid(&output)
        ]
        .concat()
    ));
    assert!(!copy(
        command("exec-inner"),
        [
            record(6, "event_msg", json!({"type":"task_complete"})),
            replay,
            command("exec-inner"),
            valid(&output)
        ]
        .concat()
    ));
    assert!(!copy(
        [
            record(
                5,
                "response_item",
                json!({"type":"custom_tool_call","call_id":"second"})
            ),
            command("exec-inner")
        ]
        .concat(),
        valid(&output)
    ));
    assert!(!copy(command("other"), valid(&output)));
    assert!(!copy(
        command("exec-inner"),
        result("function_call_output", "parallel", &output)
    ));
    assert!(!copy(
        command("exec-inner"),
        result("function_call_output", "outer", &output)
    ));
    for quoted in [
        format!("A quote\n{output}"),
        format!("> {output}"),
        format!("{id}\nSeedDesk Mutator fork: {id}"),
        output.replace("one-time", "stale"),
        format!("{output:?}"),
    ] {
        assert!(!copy(command("exec-inner"), valid(&quoted)));
    }
}
