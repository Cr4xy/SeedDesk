use super::*;
use crate::tests_prelude::*;
use crate::vm_bridge::{parse_tool_call, VmPortalOutcome, VmToolRequest};
use serde_json::json;
use std::fs;

const CHAT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CHAT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const CHAT_C: &str = "cccccccccccccccccccccccccccccccc";
const CHAT_D: &str = "dddddddddddddddddddddddddddddddd";
const CHAT_E: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const CHAT_F: &str = "ffffffffffffffffffffffffffffffff";

fn contributor(chat: &str) -> Contributor<'_> {
    Contributor::chat(chat)
}

fn wishlist_gateway(
    shared: &Path,
    chat: &str,
    maintainer: bool,
) -> crate::vm_controller::VmGateway {
    if maintainer {
        crate::tests_prelude::turn_on_maintainer_mode(shared);
    }
    let mut gateway = crate::vm_controller::VmGateway::new();
    gateway.harness_wishlist = Some(tools::Gateway {
        shared_directory: shared.to_owned(),
        chat: chat.to_owned(),
    });
    gateway
}

fn wishlist_request(request: tools::Request) -> VmToolRequest {
    VmToolRequest::HarnessWishlist { request }
}

fn open_store() -> (TempDir, WishlistStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = WishlistStore::open(dir.path()).unwrap();
    (dir, store)
}

fn open_repo() -> (TempDir, PathBuf, ChatStore, WishlistStore) {
    let (dir, project) = test_repository();
    let chats = ChatStore::open(&project).unwrap();
    let store = WishlistStore::open(&chats.shared_state_directory).unwrap();
    (dir, project, chats, store)
}

#[track_caller]
fn stage_interrupted_preparation(
    project: &Path,
    chats: &ChatStore,
    store: &WishlistStore,
    entry: &mut Entry,
    publish: bool,
) -> Preparation {
    let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(project).unwrap();
    let preparation = Preparation {
        identity: uuid::Uuid::new_v4().simple().to_string(),
        chat_number: 1,
        agent: crate::PickerChoice::ALL[0].agent(),
        base_oid,
        base_branch,
        created: false,
        adoption: None,
    };
    entry.preparation = Some(preparation.clone());
    store.save(std::slice::from_ref(entry)).unwrap();
    if publish {
        crate::create_dormant_prepared_chat_idempotent(
            project,
            chats,
            1,
            preparation.agent,
            entry.opening(),
            &preparation.identity,
            &preparation.base_oid,
            &preparation.base_branch,
            None,
        )
        .unwrap();
    }
    preparation
}

fn adopting_chat<'a>(
    identity: &'a str,
    chat_number: u64,
    base_oid: &'a str,
    base_branch: &'a str,
) -> AdoptingChat<'a> {
    AdoptingChat {
        identity,
        chat_number,
        agent: crate::PickerChoice::ALL[0].agent(),
        base_oid,
        base_branch,
    }
}

#[track_caller]
fn assert_bounded_reference_context(context: &str, detail: &str) {
    assert!(context.len() <= MAX_REFERENCE_CONTEXT_BYTES, "{detail}");
    assert!(
        context.ends_with("Open Harness wishlist to read it whole.]\n"),
        "{detail}"
    );
}

fn suggestion(store: &WishlistStore) -> Entry {
    store
        .add(
            contributor(CHAT_A),
            "Focused fixture inspection",
            "A fixture's setup could not be inspected.",
            "Expose the fixture prerequisites with their recorded outcomes.",
            "This would have identified which setup step failed.",
        )
        .unwrap()
}

#[test]
fn wishlist_contributions_survive_reopening_and_count_each_chat_once() {
    let (temporary, store) = open_store();
    let original = suggestion(&store);
    assert!(original.endorsements.is_empty());
    store
        .endorse(
            &original.id,
            Contributor::chat(&original.creator),
            "The creator already contributed.",
        )
        .unwrap();
    store
        .endorse(
            &original.id,
            contributor(CHAT_B),
            "My fixture failed during setup too.",
        )
        .unwrap();
    store
        .endorse(
            &original.id,
            contributor(CHAT_B),
            "A resumed turn must not count twice.",
        )
        .unwrap();
    let repeated = suggestion(&WishlistStore::open(temporary.path()).unwrap());
    assert_eq!(repeated.id, original.id);
    assert_eq!(repeated.created_unix_ms, original.created_unix_ms);
    assert_eq!(repeated.endorsements.len(), 1);
    assert_eq!(
        repeated.endorsements[0].reason,
        "My fixture failed during setup too."
    );
    let merged = store
        .add(
            contributor(CHAT_C),
            "  FOCUSED  fixture inspection  ",
            "Same obstacle",
            "Same capability",
            "Another task hit the same gap.",
        )
        .unwrap();
    assert_eq!(merged.id, original.id);
    assert_eq!(merged.endorsements.len(), 2);
    assert_eq!(store.entries().unwrap().len(), 1);
}

