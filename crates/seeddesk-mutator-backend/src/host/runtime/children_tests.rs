//! A coordinator's tools at its host: who may start, steer and archive which
//! chats, what a child's report has to name, and how its coordinator learns
//! of the report and of its own branch holding it.

use super::*;
use crate::coordination::tool_roles;
use crate::coordinator_tools::MAX_FLEET_ROWS;
use crate::host::runtime::test_support::*;
use crate::host::runtime::QueuedMessageRecord;
use crate::landing_wait::{standing, ManagerLandingRecord, Standing, StoredChatFacts};
use crate::test_git::{commit_empty, git_head};
use crate::tests_prelude::*;
use crate::{AgentModel, ChatAgent, ChatStatus, ToolRoles};
use std::path::Path;

const OTHER: &str = "33333333333333333333333333333333";
const LEAF: &str = "44444444444444444444444444444444";

#[track_caller]
fn install_inert_runner(runtime: &mut ChatHostRuntime) {
    // The real Stop path needs a real running process. This inert fixture
    // process never contacts a provider and is owned by this runtime.
    install_claude_runner(runtime, 1);
}

/// The model this coordinator runs and may start children on: one a chat can
/// still be prepared on.
fn model() -> AgentModel {
    AgentModel::first_offered(crate::Backend::Codex)
}

/// A model the person did not allow it.
fn elsewhere() -> AgentModel {
    AgentModel::first_offered(crate::Backend::Claude)
}

#[track_caller]
fn unstarted_fixture() -> (TempDir, ChatHostRuntime) {
    let (temporary, host, chat) = test_hosted_single_chat_for(943, model());
    let runtime = test_chat_host_runtime(
        host,
        chat,
        "11111111-2222-4333-8444-555555555556",
        "0123456789abcdef0123456789abcdee",
        "i-943-children.sock",
    );
    (temporary, runtime)
}

#[track_caller]
fn fixture() -> (TempDir, ChatHostRuntime) {
    let (temporary, mut runtime) = unstarted_fixture();
    assert!(runtime.core.push_user_message("Coordinate the work."));
    runtime.core.status = ChatStatus::Ready;
    (temporary, runtime)
}

fn store(runtime: &ChatHostRuntime) -> ChatStore {
    runtime.host.session.ownership.store.clone()
}

fn key(model: AgentModel) -> String {
    PickerChoice::of_agent(ChatAgent::chosen(model))
        .key()
        .to_owned()
}

#[track_caller]
fn make_coordinator(runtime: &ChatHostRuntime, models: &[AgentModel]) {
    store(runtime)
        .write_coordinator_setting(
            &runtime.own_identity(),
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: models.iter().map(|model| key(*model)).collect(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
}

#[track_caller]
fn attach_child(
    store: &ChatStore,
    child: &str,
    parent: &str,
    gate_mode: ChildGateMode,
    keep_after_integration: bool,
) {
    store
        .write_child_setting(
            child,
            &ChildSetting::new(parent, gate_mode, keep_after_integration),
        )
        .unwrap();
}

#[track_caller]
fn child_setting(store: &ChatStore, chat: &str) -> ChildSetting {
    store.read_child_setting(chat).unwrap().unwrap()
}

fn test_child_report(commit: impl Into<String>, reported_unix_ms: u64) -> ChildReport {
    ChildReport {
        evidence_manifest: None,
        mode: crate::ChildReportMode::Implementation,
        interim: false,
        reviewed_revision: None,
        repositories: Vec::new(),
        commit: Some(commit.into()),
        summary: "The parser is done.".to_owned(),
        verified: String::new(),
        open_risks: String::new(),
        accepted: false,
        reported_unix_ms,
    }
}

#[track_caller]
fn spawn_child_id(
    runtime: &mut ChatHostRuntime,
    model: AgentModel,
    coordinator_models: Option<&[AgentModel]>,
) -> String {
    spawn(runtime, model, coordinator_models).unwrap().data["chat"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[track_caller]
fn coordinator_fixture() -> (TempDir, ChatHostRuntime, String, ChatStore) {
    let (temporary, runtime) = fixture();
    let identity = runtime.own_identity();
    let store = store(&runtime);
    make_coordinator(&runtime, &[model()]);
    (temporary, runtime, identity, store)
}

#[track_caller]
fn chat_header(store: &ChatStore, chat: &str) -> crate::ChatLogHeader {
    open_chat_log_header(&store.log_path(chat))
        .unwrap()
        .unwrap()
}

#[track_caller]
fn coordinator_setting(store: &ChatStore, chat: &str) -> CoordinatorSetting {
    store.read_coordinator_setting(chat).unwrap().unwrap()
}

#[track_caller]
fn write_coordinator_enabled(store: &ChatStore, chat: &str, enabled: bool) {
    store
        .write_coordinator_setting(
            chat,
            &CoordinatorSetting {
                enabled,
                inherit_subagent_limits: false,
                allowed: Default::default(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
}

#[track_caller]
fn set_stored_gate_mode(store: &ChatStore, chat: &str, gate_mode: ChildGateMode) {
    store
        .change_child_setting(chat, |setting| setting.gate_mode = gate_mode)
        .unwrap();
}

fn archive_child(runtime: &mut ChatHostRuntime, chat: &str) -> Result<VmPortalReply> {
    runtime.answer_coordinator_tool(&CoordinatorToolCall::ArchiveChild {
        chat: chat.to_owned(),
    })
}

fn stop_child(runtime: &mut ChatHostRuntime, chat: &str) -> Result<VmPortalReply> {
    runtime.answer_coordinator_tool(&CoordinatorToolCall::StopChild {
        chat: chat.to_owned(),
    })
}

fn set_child_gate_mode(
    runtime: &mut ChatHostRuntime,
    chat: &str,
    gate_mode: ChildGateMode,
) -> Result<VmPortalReply> {
    runtime.answer_coordinator_tool(&CoordinatorToolCall::SetChildGateMode {
        chat: chat.to_owned(),
        gate_mode,
    })
}

fn set_child_coordinator(
    runtime: &mut ChatHostRuntime,
    chat: &str,
    models: Option<&[AgentModel]>,
) -> Result<VmPortalReply> {
    runtime.answer_coordinator_tool(&CoordinatorToolCall::SetChildCoordinator {
        chat: chat.to_owned(),
        models: models.map(|models| {
            models
                .iter()
                .map(|model| model.context_key().to_owned())
                .collect()
        }),
    })
}

fn message_children(
    runtime: &mut ChatHostRuntime,
    text: &str,
    chats: Option<Vec<String>>,
) -> Result<VmPortalReply> {
    runtime.answer_coordinator_tool(&CoordinatorToolCall::MessageChildren {
        options: Default::default(),
        text: text.to_owned(),
        chats,
    })
}

fn repo_commit(repository: &str, commit: impl Into<String>) -> crate::ChildRepositoryCommit {
    crate::ChildRepositoryCommit {
        repository: repository.to_owned(),
        commit: commit.into(),
    }
}

#[track_caller]
fn install_call_clock(directory: &Path) -> &'static seeddesk_core::clock::harness::HarnessClock {
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory);
    clock.opt_in_watchdog(crate::question_routing::CALL_ANSWER);
    clock
}

#[track_caller]
fn waiting_fleet_coordinator() -> (TempDir, ChatHostRuntime) {
    let (temporary, mut runtime) = fixture();
    make_coordinator(&runtime, &[model()]);
    install_inert_runner(&mut runtime);
    runtime.core.status = ChatStatus::Waiting;
    (temporary, runtime)
}

#[track_caller]
fn assert_empty<T: std::fmt::Debug>(receiver: &crate::events::mpsc::Receiver<T>) {
    assert!(matches!(
        receiver.try_recv(),
        Err(crate::events::mpsc::TryRecvError::Empty)
    ));
}

#[track_caller]
fn assert_disconnected<T: std::fmt::Debug>(receiver: &crate::events::mpsc::Receiver<T>) {
    assert!(matches!(
        receiver.try_recv(),
        Err(crate::events::mpsc::TryRecvError::Disconnected)
    ));
}

#[track_caller]
fn switch_to_worktreeless_child(
    runtime: &mut ChatHostRuntime,
    chat_number: u64,
    identity: &str,
) -> (crate::ChatWorkspace, crate::ChatWorkspace) {
    let store = store(runtime);
    let original = runtime.host.session.workspace.clone();
    let workspace = crate::ChatWorkspace::create_workspace_with_identity(
        &original.canonical_root,
        chat_number,
        identity,
        &original.base_branch,
        &original.base_oid,
        None,
    )
    .unwrap();
    runtime.core.recorder = Some(
        store
            .create_recorder(&test_created_record(identity, chat_number))
            .unwrap(),
    );
    runtime.host.session.workspace = workspace.clone();
    (original, workspace)
}

fn spawn(
    runtime: &mut ChatHostRuntime,
    model: AgentModel,
    coordinator_models: Option<&[AgentModel]>,
) -> Result<VmPortalReply> {
    runtime.answer_coordinator_tool(&CoordinatorToolCall::SpawnChild {
        request_id: uuid::Uuid::new_v4().simple().to_string(),
        title: "Parser".to_owned(),
        opening: "Build the parser.".to_owned(),
        model: model.context_key().to_owned(),
        start_commit: None,
        gate_mode: ChildGateMode::NoGates,
        coordinator_models: coordinator_models.map(|models| {
            models
                .iter()
                .map(|model| model.context_key().to_owned())
                .collect()
        }),
        keep_after_integration: false,
        lands_itself: false,
        path_access: Vec::new(),
    })
}

fn spawn_with_paths(
    runtime: &mut ChatHostRuntime,
    path_access: Vec<crate::coordinator_tools::ChildPathAccess>,
) -> Result<VmPortalReply> {
    runtime.answer_coordinator_tool(&CoordinatorToolCall::SpawnChild {
        request_id: uuid::Uuid::new_v4().simple().to_string(),
        title: "Parser".to_owned(),
        opening: "Build the parser.".to_owned(),
        model: model().context_key().to_owned(),
        start_commit: None,
        gate_mode: ChildGateMode::NoGates,
        coordinator_models: None,
        keep_after_integration: false,
        lands_itself: false,
        path_access,
    })
}

fn refusal(result: Result<VmPortalReply>) -> String {
    format!("{:#}", result.expect_err("the call is refused"))
}

#[track_caller]
fn refused(result: Result<VmPortalReply>, expected: &str) {
    let reason = refusal(result);
    assert!(reason.contains(expected), "{reason}");
}

fn worktree(runtime: &ChatHostRuntime) -> &Path {
    &runtime.host.session.workspace.path
}

fn commit(runtime: &ChatHostRuntime, message: &str) -> String {
    commit_empty(worktree(runtime), message)
}

fn report(runtime: &mut ChatHostRuntime, commit: &str) -> Result<VmPortalReply> {
    runtime.answer_coordinator_tool(&CoordinatorToolCall::Report {
        diagnostics: Vec::new(),
        mode: crate::ChildReportMode::Implementation,
        interim: false,
        reviewed_revision: None,
        repositories: Vec::new(),
        commit: Some(commit.to_owned()),
        summary: "The parser is done.".to_owned(),
        verified: "Its unit tests pass.".to_owned(),
        open_risks: String::new(),
    })
}

fn queued(runtime: &ChatHostRuntime) -> Vec<QueuedMessageRecord> {
    store(runtime)
        .read_chat_queued(&runtime.own_identity())
        .unwrap()
}

fn unwatched() -> ManagerLandingRecord {
    ManagerLandingRecord {
        submission: None,
        chat: OTHER.to_owned(),
        landed_oid: None,
        pending: false,
        done: false,
        stopped: None,
        landed_repositories: Vec::new(),
    }
}

#[test]
fn a_chat_starts_children_only_as_a_coordinator_and_only_on_allowed_models() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let identity = runtime.own_identity();
    let store = store(&runtime);
    refused(spawn(&mut runtime, model(), None), "not a coordinator");

    make_coordinator(&runtime, &[elsewhere()]);
    refused(spawn(&mut runtime, model(), None), "did not allow");
    assert!(store.coordinator_children(&identity).unwrap().is_empty());

    make_coordinator(&runtime, &[model()]);
    let head = git_head(worktree(&runtime));
    let reply = spawn(&mut runtime, model(), None).unwrap();
    let children = store.coordinator_children(&identity).unwrap();
    let [child] = children.as_slice() else {
        panic!("{children:?}")
    };
    assert_eq!(reply.data["chat"], serde_json::json!(child));

    let header = chat_header(&store, child);
    assert_eq!(header.base_branch, runtime.host.session.workspace.branch);
    assert_eq!(header.base_oid, head);
    assert_eq!(header.agent, ChatAgent::chosen(model()));
    let setting = child_setting(&store, child);
    assert_eq!(
        setting,
        ChildSetting::new(&identity, ChildGateMode::NoGates, false)
    );
    assert!(setting.start_automatically);
    let opening = store.read_chat_prepared(child).join("\n");
    assert!(opening.contains("Build the parser."), "{opening}");
    assert!(opening.contains("Gate mode: no_gates"), "{opening}");
    assert_eq!(
        tool_roles(&store, child),
        ToolRoles {
            quarantine: None,
            coordinator: false,
            child: true,
            maintainer: false,
        }
    );
}

/// A coordinator hands a child only files and folders it has itself, with
/// no more access than it has, and nothing is written for a refused child.
#[test]
fn a_coordinator_gives_a_child_only_files_and_folders_it_has_itself() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    let home = crate::agent_home_directory().unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let data = tempfile::tempdir_in(&home).unwrap();
    let root = std::fs::canonicalize(data.path()).unwrap();
    let project = root.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let notes = root.join("notes.txt");
    seeddesk_atomic_file::write(&notes, b"notes").unwrap();
    let other = root.join("other");
    std::fs::create_dir(&other).unwrap();
    let person = |path: &Path, kind, access| crate::PathGrant {
        path: path.to_path_buf(),
        kind,
        access,
        granted_by: crate::PathGrantSetter::Person,
    };
    store
        .write_path_access(
            &identity,
            &crate::ChatPathAccess {
                grants: vec![
                    person(
                        &project,
                        crate::PathKind::Directory,
                        crate::PathAccess::ReadWrite,
                    ),
                    person(&notes, crate::PathKind::File, crate::PathAccess::Read),
                ],
            },
        )
        .unwrap();
    let entry = |path: &Path, access| crate::coordinator_tools::ChildPathAccess {
        path: path.display().to_string(),
        access,
    };
    refused(
        spawn_with_paths(&mut runtime, vec![entry(&other, crate::PathAccess::Read)]),
        "no access to",
    );
    refused(
        spawn_with_paths(
            &mut runtime,
            vec![entry(&notes, crate::PathAccess::ReadWrite)],
        ),
        "may only read",
    );
    assert!(store.coordinator_children(&identity).unwrap().is_empty());
    let reply = spawn_with_paths(
        &mut runtime,
        vec![
            entry(&project.join("src"), crate::PathAccess::ReadWrite),
            entry(&notes, crate::PathAccess::Read),
        ],
    )
    .unwrap();
    let child = reply.data["chat"].as_str().unwrap();
    let given = |path: &Path, kind, access| crate::PathGrant {
        path: path.to_path_buf(),
        kind,
        access,
        granted_by: crate::PathGrantSetter::Parent {
            chat: identity.clone(),
        },
    };
    assert_eq!(
        store.read_path_access(child).unwrap().grants,
        vec![
            given(
                &project.join("src"),
                crate::PathKind::Directory,
                crate::PathAccess::ReadWrite
            ),
            given(&notes, crate::PathKind::File, crate::PathAccess::Read),
        ]
    );
    store
        .change_path_access(
            &identity,
            &crate::PathAccessChange::Remove {
                path: project.clone(),
            },
        )
        .unwrap();
    let effective = store.effective_path_access(child).unwrap();
    assert_eq!(effective[0].access, None);
    assert_eq!(effective[1].access, Some(crate::PathAccess::Read));
}

#[test]
fn a_coordinator_cannot_hand_a_child_write_access_over_a_nested_read_only_entry_or_alias() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    let home = crate::agent_home_directory().unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let data = tempfile::tempdir_in(&home).unwrap();
    let root = std::fs::canonicalize(data.path()).unwrap();
    let project = root.join("project");
    let protected = project.join("ref");
    let protected_nested = protected.join("x");
    let writable_src = project.join("src");
    let docs = root.join("docs");
    let docs_draft = docs.join("draft");
    for dir in [&protected_nested, &writable_src, &docs_draft] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let list_file = project.join("list.txt");
    let list_link = project.join("list-link.txt");
    seeddesk_atomic_file::write(&list_file, b"keep read-only").unwrap();
    std::fs::hard_link(&list_file, &list_link).unwrap();

    let person = |path: &Path, kind, access| crate::PathGrant {
        path: path.to_path_buf(),
        kind,
        access,
        granted_by: crate::PathGrantSetter::Person,
    };
    store
        .write_path_access(
            &identity,
            &crate::ChatPathAccess {
                grants: vec![
                    person(
                        &project,
                        crate::PathKind::Directory,
                        crate::PathAccess::ReadWrite,
                    ),
                    person(
                        &protected,
                        crate::PathKind::Directory,
                        crate::PathAccess::Read,
                    ),
                    person(&list_file, crate::PathKind::File, crate::PathAccess::Read),
                    person(&docs, crate::PathKind::Directory, crate::PathAccess::Read),
                    person(
                        &docs_draft,
                        crate::PathKind::Directory,
                        crate::PathAccess::ReadWrite,
                    ),
                ],
            },
        )
        .unwrap();
    let entry = |path: &Path, access| crate::coordinator_tools::ChildPathAccess {
        path: path.display().to_string(),
        access,
    };

    for target in [&protected, &protected_nested, &project, &list_link] {
        refused(
            spawn_with_paths(
                &mut runtime,
                vec![entry(target, crate::PathAccess::ReadWrite)],
            ),
            "may only read",
        );
    }
    assert!(store.coordinator_children(&identity).unwrap().is_empty());

    let reply = spawn_with_paths(
        &mut runtime,
        vec![
            entry(&writable_src, crate::PathAccess::ReadWrite),
            entry(&project, crate::PathAccess::Read),
            entry(&list_link, crate::PathAccess::Read),
            entry(&docs_draft, crate::PathAccess::ReadWrite),
        ],
    )
    .unwrap();
    let child = reply.data["chat"].as_str().unwrap();
    let effective = store.effective_path_access(child).unwrap();
    assert_eq!(effective.len(), 4);
    assert_eq!(effective[0].access, Some(crate::PathAccess::ReadWrite));
    assert_eq!(effective[1].access, Some(crate::PathAccess::Read));
    assert_eq!(effective[2].access, Some(crate::PathAccess::Read));
    assert_eq!(effective[3].access, Some(crate::PathAccess::ReadWrite));
}

#[test]
fn a_child_that_lands_itself_starts_on_canonical_under_its_coordinators_auto_merge() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    let unlanded = commit(&runtime, "Coordinator's unlanded work");
    let (_, canonical, canonical_branch) =
        crate::ChatWorkspace::canonical_base(&runtime.host.session.workspace.canonical_root)
            .unwrap();
    assert_ne!(unlanded, canonical);
    let landing = |request: &str| CoordinatorToolCall::SpawnChild {
        request_id: request.to_owned(),
        title: "Parser".to_owned(),
        opening: "Build the parser.".to_owned(),
        model: model().context_key().to_owned(),
        start_commit: None,
        gate_mode: ChildGateMode::Mandatory,
        coordinator_models: None,
        keep_after_integration: false,
        lands_itself: true,
        path_access: Vec::new(),
    };

    refused(
        runtime.answer_coordinator_tool(&landing("before-auto-merge")),
        "auto merge mode is in effect",
    );
    assert!(store.coordinator_children(&identity).unwrap().is_empty());

    store.write_chat_auto_merge(&identity, true).unwrap();
    let reply = runtime
        .answer_coordinator_tool(&landing("with-auto-merge"))
        .unwrap();
    let child = reply.data["chat"].as_str().unwrap().to_owned();
    assert_eq!(reply.data["lands_itself"], true);
    let header = chat_header(&store, &child);
    assert_eq!(header.base_branch, canonical_branch);
    assert_eq!(header.base_oid, canonical);
    assert!(crate::parent_chat_of(&header.base_branch).is_none());
    let setting = child_setting(&store, &child);
    assert!(setting.lands_itself);
    assert_eq!(setting.gate_mode, ChildGateMode::Mandatory);
    assert!(coordinates(&store, &identity, &child));
    let opening = store.read_chat_prepared(&child).join("\n");
    assert!(
        opening.contains("lands its own work on canonical"),
        "{opening}"
    );

    assert!(store.read_chat_auto_merge(&child));
    assert!(crate::coordination::auto_merge_in_effect(&store, &child));
    store.write_chat_auto_merge(&identity, false).unwrap();
    assert!(!crate::coordination::auto_merge_in_effect(&store, &child));
    assert!(store.read_chat_auto_merge(&child));

    refused(
        set_child_gate_mode(&mut runtime, &child, ChildGateMode::NoGates),
        "keeps mandatory gates",
    );
    let setting = child_setting(&store, &child);
    assert_eq!(setting.gate_mode, ChildGateMode::Mandatory);

    let mut report = test_child_report(canonical, 8);
    report.accepted = true;
    let text = report_message(&child, &report, &setting);
    assert!(text.contains("by merging canonical"), "{text}");
    assert!(!text.contains("git merge"), "{text}");
}

#[test]
fn a_coordinator_gives_a_child_coordinator_only_models_it_has_itself() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    refused(
        spawn(&mut runtime, model(), Some(&[elsewhere()])),
        "may not give",
    );
    assert!(store.coordinator_children(&identity).unwrap().is_empty());

    spawn(&mut runtime, model(), Some(&[model()])).unwrap();
    let children = store.coordinator_children(&identity).unwrap();
    let [child] = children.as_slice() else {
        panic!("{children:?}")
    };
    let child = child.clone();
    let setting = coordinator_setting(&store, &child);
    assert!(setting.enabled);
    assert_eq!(setting.allowed, BTreeSet::from([key(model())]));
    assert_eq!(
        setting.set_by,
        CoordinatorSetter::Parent {
            chat: identity.clone()
        }
    );
    assert_eq!(
        tool_roles(&store, &child),
        ToolRoles {
            quarantine: None,
            coordinator: true,
            child: true,
            maintainer: false,
        }
    );

    refused(
        set_child_coordinator(&mut runtime, &child, Some(&[elsewhere()])),
        "may not give",
    );
    set_child_coordinator(&mut runtime, &child, None).unwrap();
    assert!(!coordinator_setting(&store, &child).enabled);
}

