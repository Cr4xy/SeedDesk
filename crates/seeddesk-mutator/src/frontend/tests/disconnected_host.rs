use super::*;
use crate::frontend::headless::{accepted_host_command, HeadlessMutator};

const CHAT: &str = "0123456789abcdef0123456789abcdef";

fn restored() -> (HeadlessMutator, usize, GuardianHostedChatDescriptor) {
    let (temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let mut recorder = store
        .create_recorder(&test_created_record(CHAT, 1))
        .unwrap();
    recorder
        .record(&test_user_record(None, "earlier conversation", None))
        .unwrap();
    drop(recorder);
    let owner = test_host_descriptor(CHAT, "i-dead.sock", std::process::id());
    store.write_owner_host(CHAT, &owner, true).unwrap();
    let mut window = HeadlessMutator::open_in(temporary, repository);
    let loaded = open_chat_log(&store.log_path(CHAT)).unwrap().unwrap();
    let entry = shared_entry_from_log(&store, loaded);
    assert!(window.mutator.adopt_discovered_chat(CHAT, entry));
    let index = window.chat_index_of(CHAT);
    window.mutator.active_chat = Some(index);
    (window, index, owner)
}

fn snapshot(window: &mut HeadlessMutator, index: usize, status: &str) {
    probe_and_answer_snapshot(window, index, "earlier answer", |snapshot| {
        snapshot.status = status.to_owned();
    });
}

fn pending(window: &mut HeadlessMutator, index: usize, text: &str) -> String {
    let id = uuid::Uuid::new_v4().hyphenated().to_string();
    window.mutator.chats[index].shared.pending_submission = Some(PendingSharedSubmission {
        after_explicit_stop: window.mutator.chats[index].shared.submission_stop_fence(),
        ..pending_submission(&id, text)
    });
    window.mutator.draft_checkpoint = window.mutator.current_draft_checkpoint().unwrap();
    id
}

/// Bind without listen() so connect gets ECONNREFUSED even if a concurrent fork-without-exec
/// inherits the fd.
fn dead_host_socket(path: &std::path::Path, while_open: impl FnOnce()) {
    use std::os::unix::ffi::OsStrExt;
    let address = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let socket = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    assert!(socket >= 0, "{}", std::io::Error::last_os_error());
    let mut sockaddr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    sockaddr.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).unwrap();
    let bytes = address.as_bytes_with_nul();
    assert!(
        bytes.len() <= sockaddr.sun_path.len(),
        "the test socket path is too long for a Unix socket address"
    );
    for (slot, byte) in sockaddr.sun_path.iter_mut().zip(bytes) {
        *slot = libc::c_char::try_from(*byte).unwrap_or(0);
    }
    let bound = unsafe {
        libc::bind(
            socket,
            (&raw const sockaddr).cast(),
            libc::socklen_t::try_from(std::mem::size_of::<libc::sockaddr_un>()).unwrap(),
        )
    };
    assert_eq!(bound, 0, "{}", std::io::Error::last_os_error());
    while_open();
    assert_eq!(unsafe { libc::close(socket) }, 0);
}

/// A child of this process that holds every descriptor it inherited at the
/// fork until it is released, the way the wishlist and VM-slot tests' forked
/// holders do while they run beside this one.
struct ForkedDescriptorHolder {
    pid: libc::pid_t,
    release: libc::c_int,
}

impl ForkedDescriptorHolder {
    fn fork() -> Self {
        let mut pipe = [-1; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // Only async-signal-safe calls are valid in this multithreaded fork.
            unsafe {
                libc::close(pipe[1]);
                let mut byte = 0_u8;
                libc::read(pipe[0], (&raw mut byte).cast(), 1);
                libc::_exit(0);
            }
        }
        unsafe {
            libc::close(pipe[0]);
        }
        Self {
            pid,
            release: pipe[1],
        }
    }
}