#[test]
fn wishlist_delete_cannot_be_undone_by_a_stale_endorsement() {
    let (_temporary, store) = open_store();
    let entry = suggestion(&store);
    store.delete(&entry.id).unwrap();
    assert!(store
        .endorse(&entry.id, contributor(CHAT_B), "A late reason")
        .is_err());
    assert!(store.entries().unwrap().is_empty());
    store.delete(&entry.id).unwrap();
}

#[test]
fn wishlist_concurrent_contributors_preserve_every_unique_reason() {
    let (temporary, store) = open_store();
    let entry = suggestion(&store);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let lock = temporary.path().join(DIRECTORY).join("mutation.lock");
    let workers = (0..8)
        .map(|index| {
            let lock = lock.clone();
            let store = store.clone();
            let id = entry.id.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let deadline = test_deadline(std::time::Duration::from_secs(10));
                loop {
                    match store.endorse(
                        &id,
                        Contributor::chat(&format!("{index:032x}")),
                        &format!("Task {index} needed this."),
                    ) {
                        Ok(_) => break,
                        Err(error)
                            if error.to_string().contains("wishlist is busy")
                                && !seeddesk_test_seal::hang_guard::passed(deadline) =>
                        {
                            seeddesk_wait::lock_free(&lock, &|| {
                                seeddesk_test_seal::hang_guard::remaining(deadline)
                            })
                            .unwrap();
                        }
                        Err(error) => panic!("contribute: {error:#}"),
                    }
                }
            })
        })
        .collect::<Vec<_>>();
    for worker in workers {
        worker.join().unwrap();
    }
    let entries = store.entries().unwrap();
    assert_eq!(entries[0].endorsements.len(), 8);
    for index in 0..8 {
        assert!(entries[0]
            .endorsements
            .iter()
            .any(|endorsement| endorsement.reason == format!("Task {index} needed this.")));
    }
}

#[test]
fn wishlist_failed_creation_keeps_the_entry_and_its_creation_date() {
    let (_temporary, project, chats, store) = open_repo();
    let entry = suggestion(&store);
    assert!(store
        .prepare_chat(
            &entry.id,
            ChatAgent::Mixed,
            &project.join("missing-project"),
            &chats,
            1,
            CHAT_C,
        )
        .is_err());
    assert_eq!(store.entries().unwrap(), [entry]);
    assert!(chats.scan_chat_logs().unwrap().is_empty());
}

#[test]
fn wishlist_tools_are_bounded_and_take_identity_from_the_host_without_a_vm() {
    for invalid in [
        json!({"action": "delete", "id": CHAT_A}),
        json!({"action": "prepare_chat", "id": CHAT_A}),
        json!({"action": "list", "chat": CHAT_A}),
        json!({"action": "endorse", "id": "../escape", "reason": "Reason"}),
        json!({"action": "endorse", "id": CHAT_A, "reason": " "}),
        json!({"action": "list", "offset": u64::from(u32::MAX) + 1}),
    ] {
        assert!(
            parse_tool_call("harness_wishlist", &invalid).is_err(),
            "{invalid}"
        );
    }
    let temporary = tempfile::tempdir().unwrap();
    let gateway = wishlist_gateway(temporary.path(), CHAT_C, true);
    let request = parse_tool_call("harness_wishlist", &json!({"action": "add", "title": "Inspect a fixture", "problem": "Setup failed", "improvement": "Expose setup outcomes", "benefit": "Find the failed step"})).unwrap();
    assert!(request.answers_without_a_guest());
    assert!(!request.triggers_screen_recording());
    let answer = gateway.answer(&request);
    assert_eq!(answer.outcome, VmPortalOutcome::Ok);
    assert!(answer.data["creator_chat"]
        .as_str()
        .unwrap()
        .contains(CHAT_C));
    let list = gateway.answer(&wishlist_request(tools::Request::List { offset: 0 }));
    assert_eq!(list.data["total"], 1);
    assert_eq!(list.data["entries"][0]["additional_chats"], 0);
    for offset in [MAX_ENTRIES + 1, u32::MAX as usize] {
        let request = parse_tool_call(
            "harness_wishlist",
            &json!({"action": "list", "offset": offset}),
        )
        .unwrap();
        let answer = gateway.answer(&request);
        assert_eq!(answer.outcome, VmPortalOutcome::Ok);
        assert_eq!(answer.data["total"], 1);
        assert_eq!(answer.data["entries"], json!([]));
        assert!(answer.data["next_offset"].is_null());
    }
}