#[test]
fn a_report_names_a_commit_on_the_childs_own_branch_and_obeys_its_gate_mode() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let identity = runtime.own_identity();
    let store = store(&runtime);
    let work = commit(&runtime, "The parser.");
    refused(
        report(&mut runtime, &work),
        "No coordinator started this chat",
    );

    attach_child(&store, &identity, OTHER, ChildGateMode::Mandatory, false);
    refused(report(&mut runtime, &"0".repeat(40)), "There is no commit");
    // A commit that is not on this chat's branch is not its work.
    let tree = test_git_stdout(worktree(&runtime), &["rev-parse", "HEAD^{tree}"]).unwrap();
    let elsewhere = test_git_stdout(
        worktree(&runtime),
        &["commit-tree", tree.trim(), "-m", "Elsewhere."],
    )
    .unwrap();
    refused(
        report(&mut runtime, elsewhere.trim()),
        "is not on this chat's branch",
    );
    refused(report(&mut runtime, &work), "mandatory gates");
    assert!(store.read_child_report(&identity).unwrap().is_none());

    set_stored_gate_mode(&store, &identity, ChildGateMode::NoGates);
    let reply = report(&mut runtime, &work).unwrap();
    assert_eq!(reply.data["accepted"], serde_json::json!(false));
    let stored = store.read_child_report(&identity).unwrap().unwrap();
    assert_eq!(stored.commit.as_deref(), Some(work.as_str()));
    assert_eq!(stored.summary, "The parser is done.");
    assert!(!stored.accepted, "the broker accepted nothing");

    // Once the coordinator merged that report, a newer one is not merged
    // yet, even naming the same commit, whose asset repository commits may
    // differ: no window may archive the chat for the older merge.
    store
        .change_child_setting(&identity, |setting| setting.integrated = Some(work.clone()))
        .unwrap();
    report(&mut runtime, &work).unwrap();
    assert_eq!(child_setting(&store, &identity).integrated, None);
}

#[test]
fn missing_declared_evidence_cannot_replace_a_report_or_enable_final_archival() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let identity = runtime.own_identity();
    let store = store(&runtime);
    let work = commit(&runtime, "Checkpoint");
    attach_child(&store, &identity, OTHER, ChildGateMode::NoGates, false);
    let mut call = CoordinatorToolCall::Report {
        mode: crate::ChildReportMode::Implementation,
        interim: true,
        commit: Some(work.clone()),
        reviewed_revision: None,
        repositories: Vec::new(),
        diagnostics: Vec::new(),
        summary: "Final diagnostic remains.".into(),
        verified: String::new(),
        open_risks: String::new(),
    };
    runtime.answer_coordinator_tool(&call).unwrap();
    let checkpoint = store.read_child_report(&identity).unwrap().unwrap();
    store
        .mark_child_report_integrated(&identity, &checkpoint)
        .unwrap();
    if let CoordinatorToolCall::Report {
        interim,
        diagnostics,
        ..
    } = &mut call
    {
        *interim = false;
        diagnostics.push(crate::DiagnosticDeclaration {
            attempt: "d1a60000000000000000000000000001".into(),
            measurements: Vec::new(),
        });
    }
    assert!(runtime.answer_coordinator_tool(&call).is_err());
    assert_eq!(
        store.read_child_report(&identity).unwrap().unwrap(),
        checkpoint
    );
    assert!(child_setting(&store, &identity).integrated.is_some());
    assert!(
        checkpoint.interim,
        "the retained checkpoint still prevents automatic archive"
    );
}

/// Canonical can advance independently of the parent. A child takes that
/// work directly, keeps only its own range and reports the merge tip for
/// the parent to integrate with ordinary Git.
#[test]
fn a_child_can_report_a_canonical_merge_its_parent_does_not_yet_hold() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let repository = runtime.host.session.workspace.canonical_root.clone();
    let parent = ChatWorkspace::create(&repository, 944).unwrap();
    commit_file(&parent.path, "parent.md", "parent work\n", "Parent work");
    let parent_tip = git_head(&parent.path);
    run_git(worktree(&runtime), &["merge", "-q", &parent_tip]);
    runtime.host.session.workspace.base_branch = parent.branch.clone();
    runtime.host.session.workspace.base_oid = parent_tip;
    let identity = runtime.own_identity();
    let store = store(&runtime);
    attach_child(
        &store,
        &identity,
        &parent.identity,
        ChildGateMode::ChildDecides,
        false,
    );
    let own_path = "crates/seeddesk-desktop/src/main.rs";
    commit_file(
        worktree(&runtime),
        own_path,
        "fn main() { /* child work */ }\n",
        "Child work",
    );
    let before = runtime.host.session.workspace.inspect().unwrap();
    assert_eq!(before.changed_paths, [own_path]);

    commit_file(
        &repository,
        "canonical.md",
        "new canonical work\n",
        "Canonical work",
    );
    let canonical = git_head(&repository);
    assert!(!checkout_git_status(
        &repository,
        &[
            "merge-base",
            "--is-ancestor",
            &canonical,
            &format!("refs/heads/{}", parent.branch)
        ],
        "parent lacks canonical"
    )
    .unwrap());
    assert_eq!(
        runtime
            .host
            .session
            .workspace
            .inspect()
            .unwrap()
            .changed_paths,
        before.changed_paths
    );
    run_git(worktree(&runtime), &["merge", "-q", "main-worktree/HEAD"]);
    let merged = git_head(worktree(&runtime));
    let workspace = &runtime.host.session.workspace;
    assert_eq!(
        workspace.inspect().unwrap().changed_paths,
        before.changed_paths
    );
    let forecast = crate::refresh_incoming_merge_forecast(workspace, &merged, None)
        .unwrap()
        .unwrap();
    assert!(forecast.conflicts.is_empty(), "{forecast:?}");
    assert_eq!(
        crate::prepare_brokered_build(workspace, |_| Ok(()))
            .unwrap()
            .0,
        merged
    );

    assert_eq!(
        report(&mut runtime, &merged).unwrap().data["commit"],
        merged
    );
    let stored = store.read_child_report(&identity).unwrap().unwrap();
    assert_eq!(stored.commit.as_deref(), Some(merged.as_str()));
    run_git(
        &parent.path,
        &["merge", "-q", stored.commit.as_deref().unwrap()],
    );
    assert!(parent.path.join("canonical.md").is_file());
    assert_eq!(
        parent.inspect().unwrap().changed_paths,
        [own_path, "parent.md"]
    );
    assert!(
        report_is_integrated(&parent, &stored, &format!("refs/heads/{}", parent.branch)).unwrap()
    );
}

