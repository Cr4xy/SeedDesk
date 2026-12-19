//! Chats created with a workspace: the window, a real chat host and the Codex
//! provider double, from the first message to a worktree opened on demand.
//!
//! The double opens its worktree the way a model does, on the typed
//! `open_worktree` tool of the SeedDesk tool bridge its host declared to it
//! (`OpenWorktree SeedDesk`), and can then commit in that worktree from
//! inside its own sandbox (`... and commit`), which proves the Git grants a
//! sandbox fixed when it started reach a worktree opened afterwards.

use super::hosted::{
    chat_after_a_first_turn, codex_answer, new_codex_chat, projection, provider_pid,
    provider_pid_of, send_and_await,
};
use super::*;
use crate::frontend::headless::HeadlessMutator;

fn double_record(headless: &HeadlessMutator, name: &str) -> Option<serde_json::Value> {
    let path = crate::frontend::headless::hosted::ProviderDoubles::input_log(
        &headless.hosted().home,
        Backend::Codex,
    )
    .with_file_name(name);
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn head_of(checkout: &Path) -> String {
    test_git_stdout(checkout, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned()
}

/// A new chat starts in a bare generated workspace with no branch or worktree; open_worktree
/// creates its branch at canonical's tip.
/// Agents can commit from inside the sandbox, every window learns the worktree and base, and
/// repeated open_worktree calls are idempotent.
#[test]
fn a_new_chat_works_in_its_workspace_and_opens_its_worktree_on_demand() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let canonical = head_of(&repository);
    let mut headless = HeadlessMutator::open_hosted(temporary, repository.clone());
    let store = headless.mutator.chat_store.clone();
    let (index, identity) = chat_after_a_first_turn(&mut headless);

    let shared = &headless.mutator.chats[index].shared;
    assert!(shared.worktrees_on_demand && !shared.worktree_open);
    let directory = shared.directory.clone();
    let branch = shared.branch.clone();
    assert_eq!(shared.worktree, directory.join("SeedDesk"));
    let mut entries = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    entries.sort();
    assert_eq!(
        entries,
        [".sandbox", "AGENTS.md", "Makefile"],
        "the workspace holds generated instructions and private tool state"
    );
    assert!(
        !checkout_git_status(
            &repository,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}")
            ],
            "look for the chat's branch",
        )
        .unwrap(),
        "a chat that opened no worktree has no branch"
    );

    let started = double_record(&headless, "seeddesk-mutator-thread-start")
        .expect("the provider recorded its start");
    assert_eq!(started["cwd"], directory.to_str().unwrap());
    assert_eq!(started["process_cwd"], directory.to_str().unwrap());
    assert_eq!(started["preamble_names_open_worktree"], true);
    let instructions = started["agents_md"].as_str().expect("an AGENTS.md");
    assert!(
        instructions.contains("`SeedDesk/AGENTS.md`"),
        "{instructions}"
    );
    let copy = crate::canonical_source::current_canonical_source(
        store.shared_state_directory.parent().unwrap(),
    )
    .unwrap()
    .expect("a read-only copy of canonical exists before the agent starts");
    assert_eq!(copy.commit, canonical);
    assert!(instructions.contains("canonical-source/current/AGENTS.md"));
    assert!(copy
        .path
        .join("crates/seeddesk-desktop/src/main.rs")
        .is_file());

    headless.mutator.open_changed_files();
    let card = headless.mutator.changed_files.clone().expect("the card");
    assert!(!card.loading && card.files.is_empty());
    assert!(
        card.subtitle().contains("no SeedDesk worktree yet"),
        "{}",
        card.subtitle()
    );
    headless.focus();
    headless.press_key(Keysym::Escape, None);
    assert!(headless.mutator.changed_files.is_none());

    let provider = provider_pid(&headless, &identity);
    headless.focus();
    headless.type_text("OpenWorktree SeedDesk and commit");
    send_and_await(
        &mut headless,
        index,
        &codex_answer("OpenWorktree SeedDesk and commit"),
    );
    let opened = double_record(&headless, "seeddesk-mutator-opened-worktree")
        .expect("the opening's outcome");
    assert_eq!(opened["tool_result"]["call"]["is_error"], false, "{opened}");
    assert_eq!(opened["commit"]["returncode"], 0, "{opened}");
    assert_eq!(
        provider_pid(&headless, &identity),
        provider,
        "opening a worktree must not restart the agent"
    );
    let worktree = directory.join("SeedDesk");
    assert_eq!(
        test_git_stdout(&worktree, &["symbolic-ref", "--short", "HEAD"])
            .unwrap()
            .trim(),
        branch
    );
    assert_eq!(
        test_git_stdout(&worktree, &["rev-parse", "HEAD^"])
            .unwrap()
            .trim(),
        canonical,
        "the worktree started at canonical's committed tip"
    );
    assert_eq!(
        test_git_stdout(&worktree, &["log", "-1", "--format=%s"])
            .unwrap()
            .trim(),
        "Work in the opened worktree"
    );
    let recorded = store.read_chat_worktrees(&identity).unwrap();
    let record = recorded
        .repository(crate::SEEDDESK_REPOSITORY_NAME)
        .expect("the opened worktree is recorded");
    assert!(record.opened);
    assert_eq!(record.base_oid, canonical);
    assert_eq!(record.start_oid, canonical);
    headless.run_until("the window to learn of the opened worktree", |headless| {
        let shared = &headless.mutator.chats[index].shared;
        shared.worktree_open && shared.base_oid == canonical
    });

    headless.type_text("OpenWorktree SeedDesk");
    send_and_await(&mut headless, index, &codex_answer("OpenWorktree SeedDesk"));
    let again = double_record(&headless, "seeddesk-mutator-opened-worktree")
        .expect("the second opening's outcome");
    let text = again["tool_result"]["call"]["text"].to_string();
    assert!(text.contains("already open"), "{again}");
    assert_eq!(
        test_git_stdout(&worktree, &["log", "-1", "--format=%s"])
            .unwrap()
            .trim(),
        "Work in the opened worktree",
        "answering again changed nothing"
    );
}