/// The host refuses the wishlist while Maintainer Mode is off, as a tool it
/// does not offer, however the agent was started, and answers as soon as the
/// person turns the mode on.
#[test]
fn wishlist_is_refused_outside_maintainer_mode_and_nothing_is_written() {
    let temporary = tempfile::tempdir().unwrap();
    let gateway = wishlist_gateway(temporary.path(), CHAT_C, false);
    for arguments in [
        json!({"action": "list"}),
        json!({"action": "read", "id": CHAT_A}),
        json!({"action": "add", "title": "Inspect", "problem": "P", "improvement": "I", "benefit": "B"}),
        json!({"action": "endorse", "id": CHAT_A, "reason": "R"}),
        json!({"action": "object", "id": CHAT_A, "reason": "R"}),
    ] {
        let answer = gateway.answer(&parse_tool_call("harness_wishlist", &arguments).unwrap());
        assert_eq!(answer.outcome, VmPortalOutcome::Refused, "{arguments}");
        assert_eq!(
            answer.summary,
            "this chat has no tool named harness_wishlist"
        );
    }
    assert_eq!(std::fs::read_dir(temporary.path()).unwrap().count(), 0);
    crate::tests_prelude::turn_on_maintainer_mode(temporary.path());
    let list = parse_tool_call("harness_wishlist", &json!({"action": "list"})).unwrap();
    assert_eq!(gateway.answer(&list).outcome, VmPortalOutcome::Ok);
}

#[test]
fn wishlist_refuses_corrupt_or_symlinked_storage_without_overwriting_it() {
    let (temporary, store) = open_store();
    let entry = suggestion(&store);
    let path = store.directory.join("entries.json");
    seeddesk_atomic_file::write(&path, b"broken document").unwrap();
    assert!(store
        .endorse(&entry.id, contributor(CHAT_B), "Reason")
        .is_err());
    assert_eq!(fs::read(&path).unwrap(), b"broken document");
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(temporary.path().join("elsewhere"), &path).unwrap();
    assert!(store.entries().is_err());
}

#[test]
fn wishlist_lock_publishes_bounded_acquisition_evidence_and_releases_on_drop() {
    let (_temporary, store) = open_store();
    let guard = locking::acquire(&store.directory, locking::Purpose::Contribute).unwrap();
    let error = locking::acquire(&store.directory, locking::Purpose::Delete)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("delete an entry") && error.contains("does not prove who currently holds"),
        "{error}"
    );
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(store.directory.join("mutation.lock")).unwrap()).unwrap();
    assert!(record["start_ticks"].as_u64().unwrap() > 0);
    assert!(record["executable_inode"].as_u64().unwrap() > 0);
    drop(guard);
    locking::acquire(&store.directory, locking::Purpose::Delete).unwrap();
}

#[test]
fn wishlist_transaction_unlocks_even_while_a_fork_retains_the_descriptor() {
    let (_temporary, store) = open_store();
    let guard = locking::acquire(&store.directory, locking::Purpose::Contribute).unwrap();
    let _holder = seeddesk_test_seal::descriptors::ForkedDescriptorHolder::fork();
    drop(guard);
    locking::acquire(&store.directory, locking::Purpose::Delete).unwrap();
}

