use super::*;
use crate::events::store::{DirtyChats, StoreChanges, MAX_QUEUED_CHAT_INVALIDATIONS};
use crate::frontend::headless::{HeadlessMutator, Lane};

fn empty_store_observation(
    serial: u64,
    discovery_traversal_finished: bool,
    scan_error: Option<&str>,
) -> crate::ChatStoreObservationResult {
    crate::ChatStoreObservationResult {
        serial,
        sidecars: Vec::new(),
        awaited: Vec::new(),
        discoveries: Vec::new(),
        noticed: Vec::new(),
        selection_requested: None,
        launch_restart_requested: None,
        launch_restart_withdrawn: None,
        scan_error: scan_error.map(str::to_owned),
        discovery_cursor: None,
        discovery_traversal_finished,
        listed_archived: None,
    }
}

#[track_caller]
fn complete_history_reads(window: &mut HeadlessMutator) -> bool {
    let mut restored = false;
    loop {
        window.mutator.poll_transcript_restores();
        let Some(read) = window.history_read() else {
            break;
        };
        read.complete();
        restored = true;
    }
    restored
}

#[track_caller]
fn answer_not_modified(window: &mut HeadlessMutator, request: FrontendHostOperationRequest) {
    let mut reply = crate::frontend::headless::accepted_host_command(&request, "unchanged");
    reply.payload = Some(ChatHostWirePayload::NotModified);
    answer_host_and_poll(window, request, reply);
}

fn idle_history(window: &mut HeadlessMutator, count: usize) {
    window.mutator.chats =
        super::render_performance::synthetic_chats(&window.mutator.chat_store, count).into();
    for entry in &mut window.mutator.chats {
        settle_as_history(entry);
    }
    window.mutator.active_chat = None;
    window.mutator.readiness.known = Arc::new(
        window
            .mutator
            .chats
            .iter()
            .map(|entry| entry.identity().to_owned())
            .collect(),
    );
    window.mutator.readiness.resync = None;
    window.mutator.readiness.catalog = false;
    window.mutator.readiness.store_requests = false;
    window.mutator.readiness.models = false;
    window.mutator.readiness.manager = false;
    window.mutator.readiness.hunt = false;
    window.mutator.readiness.retries = false;
    window.mutator.next_shared_poll = None;
}

/// Make one synthetic chat a reclaimed archive, which needs no maintenance.
fn settle_as_history(entry: &mut ChatEntry) {
    entry.chat.archived = true;
    entry.shared.workspace_present = false;
    entry.shared.liveness = SharedLiveness::Dormant;
    entry.shared.storage.stop_refreshing();
    entry.chat.trim_retained_transcript_to(1, 0);
    entry.chat.release_inactive_projection();
    entry.shared.settled_workspace_cleanup = Some(WorkspaceCleanupInputs::of(entry));
}

fn read_due_chat_storage(window: &mut HeadlessMutator) -> bool {
    window.mutator.poll_chat_storage();
    if window.mutator.workers.chat_storage_pending.is_none() {
        return false;
    }
    window.finish(Lane::ChatStorage);
    assert!(window.mutator.workers.chat_storage_pending.is_none());
    true
}

fn measured_chat(window: &mut HeadlessMutator, identity: &str) -> usize {
    let index = window.store_recorded_chat(&test_created_record(identity, 7), &[]);
    window.mutator.active_chat = None;
    let directory = window
        .mutator
        .chat_store
        .shared_state_directory
        .join(format!("{identity}-workspace"));
    std::fs::create_dir_all(&directory).unwrap();
    seeddesk_atomic_file::write(directory.join("built"), b"output").unwrap();
    window.mutator.chats[index].shared.directory = directory;
    window.mutator.chats[index].shared.workspace_present = true;
    window.mutator.chats[index].shared.storage.refresh_now();
    window.mutator.readiness.storage_dirty = true;
    assert!(read_due_chat_storage(window), "a new chat is measured");
    assert!(window.mutator.chats[index].shared.storage.label().is_some());
    index
}

fn chat_notice(identity: &str) -> StoreChanges {
    StoreChanges {
        chats: [identity.to_owned()].into(),
        metadata: [identity.to_owned()].into(),
        ..StoreChanges::default()
    }
}

fn append_answer(window: &HeadlessMutator, index: usize, text: &str) {
    let mut recorder = window
        .mutator
        .chat_store
        .open_recorder(window.mutator.chats[index].identity())
        .unwrap();
    recorder
        .record(&test_final_record(text, text, None))
        .unwrap();
}

fn deliver_cleanup(window: &mut HeadlessMutator, index: usize, outcome: WorkspaceCleanupOutcome) {
    let entry = &window.mutator.chats[index];
    let identity = entry.identity().to_owned();
    let path = entry.shared.directory.clone();
    deliver_workspace_cleanup(window, identity, path, outcome);
}

fn admit_cleanup(window: &mut HeadlessMutator, index: usize) {
    let entry = &window.mutator.chats[index];
    let identity = entry.identity().to_owned();
    window
        .mutator
        .workspace_cleanup_inputs
        .insert(identity.clone(), WorkspaceCleanupInputs::of(entry));
    window.mutator.pending_workspace_cleanups.insert(identity);
}

fn quiet_whole_turn_window(history: usize) -> (HeadlessMutator, usize, String) {
    let mut window = HeadlessMutator::open();
    idle_history(&mut window, history);
    for index in 0..4.min(history) {
        let entry = &mut window.mutator.chats[index];
        entry.chat.archived = true;
        entry.chat.keep_worktree = true;
        entry.shared.workspace_present = true;
        entry.shared.storage.stop_refreshing();
        entry.shared.settled_workspace_cleanup = Some(WorkspaceCleanupInputs::of(entry));
    }
    let identity = "0000000000000000000000000000c1e0".to_owned();
    let active = window.store_chat(&identity);
    window.attach_host(active);
    {
        let entry = &mut window.mutator.chats[active];
        entry.shared.owner_active = true;
        entry.shared.workspace_present = false;
        entry.chat.status = ChatStatus::Ready;
        entry.shared.storage.stop_refreshing();
    }
    while window.host_request().is_some() {}
    window.mutator.active_chat = Some(active);
    window.report_idle_merge_manager();

    let far = seeddesk_core::clock::behaviour() + Duration::from_secs(3600);
    window.mutator.readiness.catalog = false;
    window.mutator.readiness.resync = None;
    window.mutator.readiness.store_requests = false;
    window.mutator.readiness.models = false;
    window.mutator.readiness.manager = false;
    window.mutator.readiness.retries = false;
    window.mutator.readiness.hunt = false;
    window.mutator.readiness.storage_dirty = false;
    window.mutator.readiness.storage_next = None;
    window.mutator.readiness.drafts = false;
    window.mutator.readiness.usage = false;
    window.mutator.readiness.settings = false;
    window.mutator.readiness.templates = false;
    window.mutator.readiness.tails = DirtyChats::default();
    window.mutator.readiness.sidecars = DirtyChats::default();
    window.mutator.readiness.notices = DirtyChats::default();
    window.mutator.next_shared_poll = None;
    window.mutator.next_workspace_refresh = far;
    window.mutator.next_gate_progress_refresh = far;
    window.mutator.next_test_jobs_refresh = far;
    window.mutator.next_usage_claim = far;
    window.mutator.workers.restart_probe.next_check = far;
    window.mutator.workers.active_generation.next_check = far;
    window.mutator.workers.workspace_space.stop();
    window.mutator.usage_polling = crate::usage::UsagePolling::Stopped;
    window.mutator.settle_attention_if_changed(true);
    window.mutator.relabel_controlled_windows();
    window.mutator.poll_maintainer_mode();
    window.mutator.frames.clear();
    window.mutator.frames.invalidate();
    window.whole_turn();
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.mutator.frames.clear();
    (window, active, identity)
}