impl Drop for ForkedDescriptorHolder {
    /// Release and reap the child on every exit path, a failed assertion's
    /// unwinding included.
    fn drop(&mut self) {
        unsafe {
            let byte = 1_u8;
            libc::write(self.release, (&raw const byte).cast(), 1);
            libc::close(self.release);
            while libc::waitpid(self.pid, std::ptr::null_mut(), 0) < 0 {
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    break;
                }
            }
        }
    }
}

#[test]
fn disconnected_host_restored_provenance_never_claims_provider_startup() {
    seeddesk_test_seal::seal_test!();
    for refused in [false, true] {
        let (mut window, index, owner) = restored();
        // The holder outlives the probe below, so a copy of the predecessor's
        // socket exists in another process throughout the connect it refuses.
        let mut holder = None;
        if refused {
            dead_host_socket(
                &window
                    .mutator
                    .chat_store
                    .directory
                    .join(&owner.ipc_socket_name),
                || holder = Some(ForkedDescriptorHolder::fork()),
            );
        }
        let entry = &window.mutator.chats[index];
        assert!(!entry.agent_is_working());
        assert!(!entry.agent_is_running());
        assert!(!entry.status_line(now_unix_ms()).0.contains("Connecting"));
        window.mutator.probe_shared_chat_at(index);
        let probe = window.host_request().unwrap();
        window.execute_host_operation(probe);
        let entry = &window.mutator.chats[index];
        assert_eq!(
            entry.shared.host.as_ref(),
            Some(&owner),
            "retain predecessor provenance"
        );
        assert_eq!(entry.shared.liveness, SharedLiveness::Dormant);
        assert!(entry
            .status_line(now_unix_ms())
            .0
            .contains("send a message to resume"));
        assert!(!entry.agent_is_working());
        assert!(!entry.agent_is_running());
        window.mutator.probe_shared_chat_at(index);
        assert!(
            window.host_request().is_none(),
            "the failed probe respects its cadence"
        );
        assert!(
            window.guardian_request().is_none(),
            "passive restoration starts nothing"
        );
        drop(holder);
    }
}

#[test]
fn disconnected_host_stop_after_live_snapshot_cancels_only_prior_work_and_resumes_once() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, owner) = restored();
    snapshot(&mut window, index, "streaming");
    assert!(window.mutator.chats[index].agent_is_running());
    pending(&mut window, index, "cancel this pending message");
    window.mutator.stop_active_agent();
    let stop = window.host_request().unwrap();
    assert!(matches!(stop.command, ChatHostWireCommand::Stop));
    let stop_id = stop.request_id.clone();
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "cancel this pending message"
    );
    let later_id = pending(&mut window, index, "resume the same conversation");
    window.mutator.dispatch_durable_submissions();
    assert!(
        window.host_request().is_none(),
        "later input waits for Stop"
    );
    window.execute_host_operation(stop);
    let durable = window
        .mutator
        .chat_store
        .read_owner_record(CHAT)
        .unwrap()
        .unwrap();
    assert!(!durable.active);
    assert_eq!(durable.host, owner);
    assert_eq!(durable.last_stop.unwrap().request_id, stop_id);
    assert_eq!(
        window.mutator.chats[index]
            .shared
            .pending_submission
            .as_ref()
            .unwrap()
            .request_id,
        later_id
    );
    assert!(
        window.guardian_request().is_none(),
        "Stop never launches a host or provider"
    );

    let (_server, stream) = UnixStream::pair().unwrap();
    window.mutator.guardian_hosts = Some(Arc::new(GuardianHostClient {
        connection: Mutex::new(GuardianHostConnection {
            reader: BufReader::new(stream.try_clone().unwrap()),
            writer: stream,
        }),
        guardian_epoch: "22222222-3333-4444-8555-666666666666".to_owned(),
        recovery_identity: None,
        recovery_problem: None,
        guardian_process: None,
    }));
    window.mutator.dispatch_durable_submissions();
    let start = window.guardian_request().unwrap();
    assert_eq!(start.identity, CHAT);
    window.mutator.dispatch_durable_submissions();
    assert!(window.guardian_request().is_none());
    let replacement = test_host_descriptor(CHAT, "i-replacement.sock", std::process::id());
    window
        .mutator
        .attach_local_chat_host(index, replacement, true)
        .unwrap();
    snapshot(&mut window, index, "ready");
    window.mutator.dispatch_durable_submissions();
    let submit = window.host_request().unwrap();
    assert_eq!(submit.request_id, later_id);
    assert!(matches!(submit.command, ChatHostWireCommand::Submit { .. }));
    let mut accepted = accepted_host_command(&submit, "accepted");
    accepted.revision = window.mutator.chats[index].shared.host_revision + 1;
    answer_host_and_poll(&mut window, submit, accepted);
    assert!(
        window.mutator.chats[index].agent_is_running(),
        "accepted input stays cancellable before its first provider snapshot"
    );
    window.mutator.dispatch_durable_submissions();
    assert!(
        window.host_request().is_none(),
        "one admission of the exact pending input"
    );
}

