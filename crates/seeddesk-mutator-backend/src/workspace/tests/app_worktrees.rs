//! Worktrees a workspace chat opens in asset repositories, against real clones
//! the guardian's keeper made in a sealed test's home.
//!
//! Every test here is sealed: the Asset Repositories configuration is read from the
//! sealed home alone, so the person's own repositories never reach a test.

use super::app_worktrees::*;
use super::lifecycle_tests::helpers::{
    agent_true_cmd, cmd_args, cmd_has_bind_source, make_fifo, remove_archived_directory,
    workspace_chat, write_file,
};
use super::*;
use crate::test_git::{
    commit_file_at, git_has_ref, git_head, git_in, git_symbolic_head, merge_side_branch,
};
use crate::tests_prelude::*;
use crate::{ChatStore, ChatWorktreeRecord};
use seeddesk_asset_repositories::{configuration, RepositoryTrust};

pub use super::app_worktrees::test_fixtures::{
    commit_as_agent, git_quietly, AssetRepositoryFixture,
};

#[track_caller]
fn add_hello_app(fixture: &AssetRepositoryFixture) -> AssetRepository {
    fixture.add(
        "our-apps",
        &[
            ("hello/seeddesk-app.toml", "id = \"hello\"\n"),
            ("hello/src/main.rs", "fn main() {}\n"),
        ],
    )
}

#[track_caller]
fn setup_mock_app_gate_repo(repository: &Path, makefile: &str, message: &str) -> String {
    write_file(repository.join("Makefile"), makefile);
    write_file(repository.join(".gitignore"), "/target/\n/.artifacts/\n");
    write_file(repository.join("fixture-app-catalog.json"), "{}\n");
    git_in(
        repository,
        &["add", "Makefile", ".gitignore", "fixture-app-catalog.json"],
    );
    git_in(repository, &["commit", "--quiet", "-m", message]);
    git_head(repository)
}

struct BrokerTestClient<'a>(&'a ChatBuildBroker);

impl<'a> BrokerTestClient<'a> {
    #[track_caller]
    fn connect(&self, request: &AuthenticatedBuildRequest) -> std::os::unix::net::UnixStream {
        use std::io::Write as _;
        let mut stream =
            std::os::unix::net::UnixStream::connect(&self.0.access().socket_path).unwrap();
        stream
            .write_all(&crate::build_broker_request_for(
                &self.0.access().credential,
                request,
            ))
            .unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        stream
    }

    #[track_caller]
    fn settled(&self) {
        crate::gate::await_gate_activity(
            test_deadline(TEST_LOADED_PROCESS_DEADLINE),
            || !self.0.build_in_progress(),
            || "the brokered operation did not retire".to_owned(),
        );
    }

    #[track_caller]
    fn run(&self, request: &AuthenticatedBuildRequest) -> std::result::Result<String, String> {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let answer =
            crate::relay_build_frames(&mut self.connect(request), &mut stdout, &mut stderr);
        self.settled();
        let said =
            String::from_utf8_lossy(&stdout).into_owned() + &String::from_utf8_lossy(&stderr);
        match answer {
            Ok(0) => Ok(said),
            Ok(status) => Err(format!("status {status}: {said}")),
            Err(error) => Err(format!("{error:#}")),
        }
    }

    #[track_caller]
    fn refused(&self, request: &AuthenticatedBuildRequest) -> String {
        let refused = crate::relay_build_frames(&mut self.connect(request), Vec::new(), Vec::new())
            .unwrap_err()
            .to_string();
        self.settled();
        refused
    }

    #[track_caller]
    fn focused(&self, line: &str) -> std::result::Result<String, String> {
        self.run(&AuthenticatedBuildRequest::focused(
            crate::FocusedCommand::parse(line).unwrap(),
        ))
    }

    #[track_caller]
    fn run_barrier(&self, requested: AuthenticatedBuildRequest) -> (Option<i32>, String) {
        let barrier = Arc::new(Barrier::new(2));
        let access = self.0.access().clone();
        let client_barrier = Arc::clone(&barrier);
        let client =
            std::thread::spawn(move || run_test_broker_request(access, client_barrier, &requested));
        barrier.wait();
        let (raw_status, stdout, stderr) = client.join().unwrap();
        self.settled();
        (
            std::process::ExitStatus::from_raw(raw_status).code(),
            String::from_utf8_lossy(&stdout).into_owned() + &String::from_utf8_lossy(&stderr),
        )
    }

    #[track_caller]
    fn focused_barrier(&self, line: &str) -> (Option<i32>, String) {
        self.run_barrier(AuthenticatedBuildRequest::focused(
            crate::FocusedCommand::parse(line).unwrap(),
        ))
    }
}

fn open(
    workspace: &mut ChatWorkspace,
    fixture: &AssetRepositoryFixture,
    repository: &AssetRepository,
) -> AppWorktree {
    let record = workspace.app_worktree_request(repository).unwrap();
    let opened = workspace
        .materialize_app_worktree(&fixture.locations, repository, &record)
        .unwrap();
    workspace.app_worktrees.push(opened.clone());
    opened
}

fn child_of(parent: &ChatWorkspace, chat_id: u64) -> ChatWorkspace {
    ChatWorkspace::create_workspace_with_identity(
        &parent.canonical_root,
        chat_id,
        &uuid::Uuid::new_v4().simple().to_string(),
        &parent.branch,
        &parent.base_oid,
        None,
    )
    .unwrap()
}

#[test]
fn a_child_app_worktree_starts_at_its_parents_tip_and_records_that_branch_as_its_base() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let clone_tip = git_head(&apps.clone);
    let (_temporary, repository) = test_repository();
    let mut parent = workspace_chat(&repository, 51);
    let parent_apps = open(&mut parent, &fixture, &apps);
    let parent_tip = commit_file_at(
        &parent_apps.path,
        "parent.txt",
        "parent\n",
        "Parent app work",
    );
    write_file(parent_apps.path.join("draft.txt"), "uncommitted\n");
    let mut child = child_of(&parent, 52);
    assert!(
        !child.has_worktree(),
        "app work does not require a SeedDesk worktree"
    );

    let record = child.app_worktree_request(&apps).unwrap();
    assert_eq!(record.start_oid, parent_tip);
    assert_eq!(record.base_oid, parent_tip);
    assert_eq!(record.base_branch, parent.branch);
    assert!(!record.opened);

    // Freeze the opening before materialization, as the host records it.
    commit_file_at(
        &parent_apps.path,
        "later.txt",
        "later\n",
        "More parent app work",
    );
    let opened = child
        .materialize_app_worktree(&fixture.locations, &apps, &record)
        .unwrap();
    child.app_worktrees.push(opened.clone());
    assert_eq!(git_head(&opened.path), parent_tip);
    assert!(opened.path.join("parent.txt").is_file());
    assert!(!opened.path.join("draft.txt").exists());
    assert!(!opened.path.join("later.txt").exists());
    assert_eq!(opened.base_branch, parent.branch);
    assert_eq!(opened.base_oid, parent_tip);
    assert_eq!(
        git_symbolic_head(&opened.path).as_deref(),
        Some(child.branch.as_str())
    );
    assert_eq!(git_head(&apps.clone), clone_tip);
    assert_eq!(
        opened.work().unwrap().commits,
        0,
        "the parent's work is the child's base"
    );

    commit_file_at(&opened.path, "child.txt", "child\n", "Child app work");
    let work = opened.work().unwrap();
    assert_eq!(work.commits, 1);
    assert_eq!(work.changed_paths, ["child.txt"]);
    let input = child.asset_repository_host_input().unwrap().unwrap();
    assert_eq!(input.repositories[0].checkout, opened.path);
    assert_eq!(
        input.repositories[0].base.as_deref(),
        Some(parent_tip.as_str())
    );
    let reply = crate::worktree_opening::app_opened_reply(
        &opened,
        &child.branch,
        child.parent_chat(),
        false,
        crate::worktree_opening::SandboxRefresh::None,
    );
    assert!(
        reply.summary.contains("its parent chat's commit"),
        "{}",
        reply.summary
    );
    assert!(reply.summary.contains(&format!("chat:{}", parent.identity)));
    assert!(!reply.summary.contains("Try this version"));
}

#[test]
fn a_child_app_worktree_without_a_parent_branch_starts_on_the_clone() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let empty = fixture.add("blank-apps", &[]);
    let (_temporary, repository) = test_repository();
    let parent = workspace_chat(&repository, 53);
    let mut child = child_of(&parent, 54);
    for repository in [&apps, &empty] {
        assert!(
            existing_commit(&repository.clone, &format!("refs/heads/{}", parent.branch))
                .unwrap()
                .is_none()
        );
        let record = child.app_worktree_request(repository).unwrap();
        assert_eq!(record.base_branch, "main");
        assert_eq!(record.start_oid, record.base_oid);
        let opened = open(&mut child, &fixture, repository);
        if repository == &empty {
            assert!(is_unborn_start(&record.start_oid));
            assert!(!git_has_ref(&opened.path, "HEAD"));
        } else {
            assert_eq!(record.start_oid, git_head(&repository.clone));
            assert_eq!(git_head(&opened.path), record.start_oid);
        }
        let reply = crate::worktree_opening::app_opened_reply(
            &opened,
            &child.branch,
            child.parent_chat(),
            false,
            crate::worktree_opening::SandboxRefresh::None,
        );
        assert!(reply.summary.contains(&format!("chat:{}", parent.identity)));
        assert!(!reply.summary.contains("Try this version"));
    }
}