#[test]
fn a_new_chat_is_listed_as_a_workspace_chat_without_a_worktree() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository);
    let (index, identity) = new_codex_chat(&mut headless);
    let header = open_chat_log_header(&headless.mutator.chat_store.log_path(&identity))
        .unwrap()
        .expect("the new chat's identity line");
    assert!(header.worktrees_on_demand);
    let shared = &headless.mutator.chats[index].shared;
    assert_eq!(shared.directory, header.worktree);
    assert_eq!(shared.worktree, header.worktree.join("SeedDesk"));
    assert!(shared.worktrees_on_demand && !shared.worktree_open);
    assert_eq!(
        headless.mutator.chats[index].worktree_path(),
        header.worktree
    );
}

/// End-to-end asset-repo workflow: open_worktree works on both populated and empty repos (starting
/// branch with no commit) using sandbox Git grants fixed at start.
/// Commits land on the chat's branch while the clone stays put and held; all windows list commits
/// and show Try/Merge blocked until gated.
#[test]
fn a_chat_opens_worktrees_in_configured_asset_repositories_and_commits_from_its_sandbox() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository);
    // The person's configuration and clones, in the home the window's chat
    // hosts and agents run with, before the chat's agent starts.
    let fixture = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::under_home(
        &headless.hosted().home,
    );
    crate::workspace::read_asset_repositories_under_for_test(&headless.hosted().home);
    let apps = fixture.add(
        "our-apps",
        &[(
            "AGENTS.md",
            "# Our apps\n\nRead this before changing an app.\n",
        )],
    );
    let blank = fixture.add("blank-apps", &[]);
    let tip = head_of(&apps.clone);
    let store = headless.mutator.chat_store.clone();
    let (index, identity) = chat_after_a_first_turn(&mut headless);
    let directory = headless.mutator.chats[index].shared.directory.clone();
    let branch = headless.mutator.chats[index].shared.branch.clone();

    let started = double_record(&headless, "seeddesk-mutator-thread-start")
        .expect("the provider recorded its start");
    let instructions = started["agents_md"].as_str().expect("an AGENTS.md");
    assert!(
        instructions.contains("## Asset repositories"),
        "{instructions}"
    );
    assert!(instructions.contains(&format!(
        "`our-apps`: its clone is `{}`",
        apps.clone.display()
    )));
    assert!(instructions.contains(&apps.clone.join("AGENTS.md").display().to_string()));
    assert!(instructions.contains("`blank-apps`"));

    let provider = provider_pid(&headless, &identity);
    headless.focus();
    headless.type_text("OpenWorktree our-apps and commit");
    send_and_await(
        &mut headless,
        index,
        &codex_answer("OpenWorktree our-apps and commit"),
    );
    let opened = double_record(&headless, "seeddesk-mutator-opened-worktree")
        .expect("the opening's outcome");
    assert_eq!(opened["tool_result"]["call"]["is_error"], false, "{opened}");
    assert_eq!(opened["commit"]["returncode"], 0, "{opened}");
    assert!(
        opened["tool_result"]["call"]["text"]
            .to_string()
            .contains("make check gates your commits in our-apps"),
        "{opened}"
    );
    assert_eq!(
        provider_pid(&headless, &identity),
        provider,
        "opening a worktree must not restart the agent"
    );
    let worktree = directory.join("our-apps");
    assert_eq!(
        test_git_stdout(&worktree, &["symbolic-ref", "--short", "HEAD"])
            .unwrap()
            .trim(),
        branch
    );
    assert_eq!(
        test_git_stdout(&worktree, &["rev-parse", "HEAD^"])
            .unwrap()
            .trim(),
        tip,
        "the worktree started at the clone's committed tip"
    );
    assert_eq!(
        crate::existing_commit(&apps.clone, &format!("refs/heads/{branch}"))
            .unwrap()
            .as_deref(),
        Some(head_of(&worktree).as_str()),
        "the commit is on the chat's branch in the clone"
    );
    assert_eq!(
        head_of(&apps.clone),
        tip,
        "the clone's own branch stays put"
    );
    let record = store
        .read_chat_worktrees(&identity)
        .unwrap()
        .repository("our-apps")
        .cloned()
        .expect("the opened worktree is recorded");
    assert!(record.opened);
    assert_eq!(
        (record.base_oid.as_str(), record.base_branch.as_str()),
        (tip.as_str(), "main")
    );
    assert_eq!(fixture.chat_holders(&apps), std::slice::from_ref(&identity));

    // An empty repository gives the chat a branch whose first commit starts
    // the repository's history.
    headless.type_text("OpenWorktree blank-apps and commit");
    send_and_await(
        &mut headless,
        index,
        &codex_answer("OpenWorktree blank-apps and commit"),
    );
    let opened = double_record(&headless, "seeddesk-mutator-opened-worktree")
        .expect("the second opening's outcome");
    assert_eq!(opened["tool_result"]["call"]["is_error"], false, "{opened}");
    assert_eq!(opened["commit"]["returncode"], 0, "{opened}");
    let first = directory.join("blank-apps");
    assert_eq!(
        test_git_stdout(&first, &["rev-list", "--count", "HEAD"])
            .unwrap()
            .trim(),
        "1"
    );
    assert!(crate::existing_commit(&blank.clone, "HEAD")
        .unwrap()
        .is_none());

    headless.run_until(
        "the window to learn the asset repository worktrees",
        |headless| headless.mutator.chats[index].shared.app_worktrees.len() == 2,
    );
    assert!(!headless.mutator.chats[index].shared.worktree_open);
    headless.mutator.open_changed_files();
    headless.run_until("the Changes card to read both worktrees", |headless| {
        headless
            .mutator
            .changed_files
            .as_ref()
            .is_some_and(|card| !card.loading)
    });
    let card = headless.mutator.changed_files.clone().expect("the card");
    let listed = card
        .files
        .iter()
        .map(|file| file.label())
        .collect::<Vec<_>>();
    assert_eq!(listed, ["our-apps/opened.txt", "blank-apps/opened.txt"]);
    assert!(
        card.subtitle().contains("In our-apps: 1 commit")
            && card.subtitle().contains("In blank-apps: 1 commit"),
        "{}",
        card.subtitle()
    );
    headless.focus();
    headless.press_key(Keysym::Escape, None);

    headless.run_until("the offer to say the app work needs its gate", |headless| {
        headless.mutator.chats[index]
            .shared
            .blocked_try_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("has not passed the authoritative check"))
    });

    headless.type_text("OpenWorktree our-apps");
    send_and_await(&mut headless, index, &codex_answer("OpenWorktree our-apps"));
    let again = double_record(&headless, "seeddesk-mutator-opened-worktree")
        .expect("the third opening's outcome");
    assert!(
        again["tool_result"]["call"]["text"]
            .to_string()
            .contains("already open"),
        "{again}"
    );
}

