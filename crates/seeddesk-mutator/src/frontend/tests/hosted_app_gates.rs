//! A chat's gate across the asset repositories it opened worktrees in, on a
//! real chat host with the Codex provider double.
//!
//! The person's Asset Repositories configuration and the clones the keeper makes of
//! it are a temporary home's (`AssetRepositoryFixture`). The double runs the
//! chat's own `make check` within its turn (`MakeCheck`), through the chat's
//! real build broker and build sandbox, and records what the gate said and
//! how it ended. The gate is a fixture in the fixture repository: it reports
//! what the broker named to SeedDesk's tools in `SEEDDESK_APP_REPOSITORIES` —
//! each repository's checkout and base — and what each repository changed
//! against that base, which is what the job model makes pending, read from
//! inside the sandbox; then it passes as an app preview's gate does.
//! `frontend/headless/hosted.rs` describes the harness.

use super::hosted::{
    chat_after_a_first_turn, codex_answer, codex_tool_record_path, open_the_worktree,
    send_and_await,
};
use super::*;
use crate::frontend::headless::hosted::PreviewBroker;
use crate::frontend::headless::HeadlessMutator;
use crate::workspace::app_worktrees_tests::AssetRepositoryFixture;

/// The gate: report every repository the host input names, as the tools
/// read it from inside the gate's sandbox, then pass.
const APP_GATE_FIXTURE: &str = r#"#!/bin/sh
set -eu
mkdir -p target
/usr/bin/python3 -I - "$SEEDDESK_APP_REPOSITORIES" >target/app-gate-report.json <<'REPORT' # atomic-write: exempt read after the fixture gate exits
import json, pathlib, subprocess, sys
def git(checkout, *arguments):
    return subprocess.run(["git", "-C", checkout, *arguments], capture_output=True, text=True,
                          check=True).stdout
named = json.load(open(sys.argv[1], encoding="utf-8"))
report = {}
for repository in named["repositories"]:
    checkout, base = repository["checkout"], repository.get("base")
    report[repository["name"]] = {
        "checkout": checkout,
        "base": base,
        "head": git(checkout, "rev-parse", "HEAD").strip(),
        "changed": git(checkout, "diff", "--name-only", base, "HEAD").split() if base else None,
        "gate_holds": sorted(path.name for path in
                             (pathlib.Path(checkout).parent / ".holds" / repository["name"]).glob("gate.*")),
    }
json.dump(report, sys.stdout)
REPORT
mkdir -p target/seeddesk-app-preview-catalog/seeddesk-app-catalog
cp fixture-app-catalog.json target/seeddesk-app-preview-catalog/seeddesk-app-catalog/catalog.json
echo app-gate-fixture-completed
"#;

#[derive(Debug, serde::Deserialize, PartialEq, Eq)]
struct ReportedRepository {
    checkout: PathBuf,
    base: Option<String>,
    head: String,
    changed: Option<Vec<String>>,
    /// The gates' hold records beside the named checkout while this one
    /// ran: a clone's, in the store; a chat's worktree lies in its
    /// workspace, where there are none.
    gate_holds: Vec<String>,
}