#[test]
fn a_child_app_worktrees_base_merge_follows_its_parent_in_that_repository() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    git_in(&apps.clone, &["config", "user.name", "Agent"]);
    git_in(
        &apps.clone,
        &["config", "user.email", "agent@example.invalid"],
    );
    let (_temporary, repository) = test_repository();
    let mut parent = workspace_chat(&repository, 55);
    let parent_apps = open(&mut parent, &fixture, &apps);
    commit_file_at(
        &parent_apps.path,
        "parent.txt",
        "parent\n",
        "Parent app work",
    );
    let mut child = child_of(&parent, 56);
    let opened = open(&mut child, &fixture, &apps);
    commit_file_at(&opened.path, "child.txt", "child\n", "Child app work");
    let parent_tip = commit_file_at(
        &parent_apps.path,
        "parent.txt",
        "new parent\n",
        "New parent app work",
    );
    commit_file_at(
        &apps.clone,
        "clone.txt",
        "landed\n",
        "Other landed app work",
    );
    assert_ne!(git_head(&apps.clone), parent_tip);

    let incoming =
        resolve_chat_merge_source(MergeSource::Canonical, &apps.clone, &opened.base_branch)
            .unwrap();
    assert_eq!(incoming, parent_tip);
    assert!(
        resolve_chat_merge_source(MergeSource::Integration, &apps.clone, &opened.base_branch)
            .is_err()
    );
    let merge = merge_into_worktree_on_branch(
        &child.app_git_places(&opened).unwrap(),
        &incoming,
        "the parent's app work",
        &mut |_| {},
    )
    .unwrap();
    assert!(matches!(merge, IncomingMerge::Merged { .. }), "{merge:?}");
    assert_eq!(
        fs::read_to_string(opened.path.join("parent.txt")).unwrap(),
        "new parent\n"
    );
    assert!(!opened.path.join("clone.txt").exists());
    let work = opened.work().unwrap();
    assert_eq!(work.base_oid, Some(parent_tip.clone()));
    assert_eq!(work.changed_paths, ["child.txt"]);
    let input = child.asset_repository_host_input().unwrap().unwrap();
    assert_eq!(input.repositories[0].base, Some(parent_tip));
}

#[test]
fn a_chat_opens_its_worktree_on_its_own_branch_at_the_clone_tip_and_holds_the_clone() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add(
        "our-apps",
        &[
            ("AGENTS.md", "# Our apps\n"),
            ("hello/seeddesk-app.toml", "id = \"hello\"\n"),
        ],
    );
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 21);

    let instructions = fs::read_to_string(workspace.directory.join("AGENTS.md")).unwrap();
    assert!(
        instructions.contains("## Asset repositories"),
        "{instructions}"
    );
    assert!(
        instructions.contains(&format!(
            "`our-apps`: its clone is `{}`",
            apps.clone.display()
        )),
        "{instructions}"
    );
    assert!(
        instructions.contains(&apps.clone.join("AGENTS.md").display().to_string()),
        "{instructions}"
    );
    assert!(
        instructions.contains("`make check` gates the chat's commits in every worktree"),
        "{instructions}"
    );
    assert!(instructions.contains("the Merge Manager integrates, lands and pushes"));
    assert!(
        instructions.contains("Its section \"Moving an app out of SeedDesk\" is the whole"),
        "{instructions}"
    );

    let tip = git_head(&apps.clone);
    let record = workspace.app_worktree_request(&apps).unwrap();
    assert_eq!(
        record,
        ChatWorktreeRecord {
            repository: "our-apps".to_owned(),
            start_oid: tip.clone(),
            base_branch: "main".to_owned(),
            base_oid: tip.clone(),
            opened: false,
        }
    );
    let opened = workspace
        .materialize_app_worktree(&fixture.locations, &apps, &record)
        .unwrap();
    assert_eq!(opened.path, workspace.directory.join("our-apps"));
    assert_eq!(
        git_symbolic_head(&opened.path).as_deref(),
        Some(workspace.branch.as_str())
    );
    assert_eq!(git_head(&opened.path), tip);
    assert!(opened.path.join("hello/seeddesk-app.toml").is_file());
    assert_eq!(
        fixture.chat_holders(&apps),
        std::slice::from_ref(&workspace.identity)
    );
    assert_eq!(git_head(&apps.clone), tip);
    assert_eq!(git_symbolic_head(&apps.clone).as_deref(), Some("main"));
    assert_eq!(git_in(&apps.clone, &["status", "--porcelain"]), "");

    write_file(opened.path.join("draft.txt"), "uncommitted\n");
    let again = workspace
        .materialize_app_worktree(
            &fixture.locations,
            &apps,
            &ChatWorktreeRecord {
                opened: true,
                ..record
            },
        )
        .unwrap();
    assert_eq!(again, opened);
    assert!(opened.path.join("draft.txt").is_file());

    let head = commit_file_at(
        &opened.path,
        "hello/notes.md",
        "notes\n",
        "Work in our apps",
    );
    workspace.app_worktrees.push(opened.clone());
    let assessment = workspace.inspect().unwrap();
    let work = assessment.app_work.clone();
    assert_eq!(
        work,
        [AppWorktreeWork {
            manual_integration_reasons: Vec::new(),
            repository: "our-apps".to_owned(),
            commits: 1,
            uncommitted: true,
            head_oid: Some(head),
            base_oid: Some(tip.clone()),
            changed_paths: vec!["draft.txt".to_owned(), "hello/notes.md".to_owned()],
            path: opened.path.clone(),
            clone: apps.clone.clone(),
            base_branch: "main".to_owned(),
        }]
    );
    assert!(assessment.uncommitted() && assessment.has_app_commits());
    assert_eq!(
        assessment.eligibility,
        HotReloadEligibility::CommitRequired,
        "uncommitted work in an app worktree keeps the chat from its offers"
    );
    assert_eq!(
        committed_app_work(&work).as_deref(),
        Some("our-apps (1 commit)")
    );
}

#[test]
fn an_empty_asset_repository_gives_the_chat_a_branch_with_no_commit_yet() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let empty = fixture.add("blank-apps", &[]);
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 22);

    let record = workspace.app_worktree_request(&empty).unwrap();
    assert!(is_unborn_start(&record.start_oid), "{record:?}");
    assert_eq!(record.base_oid, record.start_oid);
    assert_eq!(record.base_branch, "main");
    let opened = open(&mut workspace, &fixture, &empty);
    assert_eq!(
        git_symbolic_head(&opened.path).as_deref(),
        Some(workspace.branch.as_str())
    );
    assert!(
        crate::existing_commit(&empty.clone, &format!("refs/heads/{}", workspace.branch))
            .unwrap()
            .is_none(),
        "the branch has no commit until the chat makes one"
    );
    assert_eq!(
        workspace.inspect().unwrap().app_work[0],
        AppWorktreeWork {
            manual_integration_reasons: Vec::new(),
            repository: "blank-apps".to_owned(),
            commits: 0,
            uncommitted: false,
            head_oid: None,
            base_oid: None,
            changed_paths: Vec::new(),
            path: opened.path.clone(),
            clone: empty.clone.clone(),
            base_branch: "main".to_owned(),
        }
    );

    let first_head = commit_file_at(
        &opened.path,
        "README.md",
        "# Blank apps\n",
        "Start the repository",
    );
    assert_eq!(
        git_in(&opened.path, &["rev-list", "--parents", "-n", "1", "HEAD"]),
        first_head,
        "the first commit has no parent"
    );
    assert_eq!(workspace.inspect().unwrap().app_work[0].commits, 1);
    let starts = workspace.app_worktree_starts().unwrap();
    assert_eq!(starts[0].start_oid, first_head);
    assert!(is_unborn_start(&starts[0].base_oid));
}

/// A no-SeedDesk-worktree chat gates in a checkout beside its workspace: moved across canonical
/// commits while cleaning stray files and keeping earlier gate target/ outputs, named as the
/// SeedDesk head in assessment, and removed on archive.
#[test]
fn a_chat_without_a_seeddesk_worktree_gates_in_a_checkout_beside_its_workspace() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = add_hello_app(&fixture);
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 24);
    assert!(workspace.gate_checkout().unwrap().is_none());
    let opened = open(&mut workspace, &fixture, &apps);
    commit_file_at(
        &opened.path,
        "hello/src/main.rs",
        "fn main() { }\n",
        "App work",
    );

    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.eligibility, HotReloadEligibility::HotReloadable);
    assert!(assessment.head_oid.is_empty());
    assert_eq!(
        chat_preview_scope(&workspace).unwrap(),
        seeddesk_core::repository_apps::PreviewScope::registry(["hello".to_owned()]).unwrap()
    );

    let first = git_head(&repository);
    let gated = workspace.prepare_gate_checkout(&first).unwrap();
    let leaf = format!(
        "{}.gate",
        workspace.directory.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(gated.path, workspace.directory.with_file_name(&leaf));
    assert!(gated.has_worktree() && !workspace.has_worktree());
    assert_eq!(git_head(&gated.path), first);
    assert_eq!(
        workspace.gated_checkout().unwrap().map(|view| view.path),
        Some(gated.path.clone())
    );
    let assessment = workspace.inspect().unwrap();
    assert_eq!(assessment.head_oid, first);
    assert_eq!(
        assessment.app_heads(),
        [("our-apps".to_owned(), git_head(&opened.path))]
    );
    let gated_assessment = gated.inspect().unwrap();
    assert!(!gated_assessment.dirty && gated_assessment.changed_paths.is_empty());

    let second = commit_file_at(&repository, "later.txt", "later\n", "Canonical moves");
    write_file(gated.path.join("stray.txt"), "left behind\n");
    write_file(gated.path.join("target/kept"), "an earlier gate's\n");
    let moved = workspace.prepare_gate_checkout(&second).unwrap();
    assert_eq!(moved.path, gated.path);
    assert_eq!(git_head(&moved.path), second);
    assert!(moved.path.join("later.txt").is_file());
    assert!(!moved.path.join("stray.txt").exists());
    assert!(
        moved.path.join("target/kept").is_file(),
        "ignored outputs stay for the next gate"
    );
    assert_eq!(
        workspace.gate_checkout_head().as_deref(),
        Some(second.as_str())
    );

    // Its gates kept read-only asset repository snapshots below `target/`,
    // which Git cannot empty by itself.
    let snapshot = moved
        .path
        .join("target/app-repository-snapshots/our-apps/0123abcd");
    write_file(snapshot.join("app/Cargo.toml"), "[package]\n");
    for directory in [snapshot.join("app"), snapshot] {
        fs::set_permissions(
            &directory,
            std::os::unix::fs::PermissionsExt::from_mode(0o555),
        )
        .unwrap();
    }
    super::gate_checkout::remove_gate_checkout(
        &workspace.common_git_directory,
        &workspace.directory,
        &[],
    )
    .unwrap();
    assert!(!moved.path.exists());
    assert!(!workspace
        .common_git_directory
        .join("worktrees")
        .join(&leaf)
        .exists());
    assert!(workspace.gate_checkout().unwrap().is_none());
}