#[test]
fn archive_catalog_discovery_ordering_and_new_chat() {
    seeddesk_test_seal::seal_test!();
    // Terminal launch observes an open window before the first store pass.
    let (temporary, repository) = crate::tests_prelude::test_repository();
    let launch = ChatStore::open(&repository).unwrap();
    assert!(!launch.mutator_window_is_running().unwrap());
    let mut window = HeadlessMutator::open_in(temporary, repository);
    assert!(launch.mutator_window_is_running().unwrap());

    // Adopting a discovered chat uses the worker snapshot without re-reading disk.
    let store = window.mutator.chat_store.clone();
    let discovered = "fffffffffffffffffffffffffffffff2";
    drop(
        store
            .create_recorder(&test_created_record(discovered, 1))
            .unwrap(),
    );
    store
        .write_chat_name(discovered, "Read by the worker")
        .unwrap();
    window.mutator.readiness.catalog = true;
    window.mutator.request_chat_store_observation();
    let observed = window.take_store_observation();
    let entry = observed
        .discoveries
        .iter()
        .find(|d| d.identity == discovered)
        .and_then(|d| d.outcome.as_ref().ok()?.as_ref())
        .expect("the pass read the new chat");
    assert_eq!(
        entry.records.custom_name.as_deref(),
        Some("Read by the worker")
    );
    store
        .write_chat_name(discovered, "Written after the read")
        .unwrap();
    store.write_chat_archived(discovered, true).unwrap();
    deliver_store_observation(&mut window, observed);
    let adopted = window
        .mutator
        .chats
        .iter()
        .find(|entry| entry.identity() == discovered)
        .expect("the discovered chat is listed");
    assert_eq!(
        adopted.chat.custom_name.as_deref(),
        Some("Read by the worker")
    );
    assert!(!adopted.chat.archived);

    // Discovery loads reclaimed history settled without extra cleanup work.
    let reclaimed_id = "ffffffffffffffffffffffffffffffa5";
    window.store_recorded_chat(
        &test_created_record(reclaimed_id, 1),
        &[test_final_record("saved", "Kept on disk", None)],
    );
    store.write_chat_archived(reclaimed_id, true).unwrap();
    for kept in [false, true] {
        store.write_chat_keep_worktree(reclaimed_id, kept).unwrap();
        let loaded = open_chat_log(&store.log_path(reclaimed_id))
            .unwrap()
            .unwrap();
        let entry = shared_entry_from_log(&store, loaded);
        assert_eq!(entry.chat.keep_worktree, kept);
        assert!(!entry.needs_maintenance());
        assert!(entry.shared.settled_workspace_cleanup.is_some());
        assert!(entry.chat.messages[0].text.is_empty());
        assert!(transcript_projection_is_behind(
            &entry.shared,
            &entry.chat.core
        ));
    }

    // Long archive: arriving coordinator tree joins without reindexing, then discovery
    // and new-chat creation still succeed past the old catalog ceiling.
    let mut window = HeadlessMutator::open();
    window
        .mutator
        .settings_store
        .set_provider_enabled(Backend::Codex, true)
        .unwrap();
    window
        .mutator
        .settings
        .enabled_providers
        .insert(Backend::Codex);
    let base_archived = 4_104;
    idle_history(&mut window, base_archived);
    assert!(window.mutator.chats.maintenance_indices().is_empty());
    let mut arriving =
        super::render_performance::synthetic_chats(&window.mutator.chat_store, base_archived + 3)
            .split_off(base_archived);
    let coordinator = arriving[2].identity().to_owned();
    let child = arriving[0].identity().to_owned();
    for (entry, (parent, usd)) in
        arriving
            .iter_mut()
            .zip([(Some(&coordinator), 3.0), (Some(&child), 5.0), (None, 2.0)])
    {
        settle_as_history(entry);
        entry.chat.child = parent
            .map(|parent| crate::ChildSetting::new(parent, crate::ChildGateMode::NoGates, false));
        entry.chat.spend.claude_usd = usd;
    }
    let before = window.mutator.chats.membership_examinations();
    let visits = window.mutator.chats.full_catalog_visits();
    for entry in arriving {
        window.mutator.chats.push(entry);
    }
    assert_eq!(
        window.mutator.chats.index_of(&coordinator),
        Some(base_archived + 2)
    );
    assert_eq!(window.mutator.chats.index_of(&child), Some(base_archived));
    assert!(window.mutator.chats.membership_examinations() - before < 16);
    let totals = window.mutator.chats.tree_spends();
    assert_eq!(window.mutator.chats.full_catalog_visits(), visits);
    assert_eq!(totals[&(base_archived + 2)].spend.claude_usd, 10.0);
    assert_eq!(totals[&(base_archived + 2)].chats_below, 2);
    assert_eq!(*totals, crate::tree_spends(&window.mutator.chats));
    drop(totals);

    let archived = base_archived + 3;
    let fresh = "fffffffffffffffffffffffffffffff1";
    drop(
        window
            .mutator
            .chat_store
            .create_recorder(&test_created_record(fresh, 1))
            .unwrap(),
    );
    window.mutator.readiness.catalog = true;
    window.mutator.request_chat_store_observation();
    let observed = window.take_store_observation();
    assert!(observed
        .discoveries
        .iter()
        .any(|entry| entry.identity == fresh));
    assert!(observed.discoveries.len() <= MAX_SHARED_CHAT_LOG_OPENS_PER_POLL);
    deliver_store_observation(&mut window, observed);
    assert_eq!(window.mutator.chats.len(), archived + 1);

    window
        .mutator
        .start_new_chat(ChatAgent::chosen(AgentModel::CodexSol))
        .unwrap();
    let identity = window.mutator.chats[window.mutator.active_chat.unwrap()]
        .identity()
        .to_owned();
    assert_eq!(window.mutator.chats.len(), archived + 2);
    window.settle_filesystem();
    let loaded = open_chat_log(&window.mutator.chat_store.log_path(&identity))
        .unwrap()
        .unwrap();
    assert_eq!(loaded.header.uuid, identity);
    assert!(!window
        .mutator
        .chats
        .iter()
        .find(|entry| entry.identity() == identity)
        .unwrap()
        .shared
        .liveness
        .is_provisional());
    assert_eq!(
        window
            .mutator
            .chats
            .iter()
            .filter(|entry| entry.chat.archived)
            .count(),
        archived
    );

    // Starting window lists in-use chats in its first slice and sizes the archive at once.
    let window = HeadlessMutator::open();
    let store = window.mutator.chat_store.clone();
    let in_use: BTreeSet<String> = (0..3).map(|index| format!("{:032x}", index * 61)).collect();
    let archived = 150;
    for index in 0..(archived + in_use.len()) {
        let identity = if index % 61 == 0 && index < 61 * 3 {
            format!("{:032x}", index)
        } else {
            format!("{:032x}", 0xa000 + index)
        };
        drop(
            store
                .create_recorder(&test_created_record(&identity, now_unix_ms()))
                .unwrap(),
        );
        if !in_use.contains(&identity) {
            seeddesk_atomic_file::write(store.archived_path(&identity), "").unwrap();
        }
    }
    let mut window = window.reopen();
    assert!(window.mutator.chats.is_empty());
    while window.mutator.chats.is_empty() {
        assert!(!window.observe_store_once());
    }
    let listed: BTreeSet<String> = window
        .mutator
        .chats
        .iter()
        .map(|entry| entry.identity().to_owned())
        .collect();
    assert!(in_use.is_subset(&listed));
    assert!(window.mutator.chats.len() < archived + in_use.len());
    assert_eq!(
        window.mutator.chat_catalog_pass.archive_arriving(),
        Some(archived)
    );
    window.observe_store();
    assert_eq!(window.mutator.chats.len(), archived + in_use.len());
    assert_eq!(window.mutator.chat_catalog_pass.archive_arriving(), None);
    assert_eq!(
        window
            .mutator
            .chats
            .iter()
            .filter(|entry| entry.chat.archived)
            .count(),
        archived
    );
}

#[test]
fn inactive_transcript_cache_eviction_and_reclaimed_archive_reopen() {
    seeddesk_test_seal::seal_test!();
    // Bounded unopened transcript cache pins active chat and restores evicted streams losslessly.
    let mut window = HeadlessMutator::open();
    idle_history(&mut window, 1_050);
    let identity = "fffffffffffffffffffffffffffffff2";
    let initial = "original".repeat(2_048);
    let target = window.store_recorded_chat(
        &test_created_record(identity, 1),
        &[TranscriptRecord::Delta {
            item: "answer".to_owned(),
            text: initial.to_owned(),
            model: None,
            at_unix_ms: Some(2),
        }],
    );
    let entry = window.mutator.chats.remove(target);
    window.mutator.chats.insert(0, entry);
    window.mutator.active_chat = Some(1);
    for entry in &mut window.mutator.chats[1..] {
        entry.shared.settled_workspace_cleanup = None;
        entry.chat.messages.last_mut().unwrap().text = "x".repeat(MAX_INACTIVE_TRANSCRIPT_BYTES);
    }
    window.mutator.enforce_inactive_transcript_budget();
    let retained = window
        .mutator
        .chats
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 1)
        .flat_map(|(_, entry)| &entry.chat.messages)
        .map(|message| message.text.capacity())
        .sum::<usize>();
    assert!(retained <= super::super::limits::MAX_INACTIVE_TRANSCRIPTS_BYTES);
    assert_eq!(
        window.mutator.chats[1]
            .chat
            .messages
            .last()
            .unwrap()
            .text
            .len(),
        MAX_INACTIVE_TRANSCRIPT_BYTES
    );
    let chat = &window.mutator.chats[0].chat;
    assert!(chat.messages[0].text.is_empty());
    assert_eq!(chat.transcript_base, 0);
    assert_eq!(chat.transcript_messages_total, 1);
    assert!(transcript_projection_is_behind(
        &window.mutator.chats[0].shared,
        &chat.core
    ));

    let suffix = " and the later streamed text";
    window
        .mutator
        .chat_store
        .open_recorder(identity)
        .unwrap()
        .record(&TranscriptRecord::Delta {
            item: "answer".to_owned(),
            text: suffix.to_owned(),
            model: None,
            at_unix_ms: Some(3),
        })
        .unwrap();
    window.mutator.poll_shared_tail_at(0);
    assert_eq!(window.mutator.chats[0].chat.transcript_messages_total, 1);
    window.mutator.transition_active_chat(Some(0));
    assert!(complete_history_reads(&mut window));
    let chat = &window.mutator.chats[0].chat;
    assert_eq!(chat.messages[0].text, format!("{initial}{suffix}"));
    assert_eq!(chat.transcript_messages_total, 1);
    assert!(chat.truncated_transcript_ordinals.is_empty());

    // Opening a reclaimed archive restores its text without starting a host.
    let mut window = HeadlessMutator::open();
    let index = window.store_recorded_chat(
        &test_created_record("ffffffffffffffffffffffffffffffa3", 1),
        &[test_final_record(
            "saved",
            "The complete saved answer",
            None,
        )],
    );
    window.mutator.active_chat = None;
    window.mutator.chats[index].chat.archived = true;
    window.mutator.chats[index].shared.workspace_present = false;
    admit_cleanup(&mut window, index);
    deliver_cleanup(&mut window, index, WorkspaceCleanupOutcome::Nothing);
    assert!(window.mutator.chats.maintenance_indices().is_empty());
    assert!(window.mutator.chats[index].chat.messages[0].text.is_empty());
    window.mutator.transition_active_chat(Some(index));
    complete_history_reads(&mut window);
    assert_eq!(
        window.mutator.chats[index].chat.messages[0].text,
        "The complete saved answer"
    );
    assert!(window.mutator.chats[index].shared.host.is_none());
    assert!(!window.mutator.chats[index].shared.host_start_pending);

    // Dormant archive unsent draft stays in recovery & memory accounting; unreadable
    // archive cost is reported once before becoming dormant; dormant children keep
    // their costs and cached sidebar rows when live costs change.
    idle_history(&mut window, 512);
    let draft_id = window.mutator.chats[37].identity().to_owned();
    window.mutator.chats[37]
        .chat
        .input
        .insert_str("Saved unsent words");
    assert!(window.mutator.chats.maintenance_indices().is_empty());
    let checkpoint = window.mutator.current_draft_checkpoint().unwrap();
    assert_eq!(checkpoint.chats[&draft_id].text, "Saved unsent words");
    assert!(window.mutator.retained_draft_projection_bytes() >= "Saved unsent words".len());

    for index in [36, 37] {
        window.mutator.chats[index].chat.spend_availability =
            crate::SpendAvailability::Unreadable {
                reason: "test unreadable record".to_owned(),
            };
    }
    window.mutator.chats[37].shared.created_unix_ms = 1_790_812_800_000;
    assert_eq!(window.mutator.chats.maintenance_indices(), [37]);
    window.mutator.note_unreadable_spending();
    assert!(window.mutator.notice.is_some());
    assert_eq!(window.mutator.chats.unreadable_spending_count(), 1);
    assert!(window.mutator.chats.maintenance_indices().is_empty());
    window.mutator.notice = None;
    window.mutator.note_unreadable_spending();
    assert!(window.mutator.notice.is_none());

    let parent = window.store_chat("ffffffffffffffffffffffffffffffa4");
    let parent_id = window.mutator.chats[parent].identity().to_owned();
    let child_id = window.mutator.chats[137].identity().to_owned();
    window.mutator.chats[137].chat.child = Some(crate::ChildSetting::new(
        &parent_id,
        crate::ChildGateMode::NoGates,
        false,
    ));
    window.mutator.chats[137].chat.spend.claude_usd = 3.0;
    window.mutator.chats[138].chat.child = Some(crate::ChildSetting::new(
        &child_id,
        crate::ChildGateMode::NoGates,
        false,
    ));
    window.mutator.chats[138].chat.spend.claude_usd = 5.0;
    let model = AgentModel::CodexSol.context_key().to_owned();
    window.mutator.chats[137]
        .chat
        .spend
        .codex_usd
        .insert(model.clone(), 0.25);
    window.mutator.chats[138]
        .chat
        .spend
        .codex_usd
        .insert(model, 1.25);
    window.mutator.chats[parent].chat.spend.claude_usd = 2.0;
    assert_eq!(window.mutator.chats.maintenance_indices(), [parent]);
    let rows = window.mutator.chats.sidebar_rows(false, false);
    assert_eq!(
        window.mutator.chats.tree_spends()[&parent].spend.claude_usd,
        10.0
    );
    window.mutator.chats[parent].chat.spend.claude_usd = 4.0;
    let updated = window.mutator.chats.tree_spends();
    assert_eq!(updated[&parent].spend.claude_usd, 12.0);
    assert_eq!(updated[&parent].chats_below, 2);
    assert_eq!(*updated, crate::tree_spends(&window.mutator.chats));
    assert!(Arc::ptr_eq(
        &rows,
        &window.mutator.chats.sidebar_rows(false, false)
    ));
    drop(updated);
    window.mutator.chats[138].chat.spend.claude_usd = 1.0;
    window.mutator.chats[138].chat.spend.codex_usd.clear();
    assert_eq!(
        *window.mutator.chats.tree_spends(),
        crate::tree_spends(&window.mutator.chats)
    );
    window.mutator.chats[137].chat.spend.codex_usd.clear();
    assert_eq!(
        *window.mutator.chats.tree_spends(),
        crate::tree_spends(&window.mutator.chats)
    );
    window.mutator.chats.swap(137, parent);
    assert_eq!(window.mutator.chats.index_of(&parent_id), Some(137));
    assert_eq!(
        *window.mutator.chats.tree_spends(),
        crate::tree_spends(&window.mutator.chats)
    );
}