#[test]
fn a_coordinator_is_handed_each_report_once_and_sees_it_integrated() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    attach_child(&store, OTHER, &identity, ChildGateMode::NoGates, false);
    // The child's work is this chat's own commit here, so this chat's
    // branch holds it once it is reported.
    let work = commit(&runtime, "The child's work.");
    let mut reported = test_child_report(work.clone(), 7);
    reported.open_risks = "Error messages are terse.".to_owned();
    store.write_child_report(OTHER, &reported).unwrap();
    assert_eq!(
        standing(
            &StoredChatFacts::read(&store, OTHER),
            &unwatched(),
            crate::landing_wait::Until::Landed
        ),
        Standing::Reported(work.clone())
    );

    runtime.follow_children().unwrap();
    let setting = child_setting(&store, OTHER);
    assert_eq!(setting.integrated.as_deref(), Some(work.as_str()));
    assert_eq!(setting.acknowledged, Some(7));
    let records = queued(&runtime);
    assert!(
        matches!(records.as_slice(), [QueuedMessageRecord::Instruction { item, text, .. }]
            if item == "child-report:33333333333333333333333333333333:7"
                && text.contains("The parser is done.")
                && text.contains("Left open: Error messages are terse.")
                && text.contains(&work)),
        "{records:?}"
    );
    runtime.follow_children().unwrap();
    assert_eq!(queued(&runtime).len(), 1, "a report is handed once");

    // Handed, it is news to no later wait, until the child is archived with
    // that work integrated and nothing more can come.
    assert_eq!(StoredChatFacts::read(&store, OTHER).reported, None);
}

#[test]
fn a_followed_coordinator_reads_its_children_from_the_store_only_after_they_change() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    attach_child(&store, OTHER, &identity, ChildGateMode::NoGates, false);
    let mut watch = crate::events::store::StoreWatch::new(store.clone()).unwrap();
    watch.take().unwrap();
    runtime.child_index.follow();
    let scans = |runtime: &mut ChatHostRuntime| {
        let before = crate::store::COORDINATOR_CHILDREN_SCANS.get();
        runtime.follow_children().unwrap();
        crate::store::COORDINATOR_CHILDREN_SCANS.get() - before
    };
    assert_eq!(scans(&mut runtime), 1);
    for _ in 0..3 {
        assert_eq!(
            scans(&mut runtime),
            0,
            "an unchanged family is not listed again"
        );
    }
    assert_eq!(runtime.own_children().unwrap(), [OTHER]);

    attach_child(&store, LEAF, &identity, ChildGateMode::NoGates, false);
    let changed = watch.take().unwrap();
    assert!(changed.relationships, "{changed:?}");
    runtime.child_index.invalidate();
    assert_eq!(scans(&mut runtime), 1);
    let mut children = runtime.own_children().unwrap();
    children.sort();
    assert_eq!(children, [OTHER, LEAF]);
}

/// Guards both invariants: an unchanged branch spawns zero Git processes, and a moved branch
/// batches all waiting children into a single Git process.
#[test]
fn an_unchanged_coordinator_starts_no_git_for_its_childrens_reports() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    let repository = runtime.host.session.workspace.canonical_root.clone();
    let mut work = Vec::new();
    for (number, child) in [(945, OTHER), (946, LEAF)] {
        attach_child(&store, child, &identity, ChildGateMode::NoGates, false);
        let chat = ChatWorkspace::create(&repository, number).unwrap();
        commit_file(
            &chat.path,
            &format!("{child}.md"),
            "child work\n",
            "Child work",
        );
        let commit = git_head(&chat.path);
        store
            .write_child_report(child, &test_child_report(commit.clone(), 7))
            .unwrap();
        work.push(commit);
    }
    let processes = |runtime: &mut ChatHostRuntime| {
        let before = crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get();
        runtime.follow_children().unwrap();
        crate::SANDBOX_SPAWNS_ON_THIS_THREAD.get() - before
    };
    let integrated = |child: &str| child_setting(&store, child).integrated;

    assert_eq!(
        processes(&mut runtime),
        1,
        "both reports are asked about at once"
    );
    for _ in 0..3 {
        assert_eq!(
            processes(&mut runtime),
            0,
            "an unmoved branch is not asked again"
        );
    }
    commit(&runtime, "Coordinator work of its own.");
    assert_eq!(
        processes(&mut runtime),
        1,
        "a moved branch is asked again, once"
    );
    assert_eq!(processes(&mut runtime), 0);
    assert_eq!((integrated(OTHER), integrated(LEAF)), (None, None));

    run_git(worktree(&runtime), &["merge", "-q", "--no-edit", &work[0]]);
    assert_eq!(processes(&mut runtime), 1);
    assert_eq!(integrated(OTHER).as_deref(), Some(work[0].as_str()));
    assert_eq!(integrated(LEAF), None);
    assert_eq!(
        processes(&mut runtime),
        0,
        "the remaining report is still known"
    );

    run_git(worktree(&runtime), &["merge", "-q", "--no-edit", &work[1]]);
    assert_eq!(processes(&mut runtime), 1, "a single report is asked alone");
    assert_eq!(integrated(LEAF).as_deref(), Some(work[1].as_str()));
    assert_eq!(
        processes(&mut runtime),
        0,
        "integrated reports are never asked again"
    );
}

#[test]
fn archiving_a_child_archives_its_subtree_and_only_its_own_chats() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    refused(archive_child(&mut runtime, OTHER), "did not start");

    attach_child(&store, OTHER, &identity, ChildGateMode::NoGates, false);
    attach_child(&store, LEAF, OTHER, ChildGateMode::NoGates, false);
    refused(archive_child(&mut runtime, LEAF), "did not start");
    archive_child(&mut runtime, OTHER).unwrap();
    for chat in [OTHER, LEAF] {
        assert!(child_setting(&store, chat).archive_requested, "{chat}");
    }

    set_child_gate_mode(&mut runtime, OTHER, ChildGateMode::ChildDecides).unwrap();
    assert_eq!(
        child_setting(&store, OTHER).gate_mode,
        ChildGateMode::ChildDecides
    );
    refused(
        set_child_gate_mode(&mut runtime, LEAF, ChildGateMode::Mandatory),
        "did not start",
    );
}

#[test]
fn a_child_the_person_took_over_refuses_its_coordinators_controls() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    attach_child(&store, OTHER, &identity, ChildGateMode::NoGates, false);
    let taken = store.take_over_child(OTHER, 5).unwrap();
    for result in [
        archive_child(&mut runtime, OTHER),
        set_child_gate_mode(&mut runtime, OTHER, ChildGateMode::Mandatory),
        set_child_coordinator(&mut runtime, OTHER, Some(&[model()])),
        set_child_coordinator(&mut runtime, OTHER, None),
    ] {
        refused(result, "took it out of this chat's control");
    }
    assert_eq!(store.read_child_setting(OTHER).unwrap(), Some(taken));
    assert!(store.read_coordinator_setting(OTHER).unwrap().is_none());
    attach_child(&store, LEAF, &identity, ChildGateMode::NoGates, false);
    set_child_gate_mode(&mut runtime, LEAF, ChildGateMode::Mandatory).unwrap();
}

#[test]
fn archiving_a_child_leaves_out_what_the_person_took_over_below_it() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    const BELOW: &str = "55555555555555555555555555555555";
    for (chat, parent) in [(OTHER, identity.as_str()), (LEAF, OTHER), (BELOW, LEAF)] {
        attach_child(&store, chat, parent, ChildGateMode::NoGates, false);
    }
    store.take_over_child(LEAF, 5).unwrap();
    let reply = archive_child(&mut runtime, OTHER).unwrap();
    assert_eq!(reply.data["chats"], serde_json::json!([OTHER]));
    assert_eq!(reply.data["stayed"], serde_json::json!(2));
    assert!(
        reply.summary.contains("2 chats below it stay"),
        "{}",
        reply.summary
    );
    let requested = |chat: &str| child_setting(&store, chat).archive_requested;
    assert!(requested(OTHER));
    assert!(!requested(LEAF), "the person's chat stays");
    assert!(!requested(BELOW), "and so does what it started");
}

/// Also guards that the taken-over child's reports still reach the coordinator without instructing
/// it to archive a chat it no longer controls.
#[test]
fn a_coordinator_is_told_once_that_the_person_took_a_child_over() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    attach_child(&store, OTHER, &identity, ChildGateMode::NoGates, false);
    runtime.follow_children().unwrap();
    assert!(queued(&runtime).is_empty(), "a controlled child is no news");

    store.take_over_child(OTHER, 5).unwrap();
    runtime.follow_children().unwrap();
    let records = queued(&runtime);
    assert!(
        matches!(records.as_slice(), [QueuedMessageRecord::Instruction { item, text, .. }]
            if item == "child-taken-over:33333333333333333333333333333333:5"
                && text.contains("The person wrote into")
                && text.contains("(chat:33333333333333333333333333333333)")
                && text.contains("message_chat")),
        "{records:?}"
    );
    assert!(child_setting(&store, OTHER).takeover_told);
    runtime.follow_children().unwrap();
    assert_eq!(queued(&runtime).len(), 1, "the coordinator is told once");

    let work = commit(&runtime, "The child's work.");
    store
        .write_child_report(OTHER, &test_child_report(work, 9))
        .unwrap();
    runtime.follow_children().unwrap();
    let records = queued(&runtime);
    assert_eq!(records.len(), 2, "{records:?}");
    assert!(
        records.iter().any(|record| matches!(record,
            QueuedMessageRecord::Instruction { item, text, .. }
                if item == "child-report:33333333333333333333333333333333:9"
                    && text.contains("The parser is done.")
                    && text.contains("leave the chat to the person")
                    && !text.contains("archive_child"))),
        "{records:?}"
    );
}

#[test]
fn returning_a_child_restores_controls_and_notifies_the_coordinator_once() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    let mut setting = ChildSetting::new(&identity, ChildGateMode::NoGates, true);
    setting.integrated = Some("a".repeat(40));
    store.write_child_setting(OTHER, &setting).unwrap();
    store.take_over_child(OTHER, 5).unwrap();
    runtime.follow_children().unwrap();
    let returned = store.return_child_to_coordinator(OTHER, 6).unwrap();
    assert!(returned.refuses_gates());
    assert_eq!(returned.integrated, setting.integrated);
    assert!(returned.keep_after_integration);
    runtime.follow_children().unwrap();
    runtime.follow_children().unwrap();
    let records = queued(&runtime);
    assert_eq!(records.len(), 2, "one takeover and one return notice");
    assert!(
        records.iter().any(
            |record| matches!(record, QueuedMessageRecord::Instruction { item, text, .. }
        if item == &format!("child-returned:{OTHER}:6")
            && text.contains("gave [child chat]") && text.contains("change its gate"))
        ),
        "{records:?}"
    );
    assert_eq!(child_setting(&store, OTHER).returned, None);
    set_child_gate_mode(&mut runtime, OTHER, ChildGateMode::Mandatory).unwrap();
    set_child_coordinator(&mut runtime, OTHER, Some(&[model()])).unwrap();
    // Each later takeover has its own durable instruction identity.
    store.take_over_child(OTHER, 7).unwrap();
    runtime.follow_children().unwrap();
    assert_eq!(queued(&runtime).len(), 3);
    refused(
        archive_child(&mut runtime, OTHER),
        "took it out of this chat's control",
    );
    store.return_child_to_coordinator(OTHER, 8).unwrap();
    runtime.follow_children().unwrap();
    assert_eq!(queued(&runtime).len(), 4);
    archive_child(&mut runtime, OTHER).unwrap();
    assert!(child_setting(&store, OTHER).archive_requested);
}

#[test]
fn fleet_tools_recheck_authority_and_stop_only_direct_children() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let identity = runtime.own_identity();
    let store = store(&runtime);
    refused(observe_fleet(&mut runtime), "not a coordinator");
    refused(stop_child(&mut runtime, OTHER), "not a coordinator");
    make_coordinator(&runtime, &[model()]);
    attach_child(&store, OTHER, &identity, ChildGateMode::NoGates, false);
    attach_child(&store, LEAF, OTHER, ChildGateMode::NoGates, false);
    refused(stop_child(&mut runtime, LEAF), "direct children");
    let reply = stop_child(&mut runtime, OTHER).unwrap();
    assert_eq!(reply.data["stopped"], false);
    assert!(!child_setting(&store, OTHER).archive_requested);
    store
        .change_coordinator_setting(&identity, &crate::CoordinatorChange::SwitchOff)
        .unwrap();
    refused(observe_fleet(&mut runtime), "not a coordinator");
    refused(stop_child(&mut runtime, OTHER), "not a coordinator");
}

#[test]
fn fleet_status_reports_an_absent_exact_child_branch_without_a_git_error() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, _identity, store) = coordinator_fixture();
    let child = spawn_child_id(&mut runtime, model(), None);
    let header = chat_header(&store, &child);
    let reference = format!("refs/heads/{}", header.branch);
    let repository = &runtime.host.session.workspace.canonical_root;
    assert!(crate::checkout_git_stdout(
        repository,
        &["for-each-ref", "--format=%(objectname)", &reference],
        "read the absent child branch"
    )
    .unwrap()
    .trim()
    .is_empty());
    // A similarly named descendant ref is not this child's branch.
    run_git(
        repository,
        &["update-ref", &format!("{reference}/other"), "HEAD"],
    );
    let reply = observe_fleet(&mut runtime).unwrap();
    let rows = reply.data["children"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["identity"], child);
    assert_eq!(rows[0]["title"], "Parser");
    assert_eq!(rows[0]["branch_tip"], Value::Null);
    assert_eq!(rows[0]["ahead"], Value::Null);
    assert_eq!(rows[0]["behind"], Value::Null);
    assert_eq!(rows[0]["git_unknown_reason"], "No branch tip is recorded.");
}