#[test]
fn wishlist_creation_retains_the_complete_opening_and_keeps_the_entry_until_it_merges() {
    let (_temporary, project, chats, store) = open_repo();
    let entry = suggestion(&store);
    store
        .endorse(
            &entry.id,
            contributor(CHAT_B),
            "The same setup failed in another task.",
        )
        .unwrap();
    store.comment(&entry.id, "Does this still apply?").unwrap();
    let second = store
        .add(
            contributor(CHAT_C),
            "Different gap",
            "Other problem",
            "Other improvement",
            "Other benefit",
        )
        .unwrap();
    let identity = store
        .prepare_chat(
            &entry.id,
            crate::PickerChoice::ALL[0].agent(),
            &project,
            &chats,
            1,
            "0123456789abcdef0123456789abcdef",
        )
        .unwrap();
    let prepared = chats.read_chat_prepared(&identity);
    assert_eq!(prepared.len(), 1);
    assert!(prepared[0].contains(&format!("(chat:{})", entry.creator)));
    assert!(
        prepared[0].contains(&format!(
            "[Open this entry in Harness wishlist]({})",
            entry.reference()
        )),
        "the chat links back to the entry it implements"
    );
    assert!(prepared[0].contains("The same setup failed in another task."));
    assert!(
        prepared[0].contains("Does this still apply?"),
        "the chat is handed what the person wrote on the entry"
    );
    let header = crate::open_chat_log_header(&chats.log_path(&identity))
        .unwrap()
        .unwrap();
    assert!(header.workspace_deferred);
    assert!(
        !header.worktree.exists(),
        "Preparing a wishlist chat must not start its worktree or provider."
    );

    let standing = store.entries().unwrap();
    assert_eq!(standing.len(), 2);
    let underway = standing.iter().find(|held| held.id == entry.id).unwrap();
    assert!(underway.chat_is_underway());
    assert_eq!(
        underway
            .preparation
            .as_ref()
            .map(|held| held.identity.as_str()),
        Some(identity.as_str())
    );
    assert!(
        store
            .endorse(&entry.id, contributor(CHAT_D), "A later task met it too.")
            .is_err(),
        "an entry a chat is already carrying takes no further judgement"
    );

    assert_eq!(
        store.retire_merged_chats(&MergedWork::default()).unwrap(),
        0
    );
    assert_eq!(
        store
            .retire_merged_chats(&MergedWork::chats([second.creator.as_str()]))
            .unwrap(),
        0
    );
    assert_eq!(store.entries().unwrap().len(), 2);

    assert_eq!(
        store
            .retire_merged_chats(&MergedWork::chats([identity.as_str()]))
            .unwrap(),
        1
    );
    assert_eq!(store.entries().unwrap(), std::slice::from_ref(&second));
    assert_eq!(
        store
            .retire_merged_chats(&MergedWork::chats([
                identity.as_str(),
                second.creator.as_str()
            ]))
            .unwrap(),
        0
    );
}

#[test]
fn wishlist_creation_retried_after_success_keeps_one_chat_and_the_entry() {
    let (_temporary, project, chats, store) = open_repo();
    let entry = suggestion(&store);
    let agent = crate::PickerChoice::ALL[0].agent();
    let first = store
        .prepare_chat(&entry.id, agent, &project, &chats, 1, CHAT_C)
        .unwrap();
    // The window asking again under another identity is answered with the
    // chat the entry already recorded.
    let again = store
        .prepare_chat(&entry.id, agent, &project, &chats, 2, CHAT_D)
        .unwrap();
    assert_eq!(first, CHAT_C);
    assert_eq!(first, again);
    assert_eq!(chats.scan_chat_logs().unwrap().len(), 1);
    assert_eq!(store.entries().unwrap().len(), 1);
}

#[test]
fn wishlist_retries_the_same_durable_chat_after_an_interrupted_creation() {
    let (_temporary, project, chats, store) = open_repo();
    let mut entry = suggestion(&store);
    let preparation = stage_interrupted_preparation(&project, &chats, &store, &mut entry, true);
    let original_opening = chats.read_chat_prepared(&preparation.identity);
    store
        .comment(
            &entry.id,
            "A comment after publication stays on the wishlist.",
        )
        .unwrap();
    // The process died before the entry could record that its chat exists.
    // The retry reaches the same durable chat and finishes the record.
    let identity = store
        .prepare_chat(&entry.id, ChatAgent::Mixed, &project, &chats, 99, CHAT_D)
        .unwrap();
    assert_eq!(identity, preparation.identity);
    assert_eq!(chats.scan_chat_logs().unwrap().len(), 1);
    let standing = store.entries().unwrap();
    assert_eq!(standing.len(), 1);
    assert!(standing[0].chat_is_underway());
    assert_eq!(chats.read_chat_prepared(&identity), original_opening);
    assert_eq!(
        standing[0].comments.last().unwrap().text,
        "A comment after publication stays on the wishlist."
    );
    let retained = standing[0].preparation.as_ref().unwrap();
    assert_eq!(retained.identity, preparation.identity);
    assert_eq!(retained.chat_number, preparation.chat_number);
    assert_eq!(retained.agent, preparation.agent);
    assert_eq!(retained.base_oid, preparation.base_oid);
    assert_eq!(retained.base_branch, preparation.base_branch);
    assert!(retained.created);
    // An unfinished creation is not a chat that merged, so nothing retires it.
    let mut interrupted = entry;
    interrupted.preparation = Some(Preparation {
        created: false,
        ..preparation.clone()
    });
    store.replace_for_test(&[interrupted]).unwrap();
    assert_eq!(
        store
            .retire_merged_chats(&MergedWork::chats([preparation.identity.as_str()]))
            .unwrap(),
        0
    );
}