/// Acceptance compares start vs. end app-worktree commits sorted by repository name (matching
/// proposal order), so opening order does not break an unchanged gate while mid-gate commits are
/// still refused.
#[test]
fn an_acceptance_holds_whatever_order_the_chat_opened_its_app_worktrees_in() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let west = fixture.add(
        "west-apps",
        &[
            ("dusk/seeddesk-app.toml", "id = \"dusk\"\n"),
            ("dusk/src/main.rs", "fn main() {}\n"),
        ],
    );
    let east = fixture.add(
        "east-apps",
        &[
            ("dawn/seeddesk-app.toml", "id = \"dawn\"\n"),
            ("dawn/src/main.rs", "fn main() {}\n"),
        ],
    );
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 25);
    let west_opened = open(&mut workspace, &fixture, &west);
    let east_opened = open(&mut workspace, &fixture, &east);
    let west_head = commit_file_at(
        &west_opened.path,
        "dusk/src/main.rs",
        "fn main() { }\n",
        "West work",
    );
    let east_head = commit_file_at(
        &east_opened.path,
        "dawn/src/main.rs",
        "fn main() { }\n",
        "East work",
    );
    let gated = workspace
        .prepare_gate_checkout(&git_head(&repository))
        .unwrap();
    let by_name = vec![
        ("east-apps".to_owned(), east_head),
        ("west-apps".to_owned(), west_head),
    ];

    let prepared = crate::prepare_brokered_acceptance(&gated, |_| Ok(())).unwrap();
    assert_eq!(prepared.repositories, by_name);
    assert_eq!(crate::app_worktree_heads(&gated).unwrap(), by_name);
    let assessment = gated.inspect().unwrap();
    assert_eq!(assessment.app_heads(), by_name);
    assert_eq!(
        crate::proposal_repositories(&assessment)
            .into_iter()
            .map(|part| (part.name, part.commit_oid))
            .collect::<Vec<_>>(),
        by_name
    );

    let receipt = crate::BuildReceipt {
        contract_key: None,
        head_oid: prepared.head_oid.clone(),
        runtime_head_oid: prepared.head_oid.clone(),
        selection: prepared.preview.gate_selection().unwrap(),
        app_size_advisories: Vec::new(),
        repositories: Vec::new(),
        runtime_deferred: false,
    };
    let accepted = crate::validate_brokered_acceptance(
        &gated,
        &prepared.head_oid,
        &prepared.preview,
        &receipt,
        &prepared.repositories,
    )
    .unwrap();
    assert_eq!(accepted.repositories, by_name);
    crate::validate_attested_build(&gated, &prepared.head_oid, &accepted).unwrap();

    commit_file_at(
        &west_opened.path,
        "dusk/src/main.rs",
        "fn main() {  }\n",
        "West work moves on",
    );
    let refusal = crate::validate_brokered_acceptance(
        &gated,
        &prepared.head_oid,
        &prepared.preview,
        &receipt,
        &prepared.repositories,
    )
    .unwrap_err();
    assert!(
        format!("{refusal:#}").contains("asset repository worktrees changed during the build"),
        "{refusal:#}"
    );
    let refusal =
        crate::validate_attested_build(&gated, &prepared.head_oid, &accepted).unwrap_err();
    assert!(
        format!("{refusal:#}").contains("other commits in this chat's asset repository worktrees"),
        "{refusal:#}"
    );
}