#[test]
fn chat_storage_walk_cadence_and_notice_suppression() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();

    // Resting chat is walked once, restores its last reading in a next window without
    // walking again, and resumes only while running something.
    let id_rest = "0000000000000000000000000000057e";
    let rest_idx = measured_chat(&mut window, id_rest);
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    let directory = window.mutator.chats[rest_idx].shared.directory.clone();
    let label = window.mutator.chats[rest_idx].shared.storage.label();
    let restored = window
        .mutator
        .chat_store
        .read_chat_allocated_bytes(id_rest, &directory);
    assert_eq!(
        restored,
        window.mutator.chats[rest_idx]
            .shared
            .storage
            .allocated_bytes()
    );
    let mut next = crate::storage::ChatStorageUsage::pending();
    next.restore_allocated_bytes(restored);
    assert_eq!(next.label(), label);
    assert!(next.is_resting() && next.deadline().is_none());
    let mut older = crate::storage::ChatStorageUsage::pending();
    older.restore_allocated_bytes(None);
    assert!(!older.is_resting() && older.deadline().is_some());

    for _ in 0..5 {
        window.advance(Duration::from_secs(60));
        assert!(!read_due_chat_storage(&mut window));
    }
    assert!(window.mutator.readiness.storage_next.is_none());

    // A live hosted Ready chat and a parked chat without an active gate or VM both stay at rest.
    window.attach_host(rest_idx);
    window.mutator.chats[rest_idx].shared.owner_active = true;
    window.mutator.chats[rest_idx].chat.status = ChatStatus::Ready;
    for _ in 0..5 {
        window.advance(Duration::from_secs(60));
        assert!(!read_due_chat_storage(&mut window));
    }
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    assert!(window.mutator.readiness.storage_next.is_none());

    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 2;
        snapshot.status = "ready".to_owned();
        snapshot.provider_parked = true;
        snapshot.queued_messages = vec![crate::ChatHostQueuedMessageWire {
            item: "queued-1".to_owned(),
            text: "wait for child".to_owned(),
            refused: None,
        }];
    });
    for _ in 0..5 {
        window.advance(Duration::from_secs(60));
        assert!(!read_due_chat_storage(&mut window));
    }
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    assert!(window.mutator.readiness.storage_next.is_none());

    // Starting an active gate on a resting parked chat resumes storage refreshes until the gate
    // finishes, then captures one final post-completion reading before resting again.
    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 3;
        snapshot.status = "ready".to_owned();
        snapshot.provider_parked = true;
        snapshot.build_in_progress = true;
        snapshot.build_authoritative = true;
        snapshot.build_elapsed_millis = Some(1_000);
    });
    assert!(read_due_chat_storage(&mut window));
    assert!(!window.mutator.chats[rest_idx].shared.storage.is_resting());
    let before_growth = window.mutator.chats[rest_idx]
        .shared
        .storage
        .allocated_bytes()
        .unwrap();
    window.advance(crate::storage::CHAT_STORAGE_REFRESH_INTERVAL);
    assert!(read_due_chat_storage(&mut window));
    assert!(!window.mutator.chats[rest_idx].shared.storage.is_resting());
    seeddesk_atomic_file::write(directory.join("gate-artifact"), vec![0x5a_u8; 64 * 1024]).unwrap();
    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 4;
        snapshot.status = "ready".to_owned();
        snapshot.provider_parked = true;
        snapshot.build_in_progress = false;
    });
    window.advance(crate::storage::CHAT_STORAGE_REFRESH_INTERVAL);
    assert!(read_due_chat_storage(&mut window));
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    assert!(
        window.mutator.chats[rest_idx]
            .shared
            .storage
            .allocated_bytes()
            .unwrap()
            > before_growth
    );
    window.advance(Duration::from_secs(600));
    assert!(!read_due_chat_storage(&mut window));

    // When active work ends while a storage walk is already in flight, that pre-completion reading
    // must not immediately rest; one clean post-completion walk picks up the final size and rests.
    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 5;
        snapshot.status = "streaming".to_owned();
        snapshot.provider_parked = false;
    });
    assert!(read_due_chat_storage(&mut window));
    let before_inflight_growth = window.mutator.chats[rest_idx]
        .shared
        .storage
        .allocated_bytes()
        .unwrap();
    window.advance(crate::storage::CHAT_STORAGE_REFRESH_INTERVAL);
    window.mutator.poll_chat_storage();
    assert!(window.mutator.workers.chat_storage_pending.is_some());
    // Finish the worker before writing the final file so the in-flight reading captures the old
    // size, then end the turn before delivering that stale reading to the frontend.
    window.run(Lane::ChatStorage);
    seeddesk_atomic_file::write(directory.join("final-output"), vec![0x7c_u8; 64 * 1024]).unwrap();
    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 6;
        snapshot.status = "ready".to_owned();
        snapshot.completed_turns = 1;
    });
    window.deliver(Lane::ChatStorage);
    window.mutator.poll_chat_storage();
    assert!(window.mutator.workers.chat_storage_pending.is_none());
    assert!(
        !window.mutator.chats[rest_idx].shared.storage.is_resting(),
        "an in-flight walk started while active must schedule one post-completion walk before resting"
    );
    assert_eq!(
        window.mutator.chats[rest_idx]
            .shared
            .storage
            .allocated_bytes()
            .unwrap(),
        before_inflight_growth
    );
    window.advance(crate::storage::CHAT_STORAGE_REFRESH_INTERVAL);
    assert!(read_due_chat_storage(&mut window));
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    assert!(
        window.mutator.chats[rest_idx]
            .shared
            .storage
            .allocated_bytes()
            .unwrap()
            > before_inflight_growth
    );
    window.advance(Duration::from_secs(600));
    assert!(!read_due_chat_storage(&mut window));

    // A fast turn or workspace change observed only in a settled Ready snapshot still triggers one
    // fresh measurement on a resting hosted chat, then returns to rest.
    seeddesk_atomic_file::write(directory.join("quick-turn"), vec![0x33_u8; 64 * 1024]).unwrap();
    let before_quick_turn = window.mutator.chats[rest_idx]
        .shared
        .storage
        .allocated_bytes()
        .unwrap();
    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 7;
        snapshot.status = "ready".to_owned();
        snapshot.completed_turns = 2;
    });
    assert!(!window.mutator.chats[rest_idx].shared.storage.is_resting());
    assert!(window.mutator.readiness.storage_dirty);
    window.mutator.frames.clear();
    assert_eq!(window.mutator.next_dispatch_timeout(), Some(Duration::ZERO));
    assert!(read_due_chat_storage(&mut window));
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    assert!(
        window.mutator.chats[rest_idx]
            .shared
            .storage
            .allocated_bytes()
            .unwrap()
            > before_quick_turn
    );
    window.advance(Duration::from_secs(600));
    assert!(!read_due_chat_storage(&mut window));

    // A workspace change observed in a settled Ready snapshot also triggers one fresh reading.
    seeddesk_atomic_file::write(directory.join("manual-edit"), vec![0x44_u8; 64 * 1024]).unwrap();
    let before_workspace_edit = window.mutator.chats[rest_idx]
        .shared
        .storage
        .allocated_bytes()
        .unwrap();
    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 8;
        snapshot.status = "ready".to_owned();
        snapshot.completed_turns = 2;
        snapshot.workspace_dirty = true;
    });
    assert!(!window.mutator.chats[rest_idx].shared.storage.is_resting());
    assert!(read_due_chat_storage(&mut window));
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    assert!(
        window.mutator.chats[rest_idx]
            .shared
            .storage
            .allocated_bytes()
            .unwrap()
            > before_workspace_edit
    );
    window.advance(Duration::from_secs(600));
    assert!(!read_due_chat_storage(&mut window));

    // A Flake Gate run on a resting hosted chat resumes refreshes and rests once finished.
    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 9;
        snapshot.status = "ready".to_owned();
        snapshot.provider_parked = true;
        snapshot.completed_turns = 2;
        snapshot.workspace_dirty = true;
        snapshot.flake_gate = Some(crate::FlakeGateWire {
            required_repetitions: 5,
            checks: Vec::new(),
            omitted: 0,
            running: Some(crate::FlakeGateRunWire {
                elapsed_millis: 1_000,
                queued: false,
                check: Some("mutator:storage".to_owned()),
                repetition: Some(1),
                profile: None,
                tests_done: 0,
                tests_total: 1,
                failures: 0,
                finish_unix_ms: None,
            }),
        });
    });
    assert!(read_due_chat_storage(&mut window));
    assert!(!window.mutator.chats[rest_idx].shared.storage.is_resting());
    probe_and_answer_snapshot(&mut window, rest_idx, "", |snapshot| {
        snapshot.revision = 10;
        snapshot.status = "ready".to_owned();
        snapshot.provider_parked = true;
        snapshot.completed_turns = 2;
        snapshot.workspace_dirty = true;
        snapshot.flake_gate = None;
    });
    window.advance(crate::storage::CHAT_STORAGE_REFRESH_INTERVAL);
    assert!(read_due_chat_storage(&mut window));
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    window.advance(Duration::from_secs(600));
    assert!(!read_due_chat_storage(&mut window));

    // A resting chat's notice measures it once, then rests again.
    window.mutator.note_store_changes(chat_notice(id_rest));
    assert!(read_due_chat_storage(&mut window));
    assert!(window.mutator.chats[rest_idx].shared.storage.is_resting());
    window.advance(Duration::from_secs(600));
    assert!(!read_due_chat_storage(&mut window));

    // A live working chat's notices neither hurry nor discard its in-flight storage reading.
    let id_live = "00000000000000000000000000000580";
    let live_idx = measured_chat(&mut window, id_live);
    window.attach_host(live_idx);
    window.mutator.chats[live_idx].shared.owner_active = true;
    window.mutator.chats[live_idx].chat.status = ChatStatus::Streaming;
    assert!(read_due_chat_storage(&mut window));
    assert!(!window.mutator.chats[live_idx].shared.storage.is_resting());
    for _ in 0..6 {
        window.advance(Duration::from_secs(1));
        window.mutator.note_store_changes(chat_notice(id_live));
        assert!(!read_due_chat_storage(&mut window));
    }
    window.advance(crate::storage::CHAT_STORAGE_REFRESH_INTERVAL);
    window.mutator.poll_chat_storage();
    assert!(window.mutator.workers.chat_storage_pending.is_some());
    let generation = window.mutator.chats[live_idx].shared.storage.generation();
    for _ in 0..6 {
        window.mutator.note_store_changes(chat_notice(id_live));
    }
    window.finish(Lane::ChatStorage);
    assert_eq!(
        window.mutator.chats[live_idx].shared.storage.generation(),
        generation
    );
    assert!(!read_due_chat_storage(&mut window));
    window.advance(crate::storage::CHAT_STORAGE_REFRESH_INTERVAL);
    assert!(read_due_chat_storage(&mut window));
    window.mutator.chats[live_idx].chat.status = ChatStatus::Ready;
    window.advance(crate::storage::CHAT_STORAGE_REFRESH_INTERVAL);
    assert!(read_due_chat_storage(&mut window));
    assert!(window.mutator.chats[live_idx].shared.storage.is_resting());

    // An archived chat without a workspace measures nothing on notices.
    let id_arch = "00000000000000000000000000000582";
    let arch_idx = measured_chat(&mut window, id_arch);
    window.mutator.chats[arch_idx].chat.archived = true;
    window.mutator.chats[arch_idx].shared.workspace_present = false;
    window.mutator.chats[arch_idx]
        .shared
        .storage
        .stop_refreshing();
    window.mutator.readiness.storage_dirty = true;
    for _ in 0..6 {
        window.mutator.note_store_changes(chat_notice(id_arch));
        assert!(!read_due_chat_storage(&mut window));
        window.advance(Duration::from_secs(60));
    }
    assert_eq!(
        window.mutator.chats[arch_idx].shared.storage.deadline(),
        None
    );

    // Exhaustive predicate matrix for `chat_storage_may_change`: only genuine disk-mutating
    // provider, command, gate/Flake Gate, or running-VM states keep 15s polling alive.
    let id_matrix = "00000000000000000000000000000584";
    let matrix_idx = window.store_chat(id_matrix);
    window.attach_host(matrix_idx);
    let reset_idle = |entry: &mut ChatEntry| {
        entry.chat.status = ChatStatus::Ready;
        entry.chat.background_tasks = 0;
        entry.chat.live_subordinate_agents = 0;
        entry.shared.host_revision = 1;
        entry.shared.liveness = SharedLiveness::Live {
            status: "ready".to_owned(),
            accepts_handover: true,
            submission_fenced: false,
        };
        entry.shared.provider_parked = false;
        entry.shared.background_tasks_overdue = false;
        entry.shared.host_queued.clear();
        entry.shared.pending_submission = None;
        entry.shared.agent_input_snapshots_awaited = 0;
        entry.shared.submission_described_from = None;
        entry.shared.pending_host_operations.clear();
        entry.shared.authoritative_gate_progress = None;
        entry.shared.flake_gate = None;
        entry.shared.vm = None;
    };
    reset_idle(&mut window.mutator.chats[matrix_idx]);
    assert!(!super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));

    for active_status in [
        ChatStatus::Connecting,
        ChatStatus::Waiting,
        ChatStatus::Streaming,
        ChatStatus::Stalled,
        ChatStatus::TransportProblem("retrying".to_owned()),
    ] {
        reset_idle(&mut window.mutator.chats[matrix_idx]);
        window.mutator.chats[matrix_idx].chat.status = active_status.clone();
        assert!(
            super::super::operations::chat_storage_may_change(&window.mutator.chats[matrix_idx]),
            "live status {active_status:?} holds the worktree and must refresh storage"
        );
    }

    for idle_status in [
        ChatStatus::Ready,
        ChatStatus::UsageLimited,
        ChatStatus::CapacityLimited,
        ChatStatus::TransientError,
        ChatStatus::CredentialLimited,
        ChatStatus::Failed("stopped".to_owned()),
    ] {
        reset_idle(&mut window.mutator.chats[matrix_idx]);
        window.mutator.chats[matrix_idx].chat.status = idle_status.clone();
        assert!(
            !super::super::operations::chat_storage_may_change(&window.mutator.chats[matrix_idx]),
            "released status {idle_status:?} with no background/gate/VM work must rest"
        );
    }

    // Background tasks (including overdue ones), subordinate agents, post-turn settling,
    // unparked ready queues, pending submissions, and in-flight non-Stop commands stay active.
    reset_idle(&mut window.mutator.chats[matrix_idx]);
    window.mutator.chats[matrix_idx].chat.background_tasks = 1;
    window.mutator.chats[matrix_idx]
        .shared
        .background_tasks_overdue = true;
    assert!(super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));

    reset_idle(&mut window.mutator.chats[matrix_idx]);
    window.mutator.chats[matrix_idx]
        .chat
        .live_subordinate_agents = 1;
    assert!(super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));

    reset_idle(&mut window.mutator.chats[matrix_idx]);
    window.mutator.chats[matrix_idx].shared.liveness = SharedLiveness::Live {
        status: "ready".to_owned(),
        accepts_handover: true,
        submission_fenced: true,
    };
    assert!(super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));

    reset_idle(&mut window.mutator.chats[matrix_idx]);
    window.mutator.chats[matrix_idx]
        .shared
        .host_queued
        .push(QueuedMessage {
            item: "queued-ready".to_owned(),
            text: "run next".to_owned(),
        });
    assert!(super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));
    window.mutator.chats[matrix_idx].shared.provider_parked = true;
    assert!(
        !super::super::operations::chat_storage_may_change(&window.mutator.chats[matrix_idx]),
        "a parked chat holding a queued follow-up without a running gate must rest"
    );

    reset_idle(&mut window.mutator.chats[matrix_idx]);
    window.mutator.chats[matrix_idx].shared.pending_submission =
        Some(pending_submission("submit-storage", "build this"));
    assert!(super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));

    reset_idle(&mut window.mutator.chats[matrix_idx]);
    reserve_frontend_host_operation(
        &mut window.mutator.chats[matrix_idx]
            .shared
            .pending_host_operations,
        &ChatHostWireCommand::Candidate {
            action: CandidateAction::Try,
            merge_manager_socket: None,
            request: CandidateRequest::Ordinary,
            repair_operation: None,
        },
    )
    .unwrap();
    assert!(super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));
    reset_idle(&mut window.mutator.chats[matrix_idx]);
    reserve_frontend_host_operation(
        &mut window.mutator.chats[matrix_idx]
            .shared
            .pending_host_operations,
        &ChatHostWireCommand::Stop,
    )
    .unwrap();
    assert!(!super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));

    // VM phases: active guest phases refresh; off/idle/waiting/failed rest.
    let vm_in = |phase: &str| crate::VmStatusWire {
        phase: phase.to_owned(),
        detail: None,
        revision_oid: None,
        incarnation: None,
        accepted: false,
        profile: None,
        grant_available: false,
        release_available: matches!(
            phase,
            "idle" | "waiting" | "booting" | "ready" | "degraded" | "pausing"
        ),
        failure: None,
        archived: false,
    };
    for phase in ["booting", "ready", "degraded", "pausing", "stopping"] {
        reset_idle(&mut window.mutator.chats[matrix_idx]);
        window.mutator.chats[matrix_idx].shared.vm = Some(vm_in(phase));
        assert!(
            super::super::operations::chat_storage_may_change(&window.mutator.chats[matrix_idx]),
            "VM phase {phase:?} can write or reclaim overlay files"
        );
    }
    for phase in ["off", "idle", "waiting", "failed"] {
        reset_idle(&mut window.mutator.chats[matrix_idx]);
        window.mutator.chats[matrix_idx].shared.vm = Some(vm_in(phase));
        assert!(
            !super::super::operations::chat_storage_may_change(&window.mutator.chats[matrix_idx]),
            "VM phase {phase:?} runs no guest and must rest"
        );
    }

    // A dormant host never keeps storage polling alive even if stale gate/VM/status fields remain.
    reset_idle(&mut window.mutator.chats[matrix_idx]);
    window.mutator.chats[matrix_idx].chat.status = ChatStatus::Streaming;
    window.mutator.chats[matrix_idx].shared.vm = Some(vm_in("ready"));
    crate::frontend::chat_state::project_authoritative_gate_progress(
        &mut window.mutator.chats[matrix_idx]
            .shared
            .authoritative_gate_progress,
        crate::frontend::chat_state::ObservedGate {
            running: true,
            elapsed_millis: Some(500),
            authoritative: true,
            ..Default::default()
        },
        seeddesk_core::clock::behaviour(),
    );
    window.mutator.chats[matrix_idx].shared.liveness = SharedLiveness::Dormant;
    assert!(!super::super::operations::chat_storage_may_change(
        &window.mutator.chats[matrix_idx]
    ));
}