#[test]
fn fleet_status_reads_reports_integration_archiving_and_branch_distance() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, _identity, store) = coordinator_fixture();
    let first = spawn_child_id(&mut runtime, model(), None);
    let second = spawn_child_id(&mut runtime, model(), Some(&[model()]));
    let third = spawn_child_id(&mut runtime, model(), None);
    // The first host opens the chat's directory. Its agent opens the Git
    // worktree on demand, so do both before asserting actual branch tips.
    for child in [&first, &second, &third] {
        let header = chat_header(&store, child);
        let repository = &runtime.host.session.workspace.canonical_root;
        assert!(header.worktrees_on_demand);
        let workspace =
            crate::ChatWorkspace::open_stored_directory(&store, repository, &header).unwrap();
        if !workspace.has_worktree() {
            workspace
                .open_worktree_at(&header.base_oid, &header.base_branch, &header.base_oid)
                .unwrap();
        }
    }
    let work = git_head(worktree(&runtime));
    commit(&runtime, "Move the coordinator ahead.");
    for (child, handed, integrated, accepted) in [
        (&first, false, false, false),
        (&second, true, true, true),
        (&third, true, true, true),
    ] {
        let mut reported = test_child_report(work.clone(), 17);
        reported.summary = "The work.".to_owned();
        reported.accepted = accepted;
        reported.repositories = vec![repo_commit("our-apps", "a".repeat(40))];
        store.write_child_report(child, &reported).unwrap();
        store
            .change_child_setting(child, |setting| {
                setting.acknowledged = handed.then_some(17);
                setting.integrated = integrated.then_some(work.clone());
            })
            .unwrap();
    }
    store.write_chat_archived(&third, true).unwrap();
    let mut spend = crate::ChatSpend::default();
    spend
        .codex_usd
        .insert(model().context_key().to_owned(), 1.25);
    store.write_chat_spend(&first, &spend).unwrap();
    let mut usage = seeddesk_workflow::provider_usage::UsageSnapshot::default();
    usage.codex.record_reading(
        vec![seeddesk_workflow::provider_usage::UsageWindow {
            label: "weekly".to_owned(),
            scope: None,
            used_percent: 25,
            resets_at_unix_ms: None,
        }],
        crate::now_unix_ms(),
    );
    crate::UsageStore::open(&runtime.host.session.workspace.canonical_root)
        .unwrap()
        .publish(&usage)
        .unwrap();
    let header = chat_header(&store, &first);
    let metadata = std::fs::metadata(&header.worktree).unwrap();
    use std::os::unix::fs::MetadataExt;
    store
        .write_chat_worktree_usage(
            &first,
            &seeddesk_workflow::worktree_storage::artifacts::ChatFilesystemUsage {
                schema: crate::store::CHAT_SIDECAR_SCHEMA,
                allocated_bytes: 12345,
                filesystem_device: metadata.dev(),
                directory_inode: metadata.ino(),
                directory_ctime: metadata.ctime(),
                directory_ctime_nsec: metadata.ctime_nsec(),
                chat_allocated_bytes: None,
                filesystem_allocated_bytes: Default::default(),
            },
        )
        .unwrap();
    let answer = observe_fleet_with(&mut runtime, json!({"include_archived": true})).unwrap();
    let rows = answer.data["children"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(answer.data["archived_count"], 1);
    assert_eq!(rows[2]["identity"], third);
    for (child, handed, integrated, accepted) in [
        (&first, false, false, false),
        (&second, true, true, true),
        (&third, true, true, true),
    ] {
        let row = rows.iter().find(|row| row["identity"] == *child).unwrap();
        assert_eq!(row["model"], model().context_key());
        assert_eq!(row["branch_tip"], work, "{row}");
        assert_eq!(row["ahead"], 0, "{row}");
        assert_eq!(row["behind"], 1, "{row}");
        assert_eq!(row["gate"]["mode"], "no_gates");
        assert_eq!(row["latest_report"]["commit"], work);
        assert_eq!(row["latest_report"]["summary"], "The work.");
        assert_eq!(
            row["latest_report"]["repositories"],
            json!([{"repository": "our-apps", "commit": "a".repeat(40)}])
        );
        assert_eq!(row["latest_report"]["reported_unix_ms"], 17);
        assert_eq!(row["latest_report"]["accepted"], accepted);
        assert_eq!(row["latest_report"]["handed"], handed);
        assert_eq!(row["latest_report"]["integrated"], integrated);
        if child == &first {
            assert_eq!(row["workspace_allocated_bytes"], 12345);
        } else {
            assert!(
                row["workspace_allocated_bytes"].is_null(),
                "no disk measurement was recorded"
            );
        }
        if accepted {
            assert_eq!(row["gate"]["accepted_commit"], work);
            assert_eq!(row["gate"]["accepted_commit_source"], "report");
        } else {
            assert!(row["gate"]["accepted_commit"].is_null());
        }
    }
    assert_eq!(
        rows.iter().find(|r| r["identity"] == first).unwrap()["spending_usd"],
        1.25
    );
    assert!(
        rows.iter().find(|r| r["identity"] == second).unwrap()["subtree_summary"]
            .as_str()
            .unwrap()
            .contains("0 descendants")
    );
    assert_eq!(
        rows.iter().find(|r| r["identity"] == third).unwrap()["state"],
        "archived"
    );
    assert!(answer.data["truncation_note"].is_null());
    // Every allowed model comes from the actual picker, even for capacity.
    assert_eq!(
        answer.data["allowed_models"][0]["model"],
        model().context_key()
    );
    assert_eq!(
        answer.data["allowed_models"][0]["weekly_remaining_percent"],
        75
    );
}

#[test]
fn fleet_status_keeps_the_whole_current_wave_ahead_of_archived_children() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    // The earlier wave sorts before every current child by identity.
    let children = (0..66).map(|n| format!("{n:032x}")).collect::<Vec<_>>();
    let (archived, current) = children.split_at(41);
    for child in children.iter().rev() {
        attach_child(&store, child, &identity, ChildGateMode::NoGates, false);
    }
    for child in archived {
        store.write_chat_archived(child, true).unwrap();
    }
    let answer = observe_fleet(&mut runtime).unwrap();
    assert_eq!(answer.data["partial"], false);
    assert_eq!(answer.data["total_children"], 66);
    assert_eq!(answer.data["archived_count"], 41);
    assert!(answer.data["next_offset"].is_null());
    assert!(answer.data["truncation_note"].is_null());
    let rows = answer.data["children"].as_array().unwrap();
    assert_eq!(rows.len(), current.len());
    for (row, child) in rows.iter().zip(current) {
        assert_eq!(row["identity"], *child);
        assert_eq!(row["state"], "at_rest");
        assert_eq!(row["gate"]["mode"], "no_gates");
        assert!(row.get("truncation_note").is_none());
    }

    let first = observe_fleet_with(&mut runtime, json!({"include_archived": true})).unwrap();
    let rows = first.data["children"].as_array().unwrap();
    assert_eq!(rows.len(), MAX_FLEET_ROWS);
    for (row, child) in rows.iter().zip(current.iter().chain(archived)) {
        assert_eq!(row["identity"], *child);
    }
    assert_eq!(first.data["next_offset"], rows.len());
    let next = observe_fleet_with(
        &mut runtime,
        json!({
            "include_archived": true, "offset": first.data["next_offset"], "limit": 2
        }),
    )
    .unwrap();
    let more = next.data["children"].as_array().unwrap();
    assert_eq!(more.len(), 2);
    assert_eq!(more[0]["identity"], archived[rows.len() - current.len()]);
    assert_eq!(more[0]["state"], "archived");
    assert_eq!(next.data["next_offset"], rows.len() + 2);
}

#[test]
fn fleet_status_bounds_rows_without_limiting_the_number_of_children() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    let total = MAX_FLEET_ROWS + 9;
    // A long escaped verdict fits on a small page but would overflow the
    // shared row budget if repeated on every row of a full page.
    let verdict = "\u{1}".repeat(350);
    let mut wait = test_durable_gate_wait(LEAF);
    wait.phase = None;
    wait.outcome = Some(verdict.clone());
    for n in 0..total {
        let child = format!("{n:032x}");
        attach_child(&store, &child, &identity, ChildGateMode::NoGates, false);
        store.write_gate_wait(&child, &wait).unwrap();
    }
    let answer = observe_fleet(&mut runtime).unwrap();
    let rows = answer.data["children"].as_array().unwrap();
    assert_eq!(rows.len(), MAX_FLEET_ROWS);
    assert_eq!(answer.data["total_children"], total);
    assert_eq!(answer.data["archived_count"], 0);
    assert_eq!(answer.data["next_offset"], MAX_FLEET_ROWS);
    assert!(answer.data["truncation_note"]
        .as_str()
        .unwrap()
        .contains("9 rows omitted"));
    for row in rows {
        assert!(serde_json::to_vec(row).unwrap().len() <= super::status::MAX_FLEET_ROW_BYTES);
        assert!(row["truncation_note"].is_string());
    }
    assert!(serde_json::to_vec(&answer.data).unwrap().len() < 80 * 1024);
    let last =
        observe_fleet_with(&mut runtime, json!({"offset": answer.data["next_offset"]})).unwrap();
    let remaining = last.data["children"].as_array().unwrap();
    assert_eq!(remaining.len(), 9);
    assert_eq!(remaining[0]["identity"], format!("{MAX_FLEET_ROWS:032x}"));
    assert_eq!(remaining[0]["gate"]["last_verdict"], verdict);
    assert!(last.data["next_offset"].is_null());
    assert!(last.data["truncation_note"].is_null());
    assert_eq!(store.coordinator_children(&identity).unwrap().len(), total);
}

#[test]
fn fleet_status_shows_person_takeover_and_stop_refuses_it() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, _identity, store) = coordinator_fixture();
    let child = spawn_child_id(&mut runtime, model(), None);
    store
        .change_child_setting(&child, |setting| setting.taken_over = Some(19))
        .unwrap();
    let answer = observe_fleet(&mut runtime).unwrap();
    assert_eq!(answer.data["children"][0]["state"], "taken_over_by_person");
    assert_eq!(answer.data["children"][0]["taken_over_unix_ms"], 19);
    refused(
        stop_child(&mut runtime, &child),
        "took it out of this chat's control",
    );
    assert!(!child_setting(&store, &child).archive_requested);
}

#[test]
fn fleet_status_projects_live_gates_parks_and_questions_without_a_transcript() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, runtime) = fixture();
    let store = store(&runtime);
    let identity = runtime.own_identity();
    attach_child(&store, &identity, OTHER, ChildGateMode::Mandatory, false);
    let tip = git_head(worktree(&runtime));
    let row = |snapshot| {
        super::status::fleet_row_observed(
            &store,
            worktree(&runtime),
            Some(&tip),
            &identity,
            Some(snapshot),
        )
    };
    let mut snapshot = runtime.snapshot(Some(usize::MAX));
    snapshot.status = "streaming".to_owned();
    snapshot.build_ready = true;
    snapshot.workspace_head_oid = tip.clone();
    let live = row(snapshot.clone());
    assert_eq!(live["state"], "running");
    assert_eq!(live["gate"]["accepted_commit"], tip);
    assert_eq!(live["gate"]["last_verdict"], "passed");
    snapshot.provider_parked = true;
    snapshot.build_in_progress = true;
    snapshot.build_authoritative = true;
    let parked = row(snapshot.clone());
    assert_eq!(parked["state"], "parked");
    assert_eq!(parked["parked_on"]["kind"], "gate");
    assert_eq!(parked["gate"]["running"], true);
    snapshot.provider_parked = false;
    snapshot.questions = vec![crate::questions::QuestionCard::asked_with_tool(
        vec![crate::questions::Question {
            id: "decision".to_owned(),
            header: "Choose".to_owned(),
            text: "What should happen?".to_owned(),
            options: Vec::new(),
        }],
        true,
        None,
    )
    .unwrap()];
    let waiting = row(snapshot);
    assert_eq!(waiting["state"], "waiting_for_person");
    assert_eq!(waiting["open_questions_total"], 1);
    assert_eq!(waiting["open_questions"][0]["text"], "What should happen?");
    let mut wait = test_durable_gate_wait(LEAF);
    wait.id = OTHER.to_owned();
    wait.revision_oid = tip.clone();
    wait.model = model();
    wait.phase = None;
    wait.outcome = Some("The last gate failed.".to_owned());
    store.write_gate_wait(&identity, &wait).unwrap();
    let observed =
        super::status::fleet_row_observed(&store, worktree(&runtime), Some(&tip), &identity, None);
    assert_eq!(observed["gate"]["last_verdict"], "The last gate failed.");
    let mut wait = store.read_gate_wait(&identity).unwrap().unwrap();
    wait.outcome = Some("\u{1}".repeat(500));
    store.write_gate_wait(&identity, &wait).unwrap();
    let mut oversized = runtime.snapshot(Some(usize::MAX));
    oversized.questions = (0..8)
        .map(|n| {
            crate::questions::QuestionCard::asked_with_tool(
                vec![crate::questions::Question {
                    id: format!("decision_{n}"),
                    header: "Choose".to_owned(),
                    text: "\u{1}".repeat(300),
                    options: Vec::new(),
                }],
                true,
                None,
            )
            .unwrap()
        })
        .collect();
    let bounded = row(oversized);
    assert_eq!(bounded["open_questions_total"], 8);
    assert_eq!(bounded["open_questions_omitted"], 8);
    assert!(bounded["truncation_note"].is_string());
    assert!(serde_json::to_vec(&bounded).unwrap().len() <= super::status::MAX_FLEET_ROW_BYTES);
}

