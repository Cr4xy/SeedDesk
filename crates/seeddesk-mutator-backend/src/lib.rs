//! Headless Mutator backend (chat hosts, guardian, workspace containment, gate broker, agent
//! runners, store, portals, merge-manager client, VM controller/bridge/lease, soak,
//! window-control). Kept independent of Wayland/SCTK, `seeddesk-mutator` UI, `seeddesk-desktop`,
//! and the root `seeddesk` broker.

// The release build refuses a production executable carrying either marker
// (`seeddesk_core::test_only_features`).
#[cfg(feature = "fault-injection")]
seeddesk_core::test_only_feature_marker!("seeddesk-mutator-backend/fault-injection");
#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-mutator-backend/test-support");

#[cfg(test)]
pub(crate) fn is_sealed_test_process() -> bool {
    seeddesk_test_seal::is_sealed()
}

/// Matches `seeddesk_test_seal::is_sealed()` without pulling the dev-only
/// `seeddesk-test-seal` crate into `[dependencies]` (which the standing-closure
/// contract forbids).
#[cfg(all(not(test), feature = "test-support"))]
pub(crate) fn is_sealed_test_process() -> bool {
    use std::os::unix::fs::MetadataExt;
    const SEALED_TEST_ENV: &str = "SEEDDESK_SEALED_TEST";
    let Some(outer) = std::env::var_os(SEALED_TEST_ENV) else {
        return false;
    };
    let outer = outer
        .to_str()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("{SEALED_TEST_ENV} names no user namespace: {outer:?}"));
    let own = std::fs::metadata("/proc/self/ns/user")
        .expect("read this process's user namespace")
        .ino();
    assert_ne!(
        own, outer,
        "{SEALED_TEST_ENV} is set, but this process is in the user namespace it was sealed from"
    );
    true
}

pub mod accounts;
pub mod activity;
pub mod agents;
/// The clones the Asset Repositories configuration asks for, which the guardian keeps.
pub mod asset_repositories;
pub mod attachments;
pub mod attention_events;
pub mod canonical_source;
/// Which chats may write to each other and ask each other questions.
pub mod chat_links;
pub mod chat_search;
pub mod children_wait;
/// The hook that refuses a Claude chat's spin waits before they run.
pub mod command_guard;
pub mod conversation;
pub mod coordination;
pub mod coordinator_tools;
pub mod dependency_approvals;
pub mod diagnostics;
pub mod done;
/// Host-side HTTP CONNECT egress proxy and in-sandbox loopback bridge for Quarantine sandboxes.
pub mod egress_proxy;
pub mod events;
/// A flaky test an agent declared on its tool, recorded in its transcript.
pub mod flake_declaration;
/// What a chat still owes the Flake Gate: the tests its own range
/// changed, and which of them have been repeated or signed off.
pub mod flake_gate;
pub mod flake_hunt;
pub mod gate;
pub mod guardian;
/// What this computer's own displays and programs showed, beside the Release
/// Gate's checks, which run without a graphics card.
pub mod hardware_evidence;
pub mod harness_wishlist;
pub mod host;
/// How contended this machine is, and how much longer than written every
/// wall-clock budget therefore has to be.
pub mod host_pressure;
#[cfg(any(test, feature = "test-support"))]
pub mod hosted_hooks;
pub mod keep_going;
/// A chat parked until other chats' work has landed on canonical.
pub mod landing_wait;
pub mod launch_restart;
pub mod localization;
pub mod manager;
pub mod plan;
pub mod portals;
pub mod quarantine;
pub mod question_routing;
pub mod questions;
pub mod release_check_wait;
/// The Release Gate's checks, which the person runs on canonical's newest
/// commit with one press, and what each run left.
pub mod release_checks;
pub mod remote_runs;
pub mod restart_wait;
mod rust_toolchain_sync;
/// `make sandbox-sweep`: every Test Job, kept going, in a chat gate's sandbox.
pub mod sandbox_sweep;
/// A chat whose first turn is a program rather than a model.
pub mod scripted_turn;
pub mod sdscheduler_readiness;
/// Broker-owned, consent-gated repetition of the complete diagnostic gate.
pub mod soak;
/// Periodic, allocation-based accounting for everything one chat owns on
/// disk. The walk stays off the Wayland thread and deliberately excludes
/// shared repository objects which no single chat owns.
pub mod storage;
pub mod store;
/// One zip file of every chat's conversation and the Merge Manager's
/// decisions, saved where and under the name the person chose.
pub mod store_backup;
pub mod templates;
/// A provider parked for a fixed time, on the restart wait's record.
pub mod timed_park;
pub mod usage;
/// The bounded tool contract a chat's agents reach its interactive VM through,
/// and the per-provider proxy that carries it.
pub mod vm_bridge;
pub mod vm_controller;
pub mod vm_experiment;
pub mod vm_lease;
/// Who waits for whom among the chats parked until others' work has landed:
/// the rings nobody in can resume, and the queue place each chat waited for
/// takes from the chats waiting for it.
pub mod wait_graph;
pub mod window_control;
pub mod workspace;
pub mod worktree_opening;