/// Diagnostics (focused, test-vm, vm-build, Full Repository) run in the gate checkout with
/// SEEDDESK_APP_REPOSITORIES naming the chat's worktree. The first initializes at canonical;
/// afterward only a gate moves the checkout so diagnostics never invalidate an accepted commit.
#[test]
fn a_chat_without_a_seeddesk_worktree_runs_its_diagnostics_in_its_gate_checkout() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = add_hello_app(&fixture);
    let (_temporary, repository) = test_repository();
    // Mock gate repo: REPORT logs cwd, HEAD, variables, and SEEDDESK_APP_REPOSITORIES; check
    // produces the preview catalog that an accepted app preview requires.
    let first = setup_mock_app_gate_repo(
        &repository,
        "REPORT = mkdir -p target && /usr/bin/python3 -I -c 'import json, os, subprocess, sys; \
         named = json.load(open(os.environ[\"SEEDDESK_APP_REPOSITORIES\"])); \
         json.dump({\"directory\": os.getcwd(), \"head\": subprocess.run([\"git\", \"rev-parse\", \"HEAD\"], \
         capture_output=True, text=True, check=True).stdout.strip(), \"variables\": {name: os.environ.get(name) \
         for name in (\"VM_MODE\", \"VM_CASE\", \"VM_REPEAT\", \"VM_REPEAT_FIRST\", \"VM_PROFILE\", \"VM_SEED\", \
         \"VM_REVISION\", \"PROFILE_MODE\", \"SEEDDESK_VM_BUILD_REPOSITORY_APPS\")}, \"checkouts\": [entry[\"checkout\"] for entry in \
         named[\"repositories\"]]}, sys.stdout)'\n\
         check:\n\t@mkdir -p target/seeddesk-app-preview-catalog/seeddesk-app-catalog\n\
         \t@cp fixture-app-catalog.json target/seeddesk-app-preview-catalog/seeddesk-app-catalog/catalog.json\n\
         \t@echo gated\n\
         test-vm:\n\t@$(REPORT) >target/test-vm-report.json # atomic-write: exempt read after the diagnostic ended\n\
         test-all-profile:\n\t@$(REPORT) >target/test-all-profile-report.json # atomic-write: exempt read after the diagnostic ended\n\
         vm-build:\n\t@$(REPORT) >target/vm-build-report.json # atomic-write: exempt read after the diagnostic ended\n",
        "Diagnostic fixture",
    );
    let mut workspace = workspace_chat(&repository, 31);
    let opened = open(&mut workspace, &fixture, &apps);
    commit_file_at(
        &opened.path,
        "hello/src/main.rs",
        "fn main() { }\n",
        "App work",
    );
    let broker = ChatBuildBroker::start(&workspace, 31).unwrap();
    let client = BrokerTestClient(&broker);

    assert!(workspace.gate_checkout().unwrap().is_none());
    let (status, said) = client.focused_barrier("echo \"ran at $(git rev-parse HEAD) in $(pwd)\"");
    assert_eq!(status, Some(0), "{said}");
    let gated = workspace
        .gate_checkout()
        .unwrap()
        .expect("the first diagnostic made the gate checkout");
    assert!(
        said.contains(&format!("ran at {first} in {}", gated.path.display())),
        "{said}"
    );
    assert!(said.contains("in this chat's gate checkout"), "{said}");
    assert!(!workspace.has_worktree(), "the chat still has no worktree");

    let report_of = |name: &str| -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(gated.path.join("target").join(name)).unwrap())
            .unwrap()
    };

    let (status, said) = client.run_barrier(AuthenticatedBuildRequest {
        vm_case: Some(crate::VmTestCase::parse("sshfs").unwrap()),
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FocusedVm(crate::VmTestMode::Desktop))
    });
    assert_eq!(status, Some(0), "{said}");
    let report = report_of("test-vm-report.json");
    assert_eq!(report["directory"], gated.path.to_str().unwrap());
    assert_eq!(report["head"], first.as_str());
    assert_eq!(report["variables"]["VM_MODE"], "desktop");
    assert_eq!(report["variables"]["VM_CASE"], "sshfs");
    assert_eq!(report["variables"]["VM_REPEAT"], serde_json::Value::Null);
    assert_eq!(
        report["checkouts"],
        serde_json::json!([opened.path.to_str().unwrap()])
    );

    // Repetitions and revision reach the script as make variables, with revision resolved to an
    // exact commit OID in the gate checkout rather than unexpanded text make could expand.
    let selection = crate::VmTestSelection::from_assignments(
        [
            "VM_REPEAT=25",
            "VM_REPEAT_FIRST=3",
            "VM_PROFILE=narrow",
            "VM_SEED=ab",
            "VM_REVISION=HEAD",
        ],
        crate::VmTestCase::parse("appearance").as_ref(),
    )
    .unwrap();
    let (status, said) = client.run_barrier(AuthenticatedBuildRequest {
        vm_case: crate::VmTestCase::parse("appearance"),
        vm_selection: Some(selection.clone()),
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FocusedVm(crate::VmTestMode::Desktop))
    });
    assert_eq!(status, Some(0), "{said}");
    let report = report_of("test-vm-report.json");
    assert_eq!(report["directory"], gated.path.to_str().unwrap());
    assert_eq!(
        report["variables"],
        serde_json::json!({
            "VM_MODE": "desktop",
            "VM_CASE": "appearance",
            "VM_REPEAT": "25",
            "VM_REPEAT_FIRST": "3",
            "VM_PROFILE": "narrow",
            "VM_SEED": "ab",
            "VM_REVISION": first,
            "PROFILE_MODE": null,
            "SEEDDESK_VM_BUILD_REPOSITORY_APPS": null,
        })
    );
    fs::remove_file(gated.path.join("target/test-vm-report.json")).unwrap();
    let refused = client.refused(&AuthenticatedBuildRequest {
        vm_case: crate::VmTestCase::parse("appearance"),
        vm_selection: Some(selection.with_revision(Some("no-such-revision".to_owned()))),
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FocusedVm(crate::VmTestMode::Desktop))
    });
    assert!(
        refused.contains("VM_REVISION must name a commit reachable in this repository"),
        "{refused}"
    );
    assert!(!gated.path.join("target/test-vm-report.json").exists());

    let (status, said) = client.run_barrier(AuthenticatedBuildRequest::plain(
        BuildRequestKind::Acceptance,
    ));
    assert_eq!(status, Some(0), "{said}");
    assert!(broker.build_state().attestation.is_some());
    assert_eq!(workspace.inspect().unwrap().head_oid, first);

    commit_file_at(&repository, "later.txt", "later\n", "Canonical moves");
    let (status, said) = client.focused_barrier("echo \"ran at $(git rev-parse HEAD)\"");
    assert_eq!(status, Some(0), "{said}");
    assert!(said.contains(&format!("ran at {first}")), "{said}");

    let (status, said) = client.run_barrier(AuthenticatedBuildRequest::plain(
        BuildRequestKind::TestAllProfile(crate::TestAllProfileMode::Heavy),
    ));
    assert_eq!(status, Some(0), "{said}");
    let report = report_of("test-all-profile-report.json");
    assert_eq!(report["directory"], gated.path.to_str().unwrap());
    assert_eq!(report["head"], first.as_str());
    assert_eq!(report["variables"]["PROFILE_MODE"], "heavy");
    assert_eq!(
        report["checkouts"],
        serde_json::json!([opened.path.to_str().unwrap()])
    );
    // This fixture's vm-build freezes no runtime, so the broker keeps no
    // bundle of it; what matters here is where and at which commit it ran.
    let (_, said) = client.run_barrier(AuthenticatedBuildRequest::plain(BuildRequestKind::VmLab {
        fault_twins: false,
    }));
    assert!(!said.contains(crate::NO_WORKTREE_SENTENCE), "{said}");
    let report = report_of("vm-build-report.json");
    assert_eq!(report["directory"], gated.path.to_str().unwrap());
    assert_eq!(report["head"], first.as_str());
    // That checkout's scripts predate carrying the repository's apps into a
    // lab, so the build is asked for none of them and says why.
    assert_eq!(
        report["variables"]["SEEDDESK_VM_BUILD_REPOSITORY_APPS"],
        serde_json::Value::Null
    );
    assert!(said.contains(crate::OLDER_LAB_BUILD_NOTICE), "{said}");

    assert_eq!(
        workspace.gate_checkout_head().as_deref(),
        Some(first.as_str())
    );
    assert_eq!(workspace.inspect().unwrap().head_oid, first);
    assert!(broker.build_state().attestation.is_some());

    commit_file_at(
        &repository,
        "scripts/test_job_gate.py",
        "LAB_REPOSITORY_APPS_ENVIRONMENT = \"SEEDDESK_VM_BUILD_REPOSITORY_APPS\"\n",
        "Scripts that carry repository apps",
    );
    let (status, said) = client.run_barrier(AuthenticatedBuildRequest::plain(
        BuildRequestKind::Acceptance,
    ));
    assert_eq!(status, Some(0), "{said}");
    let (_, said) = client.run_barrier(AuthenticatedBuildRequest::plain(BuildRequestKind::VmLab {
        fault_twins: false,
    }));
    assert!(!said.contains(crate::OLDER_LAB_BUILD_NOTICE), "{said}");
    let gated = workspace.gate_checkout().unwrap().unwrap();
    let report: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(gated.path.join("target/vm-build-report.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["head"], git_head(&repository).as_str());
    assert_eq!(
        report["variables"]["SEEDDESK_VM_BUILD_REPOSITORY_APPS"],
        "hello"
    );
}

/// make footage-base moves a no-worktree chat's gate checkout only to canonical's tip or an
/// ancestor commit; it refuses while a diagnostic runs or when an accepted gate already names that
/// commit.
#[test]
fn footage_base_moves_the_checkout_of_a_chat_that_only_records() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = add_hello_app(&fixture);
    let (_temporary, repository) = test_repository();
    let first = commit_file_at(
        &repository,
        ".gitignore",
        "/target/\n/.artifacts/\n",
        "Ignore outputs",
    );
    let mut workspace = workspace_chat(&repository, 32);
    open(&mut workspace, &fixture, &apps);
    let broker = ChatBuildBroker::start(&workspace, 32).unwrap();
    let client = BrokerTestClient(&broker);
    let stands = || workspace.gate_checkout_head().unwrap();

    let said = client.focused("git rev-parse HEAD").unwrap();
    assert!(said.contains(&first), "{said}");
    let second = commit_file_at(&repository, "later.txt", "later\n", "Canonical moves");
    client.focused("true").unwrap();
    assert_eq!(stands(), first);
    let kept = workspace.gate_checkout().unwrap().unwrap().path;
    let take = kept.join(".artifacts/footage/welcome/take-1");
    write_file(take.join("footage.json"), "{}\n");

    let said = client.focused("make footage-base").unwrap();
    assert!(
        said.contains(&format!("This chat records from SeedDesk {second}")),
        "{said}"
    );
    assert_eq!(stands(), second);
    assert!(kept.join("later.txt").is_file());
    let said = client
        .focused(&format!("make footage-base COMMIT={}", &first[..12]))
        .unwrap();
    assert!(
        said.contains(&format!("This chat records from SeedDesk {first}")),
        "{said}"
    );
    assert_eq!(stands(), first);
    assert!(!kept.join("later.txt").exists());
    assert!(
        take.join("footage.json").is_file(),
        "recordings made before stay"
    );

    let side = git_in(
        &repository,
        &[
            "commit-tree",
            &format!("{first}^{{tree}}"),
            "-p",
            &first,
            "-m",
            "Not canonical's",
        ],
    );
    for (line, refusal) in [
        (
            format!("make footage-base COMMIT={side}"),
            "no commit of canonical's history",
        ),
        (
            format!("make footage-base COMMIT={}", "0".repeat(40)),
            "names no commit of SeedDesk",
        ),
        (
            "make footage-base COMMIT=side".to_owned(),
            "7 to 40 hexadecimal digits",
        ),
    ] {
        let refused = client.focused(&line).unwrap_err();
        assert!(refused.contains(refusal), "{line}: {refused}");
        assert_eq!(stands(), first, "{line}");
    }

    let go = kept.join(".artifacts/go");
    make_fifo(&go);
    // Held open for both, so neither side ever waits for the other to open it.
    let mut go = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(go)
        .unwrap();
    let mut held = client.connect(&AuthenticatedBuildRequest::focused(
        crate::FocusedCommand::parse("head -n 1 .artifacts/go").unwrap(),
    ));
    crate::gate::await_gate_activity(
        test_deadline(TEST_LOADED_PROCESS_DEADLINE),
        || broker.build_in_progress(),
        || "the diagnostic did not start".to_owned(),
    );
    let refused = crate::relay_build_frames(
        &mut client.connect(&AuthenticatedBuildRequest::focused(
            crate::FocusedCommand::parse("make footage-base").unwrap(),
        )),
        Vec::new(),
        Vec::new(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        refused.contains("A gate is already running for this chat"),
        "{refused}"
    );
    assert_eq!(stands(), first);
    std::io::Write::write_all(&mut go, b"done\n").unwrap();
    let mut said = Vec::new();
    assert_eq!(
        crate::relay_build_frames(&mut held, &mut said, Vec::new()).unwrap(),
        0
    );
    client.settled();

    broker.build_state.lock().unwrap().attestation =
        Some(crate::BuildReceipt::documentation(&first, &first));
    let refused = client.focused("make footage-base").unwrap_err();
    assert!(refused.contains("make check moves it"), "{refused}");
    assert_eq!(stands(), first);
}

/// A zero-worktree (e.g., scene-recording) chat runs diagnostics and make scene (with workspace
/// inputs) in its gate checkout while gates stay refused; opening an app worktree later reuses that
/// checkout for gating, and archive cleanup removes it.
#[test]
fn a_chat_without_any_worktree_runs_its_diagnostics_in_its_gate_checkout() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = add_hello_app(&fixture);
    let (_temporary, repository) = test_repository();
    let first = setup_mock_app_gate_repo(
        &repository,
        "footage:\n\t@mkdir -p $(OUT) && cp \"$(SCRIPT)\" $(OUT)/footage.json\n\
         check:\n\t@mkdir -p target/seeddesk-app-preview-catalog/seeddesk-app-catalog\n\
         \t@cp fixture-app-catalog.json target/seeddesk-app-preview-catalog/seeddesk-app-catalog/catalog.json\n\
         \t@echo gated\n",
        "Recording fixture",
    );
    let mut workspace = workspace_chat(&repository, 34);
    let leaf = workspace.directory.file_name().unwrap().to_str().unwrap();
    let checkout = workspace.directory.with_file_name(format!("{leaf}.gate"));
    let registered = workspace
        .common_git_directory
        .join("worktrees")
        .join(format!("{leaf}.gate"));
    let broker = ChatBuildBroker::start(&workspace, 34).unwrap();
    let client = BrokerTestClient(&broker);

    let gates_refused = || {
        for kind in [BuildRequestKind::Acceptance, BuildRequestKind::FlakeGate] {
            let refused = client
                .run(&AuthenticatedBuildRequest::plain(kind))
                .unwrap_err();
            assert!(refused.contains(crate::NO_WORKTREE_SENTENCE), "{refused}");
        }
    };
    gates_refused();
    assert!(!checkout.exists());

    let said = client
        .focused("echo \"ran at $(git rev-parse HEAD) in $(pwd)\"")
        .unwrap();
    assert!(
        said.contains(&format!("ran at {first} in {}", checkout.display())),
        "{said}"
    );
    assert!(said.contains("in this chat's gate checkout"), "{said}");
    assert!(!workspace.has_worktree() && workspace.app_worktrees.is_empty());
    assert!(registered.is_dir());
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::NoWorktree
    );
    gates_refused();

    let scene = workspace.directory.join("external/scenes/welcome");
    let script = "display 640x480@30\n";
    write_file(scene.join("script.footage"), script);
    write_file(
        scene.join("inputs.json"),
        serde_json::json!({"schema": 1, "files": [{
            "name": "script.footage",
            "source": "external/scenes/welcome/script.footage",
            "size_bytes": script.len(),
            "sha256": seeddesk_core::digest::hex(
                <sha2::Sha256 as sha2::Digest>::digest(script.as_bytes())),
        }]})
        .to_string(),
    );
    let inputs = crate::gate::diagnostic_inputs::DiagnosticInputs::read(
        &workspace.directory,
        "external/scenes/welcome/inputs.json",
    )
    .unwrap();
    let take = ".artifacts/footage/welcome/take-1";
    client
        .run(&AuthenticatedBuildRequest::focused(
            crate::FocusedCommand::parse(&format!(
                "SEEDDESK_FOCUSED_EXPORT={take} make footage \
                 SCRIPT=\"$SEEDDESK_DIAGNOSTIC_INPUTS/script.footage\" OUT={take}"
            ))
            .unwrap()
            .with_inputs(inputs)
            .unwrap(),
        ))
        .unwrap();
    let recorded = checkout.join(take).join("footage.json");
    assert_eq!(fs::read_to_string(&recorded).unwrap(), script);

    let second = commit_file_at(&repository, "later.txt", "later\n", "Canonical moves");
    let stands = || workspace.gate_checkout_head().unwrap();
    client.focused("true").unwrap();
    assert_eq!(stands(), first);
    client.focused("make footage-base").unwrap();
    assert_eq!(stands(), second);

    assert_ne!(
        workspace_chat(&repository, 35).gate_checkout_path(),
        workspace.gate_checkout_path()
    );

    let opened = open(&mut workspace, &fixture, &apps);
    commit_file_at(
        &opened.path,
        "hello/src/main.rs",
        "fn main() { }\n",
        "App work",
    );
    let third = commit_file_at(&repository, "newest.txt", "newest\n", "Canonical moves");
    broker.replace_workspace(&workspace);
    client.focused("true").unwrap();
    assert_eq!(workspace.gate_checkout_head().unwrap(), second);
    client
        .run(&AuthenticatedBuildRequest::plain(
            BuildRequestKind::Acceptance,
        ))
        .unwrap();
    assert!(broker.build_state().attestation.is_some());
    assert_eq!(workspace.gate_checkout_head().unwrap(), third);
    assert_eq!(workspace.inspect().unwrap().head_oid, third);
    assert!(recorded.is_file(), "recordings made before stay");
}