#[test]
fn store_observation_readiness_invalidations_and_tail_budget() {
    seeddesk_test_seal::seal_test!();
    // Pure queue invariants: duplicate coalescing, fairness, overflow, ready-chat visit.
    let mut dirty = DirtyChats::default();
    for _ in 0..1_000 {
        dirty.insert("a".to_owned());
    }
    dirty.insert("b".to_owned());
    assert_eq!(dirty.pop().as_deref(), Some("a"));
    dirty.insert("a".to_owned());
    assert_eq!(dirty.pop().as_deref(), Some("b"));
    assert_eq!(dirty.pop().as_deref(), Some("a"));
    assert!(dirty.is_empty());
    for index in 0..=MAX_QUEUED_CHAT_INVALIDATIONS {
        dirty.insert(format!("{index:032x}"));
    }
    assert!(dirty.overflow);
    assert_eq!(
        std::iter::from_fn(|| dirty.pop()).count(),
        MAX_QUEUED_CHAT_INVALIDATIONS
    );

    let mut notices = VecDeque::from_iter((0..64).map(|index| format!("{index:032x}")));
    let visits = crate::frontend::limits::noticed_host_probe_visits(&mut notices, |identity| {
        let index = usize::from_str_radix(identity, 16).unwrap();
        Some((index, index < 63))
    });
    assert_eq!(visits, [63]);
    assert_eq!(notices.len(), 63);

    // Replacing a catalog member refreshes `known` even when the chat count is unchanged.
    crate::name_test_session("new-session");
    let mut window = HeadlessMutator::open();
    let removed = "0000000000000000000000000000ee04";
    let added = "0000000000000000000000000000ee05";
    window.store_chat(removed);
    window.mutator.readiness.known = Arc::new(BTreeSet::from([removed.to_owned()]));
    assert!(window.mutator.remove_chat_entry_by_identity(removed));
    std::fs::remove_file(window.mutator.chat_store.log_path(removed)).unwrap();
    window.store_chat(added);
    window.mutator.request_chat_store_observation();
    assert_eq!(
        *window.mutator.readiness.known,
        BTreeSet::from([added.to_owned()])
    );
    let initial_obs = window.take_store_observation();
    deliver_store_observation(&mut window, initial_obs);

    // Recovery notice published after initial scan is discovered via record change.
    let recovery_id = "0000000000000000000000000000ee03";
    window.store_chat(recovery_id);
    assert!(window.mutator.restart_notices.is_empty());
    let independent =
        crate::tests_prelude::independently_reopened_chat_store(&window.mutator.chat_store);
    independent
        .write_restart_notice(
            recovery_id,
            &crate::DurableRestartNotice::new("old-session", AgentModel::CodexSol61),
        )
        .unwrap();
    window.dispatch_notifications();
    window.mutator.request_chat_store_observation();
    let result = window.take_store_observation();
    assert!(result
        .sidecars
        .iter()
        .any(|sidecar| sidecar.query.identity == recovery_id && sidecar.restart_resume_needed));
    deliver_store_observation(&mut window, result);
    assert!(!window.mutator.restart_notices.is_empty());

    // Archived transcript append wakes calloop without rebuilding sidebar metadata.
    let changed = window.store_chat("00000000000000000000000000000b01");
    let untouched = window.store_chat("00000000000000000000000000000b02");
    window.mutator.active_chat = None;
    window.mutator.chats[changed].chat.archived = true;
    window.dispatch_notifications();
    window.mutator.readiness.tails = DirtyChats::default();
    window.mutator.readiness.sidecars = DirtyChats::default();
    window.mutator.readiness.resync = None;
    window.mutator.readiness.catalog = false;
    window.mutator.readiness.known = Arc::new(
        window
            .mutator
            .chats
            .iter()
            .map(|e| e.identity().to_owned())
            .collect(),
    );
    let before = window.mutator.readiness.tail_reads;
    append_answer(&window, changed, "An appended answer");
    window.dispatch_notifications();
    window.mutator.poll_scheduled_chat_tails();
    assert_eq!(window.mutator.readiness.tail_reads - before, 1);
    assert!(window.mutator.chats[changed]
        .chat
        .messages
        .iter()
        .any(|m| m.text == "An appended answer"));
    assert!(!window.mutator.chats[untouched]
        .chat
        .messages
        .iter()
        .any(|m| m.text == "An appended answer"));
    assert!(window.mutator.readiness.sidecars.is_empty());

    // Tail burst respects MAX_SHARED_TAILS_PER_POLL and drains its continuation.
    for index in window.mutator.chats.len()..9 {
        window.store_chat(&format!("{:032x}", index + 100));
    }
    window.dispatch_notifications();
    window.mutator.readiness.tails = DirtyChats::default();
    for entry in &window.mutator.chats {
        for _ in 0..10 {
            window
                .mutator
                .readiness
                .tails
                .insert(entry.identity().to_owned());
        }
    }
    let before = window.mutator.readiness.tail_reads;
    window.mutator.poll_scheduled_chat_tails();
    assert_eq!(
        window.mutator.readiness.tail_reads - before,
        MAX_SHARED_TAILS_PER_POLL
    );
    assert!(!window.mutator.readiness.tails.is_empty());
    window.mutator.poll_scheduled_chat_tails();
    window.mutator.poll_scheduled_chat_tails();
    assert_eq!(window.mutator.readiness.tail_reads - before, 9);
    assert!(window.mutator.readiness.tails.is_empty());

    // Launch requests, read-error retries, and newer invalidations surviving in-flight observations.
    let mut window = HeadlessMutator::open();
    idle_history(&mut window, 0);
    let store = crate::tests_prelude::independently_reopened_chat_store(&window.mutator.chat_store);
    let first = "0000000000000000000000000000ee01";
    let second = "0000000000000000000000000000ee02";
    store.request_launch_restart(first).unwrap();
    window.dispatch_notifications();
    assert!(window.mutator.readiness.store_requests);
    window.mutator.request_chat_store_observation();
    let result = window.take_store_observation();
    assert_eq!(result.launch_restart_requested.as_deref(), Some(first));
    assert!(result.sidecars.is_empty() && result.discoveries.is_empty());
    store.request_launch_restart(second).unwrap();
    window.dispatch_notifications();
    deliver_store_observation(&mut window, result);
    assert!(window.mutator.readiness.store_requests);
    window.mutator.request_chat_store_observation();
    let result = window.take_store_observation();
    assert_eq!(result.launch_restart_requested.as_deref(), Some(second));
    assert!(result.sidecars.is_empty() && result.discoveries.is_empty());
    deliver_store_observation(&mut window, result);
    window.settle_filesystem();

    window.mutator.workers.chat_store_observation_pending = Some(81);
    deliver_store_observation(
        &mut window,
        empty_store_observation(81, false, Some("temporary read failure")),
    );
    let retry = window.mutator.readiness.store_retry.unwrap();
    window.mutator.request_chat_store_observation();
    assert!(window
        .mutator
        .workers
        .chat_store_observation_pending
        .is_none());
    window.advance(retry - seeddesk_core::clock::behaviour());
    window.mutator.request_chat_store_observation();
    assert!(window
        .mutator
        .workers
        .chat_store_observation_pending
        .is_some());
    assert!(window.mutator.readiness.store_retry.is_none());
    let result = window.take_store_observation();
    deliver_store_observation(&mut window, result);
    assert!(window.mutator.readiness.store_retry.is_none());
    assert!(!window.mutator.readiness.catalog);

    window.mutator.readiness.observation_epoch = window.mutator.readiness.catalog_epoch;
    window.mutator.workers.chat_store_observation_pending = Some(77);
    window.mutator.note_store_changes(StoreChanges {
        resync: true,
        ..Default::default()
    });
    deliver_store_observation(&mut window, empty_store_observation(77, true, None));
    assert!(window.mutator.readiness.catalog);
    assert!(window.mutator.readiness.resync.is_some());
    assert!(window.mutator.chat_discovery_cursor.is_none());

    // Large archive targeted wake, probe coalescing, and bounded resync slice.
    idle_history(&mut window, 1_024);
    assert!(window.mutator.chats.maintenance_indices().is_empty());
    let identity = window.mutator.chats[137].identity().to_owned();
    let before = window.mutator.chats.membership_examinations();
    let visits = window.mutator.chats.full_catalog_visits();
    window.mutator.note_store_changes(chat_notice(&identity));
    let queries = window.mutator.shared_chat_sidecar_queries();
    assert_eq!(queries.len(), 1);
    assert_eq!(queries[0].identity, identity);
    assert_eq!(window.mutator.chats.maintenance_indices(), [137]);
    assert!(window.mutator.chats.membership_examinations() - before < 16);
    assert_eq!(window.mutator.chats.full_catalog_visits(), visits);

    window.mutator.chats[137].shared.probe_requested = true;
    window.mutator.schedule_requested_host_probes();
    window.mutator.chats[137].shared.probe_requested = true;
    window.mutator.schedule_requested_host_probes();
    assert_eq!(
        window.mutator.noticed_host_probes,
        VecDeque::from([identity])
    );
    assert!(!window.mutator.chats[137].shared.probe_requested);
    assert_eq!(
        window.mutator.next_shared_poll,
        Some(seeddesk_core::clock::behaviour())
    );

    let model_passes = window.mutator.readiness.model_passes;
    window.mutator.note_store_changes(StoreChanges {
        resync: true,
        ..Default::default()
    });
    window.mutator.schedule_resync_slice();
    let queries = window.mutator.shared_chat_sidecar_queries();
    assert_eq!(queries.len(), crate::MAX_SHARED_SIDECARS_PER_OBSERVATION);
    assert!(window.mutator.readiness.resync.is_some());
    assert_eq!(window.mutator.readiness.model_passes, model_passes);
}