fn commit_in(checkout: &Path, path: &str, contents: &str, message: &str) {
    seeddesk_atomic_file::write(checkout.join(path), contents).unwrap();
    run_git(checkout, &["add", path]);
    run_git(
        checkout,
        &[
            "-c",
            "user.name=Person",
            "-c",
            "user.email=person@example.invalid",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
}

/// Hosted window over a repo using `APP_GATE_FIXTURE` for `make check`, with asset repos `our-apps`
/// (opened by the chat) and `tools` (never opened), and one chat after its first turn whose agent
/// started knowing both.
struct AppGateChat {
    // Stop the socket while the headless window still owns its directory.
    _broker: PreviewBroker,
    headless: HeadlessMutator,
    index: usize,
    identity: String,
    repository: PathBuf,
    apps: crate::AssetRepository,
    tools: crate::AssetRepository,
    _fixture: AssetRepositoryFixture,
}

impl AppGateChat {
    fn open() -> Self {
        let (temporary, repository) = test_repository_with_providers();
        let gate = repository.join("fake-app-gate.sh");
        seeddesk_atomic_file::write(&gate, APP_GATE_FIXTURE).unwrap();
        fs::set_permissions(&gate, fs::Permissions::from_mode(0o755)).unwrap();
        seeddesk_atomic_file::write(
            repository.join("Makefile"),
            "check flake-gate:\n\t./fake-app-gate.sh\n",
        )
        .unwrap();
        // A successful registry gate hands its catalog to the protected proof.
        seeddesk_atomic_file::write(repository.join("fixture-app-catalog.json"), "{}\n").unwrap();
        run_git(
            &repository,
            &[
                "add",
                "Makefile",
                "fake-app-gate.sh",
                "fixture-app-catalog.json",
            ],
        );
        run_git(&repository, &["commit", "-q", "-m", "app gate fixture"]);
        let mut headless = HeadlessMutator::open_hosted(temporary, repository.clone());
        headless.report_idle_merge_manager();
        let fixture = AssetRepositoryFixture::under_home(&headless.hosted().home);
        let apps = fixture.add(
            "our-apps",
            &[
                ("hello/seeddesk-app.toml", "id = \"hello\"\n"),
                ("hello/src/main.rs", "fn main() {}\n"),
            ],
        );
        let tools = fixture.add("tools", &[("timer/seeddesk-app.toml", "id = \"timer\"\n")]);
        let broker =
            PreviewBroker::for_hosted(headless.hosted(), crate::GENERATION_CONTROL_VERSION);
        let (index, identity) = chat_after_a_first_turn(&mut headless);
        Self {
            headless,
            index,
            identity,
            repository,
            apps,
            tools,
            _fixture: fixture,
            _broker: broker,
        }
    }

    fn say(&mut self, text: &str) {
        self.headless.focus();
        self.headless.type_text(text);
        send_and_await(&mut self.headless, self.index, &codex_answer(text));
    }

    fn directory(&self) -> PathBuf {
        self.headless.mutator.chats[self.index]
            .shared
            .directory
            .clone()
    }

    fn app_worktree(&self) -> PathBuf {
        self.directory().join("our-apps")
    }

    fn open_and_commit_in_our_apps(&mut self) {
        self.say("OpenWorktree our-apps and commit");
        let index = self.index;
        self.headless
            .run_until("the window to learn the app worktree", |headless| {
                headless.mutator.chats[index].shared.app_worktrees.len() == 1
            });
    }

    fn make_check(&mut self) -> (Option<i32>, String) {
        let record = codex_tool_record_path(&self.headless, "seeddesk-mutator-make-check");
        let _ = fs::remove_file(&record);
        self.say("MakeCheck");
        let outcome: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&record).expect("make check's outcome"))
                .unwrap();
        (
            outcome["status"]
                .as_i64()
                .map(|status| i32::try_from(status).unwrap()),
            outcome["output"].as_str().unwrap().to_owned(),
        )
    }

    fn report(&self, gated: &Path) -> std::collections::BTreeMap<String, ReportedRepository> {
        serde_json::from_str(
            &fs::read_to_string(gated.join("target/app-gate-report.json"))
                .expect("the gate fixture's report"),
        )
        .unwrap()
    }

    fn accepted(&self) -> crate::BuildReceipt {
        let store = seeddesk_workflow::worktree_storage::artifacts::chat_store(
            &self.repository.join(".git"),
            &self.identity,
            seeddesk_workflow::worktree_storage::artifacts::ChatStoreKind::Proof,
        )
        .unwrap();
        crate::read_build_receipt_file(
            &store
                .join(&self.identity)
                .join(crate::BUILD_PROOF_RECEIPT_NAME),
            "the chat's acceptance",
        )
        .expect("the chat's acceptance")
    }

    fn await_try_and_merge(&mut self) {
        let index = self.index;
        // The host reads the chat's worktrees again on its refresh cadence,
        // which runs on the session's clock.
        self.headless.run_until_time_passes(
            "Try this version, and Merge untested under Shift, for the gated app work",
            Duration::from_secs(1),
            |headless| {
                let shared = &headless.mutator.chats[index].shared;
                shared.candidate_action == Some(CandidateAction::Try)
                    && shared.unreviewed_candidate_action == Some(CandidateAction::MergeUnreviewed)
            },
        );
    }
}