#[test]
fn archive_cleanup_removes_the_gate_checkout_of_a_chat_without_any_worktree() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let workspace = workspace_chat(&repository, 36);
    let gated = workspace
        .prepare_gate_checkout(&git_head(&repository))
        .unwrap();
    write_file(
        gated
            .path
            .join(".artifacts/footage/welcome/take-1/footage.json"),
        "{}\n",
    );
    assert!(gated.private_git_directory.is_dir());

    assert!(remove_archived_directory(&store, &repository, &workspace).unwrap());
    assert!(!workspace.directory.exists());
    assert!(!gated.path.exists());
    assert!(!gated.private_git_directory.exists());
    assert!(!crate::archived_app_worktrees_may_remain(
        &workspace.identity,
        &workspace.directory
    ));
    let listed = git_in(&repository, &["worktree", "list", "--porcelain"]);
    assert!(!listed.contains(".gate"), "{listed}");
}

#[test]
fn archive_cleanup_retires_app_worktrees_and_holds_and_a_restore_brings_them_back() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("AGENTS.md", "# Our apps\n")]);
    let other = fixture.add("other-apps", &[("README.md", "other\n")]);
    let (_temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let mut workspace = workspace_chat(&repository, 23);
    let identity = workspace.identity.clone();

    let sandbox = workspace.prepare_asset_repository_sandbox().unwrap();
    assert_eq!(
        sandbox.clones,
        vec![apps.clone.clone(), other.clone.clone()]
    );
    assert_eq!(
        sandbox
            .grants
            .iter()
            .map(|grant| grant.repository.as_str())
            .collect::<Vec<_>>(),
        ["our-apps", "other-apps"]
    );
    let other_private = other
        .git_directory()
        .join("worktrees")
        .join(workspace.directory.file_name().unwrap());
    assert!(other_private.join("locked").is_file());

    let record = workspace.app_worktree_request(&apps).unwrap();
    let opened = open(&mut workspace, &fixture, &apps);
    store
        .write_chat_worktree(
            &identity,
            &ChatWorktreeRecord {
                opened: true,
                ..record
            },
        )
        .unwrap();
    let work = commit_file_at(&opened.path, "WORK.md", "the chat's work\n", "chat work");

    assert!(remove_archived_directory(&store, &repository, &workspace).unwrap());
    assert!(!workspace.directory.exists());
    assert!(!opened.private_git_directory.exists());
    assert!(!other_private.exists(), "the kept reservation goes too");
    let listed = git_in(&apps.clone, &["worktree", "list", "--porcelain"]);
    assert!(!listed.contains(opened.path.to_str().unwrap()), "{listed}");
    assert!(
        fixture.chat_holders(&apps).is_empty(),
        "archiving ends the hold"
    );
    assert_eq!(
        crate::existing_commit(&apps.clone, &format!("refs/heads/{}", workspace.branch))
            .unwrap()
            .as_deref(),
        Some(work.as_str()),
        "the chat's branch stays in the clone"
    );

    let mut restored = ChatWorkspace::attach_or_materialize_directory(
        &repository,
        23,
        &identity,
        &workspace.directory,
        &workspace.branch,
        &workspace.base_branch,
        &workspace.base_oid,
        None,
    )
    .unwrap();
    assert!(restored
        .take_up_app_worktrees(&store.read_chat_worktrees(&identity).unwrap())
        .is_empty());
    let back = restored.app_worktree("our-apps").unwrap();
    assert_eq!(back.path, opened.path);
    assert_eq!(git_head(&back.path), work);
    assert_eq!(fixture.chat_holders(&apps), std::slice::from_ref(&identity));
    assert!(
        fs::read_to_string(restored.directory.join("AGENTS.md"))
            .unwrap()
            .contains("This chat's worktree in it is `our-apps/`"),
        "the restored workspace says the worktree is open"
    );
}

#[test]
fn an_opened_app_worktree_whose_branch_is_gone_is_reported_never_started_over() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 24);
    let record = workspace.app_worktree_request(&apps).unwrap();
    let opened = open(&mut workspace, &fixture, &apps);
    git_in(
        &apps.clone,
        &[
            "worktree",
            "remove",
            "--force",
            opened.path.to_str().unwrap(),
        ],
    );
    git_in(&apps.clone, &["branch", "-D", &workspace.branch]);
    let error = workspace
        .materialize_app_worktree(
            &fixture.locations,
            &apps,
            &ChatWorktreeRecord {
                opened: true,
                ..record
            },
        )
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<crate::ChatStartupRefusalReason>(),
        Some(&crate::ChatStartupRefusalReason::BranchGone),
        "{error:#}"
    );
    assert!(!opened.path.exists(), "nothing was recreated from the base");
}

#[test]
fn a_duplicate_and_a_further_chat_take_the_sources_app_worktrees() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let empty = fixture.add("blank-apps", &[]);
    let (_temporary, repository) = test_repository();
    let head = git_head(&repository);
    let mut source = workspace_chat(&repository, 25);
    let in_apps = open(&mut source, &fixture, &apps);
    let in_empty = open(&mut source, &fixture, &empty);
    commit_file_at(&in_apps.path, "COMMITTED.md", "committed\n", "source work");
    write_file(in_apps.path.join("dirty.txt"), "uncommitted\n");
    write_file(in_empty.path.join("first.txt"), "untracked\n");

    let duplicate = ChatWorkspace::duplicate(&source, 26).unwrap();
    let copied = duplicate.app_worktree("our-apps").unwrap();
    assert_eq!(git_head(&copied.path), git_head(&in_apps.path));
    assert_eq!(
        git_symbolic_head(&copied.path).as_deref(),
        Some(duplicate.branch.as_str())
    );
    assert_eq!(
        fs::read_to_string(copied.path.join("dirty.txt")).unwrap(),
        "uncommitted\n"
    );
    assert_eq!(
        copied.base_oid, in_apps.base_oid,
        "the source's base follows"
    );
    let copied_empty = duplicate.app_worktree("blank-apps").unwrap();
    assert!(is_unborn_start(&copied_empty.base_oid));
    assert_eq!(
        fs::read_to_string(copied_empty.path.join("first.txt")).unwrap(),
        "untracked\n"
    );
    assert!(fixture.chat_holders(&apps).contains(&duplicate.identity));
    let records = duplicate.created_worktree_records().unwrap();
    assert_eq!(
        records
            .iter()
            .map(|record| (record.repository.as_str(), record.opened))
            .collect::<Vec<_>>(),
        [("our-apps", true), ("blank-apps", true)]
    );

    let source_records = vec![
        ChatWorktreeRecord {
            opened: true,
            ..source.app_worktree_request(&apps).unwrap()
        },
        ChatWorktreeRecord {
            opened: true,
            ..source.app_worktree_request(&empty).unwrap()
        },
    ];
    let starts = crate::app_worktree_starts(&source.branch, &source_records).unwrap();
    let further =
        ChatWorkspace::create_forked(&repository, 27, None, "main", &head, &starts).unwrap();
    let forked = further.app_worktree("our-apps").unwrap();
    assert_eq!(git_head(&forked.path), git_head(&in_apps.path));
    assert!(!forked.path.join("dirty.txt").exists());
    assert!(further.app_worktree("blank-apps").is_some());
}

#[test]
fn a_repository_is_found_by_its_configured_name_and_an_unknown_one_is_refused() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    fixture.add("our-apps", &[("README.md", "apps\n")]);
    let none = crate::ChatWorktrees::default();
    assert_eq!(
        resolve_asset_repository(&fixture.locations, "Our-Apps", &none)
            .unwrap()
            .name
            .as_str(),
        "our-apps"
    );
    let refused = resolve_asset_repository(&fixture.locations, "elsewhere", &none).unwrap_err();
    let said = format!("{refused:#}");
    assert!(
        said.contains("SeedDesk") && said.contains("our-apps"),
        "{said}"
    );
    let kept = crate::ChatWorktrees {
        schema: 1,
        worktrees: vec![ChatWorktreeRecord {
            repository: "gone-apps".to_owned(),
            start_oid: "a".repeat(40),
            base_branch: "main".to_owned(),
            base_oid: "a".repeat(40),
            opened: true,
        }],
    };
    assert_eq!(
        resolve_asset_repository(&fixture.locations, "gone-apps", &kept)
            .unwrap()
            .name
            .as_str(),
        "gone-apps"
    );
}