#[test]
fn idle_history_deadlines_and_reclaimed_archive_bookkeeping() {
    seeddesk_test_seal::seal_test!();
    use super::super::metadata_publication::{PublicationKind, PublicationValue};

    // Unchanged large history does zero polling/projection/controller work and sleeps
    // to its owned deadline across panels and historical chats.
    let mut window = HeadlessMutator::open();
    idle_history(&mut window, 1_024);
    let known = Arc::clone(&window.mutator.readiness.known);
    window.mutator.read_flake_hunt_now();
    window.dispatch_notifications();
    window.mutator.readiness.hunt = false;
    let controller_reads = window.mutator.readiness.controller_reads;
    for _ in 0..120 {
        window.advance(Duration::from_secs(60));
        window.mutator.poll_shared_chats();
        window.mutator.reconcile_changed_chat_models();
        window.mutator.poll_chat_storage();
        window.mutator.poll_flake_hunt();
        assert!(!window.mutator.shared_work_ready());
        assert_eq!(window.mutator.hunt_input_deadline(), None);
    }
    assert!(window.mutator.workers.chat_storage_pending.is_none());
    assert!(window.mutator.readiness.storage_next.is_none());
    assert_eq!(window.mutator.readiness.tail_reads, 0);
    assert_eq!(window.mutator.readiness.model_passes, 0);
    assert_eq!(window.mutator.readiness.controller_reads, controller_reads);
    assert!(Arc::ptr_eq(&known, &window.mutator.readiness.known));
    assert!(window
        .mutator
        .workers
        .chat_store_observation_pending
        .is_none());

    let now = seeddesk_core::clock::behaviour();
    let interval = crate::frontend::limits::RESTART_PROBE_INTERVAL;
    window.mutator.readiness.drafts = false;
    window.mutator.readiness.usage = false;
    window.mutator.readiness.settings = false;
    window.mutator.readiness.templates = false;
    window.mutator.frames.clear();
    window.mutator.workers.workspace_space.stop();
    window.mutator.workers.restart_probe.next_check = now + interval;
    window.mutator.workers.active_generation.next_check = now + interval;
    window.mutator.next_usage_claim = now + interval;
    window.mutator.next_test_jobs_refresh = now + interval;
    assert_eq!(window.mutator.next_dispatch_timeout(), Some(interval));
    window.mutator.flake_hunt = Some(crate::FlakeHuntPanel::default());
    assert_eq!(window.mutator.next_dispatch_timeout(), Some(interval));
    window.mutator.flake_hunt = None;
    window.mutator.release_gate_open = true;
    assert_eq!(window.mutator.next_dispatch_timeout(), Some(interval));
    window.mutator.release_gate_open = false;
    window.mutator.active_chat = Some(137);
    assert!(!window.mutator.active_workspace_observation_available());
    assert_eq!(window.mutator.next_dispatch_timeout(), Some(interval));

    // Cleanup receipts wait for host retirement and reject newer invalidations or deferrals.
    let mut window = HeadlessMutator::open();
    let index = window.store_chat("ffffffffffffffffffffffffffffffa2");
    let identity = window.mutator.chats[index].identity().to_owned();
    window.mutator.chats[index].chat.archived = true;
    window.mutator.chats[index].shared.workspace_present = false;
    window.mutator.chats[index].shared.owner_active = true;
    admit_cleanup(&mut window, index);
    deliver_cleanup(&mut window, index, WorkspaceCleanupOutcome::Nothing);
    assert_eq!(window.mutator.chats.maintenance_indices(), [index]);
    window.mutator.chats[index].shared.owner_active = false;
    assert!(window.mutator.chats.maintenance_indices().is_empty());

    window.mutator.forget_settled_workspace_cleanup(&identity);
    admit_cleanup(&mut window, index);
    window.mutator.note_store_changes(chat_notice(&identity));
    deliver_cleanup(&mut window, index, WorkspaceCleanupOutcome::Nothing);
    assert!(window.mutator.chats[index]
        .shared
        .settled_workspace_cleanup
        .is_none());
    assert_eq!(window.mutator.chats.maintenance_indices(), [index]);
    admit_cleanup(&mut window, index);
    deliver_cleanup(&mut window, index, WorkspaceCleanupOutcome::Deferred);
    assert!(window.mutator.chats[index]
        .shared
        .settled_workspace_cleanup
        .is_none());

    // Reconciling live chats examines only the entries it mutates.
    idle_history(&mut window, 256);
    let live = 64;
    for index in 0..live {
        window.mutator.chats[index].chat.archived = false;
        window.mutator.chats[index].shared.settled_workspace_cleanup = None;
    }
    assert_eq!(window.mutator.chats.maintenance_indices().len(), live);
    let pass = |window: &mut HeadlessMutator| {
        window.mutator.models_changed();
        window.mutator.poll_shared_chats();
        window.mutator.reconcile_changed_chat_models();
    };
    for _ in 0..4 {
        pass(&mut window);
    }
    let before = window.mutator.chats.membership_examinations();
    for _ in 0..24 {
        pass(&mut window);
    }
    assert!(window.mutator.chats.membership_examinations() - before < live);
    assert_eq!(window.mutator.chats.maintenance_indices().len(), live);

    // Live bookkeeping never visits reclaimed archives regardless of archive size.
    for count in [0, 2_048] {
        let mut window = HeadlessMutator::open();
        idle_history(&mut window, count);
        if count > 0 {
            let entry = &mut window.mutator.chats[0];
            entry.chat.keep_worktree = true;
            entry.shared.settled_workspace_cleanup = Some(WorkspaceCleanupInputs::of(entry));
        }
        let active = window.store_chat("ffffffffffffffffffffffffffffffa1");
        window.mutator.active_chat = Some(active);
        window.mutator.chats[active]
            .shared
            .storage
            .stop_refreshing();
        window.mutator.chats[active].shared.workspace_present = false;
        window.settle_filesystem();
        window.mutator.workers.restart_probe.next_check =
            seeddesk_core::clock::behaviour() + Duration::from_secs(10_000);
        window.mutator.workers.active_generation.next_check =
            seeddesk_core::clock::behaviour() + Duration::from_secs(10_000);
        assert_eq!(window.mutator.chats.maintenance_indices(), [active]);
        window.mutator.readiness.cleanup_remaining = Some(1);
        let before = window.mutator.chats.membership_examinations();
        let visits = window.mutator.chats.full_catalog_visits();
        let admissions = window.mutator.readiness.cleanup_admissions;
        for _ in 0..24 {
            window.mutator.chats[active].shared.probe_requested = false;
            window.mutator.models_changed();
            window.mutator.finish_metadata_publication(
                PublicationKind::Repair,
                vec![(
                    window.mutator.chats[active].identity().to_owned(),
                    PublicationValue::Repair(false, None, false, false, false),
                    Ok(()),
                )],
                false,
            );
            window.mutator.poll_shared_chats();
            window.mutator.reconcile_changed_chat_models();
            window.mutator.poll_frontend_host_operations();
            window.mutator.poll_workspaces_and_manager();
            window.mutator.poll_chat_storage();
            window.mutator.note_unreadable_spending();
            window.mutator.frontend_draft_fingerprint();
            window.mutator.current_draft_checkpoint().unwrap();
            window.mutator.enforce_ui_projection_budget(Some(active));
            window.mutator.attention_sign();
        }
        assert_eq!(window.mutator.chats.full_catalog_visits(), visits);
        assert!(window.mutator.chats.membership_examinations() - before < 1_000);
        assert_eq!(window.mutator.readiness.cleanup_admissions, admissions);
        assert!(window.mutator.readiness.cleanup_remaining.is_none());
        assert_eq!(window.mutator.chats.maintenance_indices(), [active]);
    }
}