#[test]
fn coordinator_stop_rechecks_control_before_any_stop_effects() {
    use crate::{
        ChatHostWireCommand, ProviderDispatchState, ScriptedTurnProgram, ScriptedTurnRecord,
    };
    for case in [
        "authorized",
        "taken-over",
        "wrong-parent",
        "missing",
        "unreadable",
        "disabled",
        "expired",
        "personal",
        "unsent",
    ] {
        let (_temporary, mut runtime) = if case == "unsent" {
            unstarted_fixture()
        } else {
            fixture()
        };
        assert_eq!(runtime.core.has_agent_input(), case != "unsent");
        let store = store(&runtime);
        let identity = runtime.own_identity();
        store
            .write_owner_host(&identity, &runtime.owner, true)
            .unwrap();
        write_coordinator_enabled(&store, OTHER, case != "disabled");
        if case != "missing" {
            attach_child(&store, &identity, OTHER, ChildGateMode::NoGates, false);
        }
        install_inert_runner(&mut runtime);
        runtime.core.status = ChatStatus::Waiting;
        store
            .write_chat_queued(
                &identity,
                &[QueuedMessageRecord::User {
                    item: "user:queued".into(),
                    text: "keep this follow-up".into(),
                    recorded: false,
                    prompt: None,
                    dispatch_unknown: ProviderDispatchState::Ready,
                    carried: Vec::new(),
                }],
            )
            .unwrap();
        store
            .write_chat_scripted_turn(
                &identity,
                &ScriptedTurnRecord::new(ScriptedTurnProgram::DependencyUpgrade, &"a".repeat(40)),
            )
            .unwrap();
        runtime.scripted_first_turn = store.read_chat_scripted_turn(&identity).unwrap();
        let mut durable = test_durable_gate_wait("c".repeat(32));
        durable.model = model();
        store.write_gate_wait(&identity, &durable).unwrap();
        runtime
            .suspension
            .set_gate(Some(crate::host::runtime::gate_wait::GateWait::recovered(
                durable.clone(),
            )))
            .unwrap();
        let mut request = wire_request_for(
            &runtime,
            "66666666-7777-4888-8999-aaaaaaaaaaaa",
            ChatHostWireCommand::CoordinatorStop {
                parent: if case == "wrong-parent" {
                    LEAF.into()
                } else {
                    OTHER.into()
                },
            },
        );
        // Represents the request waiting in the IPC queue: the durable
        // takeover wins before its semantic execution, without a timing race.
        if case == "taken-over" || case == "personal" {
            store.take_over_child(&identity, 7).unwrap();
        }
        if case == "personal" {
            request.command = ChatHostWireCommand::Stop;
        }
        if case == "expired" {
            request.deadline_unix_ms = 0;
        }
        if case == "unreadable" {
            let path = store.directory.join(format!("{identity}.child-v1"));
            seeddesk_atomic_file::write(path, b"not JSON").unwrap();
        }
        let queued = store.read_chat_queued(&identity).unwrap();
        let queued = if case == "authorized" {
            let mut queued = queued;
            for number in 1..=2 {
                queued.push(QueuedMessageRecord::User {
                    item: format!("user:later-{number}"),
                    text: format!("keep follow-up {number}"),
                    recorded: false,
                    prompt: None,
                    dispatch_unknown: ProviderDispatchState::Ready,
                    carried: Vec::new(),
                });
            }
            store.write_chat_queued(&identity, &queued).unwrap();
            runtime.host.session.runner.as_mut().unwrap().pending = queued
                .iter()
                .map(|record| match record {
                    QueuedMessageRecord::User { item, text, .. } => {
                        crate::PendingMessage::with_prompt_and_item(
                            text.clone(),
                            None,
                            item.clone(),
                        )
                    }
                    _ => unreachable!(),
                })
                .collect();
            queued
        } else {
            queued
        };
        let revision = runtime.revision;
        let response = runtime.answer_ipc(&request);
        if ["authorized", "personal", "unsent"].contains(&case) {
            assert!(response.ok, "{case}: {response:?}");
            assert!(runtime
                .host
                .session
                .runner
                .as_ref()
                .unwrap()
                .termination_started());
            assert!(store
                .read_owner_record(&identity)
                .unwrap()
                .unwrap()
                .last_stop
                .is_some());
            assert!(store.read_chat_queued(&identity).unwrap().is_empty());
            if case == "authorized" {
                let saved = crate::open_chat_log(&store.log_path(&identity))
                    .unwrap()
                    .unwrap();
                for record in &queued {
                    let QueuedMessageRecord::User { text, .. } = record else {
                        unreachable!()
                    };
                    assert_eq!(
                        saved
                            .messages
                            .iter()
                            .filter(|message| message.text == *text)
                            .count(),
                        1
                    );
                    assert_eq!(
                        runtime
                            .core
                            .messages
                            .iter()
                            .filter(|message| message.text == *text)
                            .count(),
                        1
                    );
                }
                assert!(runtime
                    .host
                    .session
                    .runner
                    .as_ref()
                    .unwrap()
                    .pending
                    .is_empty());
            }
            assert!(store.read_chat_scripted_turn(&identity).unwrap().is_none());
            assert!(runtime.suspension.gate().is_none());
            if case == "unsent" {
                assert_eq!(
                    store.read_chat_prepared(&identity),
                    vec!["keep this follow-up"]
                );
            }
            if case == "authorized" {
                store.take_over_child(&identity, 8).unwrap();
            }
        } else {
            assert!(!response.ok, "{case}: {response:?}");
            assert_eq!(runtime.revision, revision);
            assert!(!runtime
                .host
                .session
                .runner
                .as_ref()
                .unwrap()
                .termination_started());
            assert!(store
                .read_owner_record(&identity)
                .unwrap()
                .unwrap()
                .last_stop
                .is_none());
            assert_eq!(store.read_chat_queued(&identity).unwrap(), queued);
            assert!(store.read_chat_scripted_turn(&identity).unwrap().is_some());
            assert_eq!(
                serde_json::to_value(store.read_gate_wait(&identity).unwrap()).unwrap(),
                serde_json::to_value(Some(durable)).unwrap()
            );
            assert!(runtime.suspension.gate().is_some());
        }
        // Owned inert fixture processes are terminated and reaped on drop.
    }
}

#[test]
fn stop_child_delivers_the_persons_stop_command_to_the_child_host() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    attach_child(&store, OTHER, &identity, ChildGateMode::NoGates, false);
    let descriptor = test_host_descriptor(OTHER, "i-fleet-stop.sock", std::process::id());
    store.write_owner_host(OTHER, &descriptor, true).unwrap();
    let gateway = runtime.host.session.build_broker.vm_gateway().clone();
    let server = crate::ChatHostIpcServer::start(
        &store,
        &descriptor.ipc_socket_name,
        &descriptor.guardian_epoch,
        &descriptor.host_nonce,
        gateway,
    )
    .unwrap();
    let child = std::thread::spawn(move || {
        let (_temporary, mut runtime) = fixture();
        // Use the real child's host Stop handler; the IPC server has already
        // authenticated the parent against this endpoint's descriptor.
        runtime.guardian_epoch = descriptor.guardian_epoch;
        install_inert_runner(&mut runtime);
        runtime.core.status = ChatStatus::Waiting;
        let request = server
            .requests
            .recv_timeout(test_budget(std::time::Duration::from_secs(10)))
            .unwrap();
        let crate::ChatHostWireCommand::CoordinatorStop { parent } = &request.request.command
        else {
            panic!("coordinator Stop carries parent provenance");
        };
        let child_store = self::store(&runtime);
        write_coordinator_enabled(&child_store, parent, true);
        attach_child(
            &child_store,
            &runtime.own_identity(),
            parent,
            ChildGateMode::NoGates,
            false,
        );
        let is_stop = true;
        let response = runtime.answer_ipc(&request.request);
        let accepted = response.ok;
        let ended = matches!(runtime.core.status, ChatStatus::Failed(_))
            && runtime
                .host
                .session
                .runner
                .as_ref()
                .unwrap()
                .termination_started();
        request.reply.send(response).unwrap();
        (is_stop, accepted, ended)
    });
    let result = stop_child(&mut runtime, OTHER);
    let (is_stop, accepted, ended) = child.join().unwrap();
    assert!(
        is_stop && accepted && ended,
        "Stop={is_stop}, accepted={accepted}, ended={ended}, reply={result:?}"
    );
    assert_eq!(result.unwrap().data["stopped"], true);
    assert!(!store.read_chat_archived(OTHER));
    assert!(!child_setting(&store, OTHER).archive_requested);
}

#[test]
fn app_only_reports_name_the_accepted_context_without_opening_seeddesk() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let store = store(&runtime);
    let (original, workspace) = switch_to_worktreeless_child(&mut runtime, 944, OTHER);
    assert!(!workspace.has_worktree());
    let base = workspace.base_oid.clone();
    attach_child(
        &store,
        OTHER,
        &original.identity,
        ChildGateMode::Mandatory,
        true,
    );
    let apps = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::new();
    let repository = apps.add("our-apps", &[("README.md", "Our apps\n")]);
    run_git(
        &repository.clone,
        &["checkout", "-q", "-b", &workspace.branch],
    );
    let app = commit_empty(&repository.clone, "App-only work");
    let parts = vec![repo_commit("our-apps", app.clone())];
    let call = |context: &str, repositories: Vec<crate::ChildRepositoryCommit>| {
        CoordinatorToolCall::Report {
            diagnostics: Vec::new(),
            mode: crate::ChildReportMode::Implementation,
            interim: false,
            reviewed_revision: None,
            commit: Some(context.into()),
            repositories,
            summary: "App-only work".into(),
            verified: "deterministic tests".into(),
            open_risks: String::new(),
        }
    };
    refused(
        runtime.answer_coordinator_tool(&call(&base, vec![])),
        "at least one",
    );
    refused(
        runtime.answer_coordinator_tool(&call(&base, parts.clone())),
        "mandatory gates",
    );
    set_stored_gate_mode(&store, OTHER, ChildGateMode::ChildDecides);
    assert_eq!(
        runtime
            .answer_coordinator_tool(&call(&base, parts.clone()))
            .unwrap()
            .data["accepted"],
        false
    );
    let context = commit_empty(&original.path, "New accepted context");
    let mut receipt =
        crate::BuildReceipt::gated(&context, seeddesk_core::repository_apps::GateScope::Full);
    receipt.repositories = vec![("our-apps".into(), app.clone())];
    runtime
        .host
        .session
        .build_broker
        .build_state
        .lock()
        .unwrap()
        .attestation = Some(receipt);
    // Canonical can move after this exact receipt without becoming the
    // context of the child's already accepted app commits.
    commit_empty(&original.canonical_root, "Canonical moved after receipt");
    refused(
        runtime.answer_coordinator_tool(&call(&base, parts.clone())),
        "accepted SeedDesk context",
    );
    assert_eq!(
        runtime
            .answer_coordinator_tool(&call(&context, parts.clone()))
            .unwrap()
            .data["accepted"],
        true
    );
    store
        .change_child_setting(OTHER, |setting| {
            setting.gate_mode = ChildGateMode::Mandatory;
            setting.integrated = Some(base.clone());
        })
        .unwrap();
    let reply = runtime
        .answer_coordinator_tool(&call(&context, parts.clone()))
        .unwrap();
    assert_eq!(reply.data["accepted"], true);
    assert!(!workspace.has_worktree() && !workspace.path.exists());
    let saved = store.read_child_report(OTHER).unwrap().unwrap();
    assert_eq!(saved.commit.as_deref(), Some(context.as_str()));
    assert_eq!(saved.repositories, parts);
    assert!(saved.accepted);
    assert!(child_setting(&store, OTHER).integrated.is_none());
    let parent = format!("refs/heads/{}", original.branch);
    run_git(&repository.clone, &["update-ref", &parent, &app]);
    assert!(report_is_integrated(&original, &saved, &parent).unwrap());
    run_git(&repository.clone, &["update-ref", &parent, "main"]);
    assert!(!report_is_integrated(&original, &saved, &parent).unwrap());
    runtime
        .host
        .session
        .build_broker
        .build_state
        .lock()
        .unwrap()
        .attestation
        .as_mut()
        .unwrap()
        .repositories
        .clear();
    refused(
        runtime.answer_coordinator_tool(&call(&base, parts.clone())),
        "mandatory gates",
    );
    assert_eq!(store.read_child_report(OTHER).unwrap().unwrap(), saved);
    set_stored_gate_mode(&store, OTHER, ChildGateMode::ChildDecides);
    refused(
        runtime.answer_coordinator_tool(&call(&context, parts.clone())),
        "recorded base",
    );
    assert_eq!(
        runtime
            .answer_coordinator_tool(&call(&base, parts.clone()))
            .unwrap()
            .data["accepted"],
        false
    );
    set_stored_gate_mode(&store, OTHER, ChildGateMode::NoGates);
    assert_eq!(
        runtime
            .answer_coordinator_tool(&call(&base, parts))
            .unwrap()
            .data["accepted"],
        false
    );
}

#[test]
fn asset_repository_reports_require_child_commits_and_every_parent_integration() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let apps = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::new();
    let repository = apps.add("our-apps", &[("README.md", "Our apps\n")]);
    let workspace = runtime.host.session.workspace.clone();
    let branch = workspace.branch.clone();
    run_git(&repository.clone, &["checkout", "-q", "-b", &branch]);
    let app_commit = commit_empty(&repository.clone, "The child app work");
    let parts = vec![repo_commit("our-apps", app_commit.clone())];
    assert!(validate_repository_commits(&workspace, &parts).is_ok());
    let unknown = vec![repo_commit("unknown-apps", app_commit.clone())];
    assert!(validate_repository_commits(&workspace, &unknown).is_err());
    let missing = vec![repo_commit("our-apps", "f".repeat(40))];
    assert!(validate_repository_commits(&workspace, &missing).is_err());
    run_git(
        &repository.clone,
        &["checkout", "-q", "-b", "foreign-work", "main"],
    );
    let foreign = vec![repo_commit(
        "our-apps",
        commit_empty(&repository.clone, "Foreign app work"),
    )];
    assert!(validate_repository_commits(&workspace, &foreign).is_err());

    let parent = format!("refs/heads/{branch}");
    run_git(&repository.clone, &["update-ref", &parent, "main"]);
    let seed_commit = git_head(worktree(&runtime));
    let mut report = test_child_report(seed_commit.clone(), 8);
    report.repositories = parts;
    report.summary = "Updated apps.".to_owned();
    assert!(
        !report_is_integrated(&workspace, &report, &parent).unwrap(),
        "SeedDesk alone does not integrate an app report"
    );
    run_git(&repository.clone, &["update-ref", &parent, &app_commit]);
    let context = commit_empty(&workspace.canonical_root, "Child SeedDesk context");
    let mut missing_context = report.clone();
    missing_context.commit = Some(context);
    assert!(
        !report_is_integrated(&workspace, &missing_context, &parent).unwrap(),
        "app commits do not replace a missing SeedDesk context"
    );
    assert!(report_is_integrated(&workspace, &report, &parent).unwrap());
    let store = store(&runtime);
    make_coordinator(&runtime, &[model()]);
    attach_child(
        &store,
        OTHER,
        &runtime.own_identity(),
        ChildGateMode::NoGates,
        true,
    );
    store.write_child_report(OTHER, &report).unwrap();
    runtime.follow_children().unwrap();
    assert_eq!(child_setting(&store, OTHER).integrated, Some(seed_commit));
    let reopened = ChatStore::open(&workspace.canonical_root).unwrap();
    assert_eq!(reopened.read_child_report(OTHER).unwrap(), Some(report));
    runtime.host.session.ownership.store = reopened;
    runtime.follow_children().unwrap();
    let text = serde_json::to_string(&queued(&runtime)).unwrap();
    assert_eq!(
        text.matches("Asset repository our-apps").count(),
        1,
        "reopened report is delivered once"
    );
    assert!(
        text.contains("Asset repository our-apps") && text.contains(&app_commit),
        "{text}"
    );
}