#[test]
fn external_repositories_are_hidden_from_chats_and_refused_unless_already_opened() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let external = fixture.add_external("external-tools", &[("README.md", "external\n")]);
    let none = crate::ChatWorktrees::default();

    assert_eq!(
        configured_asset_repositories(&fixture.locations),
        vec![apps.clone()],
        "configured_asset_repositories excludes external repositories"
    );
    let refused =
        resolve_asset_repository(&fixture.locations, "external-tools", &none).unwrap_err();
    let said = format!("{refused:#}");
    assert!(
        said.contains("external"),
        "refusal explains the repository is external: {said}"
    );

    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 29);
    assert_eq!(
        workspace.asset_repositories(&fixture.locations),
        vec![apps.clone()]
    );
    assert_eq!(
        workspace.committable_asset_repositories(),
        BTreeSet::from(["our-apps".to_owned()])
    );
    let sandbox = workspace.prepare_asset_repository_sandbox().unwrap();
    assert_eq!(sandbox.clones, vec![apps.clone.clone()]);
    assert!(
        !sandbox.clones.contains(&external.clone),
        "external clones are never mounted into agent sandboxes"
    );
    let preamble = crate::agents::developer_instructions(&workspace);
    assert!(preamble.contains("`our-apps`"), "{preamble}");
    assert!(!preamble.contains("external-tools"), "{preamble}");
    let instructions = fs::read_to_string(workspace.directory.join("AGENTS.md")).unwrap();
    assert!(instructions.contains("`our-apps`"), "{instructions}");
    assert!(!instructions.contains("external-tools"), "{instructions}");

    let opened = open(&mut workspace, &fixture, &apps);
    let recorded = crate::ChatWorktrees {
        schema: 1,
        worktrees: vec![ChatWorktreeRecord {
            repository: opened.repository.clone(),
            start_oid: opened.base_oid.clone(),
            base_branch: opened.base_branch.clone(),
            base_oid: opened.base_oid.clone(),
            opened: true,
        }],
    };
    assert!(configuration::set_trust(
        &fixture.locations,
        &apps.name,
        RepositoryTrust::External,
        None
    )
    .unwrap());
    assert!(configured_asset_repositories(&fixture.locations).is_empty());
    assert!(resolve_asset_repository(&fixture.locations, "our-apps", &none).is_err());
    assert_eq!(
        resolve_asset_repository(&fixture.locations, "our-apps", &recorded)
            .unwrap()
            .name
            .as_str(),
        "our-apps"
    );
    assert_eq!(workspace.asset_repositories(&fixture.locations), vec![apps]);
}

#[test]
fn an_agent_sandbox_reads_every_clone_and_commits_only_through_its_own_grants() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 28);
    let opened = open(&mut workspace, &fixture, &apps);
    crate::canonical_source::ensure_canonical_source(&repository).unwrap();
    let broker = crate::ChatBuildBroker::start(&workspace, 28).unwrap();
    let command = agent_true_cmd(&workspace, 28, &broker);
    let arguments = cmd_args(&command);
    let common = apps.git_directory();
    let branch_parent = Path::new(&workspace.branch).parent().unwrap();
    assert!(
        cmd_has_bind_source(&command, "--ro-bind", &apps.clone),
        "{arguments:?}"
    );
    assert!(cmd_has_bind_source(
        &command,
        "--bind",
        &common.join("objects")
    ));
    assert!(cmd_has_bind_source(
        &command,
        "--bind",
        &opened.private_git_directory
    ));
    assert!(cmd_has_bind_source(
        &command,
        "--bind",
        &common.join("refs/heads").join(branch_parent)
    ));
    assert!(cmd_has_bind_source(
        &command,
        "--bind",
        &common.join("logs/refs/heads").join(branch_parent)
    ));
    // Git pointer binds are mounted onto themselves by chat-sandbox assembly from pre-opened FDs
    // (each verified inside the sandbox), never passed to bwrap by path or bound by name under
    // private_git_directory.
    let binds = super::sandbox_tests::assert_held_binds_are_checked(
        &command,
        &[opened.private_git_directory.as_path()],
        &["/usr/bin/true"],
    );
    let plan = super::sandbox_tests::assembly_plan(&command);
    for pointer in [
        opened.path.join(".git"),
        opened.private_git_directory.join("commondir"),
        opened.private_git_directory.join("gitdir"),
    ] {
        assert!(
            !binds
                .iter()
                .any(|(_, destination, _)| *destination == pointer),
            "{} is handed to Bubblewrap: {binds:?}",
            pointer.display()
        );
        let metadata = fs::metadata(&pointer).unwrap();
        let folder = fs::canonicalize(pointer.parent().unwrap()).unwrap();
        let place = PathBuf::from(pointer.file_name().unwrap());
        assert!(
            plan.contains(&super::assembly::AssemblyEntry {
                kind: seeddesk_core::mount_assembly::Kind::File,
                writable: false,
                source: folder.join(&place),
                identity: seeddesk_core::mount_assembly::Identity {
                    device: metadata.dev(),
                    inode: metadata.ino(),
                },
                folder,
                place,
            }),
            "{} is not mounted by the assembly: {plan:?}",
            pointer.display()
        );
    }
    assert!(
        !cmd_has_bind_source(&command, "--bind", &common),
        "the clone's Git directory is never writable as a whole"
    );
    // The store's writable grants come after the read-only view of it.
    let store_view = arguments
        .windows(3)
        .position(|window| {
            window[0] == OsStr::new("--ro-bind") && window[1] == apps.clone.as_os_str()
        })
        .unwrap();
    let objects = arguments
        .windows(3)
        .position(|window| {
            window[0] == OsStr::new("--bind") && window[1] == common.join("objects").as_os_str()
        })
        .unwrap();
    assert!(store_view < objects);
    drop(command);

    let commondir = opened.private_git_directory.join("commondir");
    let elsewhere = _temporary.path().join("elsewhere-commondir");
    fs::rename(&commondir, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &commondir).unwrap();
    let error = workspace
        .sandboxed_agent_command(
            Path::new("/usr/bin/true"),
            &[],
            28,
            AgentModel::first_offered(crate::agents::Backend::Codex),
            broker.access(),
            None,
        )
        .expect_err("a linked commondir refuses the sandbox");
    assert!(
        format!("{error:#}").contains(&commondir.display().to_string()),
        "{error:#}"
    );
    fs::remove_file(&commondir).unwrap();
    fs::rename(&elsewhere, &commondir).unwrap();

    let preamble = crate::agents::developer_instructions(&workspace);
    assert!(preamble.contains("`our-apps` at"), "{preamble}");
    assert!(
        preamble.contains("explains command routing, child integration and gating"),
        "{preamble}"
    );
    assert!(
        preamble.contains("app-only work without a SeedDesk worktree"),
        "{preamble}"
    );
    assert!(preamble.contains("where this chat's worktree `our-apps/` is open"));
    assert!(
        preamble.contains("Before asset repository work or moving an app out of SeedDesk, read docs/agents/reference/ASSET_REPOSITORIES.md"),
        "{preamble}"
    );
    let instructions = fs::read_to_string(workspace.directory.join("AGENTS.md")).unwrap();
    for required in [
        "`make check` gates the chat's commits in every worktree",
        "the Merge Manager integrates, lands and pushes",
        "Its section \"Moving an app out of SeedDesk\" is the whole",
    ] {
        assert!(
            instructions.contains(required),
            "{required}: {instructions}"
        );
    }
}

#[test]
fn the_preamble_paragraph_stays_within_its_bound_however_many_repositories() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 29);
    let repositories = (0..seeddesk_asset_repositories::configuration::MAX_REPOSITORIES)
        .map(|index| AssetRepository {
            name: seeddesk_asset_repositories::RepositoryName::parse(&format!(
                "apps-{index}-{}",
                "x".repeat(48)
            ))
            .unwrap(),
            clone: PathBuf::from(format!("/home/{}/apps-{index}", "y".repeat(400))),
        })
        .collect::<Vec<_>>();
    let paragraph = crate::agents::asset_repositories_paragraph(&workspace, &repositories).unwrap();
    assert!(
        paragraph.len() <= crate::agents::MAX_ASSET_REPOSITORIES_PARAGRAPH_BYTES,
        "{} bytes",
        paragraph.len()
    );
    assert!(paragraph.contains("apps-0-"), "{paragraph}");
    assert!(
        paragraph.contains("more are listed in the workspace's `AGENTS.md`"),
        "{paragraph}"
    );
    for required in [
        "The workspace AGENTS.md names every configured repository",
        "explains command routing, child integration and gating",
        "app-only work without a SeedDesk worktree",
        "read docs/agents/reference/ASSET_REPOSITORIES.md",
    ] {
        assert!(paragraph.contains(required), "{required}: {paragraph}");
    }
    assert_eq!(
        crate::agents::asset_repositories_paragraph(&workspace, &[]),
        None
    );
}

/// Guards against the merge manager deleting an archived workspace while no Mutator runs: cleanup
/// still retires the Git worktree, kept reservations, and hold when the workspace directory is
/// already gone.
#[test]
fn a_workspace_removed_without_the_mutator_still_has_its_asset_repository_state_retired() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let (_temporary, repository) = test_repository();
    let store = ChatStore::open(&repository).unwrap();
    let mut workspace = workspace_chat(&repository, 30);
    let identity = workspace.identity.clone();
    let opened = open(&mut workspace, &fixture, &apps);
    assert!(!archived_app_worktrees_may_remain(
        "00000000000000000000000000000000",
        &workspace
            .directory
            .with_file_name("chat-30-00000000000000000000000000000000"),
    ));

    fs::remove_dir_all(&workspace.directory).unwrap();
    assert!(archived_app_worktrees_may_remain(
        &identity,
        &workspace.directory
    ));

    assert!(!remove_archived_directory(&store, &repository, &workspace).unwrap());
    assert!(!opened.private_git_directory.exists());
    assert!(fixture.chat_holders(&apps).is_empty());
    assert!(!archived_app_worktrees_may_remain(
        &identity,
        &workspace.directory
    ));
}