#[test]
fn wishlist_publication_recovery_preserves_consumed_and_refuses_unusual_targets() {
    for state in [
        "unpublished",
        "consumed",
        "intent",
        "unreadable",
        "multiple",
        "metadata",
    ] {
        let (_temporary, project, chats, store) = open_repo();
        let mut entry = suggestion(&store);
        let preparation = stage_interrupted_preparation(
            &project,
            &chats,
            &store,
            &mut entry,
            state != "unpublished",
        );
        if state != "unpublished" {
            // Ordinary callers still cannot replay a different payload.
            assert!(crate::create_dormant_prepared_chat_idempotent(
                &project,
                &chats,
                1,
                preparation.agent,
                "different immutable opening".into(),
                &preparation.identity,
                &preparation.base_oid,
                &preparation.base_branch,
                None
            )
            .unwrap_err()
            .to_string()
            .contains("different opening"));
        }
        match state {
            "consumed" => chats
                .write_chat_prepared(&preparation.identity, &[])
                .unwrap(),
            "intent" => {
                let path = chats.log_path(&preparation.identity);
                let bytes = std::fs::read(&path).unwrap();
                let record = serde_json::from_slice::<crate::TranscriptRecord>(
                    bytes.split(|byte| *byte == b'\n').next().unwrap(),
                )
                .unwrap();
                std::fs::remove_file(path).unwrap();
                let staged = chats.create_staged_recorder(&record).unwrap();
                let pending = chats
                    .publish_staged_recorder_observed_and_sync(
                        &preparation.identity,
                        staged,
                        |_| {},
                        |_, _, _| Err(anyhow::anyhow!("injected interrupted publication")),
                        |_| panic!("not published yet"),
                    )
                    .unwrap();
                assert_eq!(
                    pending.publication,
                    crate::store::TranscriptPublication::Pending
                );
                drop(pending);
                assert!(!chats.log_path(&preparation.identity).exists());
            }
            "unreadable" => {
                seeddesk_atomic_file::write(chats.prepared_path(&preparation.identity), b"not JSON")
                    .unwrap()
            }
            "multiple" => chats
                .write_chat_prepared(&preparation.identity, &["one".into(), "two".into()])
                .unwrap(),
            "metadata" => {
                entry.preparation.as_mut().unwrap().agent = ChatAgent::Mixed;
                store.save(&[entry.clone()]).unwrap();
            }
            _ => {}
        }
        store.comment(&entry.id, "kept after publication").unwrap();
        let before = store.entries().unwrap();
        let prepared_before = std::fs::read(chats.prepared_path(&preparation.identity)).ok();
        let result = store.prepare_chat(
            &entry.id,
            preparation.agent,
            &project,
            &chats,
            99,
            &preparation.identity,
        );
        if ["unreadable", "multiple", "metadata"].contains(&state) {
            assert!(result.is_err(), "{state}");
            assert_eq!(
                store.entries().unwrap(),
                before,
                "pending metadata is untouched"
            );
            assert_eq!(
                std::fs::read(chats.prepared_path(&preparation.identity)).ok(),
                prepared_before
            );
            assert!(
                !store.entries().unwrap()[0]
                    .preparation
                    .as_ref()
                    .unwrap()
                    .created
            );
        } else {
            assert_eq!(result.unwrap(), preparation.identity, "{state}");
            assert!(
                store.entries().unwrap()[0]
                    .preparation
                    .as_ref()
                    .unwrap()
                    .created
            );
            assert_eq!(chats.scan_chat_logs().unwrap().len(), 1);
            if state == "consumed" {
                assert!(chats.read_chat_prepared(&preparation.identity).is_empty());
            }
            if state == "unpublished" {
                assert!(chats.read_chat_prepared(&preparation.identity)[0]
                    .contains("kept after publication"));
            }
            if state == "intent" {
                assert_eq!(
                    std::fs::read(chats.prepared_path(&preparation.identity)).ok(),
                    prepared_before
                );
            }
        }
        assert_eq!(
            store.entries().unwrap()[0].comments.last().unwrap().text,
            "kept after publication"
        );
    }
}