#[test]
fn a_fleet_keeps_order_shared_openings_options_and_replays_without_resetting_children() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, parent, store) = coordinator_fixture();
    let start = git_head(worktree(&runtime));
    let request = CoordinatorToolCall::SpawnChildren {
        shared: "Read the grammar first.".to_owned(),
        children: vec![
            json!({"title": "Parser", "opening": "Build the parser.", "model": model().context_key(), "gate_mode": "child_decides", "keep_after_integration": true}),
            json!({"title": "Grammar review", "opening": "Review the grammar.", "model": model().context_key(), "start_commit": start, "coordinator_models": [model().context_key()]}),
        ],
        request_id: "fleet-one".to_owned(),
    };
    let created = runtime.answer_coordinator_tool(&request).unwrap();
    assert_eq!(created.outcome, VmPortalOutcome::Ok);
    let children = created.data["chats"].as_array().unwrap();
    assert_eq!(children.len(), 2);
    for (index, (title, task)) in [
        ("Parser", "Build the parser."),
        ("Grammar review", "Review the grammar."),
    ]
    .iter()
    .enumerate()
    {
        let child = children[index].as_str().unwrap();
        assert_eq!(child, spawn_child_identity(&parent, "fleet-one", index));
        assert_eq!(store.read_chat_name(child).as_deref(), Some(*title));
        let opening = store.read_chat_prepared(child).join("\n");
        assert!(
            opening.contains(&format!("Read the grammar first.\n\n{task}")),
            "{opening}"
        );
        assert!(opening.starts_with(&format!("[The coordinator chat {parent}")));
        let header = chat_header(&store, child);
        assert_eq!(header.base_oid, start);
        assert_eq!(header.base_branch, runtime.host.session.workspace.branch);
    }
    let first = children[0].as_str().unwrap();
    let second = children[1].as_str().unwrap();
    let mut expected = ChildSetting::new(&parent, ChildGateMode::ChildDecides, true);
    assert_eq!(
        store.read_child_setting(first).unwrap(),
        Some(expected.clone())
    );
    assert_eq!(
        coordinator_setting(&store, second).allowed,
        BTreeSet::from([key(model())])
    );
    store.take_over_child(first, 17).unwrap();
    expected.taken_over = Some(17);
    store
        .write_chat_name(second, "Grammar, as I named it")
        .unwrap();
    commit(&runtime, "The coordinator moved on.");
    let replayed = runtime.answer_coordinator_tool(&request).unwrap();
    assert_eq!(created.data, replayed.data);
    assert_eq!(store.coordinator_children(&parent).unwrap().len(), 2);
    assert_eq!(store.read_child_setting(first).unwrap(), Some(expected));
    assert_eq!(
        store.read_chat_name(second).as_deref(),
        Some("Grammar, as I named it"),
        "a replay keeps the name the person gave the child"
    );
}

#[test]
fn a_fleet_reports_later_refusals_and_keeps_earlier_children() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    make_coordinator(&runtime, &[model()]);
    let request = CoordinatorToolCall::SpawnChildren {
        shared: "Work independently.".to_owned(),
        children: vec![
            json!({"title": "Parser", "opening": "Build the parser.", "model": model().context_key()}),
            json!({"title": "Review", "opening": "Review it.", "model": elsewhere().context_key()}),
            json!({"title": "Broken", "opening": "Broken options.", "model": model().context_key(), "start_commit": "HEAD"}),
            json!({"opening": "Untitled.", "model": model().context_key()}),
            json!({"title": "Docs", "opening": "Write docs.", "model": model().context_key()}),
        ],
        request_id: "partially-created-fleet".to_owned(),
    };
    let reply = runtime.answer_coordinator_tool(&request).unwrap();
    assert_eq!(reply.outcome, VmPortalOutcome::Refused);
    assert_eq!(reply.data["chats"].as_array().unwrap().len(), 2);
    assert_eq!(reply.data["refused"][0]["index"], 1);
    assert!(reply.data["refused"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("did not allow"));
    assert_eq!(reply.data["refused"][1]["index"], 2);
    assert_eq!(reply.data["refused"][2]["index"], 3);
    assert!(reply.data["refused"][2]["reason"]
        .as_str()
        .unwrap()
        .contains("give the child a title"));
    assert_eq!(
        store(&runtime)
            .coordinator_children(&runtime.own_identity())
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        runtime.answer_coordinator_tool(&request).unwrap().data,
        reply.data
    );
}

#[test]
fn a_single_spawn_replays_but_separate_identical_requests_start_competing_children() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    make_coordinator(&runtime, &[model()]);
    let mut call = crate::coordinator_tools::parse_tool_call(
        SPAWN_CHILD_TOOL,
        &json!({"title": "Competing attempt", "opening": "Competing attempt.", "model": model().context_key()}),
    )
    .unwrap()
    .unwrap();
    call.set_spawn_request("one-call".to_owned());
    let first = runtime.answer_coordinator_tool(&call).unwrap().data;
    assert_eq!(runtime.answer_coordinator_tool(&call).unwrap().data, first);
    call.set_spawn_request("another-call".to_owned());
    let second = runtime.answer_coordinator_tool(&call).unwrap().data;
    assert_ne!(first["chat"], second["chat"]);
    assert_eq!(
        store(&runtime)
            .coordinator_children(&runtime.own_identity())
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn new_children_copy_limits_only_when_inheritance_is_on() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, parent, store) = coordinator_fixture();
    for enabled in [false, true] {
        store
            .change_coordinator_setting(
                &parent,
                &crate::CoordinatorChange::InheritSubagentLimits { enabled },
            )
            .unwrap();
        for limit in [Some(128), None] {
            store
                .write_subagent_limit(&parent, &crate::SubagentLimitSetting { limit })
                .unwrap();
            for coordinator in [false, true] {
                let reply =
                    spawn(&mut runtime, model(), coordinator.then_some(&[model()][..])).unwrap();
                let child = reply.data["chat"].as_str().unwrap();
                assert_eq!(
                    store.read_subagent_limit(child).unwrap().limit,
                    if enabled { limit } else { None }
                );
                let policy = store.read_coordinator_setting(child).unwrap();
                assert_eq!(
                    policy.map(|setting| setting.inherit_subagent_limits),
                    coordinator.then_some(enabled)
                );
            }
        }
    }
}

#[test]
fn a_fleet_copies_limits_before_start_and_replays_preserve_child_settings() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, parent, store) = coordinator_fixture();
    store
        .change_coordinator_setting(
            &parent,
            &crate::CoordinatorChange::InheritSubagentLimits { enabled: true },
        )
        .unwrap();
    store
        .write_subagent_limit(&parent, &crate::SubagentLimitSetting { limit: Some(128) })
        .unwrap();
    let request = CoordinatorToolCall::SpawnChildren {
        request_id: "inherit-fleet".into(),
        shared: "Work independently.".into(),
        children: vec![
            json!({"title": "Leaf", "opening": "Build it.", "model": model().context_key()}),
            json!({"title": "Coordinator", "opening": "Coordinate it.", "model": model().context_key(), "coordinator_models": [model().context_key()]}),
        ],
    };
    let created = runtime.answer_coordinator_tool(&request).unwrap();
    let children = created.data["chats"].as_array().unwrap();
    for child in children {
        let child = child.as_str().unwrap();
        assert!(child_setting(&store, child).start_automatically);
        assert_eq!(store.read_subagent_limit(child).unwrap().limit, Some(128));
        store
            .write_subagent_limit(child, &crate::SubagentLimitSetting { limit: Some(3) })
            .unwrap();
    }
    let coordinator = children[1].as_str().unwrap();
    store
        .change_coordinator_setting(
            coordinator,
            &crate::CoordinatorChange::InheritSubagentLimits { enabled: false },
        )
        .unwrap();
    store
        .write_subagent_limit(&parent, &crate::SubagentLimitSetting { limit: Some(64) })
        .unwrap();
    assert_eq!(
        runtime.answer_coordinator_tool(&request).unwrap().data,
        created.data
    );
    for child in children {
        assert_eq!(
            store
                .read_subagent_limit(child.as_str().unwrap())
                .unwrap()
                .limit,
            Some(3)
        );
    }
    assert!(!coordinator_setting(&store, coordinator).inherit_subagent_limits);
}

#[test]
fn fleet_messages_queue_all_children_and_subsets_and_refuse_only_invalid_targets() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime, identity, store) = coordinator_fixture();
    let children = runtime.answer_coordinator_tool(&CoordinatorToolCall::SpawnChildren {
        shared: "Shared task.".to_owned(),
        children: (0..12).map(|index| json!({"title": format!("Piece {index}"), "opening": format!("Piece {index}."), "model": model().context_key()})).collect(),
        request_id: "message-fleet".to_owned(),
    }).unwrap().data["chats"].as_array().unwrap().iter().map(|chat| chat.as_str().unwrap().to_owned()).collect::<Vec<_>>();
    store.take_over_child(&children[0], 1).unwrap();
    let all = message_children(&mut runtime, "Merge the newer parent branch.", None).unwrap();
    assert_eq!(all.outcome, VmPortalOutcome::Ok);
    assert_eq!(all.data["reached"].as_array().unwrap().len(), 12);
    let outgoing = store
        .read_question_routing(&identity)
        .unwrap()
        .unwrap()
        .outgoing;
    assert_eq!(outgoing.len(), 12);
    assert!(children.iter().all(|child| {
        outgoing.iter().any(|message| {
            &message.chat == child && message.text == "Merge the newer parent branch."
        })
    }));
    let subset = message_children(
        &mut runtime,
        "Use the revised grammar.",
        Some(vec![
            children[0].clone(),
            OTHER.to_owned(),
            children[2].clone(),
            children[0].clone(),
        ]),
    )
    .unwrap();
    assert_eq!(subset.data["reached"].as_array().unwrap().len(), 2);
    assert_eq!(subset.data["refused"][0]["chat"], OTHER);
    assert_eq!(
        store
            .read_question_routing(&identity)
            .unwrap()
            .unwrap()
            .outgoing
            .len(),
        14
    );
    assert_eq!(child_setting(&store, &children[0]).taken_over, Some(1));
    store.write_chat_archived(&children[1], true).unwrap();
    let refused =
        message_children(&mut runtime, "Follow up.", Some(vec![children[1].clone()])).unwrap();
    assert!(refused.data["refused"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("archived"));
}

fn observe_fleet(runtime: &mut ChatHostRuntime) -> Result<VmPortalReply> {
    observe_fleet_with(runtime, json!({}))
}

fn observe_fleet_with(runtime: &mut ChatHostRuntime, arguments: Value) -> Result<VmPortalReply> {
    let _clock = install_call_clock(
        runtime
            .host
            .session
            .workspace
            .canonical_root
            .parent()
            .unwrap(),
    );
    if runtime.host.session.runner.is_none() {
        install_inert_runner(runtime);
    }
    runtime.core.status = ChatStatus::Waiting;
    let (mut request, _answer) = fleet_request();
    request.call = crate::question_routing::parse_tool_call("fleet_status", &arguments)?;
    let (inputs, publisher, _pending) = runtime.prepare_fleet_observation(request)?;
    inputs.collect(&publisher)
}

fn fleet_request() -> (
    crate::question_routing::QuestionToolRequest,
    crate::events::mpsc::Receiver<VmPortalReply>,
) {
    let (reply, answer) = crate::events::mpsc::sync_channel(1);
    (
        crate::question_routing::QuestionToolRequest {
            call: crate::question_routing::QuestionToolCall::Coordinator {
                call: CoordinatorToolCall::FleetStatus(Default::default()),
            },
            reply,
            deadline: crate::question_routing::CALL_ANSWER
                .deadline(crate::question_routing::CALL_TIMEOUT),
            cancellation: std::sync::Arc::new(seeddesk_wait::Flag::new().unwrap()),
        },
        answer,
    )
}

#[test]
fn fleet_observation_services_snapshot_and_stop_before_held_completion() {
    seeddesk_test_seal::seal_test!();
    let (temporary, mut runtime) = waiting_fleet_coordinator();
    let _clock = install_call_clock(temporary.path());
    let (request, answer) = fleet_request();
    let completion = runtime.test_begin_fleet(request).unwrap();
    let identities = (1..=16)
        .rev()
        .map(|n| format!("{n:032x}"))
        .collect::<Vec<_>>();
    completion.publish(completion.unknown_rows(&identities), 16, false);
    let (send, receive) = crate::events::mpsc::channel();
    let previous = std::mem::replace(&mut runtime.ipc.requests, receive);
    let (snapshot_reply, snapshot_answer) = crate::events::mpsc::sync_channel(1);
    let mut snapshot_cmd = snapshot_command();
    if let crate::ChatHostWireCommand::Snapshot {
        after_transcript_ordinal,
        ..
    } = &mut snapshot_cmd
    {
        *after_transcript_ordinal = Some(usize::MAX);
    }
    send.send(crate::ChatHostIpcRequest {
        queued_at: seeddesk_core::clock::measurement(),
        request: wire_request_for(
            &runtime,
            "66666666-7777-4888-8999-aaaaaaaaaaaa",
            snapshot_cmd,
        ),
        reply: snapshot_reply,
    })
    .unwrap();
    runtime.tick();
    assert!(snapshot_answer.try_recv().unwrap().ok);
    assert_empty(&answer);
    let (stop_reply, stop_answer) = crate::events::mpsc::sync_channel(1);
    send.send(crate::ChatHostIpcRequest {
        queued_at: seeddesk_core::clock::measurement(),
        request: wire_request_for(
            &runtime,
            "66666666-7777-4888-8999-aaaaaaaaaaab",
            crate::ChatHostWireCommand::Stop,
        ),
        reply: stop_reply,
    })
    .unwrap();
    runtime.tick();
    assert!(stop_answer.try_recv().unwrap().ok);
    runtime.poll_fleet_observation();
    assert!(completion.cancelled());
    completion.publish(completion.unknown_rows(&identities), 16, true);
    completion.finish();
    runtime.poll_fleet_observation();
    assert_disconnected(&answer);
    assert!(runtime.fleet_observation.is_none());
    runtime.ipc.requests = previous;
}