/// Gates both a SeedDesk worktree and an asset repo worktree with one `make check`: refuses
/// uncommitted app work, then measures the opened worktree from its starting clone commit and
/// unopened repos from themselves. Acceptance records both commits, offers Try and Shift+Merge
/// untested, and a new app commit withdraws the offer.
#[test]
fn a_chat_gates_its_asset_repository_commits_with_seeddesk_and_is_offered_try_and_merge() {
    seeddesk_test_seal::seal_test!();
    let mut chat = AppGateChat::open();
    let index = chat.index;
    open_the_worktree(&mut chat.headless, index);
    let tip = head_of(&chat.apps.clone);
    chat.open_and_commit_in_our_apps();
    let app_worktree = chat.app_worktree();

    seeddesk_atomic_file::write(app_worktree.join("draft.txt"), "not committed\n").unwrap();
    let (status, said) = chat.make_check();
    assert_eq!(status, Some(1), "{said}");
    assert!(
        said.contains(&format!(
            "uncommitted changes are in our-apps ({})",
            app_worktree.display()
        )),
        "{said}"
    );
    let worktree = chat.directory().join("SeedDesk");
    assert!(
        !worktree.join("target/app-gate-report.json").exists(),
        "no gate ran"
    );
    fs::remove_file(app_worktree.join("draft.txt")).unwrap();

    let (status, said) = chat.make_check();
    assert_eq!(status, Some(0), "{said}");
    assert!(
        said.contains("This gate covers SeedDesk with this chat's commits in our-apps (1 commit)"),
        "{said}"
    );
    assert!(said.contains("app-gate-fixture-completed"), "{said}");
    let app_head = head_of(&app_worktree);
    let report = chat.report(&worktree);
    assert_eq!(
        report["our-apps"],
        ReportedRepository {
            checkout: app_worktree.clone(),
            base: Some(tip.clone()),
            head: app_head.clone(),
            changed: Some(vec!["opened.txt".to_owned()]),
            gate_holds: Vec::new(),
        }
    );
    // The repository the chat never opened is named at its clone, held for
    // the gate while it runs and released when it ends.
    let tools_head = head_of(&chat.tools.clone);
    let hold = format!("gate.{}.json", chat.identity);
    assert_eq!(
        report["tools"],
        ReportedRepository {
            checkout: chat.tools.clone.clone(),
            base: Some(tools_head.clone()),
            head: tools_head,
            changed: Some(Vec::new()),
            gate_holds: vec![hold.clone()],
        }
    );
    assert_eq!(report.len(), 2);
    assert!(!chat
        .tools
        .clone
        .parent()
        .unwrap()
        .join(".holds/tools")
        .join(&hold)
        .exists());

    let accepted = chat.accepted();
    assert_eq!(accepted.head_oid, head_of(&worktree));
    assert_eq!(
        accepted.repositories,
        [("our-apps".to_owned(), app_head.clone())]
    );
    chat.await_try_and_merge();

    commit_in(&app_worktree, "hello/notes.md", "notes\n", "More app work");
    chat.headless.run_until_time_passes(
        "the offer to follow the app worktree's new commit",
        Duration::from_secs(1),
        |headless| {
            let shared = &headless.mutator.chats[index].shared;
            shared.candidate_action.is_none()
                && shared
                    .blocked_try_reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("has not passed the authoritative check"))
        },
    );
}