#[test]
fn wishlist_counts_support_and_objection_apart() {
    let (_temporary, store) = open_store();
    let entry = suggestion(&store);
    store
        .endorse(&entry.id, contributor(CHAT_B), "My task needed this too.")
        .unwrap();
    let objected = store
        .object(
            &entry.id,
            contributor(CHAT_C),
            "make qualification-info already reports this.",
        )
        .unwrap();
    assert_eq!(objected.endorsements.len(), 1);
    assert_eq!(objected.objections.len(), 1);
    assert_eq!(
        objected.objections[0].reason,
        "make qualification-info already reports this."
    );

    // Repeating an answer is the same answer; contradicting it is refused,
    // rather than quietly rewriting what that chat said.
    store
        .object(&entry.id, contributor(CHAT_C), "Still already built.")
        .unwrap();
    assert_eq!(store.entries().unwrap()[0].objections.len(), 1);
    assert!(store
        .endorse(&entry.id, contributor(CHAT_C), "I changed my mind.")
        .is_err());
    assert!(store
        .object(&entry.id, contributor(CHAT_B), "I changed my mind.")
        .is_err());
    assert!(
        store
            .object(
                &entry.id,
                Contributor::chat(&entry.creator),
                "My own entry is wrong."
            )
            .is_err(),
        "the chat that asked for an entry cannot object to its own request"
    );
    let standing = store.entries().unwrap();
    assert_eq!(
        (standing[0].endorsements.len(), standing[0].objections.len()),
        (1, 1)
    );
    assert!(standing[0].judged_by(CHAT_B));
    assert!(standing[0].judged_by(CHAT_C));
    assert!(!standing[0].judged_by(CHAT_D));
}

#[test]
fn wishlist_comments_reach_the_tool_the_opening_and_a_reference() {
    let (temporary, store) = open_store();
    let entry = suggestion(&store);
    assert!(store.comment(&entry.id, "  ").is_err());
    let commented = store
        .comment(&entry.id, "Does this still apply after the rework?")
        .unwrap();
    assert_eq!(commented.comments.len(), 1);
    assert!(commented.comments[0].created_unix_ms > 0);
    assert!(commented
        .opening()
        .contains("Does this still apply after the rework?"));
    assert!(commented
        .reference_context()
        .contains("Does this still apply after the rework?"));

    let gateway = wishlist_gateway(temporary.path(), CHAT_D, true);
    let read = gateway.answer(&wishlist_request(tools::Request::Read {
        id: entry.id.clone(),
    }));
    assert_eq!(read.outcome, VmPortalOutcome::Ok);
    assert_eq!(
        read.data["comments_from_the_person"][0]["text"],
        json!("Does this still apply after the rework?")
    );
    let objected = gateway.answer(&wishlist_request(tools::Request::Object {
        id: entry.id,
        reason: "Answering the comment: the rework removed this gap.".to_owned(),
    }));
    assert_eq!(objected.outcome, VmPortalOutcome::Ok);
    assert_eq!(objected.data["objecting_chats"], 1);
    assert_eq!(objected.data["additional_chats"], 0);
    let list = gateway.answer(&wishlist_request(tools::Request::List { offset: 0 }));
    assert_eq!(list.data["entries"][0]["objecting_chats"], 1);
    assert_eq!(list.data["entries"][0]["comments_from_the_person"], 1);
}

/// A copied entry is answered from what it held when it was copied, so the
/// question survives the entry being deleted, and one reference can never
/// grow past the bound a durable draft keeps.
#[test]
fn wishlist_reference_carries_the_whole_entry_within_its_bound() {
    let (_temporary, store) = open_store();
    let entry = suggestion(&store);
    assert_eq!(entry.reference(), format!("{REFERENCE_PREFIX}{}", entry.id));
    assert_eq!(referenced_id(&entry.reference()), Some(entry.id.as_str()));
    assert_eq!(referenced_id(&entry.id), None);
    assert_eq!(referenced_id(&format!("{REFERENCE_PREFIX}nonsense")), None);
    let context = entry.reference_context();
    assert!(context.contains(&entry.title));
    assert!(context.contains(&entry.problem));
    assert!(context.contains(&entry.improvement));
    assert!(context.contains(&entry.benefit));

    let mut crowded = entry;
    crowded.endorsements = (0..MAX_JUDGEMENTS)
        .map(|index| Judgement {
            chat: format!("{index:032x}"),
            reason: "x".repeat(MAX_REASON_BYTES),
            created_unix_ms: 1_789_000_000_000 + index as u64,
            source: Source::Chat,
        })
        .collect();
    assert_bounded_reference_context(&crowded.reference_context(), "crowded entry");
}