pub use seeddesk_core::lock_diagnostics::CrossProcessLockPurpose;
pub use seeddesk_mutator_locale::navigation::gate_elapsed_label;
pub use seeddesk_mutator_paint::markdown;
pub use seeddesk_mutator_paint::{
    canon_color, elapsed_milliseconds, gate_failed_accent, gate_failed_bubble_color,
    gate_running_accent_color, gate_running_bubble_color, gate_succeeded_bubble_color,
    gate_warning_accent_color, gate_warning_bubble_color, input_line_height, is_chat_identity,
    local_civil_time, message_time_label, mixed_accent_color, mutator_panic_detail, now_unix_ms,
    picture_thumbnail, short_oid, themed, wishlist_referenced_id, Area, CivilTime,
    ClipboardImageKind, Color, DrawnPicture, Thumbnail, WISHLIST_REFERENCE_PREFIX,
};
pub use seeddesk_workflow::provider_usage::UsageWindow;
pub use std::sync::atomic::AtomicI32;

pub use accounts::*;
pub use activity::*;
pub use agents::*;
pub use attachments::*;
pub use conversation::*;
pub use coordinator_tools::ToolRoles;
pub use diagnostics::*;
pub use done::ChatDone;
pub use flake_gate::*;
pub use gate::*;
pub use guardian::*;
pub use host::runtime::*;
pub use host::wire::*;
pub use manager::*;
pub use portals::*;
pub use scripted_turn::*;
pub use soak::*;
pub use storage::*;
pub use store::*;
pub use templates::*;
pub use usage::*;
pub use workspace::*;

#[cfg(any(test, feature = "test-support"))]
pub mod tests_prelude;

#[cfg(test)]
pub(crate) mod test_git;

#[cfg(test)]
pub(crate) use seeddesk_performance_support as performance_support;

#[cfg(test)]
mod tests {
    use crate::tests_prelude::*;

    /// Verifies checkouts in paths exceeding Unix `sun_path` (108 bytes) still bind and answer on
    /// chat-host and private git-dir sockets at their full paths.
    #[test]
    fn every_socket_below_a_long_checkouts_git_directory_answers_its_client() {
        let (_temporary, repository) = test_repository_in(long_test_directory());
        let workspace = ChatWorkspace::create(&repository, 71).unwrap();
        let broker = ChatBuildBroker::start(&workspace, 71).unwrap();
        let access = broker.access().clone();
        for socket in [
            &access.socket_path,
            &access.diagnostic_socket_path,
            &access.soak_socket_path,
            &access.prepare_chat_socket_path,
            &access.picture_socket_path,
            &access.vm_socket_path,
        ] {
            assert!(socket.as_os_str().len() > 108, "{}", socket.display());
            assert!(
                fs::symlink_metadata(socket)
                    .unwrap()
                    .file_type()
                    .is_socket(),
                "{} is not a socket at its full path",
                socket.display()
            );
            seeddesk_core::unix_socket::probe_listener(socket).unwrap();
        }
        let status = vm_bridge::call_vm_portal(
            &access.vm_socket_path,
            &access.vm_credential,
            &vm_bridge::VmToolRequest::Status,
        )
        .unwrap();
        assert_eq!(status.outcome, vm_bridge::VmPortalOutcome::Ok, "{status:?}");
        drop(broker);
        assert!(!access.socket_path.exists());

        // The chat host's socket, with the longest name a host can give it.
        let (_store_temporary, store) = test_chat_store_in(long_test_directory());
        let socket_name = format!(
            "i-4194304-{}.sock",
            compact_socket_token(uuid::Uuid::from_u128(u128::MAX))
        );
        let server = ChatHostIpcServer::start(
            &store,
            &socket_name,
            "epoch",
            "nonce",
            Arc::new(vm_controller::VmGateway::new()),
        )
        .unwrap();
        assert!(server.socket_path.as_os_str().len() > 108);
        assert_eq!(server.socket_path, store.directory.join(&socket_name));
        // The connection the guardian's own requests open.
        let stream = seeddesk_core::unix_socket::connect_with_timeout(
            &server.socket_path,
            crate::host::wire::CHAT_CONTROL_CONNECT_TIMEOUT,
        )
        .unwrap();
        drop(stream);
        let socket_path = server.socket_path.clone();
        drop(server);
        assert!(!socket_path.exists());
    }

    #[test]
    fn a_turn_writes_its_first_delta_and_its_total_instead_of_every_delta() {
        let start = seeddesk_core::clock::behaviour();
        let mut tallies = StreamDeltaTallies::default();
        assert!(tallies.delta(1, "claude", 10, start));
        assert!(!tallies.delta(1, "claude", 20, start));
        assert!(tallies.delta(2, "codex", 5, start));
        assert!(!tallies.delta(1, "claude", 30, start + Duration::from_secs(29)));
        // A stream resuming after a pause says so again, so a turn that ended
        // without saying so cannot hide the next one's start.
        assert!(tallies.delta(
            1,
            "claude",
            40,
            start + Duration::from_secs(29) + STREAM_DELTA_QUIET_INTERVAL
        ));
        assert_eq!(tallies.finish(1, "claude"), "deltas=4 delta_bytes=100");
        assert_eq!(tallies.finish(1, "claude"), "deltas=0 delta_bytes=0");
        assert!(tallies.delta(1, "claude", 1, start));
        assert_eq!(tallies.finish(2, "codex"), "deltas=1 delta_bytes=5");
    }