#[test]
fn ui_turn_paint_before_reconcile_and_idle_poll_gating() {
    seeddesk_test_seal::seal_test!();
    // A turn with a frame paints before reconciling; the next turn reconciles first.
    let mut window = HeadlessMutator::open();
    window.observe_store();
    window.settle();
    let turn = |window: &mut HeadlessMutator, redraw: bool| {
        let mut event_loop = EventLoop::try_new().unwrap();
        event_loop
            .handle()
            .insert_idle(move |mutator: &mut Mutator| {
                if redraw {
                    mutator.frames.invalidate();
                }
            });
        crate::frontend::runtime::mutator_ui_turn(&mut event_loop, &mut window.mutator);
    };
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.mutator.frames.invalidate();
    window.mutator.models_changed();
    assert!(window
        .mutator
        .frames
        .should_draw(!window.mutator.first_configure));
    let passes = window.mutator.readiness.model_passes;
    turn(&mut window, false);
    assert!(window.mutator.frames.callback_pending());
    assert_eq!(window.mutator.readiness.model_passes, passes);
    assert!(window.mutator.readiness.models);
    assert_eq!(window.mutator.next_dispatch_timeout(), Some(Duration::ZERO));
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.mutator.frames.invalidate();
    turn(&mut window, false);
    assert_eq!(window.mutator.readiness.model_passes, passes + 1);
    assert!(!window.mutator.readiness.models);
    assert!(window.mutator.frames.callback_pending());
    window.mutator.frames.clear();
    window.mutator.models_changed();
    turn(&mut window, true);
    assert_eq!(window.mutator.readiness.model_passes, passes + 2);
    assert!(!window.mutator.readiness.models);
    assert!(window.mutator.frames.callback_pending());
    assert!(window.mutator.frames.is_dirty());

    // A disk answer arriving in an idle turn paints first and reconciles on the next turn.
    let mut window = HeadlessMutator::open();
    window.mutator.usage_polling = crate::usage::UsagePolling::Stopped;
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.mutator.frames.invalidate();
    window.mutator.models_changed();
    let passes = window.mutator.readiness.model_passes;
    window.whole_turn();
    assert!(window.mutator.frames.callback_pending());
    assert_eq!(window.mutator.readiness.model_passes, passes);
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.mutator.frames.invalidate();
    window.whole_turn();
    assert_eq!(window.mutator.readiness.model_passes, passes + 1);
    assert!(!window.mutator.readiness.models);
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.mutator.frames.clear();
    assert_eq!(window.run(Lane::Filesystem), "usage-read");
    assert_eq!(window.deliver(Lane::Filesystem), "usage-read");
    window.whole_turn();
    assert!(window.mutator.frames.callback_pending());
    assert_eq!(window.mutator.readiness.model_passes, passes + 1);
    assert!(window.mutator.readiness.models);
    assert_eq!(window.mutator.next_dispatch_timeout(), Some(Duration::ZERO));
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.whole_turn();
    assert_eq!(window.mutator.readiness.model_passes, passes + 2);
    assert!(!window.mutator.readiness.models);

    // Idle & presentation-only turns skip all four UI polls while chat, host, and
    // merge-manager updates are observed on the very next turn.
    let (mut window, active, identity) = quiet_whole_turn_window(64);
    let initial = (
        window.mutator.readiness.host_polls,
        window.mutator.readiness.shared_chat_polls,
        window.mutator.readiness.storage_polls,
        window.mutator.readiness.workspace_manager_polls,
    );
    let examined_before = window.mutator.chats.membership_examinations();
    for step in 0..8 {
        window.advance(Duration::from_millis(40));
        if step % 2 == 0 {
            let shown = crate::ui::paint::caret_is_visible(seeddesk_core::clock::behaviour_since(
                window.mutator.caret_origin,
            ));
            window.mutator.caret_shown = !shown;
        }
        window.mutator.invalidate_presentation();
        window.whole_turn();
        window
            .mutator
            .frames
            .presented(seeddesk_core::clock::behaviour());
        window.mutator.frames.clear();
    }
    assert_eq!(
        (
            window.mutator.readiness.host_polls,
            window.mutator.readiness.shared_chat_polls,
            window.mutator.readiness.storage_polls,
            window.mutator.readiness.workspace_manager_polls,
        ),
        initial
    );
    assert_eq!(
        window.mutator.chats.membership_examinations(),
        examined_before
    );

    let mut recorder = window.mutator.chat_store.open_recorder(&identity).unwrap();
    recorder
        .record(&TranscriptRecord::Final {
            item: "assistant-prompt".to_owned(),
            text: "Promptly observed reply".to_owned(),
            model: None,
            at_unix_ms: Some(now_unix_ms()),
        })
        .unwrap();
    drop(recorder);
    window.mutator.note_store_changes(StoreChanges {
        chats: BTreeSet::from([identity.clone()]),
        ..Default::default()
    });
    let shared_before = window.mutator.readiness.shared_chat_polls;
    window.whole_turn();
    assert_eq!(
        window.mutator.readiness.shared_chat_polls,
        shared_before + 1
    );
    assert!(window.mutator.chats[active]
        .chat
        .messages
        .iter()
        .any(|message| message.text == "Promptly observed reply"));

    window.mutator.probe_shared_chat_at(active);
    let snapshot_req = window.host_request().expect("queued host snapshot probe");
    let mut reply = crate::frontend::headless::accepted_host_command(&snapshot_req, "unchanged");
    reply.payload = Some(ChatHostWirePayload::NotModified);
    window.answer_host(snapshot_req, reply);
    let host_before = window.mutator.readiness.host_polls;
    window.whole_turn();
    assert_eq!(window.mutator.readiness.host_polls, host_before + 1);
    assert!(!window.mutator.chats[active].shared.pending_host_snapshot);

    let mut updated =
        test_manager_snapshot(seeddesk_workflow::merge_manager_protocol::ManagerPhase::Idle);
    updated.proposals.push(test_proposal(
        &format!("mutator/{identity}/chat-1"),
        seeddesk_workflow::merge_manager_protocol::ProposalStatus::Queued,
    ));
    window
        .mutator
        .merge_manager
        .feed_sender
        .try_send(ManagerFeedMessage::Payload(ManagerResponse::Snapshot {
            snapshot: Box::new(updated),
        }))
        .unwrap();
    let manager_before = window.mutator.readiness.workspace_manager_polls;
    window.whole_turn();
    assert_eq!(
        window.mutator.readiness.workspace_manager_polls,
        manager_before + 1
    );
    assert_eq!(
        window
            .mutator
            .merge_manager_model
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.proposals.len()),
        Some(1)
    );
    assert!(
        !window.mutator.readiness.manager && window.mutator.readiness.cleanup_remaining.is_none()
    );

    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.mutator.frames.clear();
    let after_manager = window.mutator.readiness.workspace_manager_polls;
    window.whole_turn();
    assert_eq!(
        window.mutator.readiness.workspace_manager_polls,
        after_manager
    );
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.mutator.frames.clear();
    let settled = (
        window.mutator.readiness.host_polls,
        window.mutator.readiness.shared_chat_polls,
        window.mutator.readiness.storage_polls,
        window.mutator.readiness.workspace_manager_polls,
    );
    for _ in 0..4 {
        window.advance(Duration::from_millis(40));
        window.whole_turn();
    }
    assert_eq!(
        (
            window.mutator.readiness.host_polls,
            window.mutator.readiness.shared_chat_polls,
            window.mutator.readiness.storage_polls,
            window.mutator.readiness.workspace_manager_polls,
        ),
        settled
    );

    // Controlled window relabeling, resting-storage resumption, and thinking wakeup cadence.
    let (mut window, active, _identity) = quiet_whole_turn_window(32);
    let far = Duration::from_secs(3000);
    assert!(window
        .mutator
        .next_dispatch_timeout()
        .is_some_and(|timeout| timeout >= far));

    window.mutator.chats[active].chat.custom_name = Some("Initial title".to_owned());
    window.mutator.chats[active].shared.window_control =
        Some(seeddesk_core::window_access::WindowSessionStatus {
            session: "0000000000000000000000000000cafe".to_owned(),
            epoch: 2,
            phase: "active".to_owned(),
            label: "Old label".to_owned(),
            tint: 1,
            ..Default::default()
        });
    let host_before = window.mutator.readiness.host_polls;
    window.whole_turn();
    assert_eq!(window.mutator.readiness.host_polls, host_before + 1);
    assert!(std::iter::from_fn(|| window.host_request()).any(|req| {
        matches!(
            req.command,
            ChatHostWireCommand::WindowControl {
                request: seeddesk_core::window_access::WindowSessionCommand::Label { .. }
            }
        )
    }));

    let host_idle = window.mutator.readiness.host_polls;
    for _ in 0..4 {
        window.advance(Duration::from_millis(40));
        window.whole_turn();
    }
    assert_eq!(window.mutator.readiness.host_polls, host_idle);

    window.mutator.chats[active].chat.custom_name = Some("Renamed title".to_owned());
    window.whole_turn();
    assert_eq!(window.mutator.readiness.host_polls, host_idle + 1);
    assert!(std::iter::from_fn(|| window.host_request()).any(|req| {
        matches!(
            req.command,
            ChatHostWireCommand::WindowControl {
                request: seeddesk_core::window_access::WindowSessionCommand::Label { label, .. }
            } if label == seeddesk_core::window_access::badge_label("Renamed title")
        )
    }));

    {
        let entry = &mut window.mutator.chats[active];
        entry.shared.window_control = None;
        entry.shared.liveness = SharedLiveness::Dormant;
        entry.shared.storage.rest();
    }
    window.mutator.readiness.storage_dirty = false;
    window.mutator.readiness.storage_next = None;
    assert!(window.mutator.chats[active].shared.storage.is_resting());
    let storage_idle = window.mutator.readiness.storage_polls;
    for _ in 0..4 {
        window.advance(Duration::from_millis(40));
        window.whole_turn();
    }
    assert_eq!(window.mutator.readiness.storage_polls, storage_idle);
    window.mutator.chats[active].shared.host_revision = 1;
    window.mutator.chats[active].shared.liveness = SharedLiveness::Live {
        status: "ready".to_owned(),
        accepts_handover: true,
        submission_fenced: false,
    };
    window.mutator.chats[active].chat.status = ChatStatus::Ready;
    window.whole_turn();
    assert_eq!(window.mutator.readiness.storage_polls, storage_idle);
    assert!(window.mutator.chats[active].shared.storage.is_resting());
    window.mutator.chats[active].shared.liveness = SharedLiveness::Live {
        status: "streaming".to_owned(),
        accepts_handover: false,
        submission_fenced: false,
    };
    window.mutator.chats[active].chat.status = ChatStatus::Streaming;
    window.whole_turn();
    assert_eq!(window.mutator.readiness.storage_polls, storage_idle + 1);
    assert!(!window.mutator.chats[active].shared.storage.is_resting());

    let (mut window, active, _identity) = quiet_whole_turn_window(16);
    {
        let entry = &mut window.mutator.chats[active];
        entry.shared.host_revision = 1;
        entry.shared.liveness = SharedLiveness::Live {
            status: "streaming".to_owned(),
            accepts_handover: false,
            submission_fenced: false,
        };
        entry.chat.status = ChatStatus::Streaming;
        entry.shared.storage.stop_refreshing();
    }
    window.mutator.animate_thinking();
    window.mutator.frames.clear();
    let step_timeout = window
        .mutator
        .next_dispatch_timeout()
        .expect("next thinking step deadline");
    let frame = Duration::from_micros(seeddesk_ui::appearance::motion::frame_micros());
    assert!(
        step_timeout > frame && step_timeout <= crate::frontend::tests::damage::thinking_step()
    );
}