#[test]
fn disconnected_host_lost_reply_remains_uncertain_and_retries_the_same_stop() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = restored();
    snapshot(&mut window, index, "streaming");
    window.mutator.stop_active_agent();
    let stop = window.host_request().unwrap();
    let id = stop.request_id.clone();
    fail_host_operation(&mut window, stop, false, "reply lost after write");
    assert!(
        window.mutator.chats[index].shared.pending_host_operations
            [&FrontendHostOperationKind::Stop]
            .delivery_may_have_happened
    );
    // The report itself cannot be recorded by the vanished host. Its failure
    // must leave the human-readable notice visible.
    if let Some(report) = window.host_request() {
        window.execute_host_operation(report);
    }
    assert!(window
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("could not tell"));
    let presence = window
        .mutator
        .chat_store
        .claim_chat_process_presence(CHAT)
        .unwrap()
        .unwrap();
    window.mutator.stop_active_agent();
    let retry = window.host_request().unwrap();
    assert_eq!(retry.request_id, id);
    window.execute_host_operation(retry);
    assert!(window
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("could not tell"));
    assert!(
        window
            .mutator
            .chat_store
            .read_owner_record(CHAT)
            .unwrap()
            .unwrap()
            .active
    );
    // Child intentionally holds an inherited copy of the lock fd so Stop must wait until all
    // holders close it.
    struct Carrier(std::process::Child);
    impl Drop for Carrier {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let carrier = Carrier(
        std::process::Command::new("sleep")
            .arg("infinity")
            .stdin(std::process::Stdio::from(
                presence.file.file().try_clone().unwrap(),
            ))
            .spawn()
            .unwrap(),
    );
    drop(presence);
    let ask_again = |window: &mut HeadlessMutator| {
        window.mutator.stop_active_agent();
        let retry = window.host_request().unwrap();
        assert_eq!(retry.request_id, id);
        window.execute_host_operation(retry);
    };
    ask_again(&mut window);
    assert!(
        window.mutator.chats[index].agent_is_running(),
        "a Stop was confirmed while a process of the chat still held its lease"
    );
    drop(carrier);
    let deadline = test_deadline(Duration::from_secs(10));
    assert!(
        seeddesk_wait::lock_free(&window.mutator.chat_store.process_lock_path(CHAT), &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap()
    );
    ask_again(&mut window);
    assert!(
        !window.mutator.chats[index].agent_is_running(),
        "the same Stop was never confirmed once the chat's processes were gone"
    );
    assert!(window.mutator.chats[index]
        .shared
        .pending_host_operations
        .is_empty());
}

#[test]
fn disconnected_host_unsent_stop_refusal_is_visible_without_delivery_ambiguity() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = restored();
    let claim = window
        .mutator
        .chat_store
        .claim_chat_ownership(
            CHAT,
            seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::ChatOwnershipHost,
        )
        .unwrap()
        .unwrap();
    window.mutator.stop_active_agent();
    let stop = window.host_request().unwrap();
    let id = stop.request_id.clone();
    window.execute_host_operation(stop);
    let notice = window.mutator.notice.as_ref().unwrap();
    assert!(notice.contains("No request was sent"), "{notice}");
    assert!(!notice.contains("could not tell"));
    assert_eq!(
        window.mutator.chats[index].shared.pending_host_operations
            [&FrontendHostOperationKind::Stop]
            .request_id,
        id
    );
    assert!(
        window.host_request().is_none(),
        "do not try to record a failure at a disconnected host"
    );
    drop(claim);
}