fn adopted_base() -> (String, String) {
    ("c".repeat(40), "agent/example-mainbranch".to_owned())
}

#[test]
fn wishlist_adoption_marks_the_chat_and_only_its_later_work_retires_the_entry() {
    let (temporary, store) = open_store();
    let entry = suggestion(&store);
    let (base_oid, base_branch) = adopted_base();
    let adopting = adopting_chat(CHAT_E, 7, &base_oid, &base_branch);
    assert!(store.implementable(&entry.id, CHAT_E).is_ok());
    let requested = 1_000;
    let adopted = store
        .adopt(
            &entry.id,
            &adopting,
            "Show every setup step's outcome.",
            requested,
        )
        .unwrap();
    assert!(adopted.chat_is_underway());
    assert_eq!(adopted.implementing_chat(), Some(CHAT_E));
    assert_eq!(
        adopted.adopted_plan(),
        Some("Show every setup step's outcome.")
    );
    assert_eq!(
        WishlistStore::open(temporary.path())
            .unwrap()
            .entries()
            .unwrap(),
        std::slice::from_ref(&adopted),
        "the adoption survives reopening"
    );
    assert_eq!(
        store
            .adopt(&entry.id, &adopting, "Another plan.", requested)
            .unwrap(),
        adopted,
        "accepting the same chat again changes nothing"
    );
    assert!(store
        .endorse(&entry.id, contributor(CHAT_B), "A later task met it.")
        .is_err());
    assert!(store.implementable(&entry.id, CHAT_E).is_err());
    let refused = store
        .adopt(
            &entry.id,
            &AdoptingChat {
                identity: CHAT_F,
                ..adopting
            },
            "Mine.",
            requested,
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains(&format!("(chat:{CHAT_E})")), "{refused}");
    assert!(store
        .implementable(&entry.id, CHAT_F)
        .unwrap_err()
        .to_string()
        .contains(&format!("(chat:{CHAT_E})")));

    let mut merged = MergedWork::chats([CHAT_E]);
    assert_eq!(store.retire_merged_chats(&merged).unwrap(), 0);
    merged.proposal(CHAT_E, requested - 1);
    assert_eq!(store.retire_merged_chats(&merged).unwrap(), 0);
    let mut other_work = MergedWork::default();
    other_work.proposal(CHAT_F, requested + 1);
    assert_eq!(store.retire_merged_chats(&other_work).unwrap(), 0);
    assert_eq!(store.entries().unwrap().len(), 1);
    merged.extend({
        let mut later = MergedWork::default();
        later.proposal(CHAT_E, requested);
        later
    });
    assert_eq!(store.retire_merged_chats(&merged).unwrap(), 1);
    assert!(store.entries().unwrap().is_empty());
}

#[test]
fn wishlist_release_returns_an_entry_and_adoption_refuses_what_cannot_be_taken() {
    let (_temporary, project, chats, store) = open_repo();
    let entry = suggestion(&store);
    let (base_oid, base_branch) = adopted_base();
    let adopting = adopting_chat(CHAT_E, 3, &base_oid, &base_branch);
    assert!(store.release(&entry.id).is_err(), "nothing carries it yet");
    store.adopt(&entry.id, &adopting, "The plan.", 5).unwrap();
    let released = store.release(&entry.id).unwrap();
    assert!(released.preparation.is_none());
    assert!(!released.chat_is_underway());
    store
        .endorse(&entry.id, contributor(CHAT_B), "It is a request again.")
        .unwrap();

    let identity = store
        .prepare_chat(
            &entry.id,
            crate::PickerChoice::ALL[0].agent(),
            &project,
            &chats,
            1,
            CHAT_C,
        )
        .unwrap();
    assert_eq!(
        store.entries().unwrap()[0].implementing_chat(),
        Some(identity.as_str())
    );
    assert!(store.release(&entry.id).unwrap().preparation.is_none());

    let mut pending = store.entries().unwrap()[0].clone();
    pending.preparation = Some(Preparation {
        identity: CHAT_A.to_owned(),
        chat_number: 2,
        agent: crate::PickerChoice::ALL[0].agent(),
        base_oid: base_oid.clone(),
        base_branch: base_branch.clone(),
        created: false,
        adoption: None,
    });
    store.replace_for_test(&[pending]).unwrap();
    assert!(store
        .adopt(&entry.id, &adopting, "The plan.", 5)
        .unwrap_err()
        .to_string()
        .contains("still being created"));
    assert!(store.release(&entry.id).is_err());

    store.delete(&entry.id).unwrap();
    assert!(store.adopt(&entry.id, &adopting, "The plan.", 5).is_err());
    assert!(store.implementable(&entry.id, CHAT_E).is_err());
}