#[test]
fn late_input_snapshot_tailing_and_reporter_chat_compat() {
    seeddesk_test_seal::seal_test!();
    // Late first input requires a fresh snapshot before resting is reconciled, and
    // streaming text does not re-trigger model reconciliation.
    let mut window = HeadlessMutator::open();
    let id_late = "00000000000000000000000000000b10";
    let index = window.store_chat(id_late);
    window.attach_host(index);
    {
        let entry = &mut window.mutator.chats[index];
        entry.shared.owner_active = true;
        entry.chat.status = ChatStatus::Ready;
        assert!(!entry.chat.has_agent_input());
    }
    window.mutator.models_changed();
    window.mutator.reconcile_changed_chat_models();
    assert!(!window.mutator.agents_at_rest.resting(id_late));
    window.mutator.probe_shared_chat_at(index);
    let older = window.host_request().expect("a snapshot already in flight");
    let before = window.mutator.readiness.model_passes;
    let mut recorder = window.mutator.chat_store.open_recorder(id_late).unwrap();
    recorder
        .record(&test_user_record(None, "first input", None))
        .unwrap();
    drop(recorder);
    window.mutator.poll_shared_tail_at(index);
    window.mutator.reconcile_changed_chat_models();
    assert!(window.mutator.chats[index].chat.has_agent_input());
    assert_eq!(
        window.mutator.chats[index]
            .shared
            .agent_input_snapshots_awaited,
        2
    );
    assert!(!window.mutator.agents_at_rest.resting(id_late));
    answer_not_modified(&mut window, older);
    assert_eq!(
        window.mutator.chats[index]
            .shared
            .agent_input_snapshots_awaited,
        1
    );
    assert!(window
        .mutator
        .noticed_host_probes
        .iter()
        .any(|chat| chat == id_late));
    window.mutator.probe_shared_chat_at(index);
    let fresh = window.host_request().expect("the fresh status read");
    answer_not_modified(&mut window, fresh);
    window.mutator.reconcile_changed_chat_models();
    assert_eq!(
        window.mutator.chats[index]
            .shared
            .agent_input_snapshots_awaited,
        0
    );
    assert!(window.mutator.agents_at_rest.resting(id_late));
    assert_eq!(window.mutator.readiness.model_passes, before + 2);
    append_answer(&window, index, "streamed answer");
    window.mutator.poll_shared_tail_at(index);
    window.mutator.reconcile_changed_chat_models();
    assert_eq!(window.mutator.readiness.model_passes, before + 2);

    // Turn-completion snapshot synchronously tails closing deltas before reporting Ready;
    // subsequent idle snapshots with unchanged completed_turns do not eagerly tail.
    let id_tail = "00000000000000000000000000000b11";
    let idx = window.store_chat(id_tail);
    window.attach_host(idx);
    {
        let entry = &mut window.mutator.chats[idx];
        entry.shared.owner_active = true;
        entry.shared.host_revision = 1;
        entry.shared.liveness = SharedLiveness::Live {
            status: "streaming".to_owned(),
            accepts_handover: false,
            submission_fenced: false,
        };
        entry.chat.status = ChatStatus::Streaming;
        entry.chat.completed_turns = 0;
    }
    let mut recorder = window.mutator.chat_store.open_recorder(id_tail).unwrap();
    recorder
        .record(&TranscriptRecord::User {
            item: Some("user-1".to_owned()),
            text: "Take over in mixed".to_owned(),
            at_unix_ms: None,
        })
        .unwrap();
    recorder
        .record(&TranscriptRecord::Delta {
            item: "agent-1".to_owned(),
            text: "Hello from Codex. First half ".to_owned(),
            model: Some(AgentModel::first_offered(Backend::Codex)),
            at_unix_ms: None,
        })
        .unwrap();
    window.mutator.poll_shared_tail_at(idx);
    window.mutator.chats[idx]
        .shared
        .agent_input_snapshots_awaited = 0;
    assert!(window.mutator.chats[idx].agent_is_running());

    recorder
        .record(&TranscriptRecord::Delta {
            item: "agent-1".to_owned(),
            text: "and Take over in mixed.".to_owned(),
            model: Some(AgentModel::first_offered(Backend::Codex)),
            at_unix_ms: None,
        })
        .unwrap();
    drop(recorder);

    let answer_snapshot = |window: &mut HeadlessMutator, revision: u64, completed_turns: u64| {
        window.mutator.probe_shared_chat_at(idx);
        let probe = window.host_request().expect("snapshot probe");
        let mut response = crate::tests_prelude::test_snapshot_response(String::new());
        response.revision = revision;
        response.request_id = Some(probe.request_id.clone());
        response
            .guardian_epoch
            .clone_from(&probe.host.guardian_epoch);
        let Some(ChatHostWirePayload::Snapshot { snapshot }) = response.payload.as_mut() else {
            unreachable!();
        };
        snapshot.identity = id_tail.to_owned();
        snapshot.host_pid = probe.host.host_pid;
        snapshot.revision = revision;
        snapshot.status = "ready".to_owned();
        snapshot.completed_turns = completed_turns;
        window.answer_host(probe, response);
        window.mutator.poll_frontend_host_operations();
    };

    answer_snapshot(&mut window, 2, 1);
    let entry = &window.mutator.chats[idx];
    assert!(!entry.agent_is_running());
    assert_eq!(entry.chat.completed_turns, 1);
    assert_eq!(
        entry
            .chat
            .messages
            .last()
            .map(|message| message.text.as_str()),
        Some("Hello from Codex. First half and Take over in mixed.")
    );

    let mut recorder = window.mutator.chat_store.open_recorder(id_tail).unwrap();
    recorder
        .record(&TranscriptRecord::Delta {
            item: "agent-2".to_owned(),
            text: "later unrelated append".to_owned(),
            model: Some(AgentModel::first_offered(Backend::Codex)),
            at_unix_ms: None,
        })
        .unwrap();
    drop(recorder);
    answer_snapshot(&mut window, 3, 1);
    assert_eq!(
        window.mutator.chats[idx]
            .chat
            .messages
            .last()
            .map(|message| message.text.as_str()),
        Some("Hello from Codex. First half and Take over in mixed.")
    );

    // Legacy reporter chat opens, continues, and archives while preserving `.reporter-v1`.
    const REPORTER_ID: &str = "00000000000000000000000000004e90";
    const OPENING: &str = "Inspect the compositor frame pacing.";
    const REPLY: &str = "Measured steady 60 Hz presentation.";
    const FOLLOW_UP: &str = "Check multi-monitor output next.";
    const SIDECAR_BYTES: &[u8] = br#"{"schema":1,"run":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","group":"explorer","assignment":{"kind":"explorer","index":0,"total":1},"model":"codex:gpt-5.6-luna","attempt":1,"lab_taken_away":false}"#;

    let window = HeadlessMutator::open();
    let store = window.mutator.chat_store.clone();
    {
        let mut recorder = store
            .create_recorder(&test_created_record(REPORTER_ID, now_unix_ms()))
            .unwrap();
        recorder
            .record(&test_user_record(
                Some("user-1"),
                OPENING,
                Some(now_unix_ms()),
            ))
            .unwrap();
        recorder
            .record(&test_final_record(
                "assistant-1",
                REPLY,
                Some(now_unix_ms()),
            ))
            .unwrap();
    }
    let sidecar_path = store.directory.join(format!("{REPORTER_ID}.reporter-v1"));
    seeddesk_atomic_file::write(&sidecar_path, SIDECAR_BYTES).unwrap();
    seeddesk_atomic_file::write(
        store
            .directory
            .join(format!("{REPORTER_ID}.provider-tools-v1")),
        br#"{"offered":{"roles":{"coordinator":false,"child":false,"reporter":{"Group":"Explorer"}},"models":[],"tools":["snapshot"]},"notices":[]}"#,
    )
    .unwrap();

    let mut window = window.reopen();
    while window.mutator.chats.index_of(REPORTER_ID).is_none() && !window.observe_store_once() {}
    let index = window
        .mutator
        .chats
        .index_of(REPORTER_ID)
        .expect("store discovery must load the existing reporter chat");
    assert!(!window.mutator.chats[index].chat.archived);
    assert_eq!(
        crate::coordination::tool_roles(&store, REPORTER_ID),
        crate::ToolRoles::default()
    );
    window.mutator.select_chat(index);
    assert_eq!(window.mutator.active_chat, Some(index));
    let texts: Vec<&str> = window.mutator.chats[index]
        .chat
        .messages
        .iter()
        .map(|message| message.text.as_str())
        .collect();
    assert_eq!(texts, vec![OPENING, REPLY]);
    assert!(store.read_provider_tools(REPORTER_ID).unwrap().is_some());

    window.attach_host(index);
    window.mutator.chats[index].shared.owner_active = true;
    while window.host_request().is_some() {}
    window.mutator.chats[index].chat.input = typed(FOLLOW_UP);
    window.mutator.submit_input();
    window.mutator.draft_checkpoint = window.mutator.current_draft_checkpoint().unwrap();
    window.mutator.dispatch_durable_submissions();
    let submit = std::iter::from_fn(|| window.host_request())
        .find(|request| matches!(request.command, ChatHostWireCommand::Submit { .. }))
        .expect("continuing the chat submits a normal prompt to its host");
    assert!(
        matches!(&submit.command, ChatHostWireCommand::Submit { text, .. } if text == FOLLOW_UP)
    );
    accept_host_command_and_poll(&mut window, submit, "accepted");
    assert!(window.mutator.notice.is_none());

    window.mutator.set_chat_archived(index, true);
    window.settle_filesystem();
    assert!(window.mutator.chats[index].chat.archived);
    assert!(store.read_chat_archived(REPORTER_ID));
    assert_eq!(fs::read(&sidecar_path).unwrap(), SIDECAR_BYTES);
}