#[test]
fn disconnected_host_late_stop_and_snapshot_cannot_affect_replacement() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = restored();
    window.mutator.probe_shared_chat_at(index);
    let old_probe = window.host_request().unwrap();
    window.mutator.stop_active_agent();
    let old_stop = window.host_request().unwrap();
    let replacement = test_host_descriptor(CHAT, "i-new.sock", std::process::id());
    window
        .mutator
        .attach_local_chat_host(index, replacement.clone(), true)
        .unwrap();
    snapshot(&mut window, index, "streaming");
    accept_host_command_and_poll(&mut window, old_stop, "stopped");
    window.execute_host_operation(old_probe);
    assert_eq!(window.mutator.chats[index].shared.host, Some(replacement));
    assert!(window.mutator.chats[index].agent_is_running());
    assert!(window.mutator.chats[index].agent_is_working());
}

/// Dead host snapshot backoff applies only to that host; its replacement is queried at once instead
/// of leaving the chat "unknown" until the predecessor's retry comes due on a clock that may not
/// move.
#[test]
fn disconnected_host_refusal_does_not_hold_back_the_first_look_at_its_replacement() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = restored();
    window.mutator.chats[index].shared.probe_requested = true;
    window.mutator.probe_shared_chat_at(index);
    let probe = window.host_request().unwrap();
    assert!(matches!(
        probe.command,
        ChatHostWireCommand::Snapshot { .. }
    ));
    fail_host_operation(&mut window, probe, true, "connect: Connection refused");
    assert_eq!(
        window.mutator.chats[index].shared.liveness,
        SharedLiveness::Dormant
    );
    assert!(
        window.mutator.readiness.host_retry.contains_key(CHAT),
        "the dead host's refusal no longer backs off asking it again"
    );

    let replacement = test_host_descriptor(CHAT, "i-replacement.sock", std::process::id());
    window
        .mutator
        .attach_local_chat_host(index, replacement.clone(), true)
        .unwrap();
    window.mutator.probe_shared_chat_at(index);
    let request = window
        .host_request()
        .expect("the replacement was not asked for its snapshot at once");
    assert!(matches!(
        request.command,
        ChatHostWireCommand::Snapshot { .. }
    ));
    assert_eq!(request.host, replacement);
}

#[test]
fn disconnected_host_real_provider_startup_keeps_its_stop_control() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = restored();
    snapshot(&mut window, index, "connecting");
    assert!(window.mutator.chats[index]
        .status_line(now_unix_ms())
        .0
        .contains("Connecting"));
    assert!(window.mutator.chats[index].agent_is_running());
    assert!(
        !window.mutator.chats[index].agent_is_working(),
        "connecting has not begun answering yet"
    );
    window.mutator.stop_active_agent();
    let request = window.host_request().unwrap();
    assert!(matches!(request.command, ChatHostWireCommand::Stop));
}

#[test]
fn disconnected_host_stop_in_another_window_retires_old_queue_controls() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, owner) = restored();
    snapshot(&mut window, index, "streaming");
    window.mutator.chats[index]
        .shared
        .host_queued
        .push(QueuedMessage {
            item: "old-queue".to_owned(),
            text: "previously queued input".to_owned(),
        });
    let stop_id = uuid::Uuid::new_v4().hyphenated().to_string();
    assert!(
        crate::host::stop::stop_absent_host(&window.mutator.chat_store, &owner, &stop_id).unwrap()
    );
    let query = window.mutator.chat_sidecar_query(index);
    observe_sidecar_queries(
        &mut window,
        1,
        vec![query],
        BTreeSet::from([CHAT.to_owned()]),
        true,
    );
    let entry = &window.mutator.chats[index];
    assert!(entry.shared.host_queued.is_empty());
    assert!(!entry.agent_is_running());
    assert!(!entry.agent_is_working());
    assert!(entry.status_line(now_unix_ms()).0.contains("Ready"));
    assert!(window.guardian_request().is_none());
}