#[test]
fn wishlist_adoption_message_carries_the_plan_and_the_bounded_entry() {
    let (_temporary, store) = open_store();
    let entry = suggestion(&store);
    store.comment(&entry.id, "Keep it small.").unwrap();
    let entry = store.entries().unwrap().remove(0);
    let message = entry.adoption_message("Only the outcome table.");
    assert!(message.contains("Only the outcome table."));
    assert!(message.contains(IMPLEMENTATION_INSTRUCTION));
    assert!(message.contains(&entry.reference()));
    assert!(message.contains("Keep it small."));
    assert!(message.contains(&entry.improvement));
    let mut crowded = entry;
    crowded.improvement = "x".repeat(MAX_DESCRIPTION_BYTES);
    crowded.problem = "y".repeat(MAX_DESCRIPTION_BYTES);
    for index in 0..40 {
        crowded.endorsements.push(Judgement {
            chat: format!("{index:032x}"),
            reason: "z".repeat(MAX_REASON_BYTES),
            created_unix_ms: 1,
            source: Source::Chat,
        });
    }
    assert!(
        crowded.adoption_message("Plan.").len()
            <= MAX_REFERENCE_CONTEXT_BYTES + MAX_PLAN_BYTES + 2048
    );
}

#[test]
fn person_comments_cross_the_old_byte_count_and_store_limits_without_loss() {
    let (temporary, store) = open_store();
    let entry = suggestion(&store);
    for index in 0..65 {
        store
            .comment(&entry.id, &format!("comment {index}"))
            .unwrap();
    }
    let text = format!("{} end", "é".repeat(16 * 1024 * 1024 + 1));
    let saved = store.comment(&entry.id, &text).unwrap();
    assert_eq!(saved.comments.len(), 66);
    assert_eq!(saved.comments[65].text, text);
    let reopened = WishlistStore::open(temporary.path())
        .unwrap()
        .entries()
        .unwrap();
    assert_eq!(reopened[0].comments[65].text, text);
    assert_bounded_reference_context(&reopened[0].reference_context(), "large comment");
    assert!(store.comment(&entry.id, "  ").is_err());
    assert!(store.comment(&entry.id, "bad\0text").is_err());
    assert!(store
        .add(
            contributor(CHAT_B),
            &"x".repeat(MAX_TITLE_BYTES + 1),
            "Gap",
            "Keep",
            "Help"
        )
        .is_err());
    assert_eq!(store.entries().unwrap()[0].comments[65].text, text);
}

#[test]
fn reference_context_marks_a_final_cjk_comment_cut_inside_a_character() {
    let (_temporary, store) = open_store();
    let original = suggestion(&store);
    // All three byte alignments include a mid-character cut. Backing off
    // may leave the complete excerpt below the byte budget, but still omits text.
    for padding in 0..3 {
        let mut entry = original.clone();
        entry.title.push_str(&"x".repeat(padding));
        entry.comments.push(Comment {
            created_unix_ms: 1,
            text: "界".repeat(MAX_REFERENCE_CONTEXT_BYTES),
        });
        assert_bounded_reference_context(
            &entry.reference_context(),
            &format!("alignment {padding}"),
        );
    }
}

#[test]
fn a_streamed_wishlist_write_failure_preserves_the_previous_whole_store() {
    use std::io::Write;
    let (_temporary, store) = open_store();
    let entry = suggestion(&store);
    let before = fs::read(store.directory.join("entries.json")).unwrap();
    let mut changed = entry;
    changed.comments.push(Comment {
        text: "unsaved é".repeat(5000),
        created_unix_ms: 1,
    });
    let failed = store.save_with_writer(&[changed], |file, _| {
        file.write_all(b"{partial")?;
        anyhow::bail!("injected write failure")
    });
    assert!(failed.is_err());
    assert_eq!(
        fs::read(store.directory.join("entries.json")).unwrap(),
        before
    );
    assert!(store.entries().unwrap()[0].comments.is_empty());
}