/// Asset repos configured after agent start are invisible to its sandbox's fixed mounts;
/// open_worktree still creates the worktree and flags that a restart is needed.
/// The host auto-restarts the provider on the same conversation and continues it so the new sandbox
/// can commit.
#[test]
fn a_repository_configured_while_the_agent_runs_is_committable_after_its_restart() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository);
    let fixture = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::under_home(
        &headless.hosted().home,
    );
    let store = headless.mutator.chat_store.clone();
    let (index, identity) = chat_after_a_first_turn(&mut headless);
    let session = store.read_agent_session(&identity).unwrap().unwrap();
    let provider = provider_pid(&headless, &identity);
    let directory = headless.mutator.chats[index].shared.directory.clone();
    let branch = headless.mutator.chats[index].shared.branch.clone();

    let late = fixture.add("late-apps", &[]);
    headless.focus();
    headless.type_text("OpenWorktree late-apps and commit");
    headless.press_key(Keysym::Return, None);
    headless.run_until_time_passes(
        "the host to restart the agent and resume its conversation",
        Duration::from_millis(500),
        |headless| {
            store.read_subagent_handoff(&identity).unwrap().is_none()
                && headless
                    .hosted()
                    .host_pid(&identity)
                    .and_then(provider_pid_of)
                    .is_some_and(|pid| pid != provider)
                && projection(headless, &identity)
                    .iter()
                    .any(|(speaker, text)| {
                        *speaker == Speaker::Agent
                            && text.contains(
                                "Mutator resumed this same conversation in a fresh sandbox",
                            )
                    })
                && !headless.mutator.chats[index].agent_is_running()
        },
    );
    let opened = double_record(&headless, "seeddesk-mutator-opened-worktree")
        .expect("the opening's outcome");
    assert_eq!(opened["tool_result"]["call"]["is_error"], false, "{opened}");
    let answer = opened["tool_result"]["call"]["text"].to_string();
    assert!(
        answer.contains("Git does not work in that worktree yet")
            && answer.contains("Mutator then restarts this agent on this same conversation"),
        "{opened}"
    );
    assert_ne!(
        opened["commit"]["returncode"], 0,
        "the running sandbox cannot show a clone configured after it started: {opened}"
    );
    assert_eq!(
        store.read_agent_session(&identity).unwrap(),
        Some(session),
        "the restart resumes the same conversation"
    );

    headless.focus();
    headless.type_text("OpenWorktree late-apps and commit");
    send_and_await(
        &mut headless,
        index,
        &codex_answer("OpenWorktree late-apps and commit"),
    );
    let again = double_record(&headless, "seeddesk-mutator-opened-worktree")
        .expect("the second opening's outcome");
    let answer = again["tool_result"]["call"]["text"].to_string();
    assert!(
        answer.contains("already open") && !answer.contains("Git does not work"),
        "{again}"
    );
    assert_eq!(again["commit"]["returncode"], 0, "{again}");
    let worktree = directory.join("late-apps");
    assert_eq!(
        crate::existing_commit(&late.clone, &format!("refs/heads/{branch}"))
            .unwrap()
            .as_deref(),
        Some(head_of(&worktree).as_str()),
        "the commit is on the chat's branch in the clone"
    );
    assert!(store.read_subagent_handoff(&identity).unwrap().is_none());
}