/// Without a SeedDesk worktree, gates an asset repo against canonical's committed state in a
/// broker-managed checkout the agent never edits. Conflicting clone advances refuse and name the
/// commit to merge into the app worktree; non-conflicting advances allow merging.
#[test]
fn a_chat_without_a_seeddesk_worktree_gates_its_app_work_against_canonical() {
    seeddesk_test_seal::seal_test!();
    let mut chat = AppGateChat::open();
    let index = chat.index;
    let canonical = head_of(&chat.repository);
    let tip = head_of(&chat.apps.clone);
    chat.open_and_commit_in_our_apps();
    assert!(!chat.headless.mutator.chats[index].shared.worktree_open);
    let app_worktree = chat.app_worktree();

    let (status, said) = chat.make_check();
    assert_eq!(status, Some(0), "{said}");
    let directory = chat.directory();
    let gated = directory.with_file_name(format!(
        "{}.gate",
        directory.file_name().unwrap().to_str().unwrap()
    ));
    assert!(
        said.contains(&format!(
            "This chat has no SeedDesk worktree, so this gate covers its commits in our-apps \
             (1 commit) against canonical's committed state at {}",
            crate::short_oid(&canonical)
        )),
        "{said}"
    );
    assert!(said.contains(&gated.display().to_string()), "{said}");
    assert_eq!(head_of(&gated), canonical, "gated at canonical's commit");
    assert!(
        !directory.join("SeedDesk").exists(),
        "the chat still has no SeedDesk worktree"
    );
    let app_head = head_of(&app_worktree);
    assert_eq!(
        chat.report(&gated)["our-apps"],
        ReportedRepository {
            checkout: app_worktree.clone(),
            base: Some(tip.clone()),
            head: app_head.clone(),
            changed: Some(vec!["opened.txt".to_owned()]),
            gate_holds: Vec::new(),
        }
    );
    let accepted = chat.accepted();
    assert_eq!(accepted.head_oid, canonical);
    assert_eq!(
        accepted.repositories,
        [("our-apps".to_owned(), app_head.clone())]
    );
    chat.await_try_and_merge();

    commit_in(
        &chat.apps.clone,
        "opened.txt",
        "written by someone else\n",
        "Land other work",
    );
    let landed = head_of(&chat.apps.clone);
    let (status, said) = chat.make_check();
    assert_eq!(status, Some(1), "{said}");
    assert!(
        said.contains("this chat's work in our-apps does not merge into our-apps's main"),
        "{said}"
    );
    assert!(
        said.contains(&format!("git -C {} merge {landed}", app_worktree.display())),
        "{said}"
    );
    assert!(said.contains("- `opened.txt`"), "{said}");
    // Take the conflicting change back, as a landing never would, and land
    // work that merges instead.
    run_git(&chat.apps.clone, &["reset", "-q", "--hard", &tip]);
    commit_in(
        &chat.apps.clone,
        "hello/landed.md",
        "landed\n",
        "Land other work",
    );
    let landed = head_of(&chat.apps.clone);

    // The refused gate withdrew the acceptance, which the host finds once it
    // has looked at the worktrees after the turn; a merge asked for before
    // then is answered that the chat is still looking.
    chat.headless.run_until_time_passes(
        "the host to look at the chat's worktrees after the refused gate",
        Duration::from_secs(1),
        |headless| {
            let shared = &headless.mutator.chats[index].shared;
            shared.candidate_action.is_none()
                && shared
                    .blocked_try_reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("has not passed the authoritative check"))
        },
    );
    // The identity a merge commit is made with, which the person's own Git
    // configuration gives every clone.
    run_git(&chat.apps.clone, &["config", "user.name", "Person"]);
    run_git(
        &chat.apps.clone,
        &["config", "user.email", "person@example.invalid"],
    );
    chat.headless
        .mutator
        .merge_into_chat(index, crate::MergeSource::Canonical);
    let worktree = app_worktree.clone();
    let identity = chat.identity.clone();
    chat.headless.run_until_time_passes(
        "the repository's branch to be merged into the chat's worktree there",
        Duration::from_secs(1),
        |_| test_git_status(&worktree, &["merge-base", "--is-ancestor", &landed, "HEAD"]).unwrap(),
    );
    assert!(app_worktree.join("hello/landed.md").is_file());
    assert!(app_worktree.join("opened.txt").is_file());
    assert_eq!(
        head_of(&chat.apps.clone),
        landed,
        "the clone's branch stays where it was"
    );
    chat.headless.run_until_time_passes(
        "the transcript to say what was merged where",
        Duration::from_secs(1),
        |headless| {
            super::hosted::projection(headless, &identity)
                .iter()
                .any(|(_, said)| {
                    said.contains(&format!(
                        "Merged our-apps's main at {} into this chat's our-apps worktree.",
                        crate::short_oid(&landed)
                    ))
                })
        },
    );
}