#[test]
fn fleet_completion_racing_an_interim_read_keeps_the_final_publication_for_its_next_wake() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = waiting_fleet_coordinator();
    let (request, answer) = fleet_request();
    let completion = runtime.test_begin_fleet(request).unwrap();
    completion.publish(Vec::new(), 0, false);
    runtime.test_after_fleet_update_read(move || {
        completion.publish(Vec::new(), 0, true);
        completion.finish();
    });
    runtime.poll_fleet_observation();
    assert_empty(&answer);
    runtime.poll_fleet_observation();
    let reply = answer.try_recv().unwrap();
    assert_eq!(reply.outcome, VmPortalOutcome::Ok);
    assert_eq!(reply.data["partial"], false);
    assert!(runtime.fleet_observation.is_none());
}

#[test]
fn fleet_observation_deadline_returns_sorted_partial_rows_and_keeps_one_collector() {
    seeddesk_test_seal::seal_test!();
    let (temporary, mut runtime) = waiting_fleet_coordinator();
    let clock = install_call_clock(temporary.path());
    let (request, answer) = fleet_request();
    let completion = runtime.test_begin_fleet(request).unwrap();
    assert!(runtime.fleet_deadline().is_some());
    assert!(runtime.fleet_cancellation().is_some());
    let identities = (1..=MAX_FLEET_ROWS + 3)
        .rev()
        .map(|n| format!("{n:032x}"))
        .collect::<Vec<_>>();
    let mut rows = completion.unknown_rows(&identities);
    rows[0]["state"] = serde_json::json!("running");
    rows[0]["gate"]["accepted_commit"] = serde_json::json!("a".repeat(40));
    rows[0]["gate"]["accepted_commit_source"] = serde_json::json!("live_host");
    completion.publish(rows.clone(), identities.len(), false);
    runtime.poll_fleet_observation();
    assert!(answer.try_recv().is_err());
    let (duplicate, _) = fleet_request();
    refused(
        runtime
            .test_begin_fleet(duplicate)
            .map(|_| VmPortalReply::new(VmPortalOutcome::Ok, "unexpected", serde_json::json!({}))),
        "still ending",
    );
    clock.advance(crate::question_routing::CALL_TIMEOUT);
    assert_eq!(
        seeddesk_wait::Bound::remaining(&super::super::readiness::Deadline::for_runtime(&runtime)),
        None
    );
    runtime.poll_fleet_observation();
    let reply = answer.try_recv().unwrap();
    assert_eq!(reply.outcome, VmPortalOutcome::Ok);
    assert_eq!(reply.data["children"], serde_json::json!(rows));
    assert_eq!(reply.data["partial"], true);
    assert_eq!(reply.data["total_children"], identities.len());
    assert_eq!(reply.data["next_offset"], MAX_FLEET_ROWS);
    assert!(reply.data["truncation_note"]
        .as_str()
        .unwrap()
        .contains("3 rows omitted"));
    assert_eq!(reply.data["children"][1]["state"], "unknown");
    assert!(reply.data["children"][1]["gate"]["accepted_commit"].is_null());
    assert!(completion.cancelled());
    assert!(runtime.fleet_deadline().is_none());
    assert!(runtime.fleet_cancellation().is_none());
    assert!(runtime.fleet_observation.is_some());
    completion.finish();
    runtime.poll_fleet_observation();
    assert!(runtime.fleet_observation.is_none());
}

#[test]
fn fleet_observation_fences_epoch_and_authority_and_missing_completion() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tempfile::tempdir().unwrap();
    let _clock = install_call_clock(clock_directory.path());
    for case in ["epoch", "authority", "missing", "start-failure"] {
        let (_temporary, mut runtime) = waiting_fleet_coordinator();
        let (request, answer) = fleet_request();
        if case == "start-failure" {
            assert!(runtime
                .test_fail_fleet_start(request)
                .unwrap_err()
                .to_string()
                .contains("injected"));
            assert!(runtime.fleet_observation.is_none());
            assert_disconnected(&answer);
            continue;
        }
        let completion = runtime.test_begin_fleet(request).unwrap();
        if case == "epoch" {
            runtime.host.session.runner.as_mut().unwrap().turn_epoch += 1;
        }
        if case == "authority" {
            make_coordinator(&runtime, &[]);
            write_coordinator_enabled(&store(&runtime), &runtime.own_identity(), false);
        }
        if case != "missing" {
            completion.publish(Vec::new(), 0, true);
        }
        completion.finish();
        runtime.poll_fleet_observation();
        assert!(completion.cancelled());
        assert!(runtime.fleet_observation.is_none());
        if case == "epoch" {
            assert_disconnected(&answer);
        } else {
            assert_eq!(answer.try_recv().unwrap().outcome, VmPortalOutcome::Refused);
        }
    }
}

#[test]
fn fleet_observation_ignores_foreign_live_identity() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, runtime) = fixture();
    let store = store(&runtime);
    let mut snapshot = runtime.snapshot(Some(usize::MAX));
    snapshot.identity = OTHER.into();
    snapshot.build_ready = true;
    snapshot.workspace_head_oid = "a".repeat(40);
    snapshot.status = "streaming".into();
    let row = super::status::fleet_row_observed(
        &store,
        worktree(&runtime),
        None,
        &runtime.own_identity(),
        Some(snapshot),
    );
    assert!(row["gate"]["accepted_commit"].is_null());
    assert_ne!(row["state"], "running");
}

#[test]
fn fleet_observation_receiver_drop_cancels_owned_work_without_joining() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = waiting_fleet_coordinator();
    let tools = crate::question_routing::QuestionTools::default();
    let answer = tools
        .submit(crate::question_routing::QuestionToolCall::Coordinator {
            call: CoordinatorToolCall::FleetStatus(Default::default()),
        })
        .unwrap();
    let completion = runtime.test_begin_fleet(tools.take().unwrap()).unwrap();
    drop(answer);
    runtime.poll_fleet_observation();
    assert!(completion.cancelled());
    assert!(runtime.fleet_observation.is_some());
    completion.finish();
    runtime.poll_fleet_observation();
    assert!(runtime.fleet_observation.is_none());
}

#[test]
fn fleet_observation_helpers_refuse_expired_or_cancelled_work_before_start() {
    seeddesk_test_seal::seal_test!();
    let (temporary, runtime) = fixture();
    let clock = install_call_clock(temporary.path());
    let watchdog = crate::question_routing::CALL_ANSWER;
    for expired in [false, true] {
        let flag = std::sync::Arc::new(seeddesk_wait::Flag::new().unwrap());
        let deadline = watchdog.deadline(crate::question_routing::CALL_TIMEOUT);
        if expired {
            clock.advance(crate::question_routing::CALL_TIMEOUT);
        } else {
            flag.raise();
        }
        let error =
            crate::chat_host_snapshot_until(&store(&runtime), &runtime.owner, deadline, &flag)
                .unwrap_err();
        assert!(error.to_string().contains("ended"));
        let mut command = std::process::Command::new("a-helper-that-does-not-exist");
        let error = crate::command_stdout_until(&mut command, "observe", watchdog, deadline, flag)
            .unwrap_err();
        assert!(error.to_string().contains("ended before"));
    }
}

#[test]
fn the_question_tools_fleet_reply_precedes_the_portal_deadline_with_a_child_outstanding() {
    seeddesk_test_seal::seal_test!();
    fleet_reply_before_portal_deadline_with_controlled_models(false);
}

#[test]
fn the_question_tools_fleet_reply_keeps_completed_models_with_a_child_outstanding() {
    seeddesk_test_seal::seal_test!();
    fleet_reply_before_portal_deadline_with_controlled_models(true);
}

fn fleet_reply_before_portal_deadline_with_controlled_models(release_models: bool) {
    use std::io::BufRead;
    use std::os::fd::AsFd;
    let (temporary, mut runtime) = waiting_fleet_coordinator();
    let clock = install_call_clock(temporary.path());
    let watchdog = crate::question_routing::CALL_ANSWER;
    let completion = super::status::TestFleetModelCompletion::new();
    runtime.fleet_models_completion = Some(std::sync::Arc::clone(&completion));
    let chats = store(&runtime);
    let archived = "00000000000000000000000000000001";
    attach_child(
        &chats,
        archived,
        &runtime.own_identity(),
        ChildGateMode::Mandatory,
        false,
    );
    chats.write_chat_archived(archived, true).unwrap();
    attach_child(
        &chats,
        OTHER,
        &runtime.own_identity(),
        ChildGateMode::Mandatory,
        false,
    );
    let mut host = runtime.owner.clone();
    host.identity = OTHER.into();
    host.host_pid = std::process::id();
    host.ipc_socket_name = "i-944-fleet.sock".into();
    chats.write_owner_host(OTHER, &host, true).unwrap();
    let listener =
        std::os::unix::net::UnixListener::bind(chats.directory.join(&host.ipc_socket_name))
            .unwrap();
    let tools = runtime
        .host
        .session
        .build_broker
        .vm_gateway()
        .question_tools
        .clone()
        .unwrap();
    let portal_deadline = watchdog.deadline(crate::host_pressure::dilated(
        crate::question_routing::CALL_TIMEOUT,
    ));
    let answer = tools
        .submit(crate::question_routing::QuestionToolCall::Coordinator {
            call: CoordinatorToolCall::FleetStatus(Default::default()),
        })
        .unwrap();
    runtime.poll_question_tools();
    assert!(runtime.fleet_observation.is_some());
    let guard = test_deadline(std::time::Duration::from_secs(30));
    #[track_caller]
    fn wait_readable(fd: std::os::fd::BorrowedFd<'_>, guard: std::time::Instant) {
        assert_eq!(
            seeddesk_wait::first_ready(&[(fd, seeddesk_wait::Interest::Readable)], &|| {
                seeddesk_test_seal::hang_guard::remaining(guard)
            })
            .unwrap(),
            Some(0)
        );
    }
    wait_readable(completion.started().as_fd(), guard);
    let (expected_models, held) = if release_models {
        completion.release();
        wait_readable(completion.published().as_fd(), guard);
        wait_readable(listener.as_fd(), guard);
        let held = seeddesk_core::socket_end::EndOnDrop::new(listener.accept().unwrap().0);
        let mut request = String::new();
        std::io::BufReader::new(&*held)
            .read_line(&mut request)
            .unwrap();
        assert!(request.contains("snapshot"));
        (
            json!([{
                "model": model().context_key(),
                "provider": model().backend_diagnostic_name(),
                "weekly_remaining_percent": null,
            }]),
            Some(held),
        )
    } else {
        (serde_json::Value::Null, None)
    };
    runtime.poll_question_tools();
    assert_eq!(
        runtime.test_fleet_progress().unwrap().data["allowed_models"],
        expected_models
    );
    assert_empty(&answer);
    clock.advance(watchdog.remaining(portal_deadline).saturating_sub(
        crate::host_pressure::dilated(super::status::FLEET_REPLY_RESERVE),
    ));
    runtime.poll_question_tools();
    let reply = answer
        .try_recv()
        .expect("partial facts arrive before the portal wait expires");
    assert!(!watchdog.expired(portal_deadline));
    assert_eq!(reply.data["partial"], true);
    assert_eq!(reply.data["total_children"], 2);
    assert_eq!(reply.data["archived_count"], 1);
    assert_eq!(reply.data["children"].as_array().unwrap().len(), 1);
    assert_eq!(reply.data["children"][0]["identity"], OTHER);
    assert_eq!(reply.data["children"][0]["state"], "unknown");
    assert!(reply.data["children"][0]["gate"]["accepted_commit"].is_null());
    assert_eq!(reply.data["allowed_models"], expected_models);
    drop(held);
    drop(answer);
    runtime.test_finish_fleet_worker();
}

#[test]
fn fleet_snapshot_reads_a_complete_payload_larger_than_the_old_frame_bound() {
    use std::io::{BufRead, Write};
    seeddesk_test_seal::seal_test!();
    let (temporary, runtime) = fixture();
    let _clock = install_call_clock(temporary.path());
    let watchdog = crate::question_routing::CALL_ANSWER;
    let chats = store(&runtime);
    let mut host = runtime.owner.clone();
    host.host_pid = std::process::id();
    host.ipc_socket_name = "i-943-large-fleet.sock".into();
    let listener =
        std::os::unix::net::UnixListener::bind(chats.directory.join(&host.ipc_socket_name))
            .unwrap();
    let mut snapshot = runtime.snapshot(Some(usize::MAX));
    snapshot.retained_messages.push(crate::ChatHostMessageWire {
        speaker: "system".into(),
        text: "源".repeat(30_000),
        item_id: None,
        model: None,
        at_unix_ms: None,
    });
    let expected = snapshot.clone();
    let thread = std::thread::spawn(move || {
        let mut stream = seeddesk_core::socket_end::EndOnDrop::new(listener.accept().unwrap().0);
        let mut line = String::new();
        std::io::BufReader::new(&*stream)
            .read_line(&mut line)
            .unwrap();
        let request: crate::ChatHostWireRequest = serde_json::from_str(&line).unwrap();
        let reply = crate::ChatHostWireResponse {
            version: crate::CHAT_HOST_PROTOCOL_VERSION,
            guardian_epoch: request.guardian_epoch,
            request_id: Some(request.request_id),
            revision: 1,
            ok: true,
            error: None,
            retryable: false,
            payload: Some(crate::ChatHostWirePayload::Snapshot { snapshot }),
        };
        let mut bytes = serde_json::to_vec(&reply).unwrap();
        assert!(bytes.len() > 64 * 1024);
        bytes.push(b'\n');
        stream.write_all(&bytes).unwrap();
    });
    let flag = seeddesk_wait::Flag::new().unwrap();
    let reply = crate::chat_host_snapshot_until(
        &chats,
        &host,
        watchdog.deadline(crate::question_routing::CALL_TIMEOUT),
        &flag,
    )
    .unwrap();
    let Some(crate::ChatHostWirePayload::Snapshot { snapshot }) = reply.payload else {
        panic!()
    };
    assert_eq!(snapshot.retained_messages, expected.retained_messages);
    thread.join().unwrap();
}