    #[test]
    fn a_process_that_is_ending_waits_for_its_own_last_words() {
        let far_away = DIAGNOSTIC_DRAIN.now() + Duration::from_secs(3600);
        let progress = seeddesk_wait::Signal::new();
        assert!(await_diagnostic_drain(
            0,
            far_away,
            || 0,
            || false,
            &progress
        ));
        assert!(await_diagnostic_drain(
            3,
            far_away,
            || 3,
            || false,
            &progress
        ));
        // The line is written while the wait is already running: one look is
        // not enough, and giving up early is exactly the loss being fixed.
        // Each look stands for a line written, which the writer announces.
        let looks = AtomicUsize::new(0);
        assert!(await_diagnostic_drain(
            1,
            far_away,
            || {
                progress.notify();
                usize::from(looks.fetch_add(1, Ordering::AcqRel) >= 2)
            },
            || false,
            &progress,
        ));
        assert!(looks.load(Ordering::Acquire) >= 3);
    }

    #[test]
    fn a_stalled_diagnostic_writer_never_holds_a_dying_process() {
        // A blocked stderr must delay the guardian's replacement, never
        // prevent it, so the wait ends at its deadline with the queue undrained.
        let started = DIAGNOSTIC_DRAIN.now();
        let progress = seeddesk_wait::Signal::new();
        assert!(!await_diagnostic_drain(
            1,
            started + Duration::from_millis(40),
            || 0,
            || false,
            &progress,
        ));
        assert!(DIAGNOSTIC_DRAIN.since(started) >= Duration::from_millis(40));
        assert!(DIAGNOSTIC_DRAIN.since(started) < Duration::from_secs(30));

        // A writer that has stopped for good is not worth waiting out.
        let started = DIAGNOSTIC_DRAIN.now();
        assert!(!await_diagnostic_drain(
            1,
            started + Duration::from_secs(3600),
            || 0,
            || true,
            &progress,
        ));
        assert!(DIAGNOSTIC_DRAIN.since(started) < Duration::from_secs(30));
    }

    #[test]
    fn a_queued_diagnostic_line_is_written_before_the_flush_returns() {
        let written_before = DIAGNOSTICS_WRITTEN.load(Ordering::Acquire);
        diagnostic_line("mutator_test_exit_flush\n".to_owned()).unwrap();
        assert!(
            flush_diagnostics(Duration::from_secs(30)),
            "the exit flush gave up on a line the writer could still emit"
        );
        assert!(DIAGNOSTICS_WRITTEN.load(Ordering::Acquire) > written_before);
    }

    #[test]
    fn a_lifecycle_receipt_is_waitable_as_soon_as_its_compatible_reply_arrives() {
        let (_temporary, host, chat) = test_hosted_single_chat(178);
        let mut runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555555",
            "0123456789abcdef0123456789abcdef",
            "i-178-09abcdef.sock",
        );
        runtime.vm.grant("nonce".to_owned()).unwrap();
        runtime.publish_vm_authority();