#[test]
fn disconnected_host_durable_stop_cancels_a_reopened_pending_checkpoint() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, owner) = restored();
    pending(&mut window, index, "old pending checkpoint");
    let saved = serde_json::to_vec(&window.mutator.chats[index].shared.pending_submission).unwrap();
    let stop_id = uuid::Uuid::new_v4().hyphenated().to_string();
    assert!(
        crate::host::stop::stop_absent_host(&window.mutator.chat_store, &owner, &stop_id).unwrap()
    );
    let loaded = open_chat_log(&window.mutator.chat_store.log_path(CHAT))
        .unwrap()
        .unwrap();
    window.mutator.chats[index] = shared_entry_from_log(&window.mutator.chat_store, loaded);
    window.mutator.chats[index].shared.pending_submission = serde_json::from_slice(&saved).unwrap();
    window.mutator.draft_checkpoint = window.mutator.current_draft_checkpoint().unwrap();
    window.mutator.dispatch_durable_submissions();
    assert!(window.mutator.chats[index]
        .shared
        .pending_submission
        .is_none());
    assert_eq!(
        window.mutator.chats[index].chat.input.text(),
        "old pending checkpoint"
    );
    assert!(window.guardian_request().is_none());
    assert!(window.host_request().is_none());
    assert!(window
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("later Stop cancelled"));
}

#[test]
fn disconnected_host_stop_during_an_admitted_start_cancels_without_another_start() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = restored();
    window.mutator.chats[index].shared.host = None;
    window.mutator.chats[index].shared.host_start_pending = true;
    pending(&mut window, index, "input that requested startup");
    assert!(window.mutator.chats[index].agent_is_running());
    window.mutator.stop_active_agent();
    assert!(window.mutator.chats[index]
        .shared
        .pending_submission
        .is_none());
    assert!(window.mutator.chats[index].shared.stop_after_start);
    assert!(window.host_request().is_none());
    assert!(window.guardian_request().is_none());
    let replacement = test_host_descriptor(CHAT, "i-starting.sock", std::process::id());
    window
        .mutator
        .attach_local_chat_host(index, replacement.clone(), true)
        .unwrap();
    let stop = window.host_request().unwrap();
    assert_eq!(stop.host, replacement);
    assert!(matches!(stop.command, ChatHostWireCommand::Stop));
    accept_host_command_and_poll(&mut window, stop, "stopped");
    assert!(!window.mutator.chats[index].agent_is_running());
    assert!(window.guardian_request().is_none());
}

#[test]
fn disconnected_host_failed_cancellation_keeps_error_and_does_not_publish_a_stop() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = restored();
    seeddesk_atomic_file::write(window.mutator.chat_store.queued_path(CHAT), b"not a queue")
        .unwrap();
    window.mutator.stop_active_agent();
    let stop = window.host_request().unwrap();
    let id = stop.request_id.clone();
    window.execute_host_operation(stop);
    assert!(window
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("could not complete"));
    let owner = window
        .mutator
        .chat_store
        .read_owner_record(CHAT)
        .unwrap()
        .unwrap();
    assert!(owner.active);
    assert!(owner.last_stop.is_none());
    window
        .mutator
        .chat_store
        .write_chat_queued(CHAT, &[])
        .unwrap();
    window.mutator.stop_active_agent();
    let retry = window.host_request().unwrap();
    assert_eq!(retry.request_id, id);
    window.execute_host_operation(retry);
    assert!(!window.mutator.chats[index].agent_is_running());
    assert!(window.mutator.notice.is_none());
}