#[test]
fn asset_repository_imports_stay_owned_until_independently_accounted() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("hello/main.rs", "base\n")]);
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 205);
    let app = open(&mut workspace, &fixture, &apps);
    let base = git_head(&app.path);
    let imported = merge_side_branch(
        &app.path,
        "cli",
        Some(&base),
        &workspace.branch,
        &[("hello/main.rs", "imported\n")],
        "CLI work",
        "import",
    );
    git_in(&app.path, &["branch", "-D", "cli"]);
    assert_eq!(app.work().unwrap().changed_paths, ["hello/main.rs"]);
    git_in(
        &app.path,
        &[
            "update-ref",
            &seeddesk_workflow::chat_range::accounted_reference(&imported).unwrap(),
            &imported,
        ],
    );
    assert!(app.work().unwrap().changed_paths.is_empty());
}

#[test]
fn a_child_app_range_excludes_new_clone_work_its_parent_has_not_merged() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("README.md", "apps\n")]);
    let (_temporary, repository) = test_repository();
    let mut parent = workspace_chat(&repository, 183);
    let parent_apps = open(&mut parent, &fixture, &apps);
    commit_file_at(
        &parent_apps.path,
        "parent.md",
        "parent\n",
        "Parent app work",
    );
    let mut child = child_of(&parent, 184);
    let child_apps = open(&mut child, &fixture, &apps);
    commit_file_at(&child_apps.path, "child.md", "child\n", "Child app work");
    let before = child_apps.work().unwrap();
    assert_eq!(before.changed_paths, ["child.md"]);
    commit_file_at(&apps.clone, "canonical.md", "canonical\n", "New clone work");
    assert_eq!(
        child_apps.work().unwrap().changed_paths,
        before.changed_paths
    );
    git_in(&child_apps.path, &["merge", "-q", "main-worktree/HEAD"]);
    assert_eq!(
        child_apps.work().unwrap().changed_paths,
        before.changed_paths
    );
    let tip = git_head(&child_apps.path);
    git_in(&parent_apps.path, &["merge", "-q", &tip]);
    assert_eq!(
        parent_apps.work().unwrap().changed_paths,
        ["child.md", "parent.md"]
    );
}

#[test]
fn an_asset_worktree_restoring_an_older_file_through_an_accounted_merge_keeps_it() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("our-apps", &[("hello/main.rs", "older\n")]);
    let older = git_head(&apps.clone);
    git_in(
        &apps.clone,
        &[
            "update-ref",
            &seeddesk_workflow::chat_range::accounted_reference(&older).unwrap(),
            &older,
        ],
    );
    let current = commit_file_at(&apps.clone, "hello/main.rs", "current\n", "advance");

    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 206);
    let app = open(&mut workspace, &fixture, &apps);
    assert_eq!(git_head(&app.path), current);

    write_file(app.path.join("hello/main.rs"), "older\n");
    git_in(&app.path, &["add", "--all"]);
    let restored_tree = git_in(&app.path, &["write-tree"]);
    let merge = git_in(
        &apps.clone,
        &[
            "commit-tree",
            &restored_tree,
            "-p",
            &current,
            "-p",
            &older,
            "-m",
            "merge older state",
        ],
    );
    git_in(&app.path, &["reset", "-q", "--hard", &merge]);

    assert_eq!(
        app.work().unwrap().changed_paths,
        vec!["hello/main.rs".to_owned()]
    );
}

#[test]
fn an_unreadable_app_range_is_an_inspection_failure_and_retries() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = fixture.add("range-fixture", &[("README.md", "original")]);
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 799);
    let mut opened = open(&mut workspace, &fixture, &apps);
    opened.base_oid = commit_file_at(&opened.path, "base.md", "base", "Fixture range base");
    opened.base_branch = "absent-fixture-base".to_owned();
    let base_tree = git_in(&opened.path, &["rev-parse", "HEAD^{tree}"]);
    commit_file_at(&opened.path, "next.md", "next", "Fixture range head");
    workspace.app_worktrees[0] = opened.clone();
    let object = apps
        .clone
        .join(".git/objects")
        .join(&base_tree[..2])
        .join(&base_tree[2..]);
    let saved = fixture.remotes.path().join("saved-range-tree");
    fs::rename(&object, &saved).unwrap();
    assert!(opened
        .work()
        .unwrap_err()
        .to_string()
        .contains("read committed range failed"));
    let state = crate::gate::BrokerBuildState::default();
    let crate::host::runtime::WorkspaceObservation::Local { assessment, .. } =
        crate::host::runtime::inspect_workspace_observation(&workspace, &state, None)
    else {
        panic!("a local workspace produces local inspection evidence");
    };
    assert!(matches!(
        assessment.eligibility,
        HotReloadEligibility::InspectionFailed(_)
    ));
    assert!(matches!(
        crate::gate::RangeOffer::of(&assessment, "main", || panic!(
            "unreadable ranges offer no preview or manual integration"
        )),
        crate::gate::RangeOffer::Undetermined { .. }
    ));

    fs::rename(&saved, &object).unwrap();
    assert_eq!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::DocumentationOnly
    );
    fs::remove_file(opened.path.join("README.md")).unwrap();
    std::os::unix::fs::symlink("base.md", opened.path.join("README.md")).unwrap();
    git_in(&opened.path, &["add", "README.md"]);
    git_in(
        &opened.path,
        &["commit", "--quiet", "-m", "Fixture unsafe mode"],
    );
    assert!(matches!(
        workspace.inspect().unwrap().eligibility,
        HotReloadEligibility::ManualRequired { .. }
    ));
}

#[test]
fn committed_app_modes_are_manual_before_documentation_or_preview_offers() {
    seeddesk_test_seal::seal_test!();
    use std::os::unix::fs::{symlink, PermissionsExt};
    let fixture = AssetRepositoryFixture::new();
    for (index, scenario) in [
        "new-link",
        "gitlink",
        "delete-link",
        "replace-link",
        "regular",
        "executable",
        "first-commit",
    ]
    .into_iter()
    .enumerate()
    {
        let apps = fixture.add(
            &format!("mode-fixture-{index}"),
            if scenario == "first-commit" {
                &[]
            } else {
                &[("README.md", "original"), ("target.md", "target")]
            },
        );
        let (_temporary, repository) = test_repository();
        let mut workspace = workspace_chat(&repository, 800 + index as u64);
        let mut opened = open(&mut workspace, &fixture, &apps);
        let readme = opened.path.join("README.md");
        if matches!(scenario, "delete-link" | "replace-link") {
            fs::remove_file(&readme).unwrap();
            symlink("target.md", &readme).unwrap();
            git_in(&opened.path, &["add", "README.md"]);
            git_in(
                &opened.path,
                &["commit", "--quiet", "-m", "Fixture unsafe base"],
            );
            opened.base_oid = git_head(&opened.path);
            opened.base_branch = "fixture-base-not-present".to_owned();
            workspace.app_worktrees.last_mut().unwrap().base_oid = opened.base_oid.clone();
            workspace.app_worktrees.last_mut().unwrap().base_branch = opened.base_branch.clone();
        }
        match scenario {
            "new-link" => {
                fs::remove_file(&readme).unwrap();
                symlink("target.md", &readme).unwrap();
            }
            "gitlink" => {
                let object = git_head(&opened.path);
                git_in(
                    &opened.path,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("160000,{object},README.md"),
                    ],
                );
            }
            "delete-link" => {
                fs::remove_file(&readme).unwrap();
            }
            "replace-link" => {
                fs::remove_file(&readme).unwrap();
                write_file(&readme, "regular again");
            }
            _ => {
                write_file(&readme, "changed regular");
                if scenario == "executable" {
                    fs::set_permissions(&readme, fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
        }
        if scenario != "gitlink" {
            git_in(&opened.path, &["add", "-A"]);
        }
        git_in(
            &opened.path,
            &["commit", "--quiet", "-m", "Fixture changed entry"],
        );
        // Remove the worktree file whose index intentionally contains a
        // gitlink so status regards the metadata fixture as a clean range.
        if scenario == "gitlink" {
            fs::remove_file(&readme).unwrap();
            fs::create_dir(&readme).unwrap();
        }
        let work = opened.work().unwrap();
        assert!(!work.uncommitted, "{scenario}: {work:?}");
        assert!(work.changed_paths.contains(&"README.md".to_owned()));
        let unsafe_mode = !matches!(scenario, "regular" | "executable" | "first-commit");
        assert_eq!(
            !work.manual_integration_reasons.is_empty(),
            unsafe_mode,
            "{scenario}"
        );
        if unsafe_mode {
            for initial in [
                HotReloadEligibility::NoWorktree,
                HotReloadEligibility::DocumentationOnly,
                HotReloadEligibility::HotReloadable,
                HotReloadEligibility::MergeWithoutPreview {
                    stable_paths: vec!["standing.rs".to_owned()],
                    source_refusal: None,
                },
                HotReloadEligibility::ManualRequired {
                    reasons: vec!["SeedDesk reason".to_owned()],
                },
            ] {
                let eligibility =
                    super::assessment::with_app_work(initial, std::slice::from_ref(&work));
                let mut assessment = workspace.inspect().unwrap();
                assessment.eligibility = eligibility;
                assert!(matches!(
                    crate::gate::RangeOffer::of(&assessment, "main", || panic!(
                        "manual ranges must not classify a preview"
                    )),
                    crate::gate::RangeOffer::ManualIntegration { .. }
                ));
            }
            for _ in 0..2 {
                let assessment = workspace.inspect().unwrap();
                assert!(
                    matches!(
                        assessment.eligibility,
                        HotReloadEligibility::ManualRequired { .. }
                    ),
                    "{scenario}: {assessment:?}"
                );
            }
            assert!(work.manual_integration_reasons[0].contains(opened.path.to_str().unwrap()));
        } else {
            assert_eq!(
                workspace.inspect().unwrap().eligibility,
                HotReloadEligibility::DocumentationOnly
            );
        }
    }
}

#[test]
fn a_link_at_the_chats_branch_reflog_in_a_clone_fails_the_opening_and_leaves_the_target_alone() {
    use std::os::unix::fs::symlink;
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let apps = add_hello_app(&fixture);
    let (temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 44);
    let common = apps.clone.join(".git");
    let link = common.join("logs/refs/heads").join(&workspace.branch);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    let marker = temporary.path().join("marker");
    write_file(&marker, "the person's file\n");
    symlink(&marker, &link).unwrap();

    let record = workspace.app_worktree_request(&apps).unwrap();
    let error = workspace
        .materialize_app_worktree(&fixture.locations, &apps, &record)
        .unwrap_err();
    let detail = format!("{error:#}");
    let named = link.strip_prefix(&common).unwrap();
    assert!(
        detail.contains(named.to_str().unwrap()) && detail.contains("Permission denied"),
        "{detail}"
    );
    assert_eq!(fs::read_to_string(&marker).unwrap(), "the person's file\n");

    fs::remove_file(&link).unwrap();
    let opened = open(&mut workspace, &fixture, &apps);
    assert_eq!(git_head(&opened.path), git_head(&apps.clone));
    assert!(fs::symlink_metadata(&link).unwrap().is_file());
    assert!(fs::read_to_string(&link)
        .unwrap()
        .contains("branch: Created from"));
    assert!(common
        .join("refs/heads")
        .join(&workspace.branch)
        .parent()
        .unwrap()
        .join(super::git::BRANCH_KEEP_LOCK)
        .is_file());
    assert_eq!(fs::read_to_string(&marker).unwrap(), "the person's file\n");
}

/// The gate checkout's Git pointers are written through held folders: a
/// link at `HEAD` is replaced by the commit, never written through, and an
/// unchanged gate keeps `commondir` and `gitdir` the very files they were.
#[test]
fn the_gate_checkout_replaces_a_link_at_head_and_keeps_its_pointers_when_unchanged() {
    use std::os::unix::fs::{symlink, MetadataExt};
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 45);
    let commit = git_head(&repository);
    let gated = workspace.prepare_gate_checkout(&commit).unwrap();
    let private = gated.private_git_directory.clone();
    let inode = |name: &str| fs::metadata(private.join(name)).unwrap().ino();
    let (commondir, gitdir) = (inode("commondir"), inode("gitdir"));

    let marker = temporary.path().join("marker");
    write_file(&marker, "the person's file\n");
    fs::remove_file(private.join("HEAD")).unwrap();
    symlink(&marker, private.join("HEAD")).unwrap();

    let again = workspace.prepare_gate_checkout(&commit).unwrap();
    assert_eq!(git_head(&again.path), commit);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "the person's file\n");
    let head = fs::symlink_metadata(private.join("HEAD")).unwrap();
    assert!(head.is_file());
    assert_eq!(
        fs::read_to_string(private.join("HEAD")).unwrap(),
        format!("{commit}\n")
    );
    assert_eq!((inode("commondir"), inode("gitdir")), (commondir, gitdir));
}