#[test]
fn a_review_without_any_worktree_is_reported_in_every_gate_mode_and_never_integrated() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let store = store(&runtime);
    let (original, workspace) = switch_to_worktreeless_child(&mut runtime, 944, OTHER);
    let revision = workspace.base_oid.clone();
    for gate_mode in ChildGateMode::ALL {
        attach_child(&store, OTHER, &original.identity, gate_mode, true);
        for reviewed_revision in [None, Some(revision.clone())] {
            let args = json!({"mode": "findings_only", "summary": "Reviewed source ownership.",
                "verified": "Static review of allocation and cleanup.", "open_risks": "Runtime untested."});
            let mut call = crate::coordinator_tools::parse_tool_call(
                crate::coordinator_tools::REPORT_TOOL,
                &args,
            )
            .unwrap()
            .unwrap();
            if let CoordinatorToolCall::Report {
                reviewed_revision: value,
                ..
            } = &mut call
            {
                *value = reviewed_revision.clone();
            }
            let reply = runtime.answer_coordinator_tool(&call).unwrap();
            assert_eq!(reply.data["merge_offered"], false);
            assert_eq!(reply.data["accepted"], false);
            assert!(reply.data["commit"].is_null());
            let report = store.read_child_report(OTHER).unwrap().unwrap();
            assert_eq!(report.reviewed_revision, reviewed_revision);
            assert!(!report_is_integrated(
                &original,
                &report,
                &format!("refs/heads/{}", original.branch)
            )
            .unwrap());
            assert!(!store.mark_child_report_integrated(OTHER, &report).unwrap());
            let reopened = independently_reopened_chat_store(&store);
            assert_eq!(
                reopened.read_child_report(OTHER).unwrap(),
                Some(report.clone())
            );
            let text = crate::children_wait::report_text(OTHER, &report, false);
            assert!(text.contains("Nothing is offered for merging"));
            assert!(!text.contains("git merge"));
            let row =
                status::fleet_row_observed(&store, &workspace.canonical_root, None, OTHER, None);
            assert_eq!(row["latest_report"]["status"], "review_completed");
            assert_eq!(row["latest_report"]["integrated"], false);
            assert_eq!(
                super::plan::store_child_view(&store, OTHER)
                    .unwrap()
                    .standing,
                crate::plan::ChildStanding::Reviewed
            );
            let counts = crate::children_wait::Counts::read(&store, &original.identity).unwrap();
            assert_eq!((counts.reported, counts.reviewed, counts.merged), (1, 1, 0));
            let facts = StoredChatFacts::read(&store, OTHER);
            assert!(facts.reviewed && facts.reported.is_none() && !facts.integrated);
            assert_eq!(
                standing(&facts, &unwatched(), crate::landing_wait::Until::Landed),
                Standing::Reviewed
            );
        }
    }
    assert!(!workspace.has_worktree());
    assert!(existing_commit(
        &workspace.canonical_root,
        &format!("refs/heads/{}", workspace.branch)
    )
    .unwrap()
    .is_none());
}

#[test]
fn a_worktreeless_coordinator_spawns_lands_itself_children_and_reads_them_landed() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let store = store(&runtime);
    let (_original, workspace) = switch_to_worktreeless_child(&mut runtime, 945, OTHER);
    assert!(!workspace.has_worktree());
    let identity = runtime.own_identity();
    make_coordinator(&runtime, &[model()]);
    store.write_chat_auto_merge(&identity, true).unwrap();

    // Self-landing children branch from canonical and succeed without a coordinator worktree.
    let (_, canonical, canonical_branch) =
        crate::ChatWorkspace::canonical_base(&workspace.canonical_root).unwrap();
    let spawn_self_landing = |request_id: &str, title: &str| CoordinatorToolCall::SpawnChild {
        request_id: request_id.to_owned(),
        title: title.to_owned(),
        opening: "Deliver the change.".to_owned(),
        model: model().context_key().to_owned(),
        start_commit: None,
        gate_mode: ChildGateMode::Mandatory,
        coordinator_models: None,
        keep_after_integration: false,
        lands_itself: true,
        path_access: Vec::new(),
    };
    let seeddesk_child = runtime
        .answer_coordinator_tool(&spawn_self_landing("self-land-seeddesk", "SeedDesk fix"))
        .unwrap()
        .data["chat"]
        .as_str()
        .unwrap()
        .to_owned();
    let app_child = runtime
        .answer_coordinator_tool(&spawn_self_landing("self-land-app", "Asset app fix"))
        .unwrap()
        .data["chat"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!runtime.host.session.workspace.has_worktree());
    for child in [&seeddesk_child, &app_child] {
        let header = chat_header(&store, child);
        assert_eq!(header.base_branch, canonical_branch);
        assert_eq!(header.base_oid, canonical);
        assert!(child_setting(&store, child).lands_itself);
    }

    // Bind both children to a wave plan via plan_update.
    let plan_reply = runtime
        .answer_coordinator_tool(&CoordinatorToolCall::PlanUpdate {
            arguments: json!({
                "title": "Pure coordinator wave",
                "sections": [{
                    "title": "Wave 1",
                    "kind": "wave",
                    "items": [
                        {"title": "SeedDesk fix", "child": seeddesk_child},
                        {"title": "Asset app fix", "child": app_child}
                    ]
                }]
            }),
        })
        .unwrap();
    assert_eq!(plan_reply.outcome, VmPortalOutcome::Ok);

    // SeedDesk final report + asset-repo-only final report (unsorted repositories).
    let seeddesk_commit = "a".repeat(40);
    let app_context = canonical.clone();
    let app_commit_a = "b".repeat(40);
    let app_commit_b = "c".repeat(40);
    let mut seeddesk_report = test_child_report(&seeddesk_commit, 100);
    seeddesk_report.accepted = true;
    store
        .write_child_report(&seeddesk_child, &seeddesk_report)
        .unwrap();
    let mut app_report = test_child_report(&app_context, 110);
    app_report.accepted = true;
    app_report.repositories = vec![
        repo_commit("z-apps", &app_commit_b),
        repo_commit("a-apps", &app_commit_a),
    ];
    store.write_child_report(&app_child, &app_report).unwrap();

    // Before landing sidecars exist, both stay Reported.
    assert_eq!(
        super::plan::store_child_view(&store, &seeddesk_child)
            .unwrap()
            .standing,
        crate::plan::ChildStanding::Reported
    );
    assert_eq!(
        super::plan::store_child_view(&store, &app_child)
            .unwrap()
            .standing,
        crate::plan::ChildStanding::Reported
    );

    // Write retained landed-submission sidecars as frontend workspace storage does.
    store
        .write_landed_submission(&ManagerLandingRecord {
            chat: seeddesk_child.clone(),
            submission: Some(crate::landing_wait::Submission {
                commit: seeddesk_commit.clone(),
                repositories: Vec::new(),
            }),
            landed_oid: Some("d".repeat(40)),
            landed_repositories: Vec::new(),
            pending: false,
            stopped: None,
            done: false,
        })
        .unwrap();
    let sorted_app_repos = vec![
        crate::landing_wait::LandedRepository {
            name: "a-apps".to_owned(),
            commit: app_commit_a,
        },
        crate::landing_wait::LandedRepository {
            name: "z-apps".to_owned(),
            commit: app_commit_b,
        },
    ];
    store
        .write_landed_submission(&ManagerLandingRecord {
            chat: app_child.clone(),
            submission: Some(crate::landing_wait::Submission {
                commit: app_context,
                repositories: sorted_app_repos.clone(),
            }),
            landed_oid: Some("e".repeat(40)),
            landed_repositories: sorted_app_repos,
            pending: false,
            stopped: None,
            done: false,
        })
        .unwrap();

    assert_eq!(
        super::plan::store_child_view(&store, &seeddesk_child)
            .unwrap()
            .standing,
        crate::plan::ChildStanding::Landed
    );
    assert_eq!(
        super::plan::store_child_view(&store, &app_child)
            .unwrap()
            .standing,
        crate::plan::ChildStanding::Landed
    );

    let full = runtime
        .answer_coordinator_tool(&CoordinatorToolCall::PlanRead {
            read: crate::plan::tools::PlanRead {
                view: crate::plan::tools::PlanView::Full,
                item: None,
                chat: None,
            },
        })
        .unwrap();
    assert_eq!(full.data["done"], 2);
    assert_eq!(full.data["total"], 2);
    assert!(
        full.summary.contains("(landed on canonical)"),
        "{}",
        full.summary
    );

    let remaining = runtime
        .answer_coordinator_tool(&CoordinatorToolCall::PlanRead {
            read: crate::plan::tools::PlanRead {
                view: crate::plan::tools::PlanView::Remaining,
                item: None,
                chat: None,
            },
        })
        .unwrap();
    assert!(
        remaining.summary.contains("Nothing is left"),
        "{}",
        remaining.summary
    );

    // An interim report from a self-landing child stays Reported even when that exact
    // interim commit is recorded as landed.
    let mut interim_report = test_child_report(&seeddesk_commit, 200);
    interim_report.interim = true;
    interim_report.accepted = true;
    store
        .write_child_report(&seeddesk_child, &interim_report)
        .unwrap();
    assert_eq!(
        super::plan::store_child_view(&store, &seeddesk_child)
            .unwrap()
            .standing,
        crate::plan::ChildStanding::Reported
    );
}

#[test]
fn a_worktreeless_coordinator_starts_children_where_its_own_worktree_would_open() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, mut runtime) = fixture();
    let store = store(&runtime);
    let (_original, workspace) = switch_to_worktreeless_child(&mut runtime, 946, OTHER);
    let identity = runtime.own_identity();
    make_coordinator(&runtime, &[model()]);
    let recorded = workspace.base_oid.clone();
    // Canonical moved on after this chat was created.
    run_git(
        &workspace.canonical_root,
        &["commit", "--allow-empty", "-m", "Landed since"],
    );
    let (_, newest, _) = crate::ChatWorkspace::canonical_base(&workspace.canonical_root).unwrap();
    assert_ne!(newest, recorded);

    let spawn_at = |runtime: &mut ChatHostRuntime, request: &str, start_commit: Option<String>| {
        runtime.answer_coordinator_tool(&CoordinatorToolCall::SpawnChild {
            request_id: request.to_owned(),
            title: "Parser".to_owned(),
            opening: "Build the parser.".to_owned(),
            model: model().context_key().to_owned(),
            start_commit,
            gate_mode: ChildGateMode::NoGates,
            coordinator_models: None,
            keep_after_integration: false,
            lands_itself: false,
            path_access: Vec::new(),
        })
    };
    refused(
        spawn_at(&mut runtime, "missing", Some("f".repeat(40))),
        "There is no commit",
    );
    assert!(store.coordinator_children(&identity).unwrap().is_empty());

    let by_default = spawn_at(&mut runtime, "default", None).unwrap();
    assert!(by_default.summary.contains("open_worktree"));
    let named = spawn_at(&mut runtime, "named", Some(recorded.clone())).unwrap();
    for (reply, start) in [(&by_default, &newest), (&named, &recorded)] {
        assert_eq!(reply.data["start_commit"], **start);
        let child = reply.data["chat"].as_str().unwrap();
        let header = chat_header(&store, child);
        assert_eq!(&header.base_oid, start);
        // The coordinator's branch marks a child, whose work comes back instead of landing.
        assert_eq!(header.base_branch, workspace.branch);
        assert_eq!(
            crate::parent_chat_of(&header.base_branch),
            Some(identity.as_str())
        );
        assert!(!child_setting(&store, child).lands_itself);

        // The child can work and be measured before its coordinator's branch exists.
        let opened =
            crate::ChatWorkspace::open_stored_directory(&store, &workspace.canonical_root, &header)
                .unwrap()
                .open_worktree_at(&header.base_oid, &header.base_branch, &header.base_oid)
                .unwrap();
        let head = git_head(&opened.path);
        assert_eq!(&head, start);
        let assessment = opened.inspect().unwrap();
        assert_eq!(&assessment.proposal_base_oid, start);
        assert!(assessment.changed_paths.is_empty());
    }
    let fleet = runtime
        .answer_coordinator_tool(&CoordinatorToolCall::SpawnChildren {
            shared: "Shared.".to_owned(),
            children: vec![
                json!({"title": "One", "opening": "Do one.", "model": model().context_key()}),
                json!({"title": "Two", "opening": "Do two.", "model": model().context_key(),
                    "start_commit": recorded}),
            ],
            request_id: "fleet".to_owned(),
        })
        .unwrap();
    assert_eq!(fleet.outcome, VmPortalOutcome::Ok, "{}", fleet.data);
    assert_eq!(fleet.data["children"][0]["start_commit"], newest);
    assert_eq!(fleet.data["children"][1]["start_commit"], recorded);
    assert!(!runtime.host.session.workspace.has_worktree());

    // A replay keeps the start it was given, though canonical moved again.
    run_git(
        &workspace.canonical_root,
        &["commit", "--allow-empty", "-m", "Landed later"],
    );
    let replayed = spawn_at(&mut runtime, "default", None).unwrap();
    assert_eq!(replayed.data["chat"], by_default.data["chat"]);
    assert_eq!(replayed.data["start_commit"], newest);

    // A child coordinator's own worktree would open at its recorded base, so its children start
    // there rather than on a canonical commit its parent may not hold.
    runtime.host.session.workspace.base_branch = format!("mutator/{LEAF}/chat-9");
    let below = spawn_at(&mut runtime, "below", None).unwrap();
    assert_eq!(below.data["start_commit"], recorded);
    assert_eq!(below.data["base_branch"], workspace.branch);
}