#[test]
fn disconnected_host_worker_fences_submission_even_before_window_observes_stop() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, owner) = restored();
    snapshot(&mut window, index, "ready");
    pending(&mut window, index, "older pending message");
    window.mutator.dispatch_durable_submissions();
    let submit = window.host_request().unwrap();
    let stop_id = uuid::Uuid::new_v4().hyphenated().to_string();
    assert!(
        crate::host::stop::stop_absent_host(&window.mutator.chat_store, &owner, &stop_id).unwrap()
    );
    assert!(
        window.mutator.chats[index]
            .shared
            .observed_explicit_stop
            .is_none(),
        "this window has not observed the other window’s Stop"
    );
    window.execute_host_operation(submit);
    assert!(window.mutator.chats[index]
        .shared
        .pending_submission
        .is_none());
    assert!(window.mutator.chats[index]
        .chat
        .input
        .text()
        .contains("older pending message"));
    assert!(window.guardian_request().is_none());
    if let Some(report) = window.host_request() {
        window.execute_host_operation(report);
    }
    assert!(window
        .mutator
        .notice
        .as_ref()
        .unwrap()
        .contains("later Stop cancelled"));
}

#[test]
fn disconnected_host_unconfirmed_stop_fences_older_handover_retry() {
    seeddesk_test_seal::seal_test!();
    let (mut window, index, _) = restored();
    let handover = ChatHostWireCommand::Handover {
        text: "context".to_owned(),
        model: AgentModel::CodexSol,
        fed: 0,
    };
    let shared = &mut window.mutator.chats[index].shared;
    let id =
        reserve_frontend_host_operation(&mut shared.pending_host_operations, &handover).unwrap();
    let lost = Err(anyhow::anyhow!("lost handover reply"));
    settle_frontend_host_operation(&mut shared.pending_host_operations, &handover, &id, &lost);
    schedule_frontend_handover_retry(
        &mut shared.pending_host_operations,
        &handover,
        &id,
        &lost,
        seeddesk_core::clock::behaviour() - SHARED_SUBMISSION_RETRY_MAX,
    );
    window.mutator.stop_active_agent();
    let stop = window.host_request().unwrap();
    window.mutator.dispatch_due_handover_retries();
    assert!(window.host_request().is_none());
    assert!(window.guardian_request().is_none());
    window.execute_host_operation(stop);
    assert!(window.mutator.chats[index]
        .shared
        .pending_host_operations
        .is_empty());
}

#[test]
fn provider_refusal_keeps_a_large_edit_and_its_reason_with_explicit_retry() {
    seeddesk_test_seal::seal_test!();
    for newer_edit in [false, true] {
        let (mut window, index, _) = restored();
        window.focus();
        if newer_edit {
            window.mutator.chats[index].chat.input =
                Editor::with_text("newer unsent edit".to_owned());
        }
        let text = "complete refused message β\n".repeat(128 * 1024);
        assert!(text.len() > 2 * 1024 * 1024);
        probe_and_answer_snapshot(&mut window, index, "earlier answer", |snapshot| {
            snapshot.status = "idle".to_owned();
            snapshot.queued_messages = vec![crate::ChatHostQueuedMessageWire {
                item: "provider-refused-message".to_owned(),
                text: text.clone(),
                refused: Some("Codex: this request exceeds the provider's context limit. The message is unsent and editable; press Enter to retry.".to_owned()),
            }];
        });
        assert!(window
            .mutator
            .notice
            .as_ref()
            .unwrap()
            .contains("provider's context limit"));
        assert_eq!(window.mutator.chats[index].shared.host_queued[0].text, text);
        if newer_edit {
            assert_eq!(
                window.mutator.chats[index].chat.input.text(),
                "newer unsent edit"
            );
        } else {
            assert_eq!(window.mutator.chats[index].chat.input.text(), text);
            assert!(
                window.mutator.chats[index]
                    .shared
                    .pending_submission
                    .is_none(),
                "no automatic retry after a provider refusal"
            );
            window.press_key(Keysym::Return, None);
            let pending = window.mutator.chats[index]
                .shared
                .pending_submission
                .as_ref()
                .unwrap();
            assert_eq!(pending.text, text.trim());
        }
    }
}