/// Gate checkout prep, HEAD read, and removal run through the Git helper so nested repos left by
/// gate code cannot run hooks or filters, and a symlink-swapped checkout refuses without writing
/// through the link.
#[test]
fn the_gate_checkout_runs_git_through_the_helper_and_refuses_a_swapped_checkout() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository();
    let workspace = workspace_chat(&repository, 61);
    let first = git_head(&repository);
    let gated = workspace.prepare_gate_checkout(&first).unwrap();

    // A gate's code leaves a nested repository whose configuration names a
    // marker program, with a change Git would hash through its filter.
    let markers = temporary.path().join("markers");
    fs::create_dir(&markers).unwrap();
    let marker = temporary.path().join("marker");
    write_file(
        &marker,
        format!(
            "#!/bin/sh\n: > '{}/ran-'\"$$\"\nexec cat\n",
            markers.display()
        ),
    );
    fs::set_permissions(
        &marker,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .unwrap();
    let nested = gated.path.join("nested");
    crate::test_git::commit_files(
        &nested,
        &[
            ("inner.txt", "inner\n"),
            (".gitattributes", "* filter=marker\n"),
        ],
    );
    git_in(
        &nested,
        &["config", "core.fsmonitor", marker.to_str().unwrap()],
    );
    git_in(
        &nested,
        &["config", "filter.marker.clean", marker.to_str().unwrap()],
    );
    write_file(nested.join("inner.txt"), "INNER\n");

    let second = commit_file_at(&repository, "later.txt", "later\n", "Canonical moves");
    let moved = workspace.prepare_gate_checkout(&second).unwrap();
    assert_eq!(workspace.gate_checkout_head(), Some(second.clone()));
    assert!(moved.path.join("later.txt").is_file());
    assert_eq!(fs::read_dir(&markers).unwrap().count(), 0);

    let common = repository.join(".git");
    let leaf = moved.path.file_name().unwrap().to_owned();
    super::gate_checkout::remove_gate_checkout(&common, &workspace.directory, &[]).unwrap();
    assert!(!moved.path.exists());
    assert!(!common.join("worktrees").join(&leaf).exists());
    assert_eq!(fs::read_dir(&markers).unwrap().count(), 0);

    let other = workspace_chat(&repository, 62);
    let gated = other.prepare_gate_checkout(&second).unwrap();
    let outside = temporary.path().join("outside");
    write_file(outside.join("later.txt"), "outside content\n");
    fs::rename(&gated.path, gated.path.with_file_name("moved-gate")).unwrap();
    std::os::unix::fs::symlink(&outside, &gated.path).unwrap();
    assert!(other.prepare_gate_checkout(&second).is_err());
    assert_eq!(
        fs::read_to_string(outside.join("later.txt")).unwrap(),
        "outside content\n"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
}

/// git-lfs stand-in; copies between tmp and objects because the test sandbox may refuse moves.
const GIT_LFS_STAND_IN: &str = r#"#!/usr/bin/python3 -I
import hashlib, os, sys
source, sink = sys.stdin.buffer, sys.stdout.buffer
def packet():
    size = source.read(4)
    if not size:
        sys.exit(0)
    size = int(size, 16)
    return b"" if size == 0 else source.read(size - 4)
def until_flush():
    lines = []
    while True:
        line = packet()
        if line == b"":
            return lines
        lines.append(line)
def send(data):
    sink.write(b"%04x" % (len(data) + 4) + data)
def flush():
    sink.write(b"0000")
    sink.flush()
if sys.argv[1:] != ["filter-process"]:
    sys.exit(1)
until_flush()
send(b"git-filter-server\n"); send(b"version=2\n"); flush()
until_flush()
send(b"capability=clean\n"); send(b"capability=smudge\n"); flush()
store = os.path.join(os.environ["GIT_COMMON_DIR"], "lfs")
while True:
    header = until_flush()
    content = b"".join(until_flush())
    if header[0].strip() == b"command=clean":
        oid = hashlib.sha256(content).hexdigest()
        os.makedirs(os.path.join(store, "tmp"), exist_ok=True)
        kept = os.path.join(store, "tmp", oid)
        with open(kept, "wb") as file:  # atomic-write: exempt git-lfs's own temporary file, which nothing reads
            file.write(content)
        folder = os.path.join(store, "objects", oid[0:2], oid[2:4])
        os.makedirs(folder, exist_ok=True)
        with open(os.path.join(folder, oid), "wb") as file:  # atomic-write: exempt the stand-in keeps an object as git-lfs does
            file.write(content)
        os.unlink(kept)
        result = b"version https://git-lfs.github.com/spec/v1\noid sha256:%s\nsize %d\n" % (oid.encode(), len(content))
    else:
        oid = content.split(b"sha256:")[1].split(b"\n")[0].decode()
        with open(os.path.join(store, "objects", oid[0:2], oid[2:4], oid), "rb") as file:
            result = file.read()
    send(b"status=success\n"); flush()
    for start in range(0, len(result), 65516):
        send(result[start:start + 65516])
    flush(); flush()
"#;

/// When git-lfs is installed, an app worktree's Git config must include SeedDesk's LFS filter
/// (matching the user's config) so a stat-stale LFS file hashes clean instead of reading as
/// changed.
#[test]
fn an_app_worktree_with_a_git_lfs_file_reads_clean_right_after_opening() {
    seeddesk_test_seal::seal_test!();
    let fixture = AssetRepositoryFixture::new();
    let content = "a large asset\n";
    let oid =
        seeddesk_core::digest::hex(<sha2::Sha256 as sha2::Digest>::digest(content.as_bytes()));
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n",
        content.len()
    );
    let apps = fixture.add(
        "lfs-apps",
        &[
            (
                ".gitattributes",
                "*.bin filter=lfs diff=lfs merge=lfs -text\n",
            ),
            ("asset.bin", &pointer),
        ],
    );
    write_file(
        apps.clone
            .join(".git/lfs/objects")
            .join(&oid[0..2])
            .join(&oid[2..4])
            .join(&oid),
        content,
    );
    let tools = tempfile::tempdir().unwrap();
    let stand_in = tools.path().join("git-lfs");
    write_file(&stand_in, GIT_LFS_STAND_IN);
    fs::set_permissions(
        &stand_in,
        <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .unwrap();
    crate::asset_repositories::git_lfs_for_test(Some(Some(stand_in)));
    let (_temporary, repository) = test_repository();
    let mut workspace = workspace_chat(&repository, 63);
    let opened = open(&mut workspace, &fixture, &apps);
    let asset = opened.path.join("asset.bin");
    assert_eq!(fs::read_to_string(&asset).unwrap(), content);
    // A time other than the one the index recorded makes Git read the file.
    fs::File::open(&asset)
        .unwrap()
        .set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000),
        )
        .unwrap();
    let named = opened.work();
    let named_status = opened.reading_git().and_then(|git| {
        let output = git.output(
            git.tree()
                .status(&["--porcelain=v1", "--untracked-files=all"]),
            "status",
        )?;
        Ok(format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    });
    crate::asset_repositories::git_lfs_for_test(Some(None));
    let unnamed = opened.work();
    crate::asset_repositories::git_lfs_for_test(None);
    assert!(!named.unwrap().uncommitted, "{named_status:?}");
    assert!(unnamed.unwrap().uncommitted);
}