        let caller_gateway = Arc::clone(runtime.host.session.build_broker.vm_gateway());
        let caller = std::thread::spawn(move || {
            let pause = caller_gateway.answer(&vm_bridge::VmToolRequest::Pause);
            let operation_id = pause.data["operation_id"]
                .as_str()
                .expect("an admitted pause returns its operation identity")
                .to_owned();
            let waited = caller_gateway.answer(&vm_bridge::VmToolRequest::WaitLifecycle {
                operation_id,
                timeout_ms: 100,
            });
            (pause, waited)
        });
        let deadline = test_deadline(Duration::from_secs(2));
        while !caller.is_finished() && !seeddesk_test_seal::hang_guard::passed(deadline) {
            runtime.drain_vm_lifecycle_requests();
            // The runtime announces none of what it waits for; step it again.
            std::thread::yield_now();
        }
        assert!(
            caller.is_finished(),
            "the lifecycle request and its immediate wait did not finish"
        );
        let (pause, waited) = caller.join().unwrap();
        assert_eq!(pause.outcome, vm_bridge::VmPortalOutcome::Ok);
        assert_eq!(pause.data["phase"], json!("idle"));
        assert_eq!(pause.data["operation_phase"], json!("idle"));
        assert_eq!(pause.data["completed"], json!(true));
        assert_eq!(waited.outcome, vm_bridge::VmPortalOutcome::Ok);
        assert_eq!(waited.data["phase"], json!("idle"));
        assert_eq!(waited.data["final_outcome"], json!("idle"));
    }

    #[test]
    fn a_chat_with_no_vm_writes_no_vm_field_at_all() {
        let (_temporary, host, chat) = test_hosted_single_chat(68);
        let epoch = "11111111-2222-4333-8444-555555555555";
        let nonce = "0123456789abcdef0123456789abcdef";
        let runtime = test_chat_host_runtime(host, chat, epoch, nonce, "i-68-09abcdef.sock");
        let snapshot = serde_json::to_value(runtime.snapshot(None)).unwrap();
        assert!(
            snapshot.get("vm").is_none(),
            "a window of any age must read the ordinary snapshot of a chat that has no VM"
        );
    }

    #[test]
    fn streamed_messages_are_reconciled_with_authoritative_completion() {
        let mut chat = chat();
        chat.append_assistant_delta("first", "Hel");
        chat.append_assistant_delta("first", "lo");
        assert_eq!(chat.messages[0].text, "Hello");
        chat.complete_assistant_item("first", "Hello!");
        assert_eq!(chat.messages[0].text, "Hello!");
        assert_eq!(chat.messages.len(), 1);
    }

    #[test]
    fn separate_turn_items_remain_separate_bubbles() {
        let mut chat = chat();
        chat.append_assistant_delta("turn-one", "First answer");
        chat.append_assistant_delta("turn-two", "Second answer");
        assert_eq!(chat.messages.len(), 2);
        assert_eq!(chat.messages[0].text, "First answer");
        assert_eq!(chat.messages[1].text, "Second answer");
    }

    #[test]
    fn queued_arrays_keep_dense_large_records_whole() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000021";
        let records: Vec<_> = (0..100_000)
            .map(|index| QueuedMessageRecord::Instruction {
                item: format!("instruction:{index}"),
                text: format!("Keep message {index} intact"),
                recorded: false,
                prompt: None,
                dispatch_unknown: ProviderDispatchState::default(),
                carried: Vec::new(),
            })
            .collect();
        let current = serde_json::to_vec(&records).unwrap();
        seeddesk_atomic_file::write(store.queued_path(identity), &current).unwrap();
        assert_eq!(store.read_chat_queued(identity).unwrap(), records);
        assert_eq!(fs::read(store.queued_path(identity)).unwrap(), current);
    }

    #[test]
    fn queued_arrays_reject_wrong_malformed_and_trailing_values_without_partial_acceptance() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000022";
        for malformed in [
            br#"["wrong",{"kind":"instruction","item":"instruction:x","text":"current","recorded":false}]"#.as_slice(),
            br#"[{"kind":"instruction","item":"instruction:x","text":"complete","recorded":false},]"#.as_slice(),
            br#"[{"kind":"instruction","item":"instruction:x","text":"complete","recorded":false}] null"#.as_slice(),
            br#"[{"kind":"instruction","item":"instruction:x","text":"complete","recorded":false}"#.as_slice(),
        ] {
            seeddesk_atomic_file::write(store.queued_path(identity), malformed).unwrap();
            assert!(store.read_chat_queued(identity).is_err());
            assert_eq!(fs::read(store.queued_path(identity)).unwrap(), malformed);
        }
    }

    #[test]
    fn archive_flags_round_trip_through_the_store_and_clear_back() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000002";
        let write = |archived| {
            let deadline = test_deadline(Duration::from_secs(3));
            loop {
                match store.write_chat_archived(uuid, archived) {
                    Ok(()) => break,
                    Err(error)
                        if error
                            .to_string()
                            .contains("workspace cleanup is in progress")
                            && !seeddesk_test_seal::hang_guard::passed(deadline) =>
                    {
                        // Another parallel test may fork while this lock is
                        // open. Its pre-exec child briefly inherits the open
                        // file description until CLOEXEC closes it.
                        seeddesk_wait::lock_free(&store.workspace_lock_path(uuid), &|| {
                            seeddesk_test_seal::hang_guard::remaining(deadline)
                        })
                        .unwrap();
                    }
                    Err(error) => panic!("write archive flag: {error:#}"),
                }
            }
        };
        assert!(!store.read_chat_archived(uuid));
        write(true);
        assert!(store.read_chat_archived(uuid));
        write(true);
        assert!(store.read_chat_archived(uuid));
        write(false);
        assert!(!store.read_chat_archived(uuid));
        assert!(!store.archived_path(uuid).exists());
        write(false);
        // A foreign marker must never hide a chat: a symlink is refused by
        // O_NOFOLLOW and reads as unarchived.
        std::os::unix::fs::symlink("/dev/null", store.archived_path(uuid)).unwrap();
        assert!(!store.read_chat_archived(uuid));
    }

    #[test]
    fn archiving_a_chat_notices_it_for_every_other_window() {
        let (_temporary, store) = test_chat_store();
        let peer = independently_reopened_chat_store(&store);
        let uuid = "00000000000000000000000000000031";
        // A window that has just opened the store owes itself nothing.
        assert!(peer.take_chat_changes().is_empty());

        store.write_chat_archived(uuid, true).unwrap();
        assert_eq!(peer.take_chat_changes(), vec![uuid.to_owned()]);
        // The notice is spent once it has been answered for. Reading it
        // again must not make the peer read the same chat every poll for as
        // long as the notice is retained.
        assert!(peer.take_chat_changes().is_empty());

        // Restoring is the other half of the same decision and is owed the
        // same notice, even though it removes the marker rather than writing
        // one.
        store.write_chat_archived(uuid, false).unwrap();
        assert_eq!(peer.take_chat_changes(), vec![uuid.to_owned()]);
        assert!(peer.take_chat_changes().is_empty());
    }

    #[test]
    fn list_places_round_trip_through_the_store() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000007";
        assert_eq!(store.read_chat_order(uuid), None);
        store.write_chat_order(uuid, 3).unwrap();
        assert_eq!(store.read_chat_order(uuid), Some(3));
        store.write_chat_order(uuid, 0).unwrap();
        assert_eq!(store.read_chat_order(uuid), Some(0));
        // A sidecar that cannot be trusted only costs the chat its arranged
        // place, never the chat: it lists in creation order instead.
        seeddesk_atomic_file::write(store.order_path(uuid), b"second\n").unwrap();
        assert_eq!(store.read_chat_order(uuid), None);
        seeddesk_atomic_file::write(store.order_path(uuid), vec![b'9'; 4096]).unwrap();
        assert_eq!(store.read_chat_order(uuid), None);
        fs::remove_file(store.order_path(uuid)).unwrap();
        std::os::unix::fs::symlink("/dev/null", store.order_path(uuid)).unwrap();
        assert_eq!(store.read_chat_order(uuid), None);
    }

    #[test]
    fn one_unwritable_position_costs_only_that_chat_its_place() {
        // A drag stores every chat it moved past, and one of them refusing
        // its sidecar must leave the rest arranged rather than abandoning the
        // arrangement partway through.
        let (_temporary, store) = test_chat_store();
        let first = "000000000000000000000000000000e0";
        let refused = "000000000000000000000000000000e1";
        let last = "000000000000000000000000000000e2";
        // A directory where the sidecar's name should be refuses the rename
        // without touching either neighbour.
        fs::create_dir(store.order_path(refused)).unwrap();

        let stored = store.write_chat_orders(&[(first, 0), (refused, 1), (last, 2)]);
        assert!(stored[0].is_ok());
        assert!(stored[1].is_err());
        assert!(stored[2].is_ok());
        assert_eq!(store.read_chat_order(first), Some(0));
        assert_eq!(store.read_chat_order(refused), None);
        assert_eq!(store.read_chat_order(last), Some(2));
        // The stage the refused rename left behind is not published under any
        // name a chat is read from.
        let staged = fs::read_dir(&store.directory)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(staged, 0, "a refused publication leaves no stage behind");
    }

    #[test]
    fn descent_markers_round_trip_and_a_mangled_sidecar_reads_as_none() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000041";
        let parent = "00000000000000000000000000000042";
        assert_eq!(store.read_chat_spawned_by(uuid), None);
        store.write_chat_spawned_by(uuid, parent).unwrap();
        assert_eq!(store.read_chat_spawned_by(uuid), Some(parent.to_owned()));
        // Surrounding whitespace is tolerated; anything that is not one chat
        // identity reads as no parent, never as an error.
        seeddesk_atomic_file::write(store.spawned_by_path(uuid), format!(" {parent}\n")).unwrap();
        assert_eq!(store.read_chat_spawned_by(uuid), Some(parent.to_owned()));
        for mangled in ["", "not an identity", "abcdef", &"g".repeat(32), uuid] {
            seeddesk_atomic_file::write(store.spawned_by_path(uuid), mangled).unwrap();
            assert_eq!(store.read_chat_spawned_by(uuid), None, "{mangled:?}");
        }
        seeddesk_atomic_file::write(store.spawned_by_path(uuid), vec![b'a'; 8192]).unwrap();
        assert_eq!(store.read_chat_spawned_by(uuid), None);
        // A marker names another chat, so nothing else can be written as one.
        fs::remove_file(store.spawned_by_path(uuid)).unwrap();
        assert!(store
            .write_chat_spawned_by(uuid, "not an identity")
            .is_err());
        assert!(store.write_chat_spawned_by(uuid, uuid).is_err());
        assert_eq!(store.read_chat_spawned_by(uuid), None);
        // A hostile store entry costs the chat its thread and never blocks.
        std::os::unix::fs::symlink("/dev/null", store.spawned_by_path(uuid)).unwrap();
        assert_eq!(store.read_chat_spawned_by(uuid), None);
    }

    #[test]
    fn group_markers_round_trip_and_a_mangled_sidecar_reads_as_none() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000031";
        let group = "00000000000000000000000000000032";
        assert_eq!(store.read_chat_group(uuid), None);
        store.write_chat_group(uuid, group).unwrap();
        assert_eq!(store.read_chat_group(uuid), Some(group.to_owned()));
        // Surrounding whitespace is tolerated; anything that is not one chat
        // identity reads as no group, never as an error.
        seeddesk_atomic_file::write(store.group_path(uuid), format!(" {group}\n")).unwrap();
        assert_eq!(store.read_chat_group(uuid), Some(group.to_owned()));
        for mangled in ["", "not an identity", "abcdef", &"g".repeat(32)] {
            seeddesk_atomic_file::write(store.group_path(uuid), mangled).unwrap();
            assert_eq!(store.read_chat_group(uuid), None, "{mangled:?}");
        }
        seeddesk_atomic_file::write(store.group_path(uuid), vec![b'a'; 8192]).unwrap();
        assert_eq!(store.read_chat_group(uuid), None);
        // A marker names a chat, so nothing else can be written as one.
        fs::remove_file(store.group_path(uuid)).unwrap();
        assert!(store.write_chat_group(uuid, "not an identity").is_err());
        assert_eq!(store.read_chat_group(uuid), None);
        // A hostile store entry costs the chat its bracket and never blocks.
        std::os::unix::fs::symlink("/dev/null", store.group_path(uuid)).unwrap();
        assert_eq!(store.read_chat_group(uuid), None);
    }

    #[test]
    fn merged_markers_round_trip_and_a_mangled_sidecar_reads_as_none() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000007";
        assert_eq!(store.read_chat_merged(uuid), None);
        store.write_chat_merged(uuid, &"a".repeat(40)).unwrap();
        assert_eq!(store.read_chat_merged(uuid), Some("a".repeat(40)));
        let second = "0123456789abcdef0123456789abcdef01234567";
        store.write_chat_merged(uuid, second).unwrap();
        assert_eq!(store.read_chat_merged(uuid), Some(second.to_owned()));
        // Surrounding whitespace is tolerated; anything that is not one
        // 40-hex OID reads as no marker, never as an error.
        seeddesk_atomic_file::write(store.merged_path(uuid), format!(" {second}\n")).unwrap();
        assert_eq!(store.read_chat_merged(uuid), Some(second.to_owned()));
        for mangled in ["", "not an oid", "abcdef", "g".repeat(40).as_str()] {
            seeddesk_atomic_file::write(store.merged_path(uuid), mangled).unwrap();
            assert_eq!(store.read_chat_merged(uuid), None, "{mangled:?}");
        }
        seeddesk_atomic_file::write(store.merged_path(uuid), vec![b'a'; 8192]).unwrap();
        assert_eq!(store.read_chat_merged(uuid), None);
    }

    #[test]
    fn guardian_retirement_preserves_the_last_explicit_stop_marker() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000001d";
        let owner = test_host_descriptor(identity, "i-42-retirement.sock", 42);
        let explicit_id = "66666666-7777-4888-8999-aaaaaaaaaaaa";
        let retire_id = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
        store
            .record_host_stop(identity, &owner, explicit_id, [31; 32], true)
            .unwrap();
        store
            .record_host_stop(identity, &owner, retire_id, [32; 32], false)
            .unwrap();

        let record = store.read_owner_record(identity).unwrap().unwrap();
        let last = record.last_stop.unwrap();
        assert_eq!(last.request_id, retire_id);
        assert!(!last.explicit, "Retire remains its own replay receipt");
        assert_eq!(
            last.explicit_request_id(),
            Some(explicit_id),
            "automatic retirement cannot erase a Stop a slower frontend still needs to order"
        );
    }

    #[test]
    fn publishing_a_staged_duplicate_never_replaces_an_existing_chat() {
        let (_temporary, store) = test_chat_store();
        let identity = "22222222222222222222222222222222";
        let header = test_created_record(identity, 20);
        let original = store.create_recorder(&header).unwrap();
        drop(original);
        let original_bytes = fs::read(store.log_path(identity)).unwrap();

        let staged = store.create_staged_recorder(&header).unwrap();
        let staged_path = staged.path.clone();
        let error = store.publish_staged_recorder(identity, staged).unwrap_err();
        assert!(format!("{error:#}").contains("refusing to replace existing chat log"));
        assert_eq!(fs::read(store.log_path(identity)).unwrap(), original_bytes);
        assert!(
            !staged_path.exists(),
            "the rejected staging file is cleaned up"
        );
    }

    #[test]
    fn stage_janitor_retains_a_live_locked_writer_then_removes_its_crash_remnant() {
        let (_temporary, store) = test_chat_store();
        let identity = "23232323232323232323232323232323";
        let recorder = store
            .create_staged_recorder(&test_created_record(identity, 23))
            .unwrap();
        let stage = recorder.path.clone();

        let live_deadline = test_deadline(Duration::from_secs(3));
        loop {
            let active = store.cleanup_abandoned_chat_stages().unwrap();
            assert_eq!(active.removed, 0);
            assert!(stage.exists(), "an active writer's flock is authoritative");
            if !active.more_possible {
                break;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(live_deadline),
                "the janitor never completed a traversal of the live stage"
            );
        }

        // Process death closes the CLOEXEC recorder descriptor without an
        // orderly unlink. Dropping just the descriptor has the same kernel
        // lock effect and leaves the exact crash remnant for the janitor.
        drop(recorder);
        let removal_deadline = test_deadline(Duration::from_secs(3));
        let mut removed = 0;
        while stage.exists() {
            let abandoned = store.cleanup_abandoned_chat_stages().unwrap();
            removed += abandoned.removed;
            if !stage.exists() {
                break;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(removal_deadline),
                "the crashed writer's process lock was not released"
            );
        }
        assert_eq!(removed, 1);
        assert!(!stage.exists());
    }

    /// A message's timestamp shows exactly as far back as the reader needs:
    /// the time of day while the message is from today, the day it fell on
    /// once it is older, and the year as well once it is from another one.
    #[test]
    fn a_message_timestamp_reaches_only_as_far_back_as_it_must() {
        let now = CivilTime {
            year: 2026,
            month: 8,
            day: 5,
            hour: 9,
            minute: 4,
        };
        assert_eq!(
            message_time_label(
                CivilTime {
                    hour: 17,
                    minute: 30,
                    ..now
                },
                now
            ),
            "17:30"
        );
        assert_eq!(
            message_time_label(CivilTime { day: 4, ..now }, now),
            "04.08. 09:04"
        );
        assert_eq!(
            message_time_label(CivilTime { month: 12, ..now }, now),
            "05.12. 09:04",
            "a day later this year is still dated, because it is not today"
        );
        assert_eq!(
            message_time_label(
                CivilTime {
                    year: 2025,
                    month: 12,
                    day: 31,
                    hour: 23,
                    minute: 59,
                },
                now
            ),
            "31.12.25 23:59"
        );
    }

    #[test]
    fn a_recorded_instant_converts_to_a_local_civil_time() {
        let epoch = local_civil_time(0).expect("the epoch converts");
        assert!(
            (1969..=1970).contains(&epoch.year),
            "no timezone puts the epoch outside the turn of 1970, but this one read {}",
            epoch.year
        );
        let before = local_civil_time(1_754_400_000_000).unwrap();
        let after = local_civil_time(1_754_400_060_000).unwrap();
        assert_eq!(
            (u16::from(after.minute) + 60 - u16::from(before.minute)) % 60,
            1,
            "a minute later reads as one minute later"
        );
    }

    #[test]
    fn owner_sidecar_distinguishes_active_and_released_chats() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000019";
        let host = test_host_descriptor(identity, "i-42-owner-state.sock", 42);
        store.write_owner_host(identity, &host, true).unwrap();
        assert!(store
            .active_owner_matches(identity, &host.ipc_socket_name)
            .unwrap());
        store.write_owner_host(identity, &host, false).unwrap();
        let released = store.read_owner_record(identity).unwrap().unwrap();
        assert_eq!(released.host, host);
        assert!(!released.active);
        assert!(!store
            .active_owner_matches(identity, &released.host.ipc_socket_name)
            .unwrap());
    }

    #[test]
    fn only_one_window_at_a_time_may_run_a_chats_agent() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000000a";
        let claim = store
            .claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipHost)
            .unwrap();
        assert!(claim.is_some());
        assert!(
            store
                .claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipHost)
                .unwrap()
                .is_none(),
            "a chat another window runs must not be taken up a second time"
        );
        assert!(
            store
                .claim_chat_ownership(
                    "0000000000000000000000000000000b",
                    CrossProcessLockPurpose::ChatOwnershipHost,
                )
                .unwrap()
                .is_some(),
            "claims are per chat"
        );
        drop(claim);
        assert!(
            store
                .claim_chat_ownership(identity, CrossProcessLockPurpose::ChatOwnershipHost)
                .unwrap()
                .is_some(),
            "a released chat — a window that closed or crashed — is claimable again"
        );
    }

    /// Archive/restore presses while a removal holds the workspace lifecycle claim are stored as
    /// requests rather than refused, answered immediately by readers, and settled by the removal
    /// before release.
    #[test]
    fn archive_changes_wait_as_requests_for_a_removal_to_apply() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000000c";
        let removal = store
            .claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceRemoval)
            .unwrap()
            .expect("the cleanup owns the lifecycle");
        store
            .write_chat_archived(identity, true)
            .expect("archiving is never refused for a running cleanup");
        assert!(store.read_chat_archived(identity));
        assert!(
            !store.archived_path(identity).exists(),
            "the marker changes only under the claim the cleanup holds"
        );
        store
            .settle_chat_archive_requests(identity, &removal)
            .unwrap();
        assert!(store.archived_path(identity).exists());
        assert!(!store.archive_request_path(identity).exists());

        let peer = independently_reopened_chat_store(&store);
        let _ = peer.take_chat_changes();
        store
            .write_chat_archived(identity, false)
            .expect("restoring is never refused for a running cleanup");
        assert!(
            !store.read_chat_archived(identity),
            "the restore is the chat's state as soon as it is stored"
        );
        assert!(
            !peer.read_chat_archived(identity),
            "and in every other window"
        );
        assert_eq!(peer.take_chat_changes(), vec![identity.to_owned()]);
        assert!(store.archived_path(identity).exists());
        assert!(store.archive_request_path(identity).exists());

        store
            .settle_chat_archive_requests(identity, &removal)
            .unwrap();
        drop(removal);
        assert!(!store.read_chat_archived(identity));
        assert!(!store.archived_path(identity).exists());
        assert!(!store.archive_request_path(identity).exists());
        assert!(!store.taken_archive_request_path(identity).exists());
    }

    /// Reconciliation settles orphaned archive requests (e.g., after a crash before settlement or a
    /// race where the holder released right after the check), but only while the claim is free.
    #[test]
    fn a_reconciliation_settles_a_request_left_behind_once_the_claim_is_free() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000002c";
        store.write_chat_archived(identity, true).unwrap();
        assert!(!store
            .settle_chat_archive_requests_if_free(identity)
            .unwrap());

        let removal = store
            .claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceRemoval)
            .unwrap()
            .unwrap();
        store.write_chat_archived(identity, false).unwrap();
        assert!(
            !store
                .settle_chat_archive_requests_if_free(identity)
                .unwrap(),
            "a reconciliation never waits for the holder, which settles itself"
        );
        assert!(store.archived_path(identity).exists());
        // A holder that ends without settling, as a crash does.
        drop(removal);
        assert!(!store.read_chat_archived(identity));
        assert!(store
            .settle_chat_archive_requests_if_free(identity)
            .unwrap());
        assert!(!store.archived_path(identity).exists());
        assert!(!store.archive_request_path(identity).exists());

        // A request a settlement took and never finished applying is the
        // chat's state until the next settlement applies it.
        seeddesk_atomic_file::write(
            store.taken_archive_request_path(identity),
            seeddesk_workflow::mutator_archive::ArchiveRequest::Archive.contents(),
        )
        .unwrap();
        assert!(store.read_chat_archived(identity));
        assert!(store
            .settle_chat_archive_requests_if_free(identity)
            .unwrap());
        assert!(store.archived_path(identity).exists());
        assert!(!store.taken_archive_request_path(identity).exists());
        assert!(store.read_chat_archived(identity));
    }

    /// Deletion supersedes pending archive requests and drops late restores so an empty chat is
    /// never left in a ghost state that is neither archived nor listed.
    #[test]
    fn a_deletion_supersedes_a_waiting_archive_change() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000003c";
        let removal = store
            .claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceRemoval)
            .unwrap()
            .unwrap();
        store.write_chat_archived(identity, false).unwrap();
        drop(removal);
        store.request_empty_chat_deletion(identity).unwrap();
        assert!(!store.archive_request_path(identity).exists());
        assert!(store.read_chat_archived(identity));

        seeddesk_atomic_file::write(
            store.archive_request_path(identity),
            seeddesk_workflow::mutator_archive::ArchiveRequest::Restore.contents(),
        )
        .unwrap();
        assert!(store
            .settle_chat_archive_requests_if_free(identity)
            .unwrap());
        assert!(store.read_chat_archived(identity));
        assert!(store.read_chat_deleting(identity));
    }

    /// User writes (e.g., draft checkpoint vs. host queueing a message) share the claim and wait
    /// each other out rather than failing the user's prepared message, unlike workspace removals
    /// (`nothing_waits_for_a_removal_and_a_removal_waits_for_nothing`).
    #[test]
    fn a_user_write_waits_out_another_write_holding_the_claim() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000010";
        let writing = store
            .claim_workspace_lifecycle(identity, CrossProcessLockPurpose::WorkspaceFrontendDraft)
            .unwrap()
            .expect("the other write takes the claim first");
        // The other write lets go only once this one has found the claim
        // held and is waiting it out.
        let waiting = crate::store::CHAT_LOCK_CLAIM_WAITING.subscribe().unwrap();
        let released = thread::spawn(move || {
            let deadline = test_deadline(Duration::from_secs(30));
            assert!(
                seeddesk_wait::ready(&*waiting, seeddesk_wait::Interest::Readable, &|| {
                    seeddesk_test_seal::hang_guard::remaining(deadline)
                })
                .unwrap(),
                "the user's write never waited for the claim"
            );
            drop(writing);
        });
        store
            .write_chat_prepared(identity, &["kept".to_owned()])
            .expect("a claim released inside the wait must not fail a user's own write");
        released.join().unwrap();
        assert_eq!(store.read_chat_prepared(identity), ["kept"]);
    }

    #[test]
    fn empty_chat_deletion_intent_is_durable_hidden_and_not_restorable() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000000e";

        store.request_empty_chat_deletion(identity).unwrap();

        assert!(store.read_chat_archived(identity));
        assert!(store.read_chat_deleting(identity));
        assert!(store.write_chat_archived(identity, false).is_err());
        assert!(store.read_chat_archived(identity));
    }

    #[test]
    fn destructive_workspace_actions_wait_for_every_crashed_host_process() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000000d";
        let lingering = store
            .claim_chat_process_presence(identity)
            .unwrap()
            .expect("old provider or build records its presence");
        assert!(
            store.claim_chat_quiescence(identity).unwrap().is_none(),
            "owner-flock release alone cannot authorize cleanup or duplication"
        );

        drop(lingering);
        // Parallel tests that fork briefly inherit the open lock fd in pre-exec children until
        // `CLOEXEC` closes it; wait out that bounded window (`lock_free`) instead of treating it as
        // a leaked host.
        let deadline = test_deadline(Duration::from_secs(3));
        assert!(
            seeddesk_wait::lock_free(&store.process_lock_path(identity), &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            })
            .unwrap(),
            "external worktree actors did not release their process fence"
        );
        let quiescence = store
            .claim_chat_quiescence(identity)
            .unwrap()
            .expect("the process fence is free once every actor let go");
        assert!(
            store
                .claim_chat_process_presence(identity)
                .unwrap()
                .is_none(),
            "the retained exclusive claim fences new actors through the destructive operation"
        );
        drop(quiescence);
    }

    #[test]
    fn usage_snapshot_requires_every_field_its_current_writer_emits() {
        let mut incomplete = serde_json::to_value(UsageSnapshot::default()).unwrap();
        incomplete["codex"]
            .as_object_mut()
            .unwrap()
            .remove("read_unix_ms");
        assert!(serde_json::from_value::<UsageSnapshot>(incomplete).is_err());
    }

    #[test]
    fn recorder_refuses_to_resume_behind_a_complete_corrupt_record() {
        let (_temporary, store) = test_chat_store();
        let identity = "00000000000000000000000000000033";
        store
            .create_recorder(&test_created_record(identity, 1))
            .unwrap();
        OpenOptions::new()
            .append(true)
            .open(store.log_path(identity))
            .unwrap()
            .write_all(b"not-json\n")
            .unwrap();
        assert!(store.open_recorder(identity).is_err());
    }

    #[test]
    fn recorder_never_appends_to_a_path_replaced_after_validation() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000003a";
        drop(
            store
                .create_recorder(&test_created_record(identity, 1))
                .unwrap(),
        );
        let path = store.log_path(identity);
        let displaced = path.with_extension("displaced");
        let replacement = format!(
            "{}\n",
            serde_json::to_string(&test_created_record(identity, 2)).unwrap()
        );

        let error = store
            .open_recorder_observed(identity, || {
                fs::rename(&path, &displaced).unwrap();
                seeddesk_atomic_file::write(&path, replacement.as_bytes()).unwrap();
            })
            .unwrap_err();
        assert!(format!("{error:#}").contains("replaced"));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            replacement,
            "a validated descriptor is never exchanged for the new path before append"
        );
    }
}
