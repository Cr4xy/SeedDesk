//! Hosted window tests beside the real merge-manager daemon (`frontend/headless/merge_manager.rs`),
//! covering the `mutator-shell` and `mutator-conversations` scenarios without a VM guest.

use super::*;
use crate::frontend::headless::hosted::PreviewBroker;
use crate::frontend::headless::{newest_exchanged, DeskFrame, HeadlessMutator};
use seeddesk_workflow::merge_manager_protocol::MERGE_MANAGER_PROTOCOL_VERSION;
use smithay_client_toolkit::seat::keyboard::Keysym;

/// How far the session's clock moves between two turns while a test waits
/// for something the manager's or the window's own timers bring about.
const STEP: Duration = Duration::from_millis(250);

fn codex_answer(said: &str) -> String {
    format!("Hello from Codex. You sent {said}.")
}

fn diagnostics_containing(fragment: &str) -> Vec<String> {
    crate::recorded_diagnostics()
        .into_iter()
        .filter(|line| line.contains(fragment))
        .collect()
}

fn index_of(headless: &HeadlessMutator, identity: &str) -> usize {
    headless
        .mutator
        .chats
        .iter()
        .position(|entry| entry.identity() == identity)
        .expect("the chat is listed")
}

fn chat_row(headless: &HeadlessMutator, identity: &str) -> ((f64, f64), crate::Area) {
    headless.chat_row_areas(identity)
}

fn select(headless: &mut HeadlessMutator, identity: &str) {
    let (row, _) = chat_row(headless, identity);
    headless.click(row);
    headless.run_until("the chat to open", |headless| {
        headless.mutator.active_chat == Some(index_of(headless, identity))
    });
    headless.focus();
}

/// Types `said` into the open chat and sends it; for a chat that has never
/// spoken, the first Enter prepares it and the empty second one sends it.
fn say(headless: &mut HeadlessMutator, identity: &str, said: &str, first: bool) {
    let users_before = users(headless, identity);
    headless.focus();
    headless.type_text(said);
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    if first {
        headless.press_key(Keysym::Return, None);
        headless.settle_filesystem();
    }
    let answer = codex_answer(said);
    headless.run_until_time_passes("the agent's answer", STEP, |headless| {
        let messages = open_chat_log(&headless.mutator.chat_store.log_path(identity))
            .ok()
            .flatten()
            .map(|log| log.messages)
            .unwrap_or_default();
        messages
            .iter()
            .filter(|message| message.speaker == Speaker::User)
            .count()
            == users_before + 1
            && newest_exchanged(&messages)
                .is_some_and(|message| message.speaker == Speaker::Agent && message.text == answer)
            && !headless.mutator.chats[index_of(headless, identity)].agent_is_running()
    });
    headless.settle_answered_host(identity, STEP);
}

fn users(headless: &HeadlessMutator, identity: &str) -> usize {
    open_chat_log(&headless.mutator.chat_store.log_path(identity))
        .ok()
        .flatten()
        .map(|log| {
            log.messages
                .iter()
                .filter(|message| message.speaker == Speaker::User)
                .count()
        })
        .unwrap_or(0)
}

fn codex_chat(headless: &mut HeadlessMutator) -> String {
    headless.focus();
    headless.click_area(crate::new_chat_button_area(headless.mutator.sidebar_width));
    headless.settle_filesystem();
    headless.press_key(Keysym::Return, None);
    headless.run_until("the new chat to be created", |headless| {
        headless.mutator.active_chat.is_some() && headless.filesystem_idle()
    });
    let identity = headless.mutator.chats[headless.mutator.active_chat.unwrap()]
        .identity()
        .to_owned();
    say(headless, &identity, "Smoke", true);
    identity
}

fn changed_pixels(before: &DeskFrame, after: &DeskFrame) -> usize {
    assert_eq!((before.width, before.height), (after.width, after.height));
    let mut changed = 0;
    for y in 0..before.height {
        for x in 0..before.width {
            if before.pixel(x, y) != after.pixel(x, y) {
                changed += 1;
            }
        }
    }
    changed
}

fn drawn(headless: &mut HeadlessMutator) -> DeskFrame {
    headless.mutator.frames.invalidate();
    headless.draw();
    headless.window_frame()
}

fn git_ok(directory: &Path, arguments: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .output()
        .is_ok_and(|output| output.status.success())
}

#[test]
fn a_window_starts_the_merge_manager_and_reads_its_entries() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless =
        HeadlessMutator::open_hosted_beside_merge_manager(temporary, repository.clone());
    let identity = codex_chat(&mut headless);
    headless.run_until_time_passes("the merge manager to come online", STEP, |headless| {
        let model = &headless.mutator.merge_manager_model;
        model.online && model.snapshot.is_some() && !model.entries.is_empty()
    });
    let snapshot = headless
        .mutator
        .merge_manager_model
        .snapshot
        .clone()
        .expect("the manager's snapshot");
    assert_eq!(snapshot.protocol_version, MERGE_MANAGER_PROTOCOL_VERSION);
    assert_eq!(
        snapshot.repository_root,
        fs::canonicalize(&repository).unwrap(),
        "the manager serves another repository"
    );
    let daemon = headless
        .mutator
        .merge_manager
        .child
        .as_ref()
        .map(std::process::Child::id)
        .expect("the window started the daemon itself");
    assert!(Path::new(&format!("/proc/{daemon}")).exists());
    let events = repository.join(".git/seeddesk/merge-manager/events.jsonl");
    assert!(
        fs::metadata(&events).is_ok_and(|events| events.len() > 0),
        "the manager keeps no durable history at {}; it said:\n{}",
        events.display(),
        headless.merge_manager_daemon().log()
    );

    let chat_view = drawn(&mut headless);
    let selected = diagnostics_containing("mutator_merge_manager_selected").len();
    headless.click_area(crate::merge_manager_button_area(
        headless.mutator.sidebar_width,
        headless.mutator.height,
        headless.mutator.settings.maintainer_mode,
    ));
    assert!(
        headless.mutator.manager_open,
        "the row opened no manager view"
    );
    assert_eq!(
        diagnostics_containing("mutator_merge_manager_selected").len(),
        selected + 1
    );
    let listed = drawn(&mut headless);
    assert!(
        changed_pixels(&chat_view, &listed) > 1_000,
        "the manager's view drew nothing the chat did not"
    );

    let x = f64::from(headless.mutator.sidebar_width + 200);
    let row = (0..headless.mutator.height)
        .map(f64::from)
        .find(|y| headless.mutator.manager_event_at((x, *y)) == Some(0))
        .expect("the list draws an entry");
    headless.click((x, row + 4.0));
    assert!(
        headless.mutator.manager_detail.is_some(),
        "pressing an entry opened nothing"
    );
    assert_eq!(
        diagnostics_containing("mutator_merge_manager_entry_opened").len(),
        1
    );
    let opened = drawn(&mut headless);
    assert!(
        changed_pixels(&listed, &opened) > 1_000,
        "the opened entry drew nothing the list did not"
    );
    headless.click_area(crate::manager_back_area(
        headless.mutator.sidebar_width,
        i32::try_from(headless.mutator.width).unwrap(),
        headless.mutator.content_top(),
    ));
    assert!(headless.mutator.manager_detail.is_none() && headless.mutator.manager_open);
    assert_eq!(
        diagnostics_containing("mutator_merge_manager_entry_closed").len(),
        1
    );
    let relisted = drawn(&mut headless);
    assert!(
        changed_pixels(&opened, &relisted) > 1_000,
        "Back did not bring the list back"
    );

    select(&mut headless, &identity);
    assert!(
        !headless.mutator.manager_open,
        "a chat's row left the manager open"
    );
}

#[test]
fn an_archived_chat_is_reclaimed_beside_the_merge_manager_and_restored_from_its_branch() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless =
        HeadlessMutator::open_hosted_beside_merge_manager(temporary, repository.clone());
    let store = headless.mutator.chat_store.clone();
    let identity = codex_chat(&mut headless);
    let index = index_of(&headless, &identity);
    // A new chat works in its workspace until its agent opens a worktree,
    // which is what creates the branch a restore recreates it from.
    say(&mut headless, &identity, "OpenWorktree SeedDesk", false);
    headless.run_until(
        "the window to learn the chat's worktree is open",
        |headless| {
            headless.mutator.chats[index_of(headless, &identity)]
                .shared
                .worktree_open
        },
    );
    let directory = headless.mutator.chats[index].shared.directory.clone();
    let worktree = headless.mutator.chats[index].shared.worktree.clone();
    let branch = format!("mutator/{identity}/chat-1");
    let host = headless.hosted().host_pid(&identity).expect("a host");
    assert!(worktree.is_dir());
    assert_eq!(worktree, directory.join("SeedDesk"));
    // Cleanup asks for fresh deletion authority once the chat is archived;
    // an active chat only needs the manager's ordinary connected snapshot.
    headless.run_until_time_passes("the merge manager to come online", STEP, |headless| {
        let model = &headless.mutator.merge_manager_model;
        model.online && model.snapshot.is_some()
    });

    // The row's own control archives it. The window asks first only while it
    // still sees the turn working, which a moment of its own clock settles.
    let archived = format!("mutator_chat_archived chat={identity}");
    headless.run_until_time_passes("the chat to be archived", STEP, |headless| {
        if headless.mutator.window_question.is_some() {
            let asked = diagnostics_containing(&format!(
                "mutator_archive_confirmation_requested chat={identity} reasons="
            ));
            assert!(
                asked
                    .iter()
                    .all(|line| line.trim_end().ends_with("reasons=working")),
                "archiving a settled chat asked first: {asked:?}"
            );
            headless.press_key(Keysym::Escape, None);
            return false;
        }
        if !diagnostics_containing(&archived).is_empty() {
            return true;
        }
        if headless.mutator.chats[index_of(headless, &identity)]
            .chat
            .archived
        {
            // The UI already accepted the press and hid its row. Let the
            // queued writer publish the archive before testing its diagnostic;
            // another click cannot target a row that no longer exists.
            return false;
        }
        let (_, control) = chat_row(headless, &identity);
        headless.click_area(control);
        false
    });
    headless.settle_filesystem();
    assert!(store.read_chat_archived(&identity));
    assert!(store
        .directory
        .join(format!("{identity}.archived"))
        .is_file());

    headless.run_until_time_passes(
        "the archived chat's host to retire and its checkout to be reclaimed",
        STEP,
        |headless| {
            headless.hosted().host_pid(&identity).is_none()
                && !diagnostics_containing(&format!(
                    "mutator_archived_workspace_cleaned chat={identity}"
                ))
                .is_empty()
        },
    );
    assert_eq!(
        diagnostics_containing(&format!(
            "mutator_archived_chat_host_retired chat={identity}"
        ))
        .len(),
        1
    );
    assert!(
        !Path::new(&format!("/proc/{host}")).exists() || {
            let stat = fs::read_to_string(format!("/proc/{host}/stat")).unwrap_or_default();
            stat.contains(") Z ")
        }
    );
    assert!(
        !directory.exists(),
        "the archived chat's workspace survived its reclaim"
    );
    assert!(
        git_ok(
            &repository,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}")
            ]
        ),
        "reclaiming the checkout took the chat's branch"
    );
    assert!(fs::metadata(store.log_path(&identity)).is_ok_and(|log| log.len() > 0));

    headless.click_area(crate::archive_toggle_area(
        headless.mutator.sidebar_width,
        headless.mutator.height,
        headless.mutator.settings.maintainer_mode,
    ));
    assert!(headless.mutator.archive_open);
    // Reclaim may still be finishing under the chat's lifecycle claim (flake hunt report #0002), so
    // restore is stored immediately and the cleanup holder applies it to the marker on release.
    let (_, control) = chat_row(&headless, &identity);
    headless.click_area(control);
    headless.settle_filesystem();
    assert!(
        !store.read_chat_archived(&identity),
        "the restore was not stored"
    );
    assert!(
        !headless.mutator.chats[index_of(&headless, &identity)]
            .chat
            .archived
    );
    headless.run_until_time_passes("the restore to reach the archive marker", STEP, |_| {
        !store
            .directory
            .join(format!("{identity}.archived"))
            .exists()
    });
    headless.click_area(crate::archive_toggle_area(
        headless.mutator.sidebar_width,
        headless.mutator.height,
        headless.mutator.settings.maintainer_mode,
    ));
    assert!(!headless.mutator.archive_open);

    select(&mut headless, &identity);
    say(&mut headless, &identity, "Restored", false);
    let restored = headless.hosted().host_pid(&identity).expect("a new host");
    assert_ne!(restored, host);
    assert!(worktree.is_dir(), "the restored chat has no worktree");
    let head = std::process::Command::new("git")
        .arg("-C")
        .arg(&worktree)
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .expect("read the checkout's branch");
    assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), branch);
    assert_eq!(
        headless.hosted().provider_inputs(),
        ["Smoke", "OpenWorktree SeedDesk", "Restored"],
        "the restored chat's agent was handed more than the new message"
    );
    assert!(
        headless.hosted().host_diagnostics().lines().any(|line| line
            .starts_with(&format!("mutator_chat_resumed chat={identity} "))
            && line.contains("conversation=resumed")),
        "the restored chat was not resumed on its recorded conversation"
    );
}

#[test]
fn a_chat_s_asset_repository_commit_is_merged_landed_and_pushed() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = repository_with_an_accepting_gate(&[]);
    let head_of = |checkout: &Path| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(checkout)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("read a commit");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let canonical = head_of(&repository);
    let mut headless =
        HeadlessMutator::open_hosted_beside_a_landing_merge_manager(temporary, repository.clone());
    let _broker = PreviewBroker::for_hosted(headless.hosted(), crate::GENERATION_CONTROL_VERSION);
    headless
        .mutator
        .settings_store
        .set_push_landed_work_to_origin(true)
        .unwrap();
    assert_eq!(
        crate::gate::probe_broker_identity().unwrap(),
        "hosted-preview-broker",
        "the window must query its owned fixture before any child host starts",
    );
    let fixture = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::under_home(
        &headless.hosted().home,
    );
    let apps = fixture.add(
        "our-apps",
        &[
            ("hello/seeddesk-app.toml", "id = \"hello\"\n"),
            ("hello/src/main.rs", "fn main() {}\n"),
        ],
    );
    let started = head_of(&apps.clone);
    let identity = codex_chat(&mut headless);
    headless.switch_auto_merge_on(&identity);
    say(
        &mut headless,
        &identity,
        "OpenWorktree our-apps and commit",
        false,
    );
    let index = index_of(&headless, &identity);
    let worktree = headless.mutator.chats[index]
        .shared
        .directory
        .join("our-apps");
    let committed = head_of(&worktree);
    assert_ne!(committed, started, "the agent committed in our-apps");
    make_check(&mut headless, &identity);

    headless.run_until_time_passes("the app work to land", STEP, |headless| {
        let snapshot = headless.mutator.merge_manager_model.snapshot.as_deref();
        // A blocked manager waits for a person, so it is a failure now rather
        // than once the hang guard runs out.
        if let Some(seeddesk_workflow::merge_manager_protocol::ManagerPhase::Blocked {
            reason,
            ..
        }) = snapshot.map(|snapshot| &snapshot.phase)
        {
            panic!(
                "the merge manager blocked: {reason}\n{}",
                headless.merge_manager_daemon().log()
            );
        }
        snapshot.is_some_and(|snapshot| {
            snapshot.proposals.iter().any(|proposal| {
                crate::manager::chat_identity_in_proposal(&proposal.chat_id)
                    == Some(identity.as_str())
                    && matches!(
                        proposal.status,
                        seeddesk_workflow::merge_manager_protocol::ProposalStatus::Landed { .. }
                    )
            })
        })
    });
    let snapshot = headless
        .mutator
        .merge_manager_model
        .snapshot
        .clone()
        .expect("the manager's snapshot");
    let proposal = snapshot
        .proposals
        .iter()
        .find(|proposal| {
            crate::manager::chat_identity_in_proposal(&proposal.chat_id) == Some(identity.as_str())
        })
        .expect("the chat's proposal");
    assert_eq!(
        proposal.status,
        seeddesk_workflow::merge_manager_protocol::ProposalStatus::Landed {
            canonical_oid: canonical.clone()
        },
        "{}",
        headless.merge_manager_daemon().log()
    );
    assert_eq!(
        proposal.commit_oid, canonical,
        "SeedDesk's side is canonical"
    );
    assert!(proposal.hot_reloadable && proposal.approved_unix_ms.is_some());
    assert_eq!(proposal.repositories.len(), 1);
    assert_eq!(proposal.repositories[0].name, "our-apps");
    assert_eq!(proposal.repositories[0].commit_oid, committed);
    assert_eq!(
        proposal.repositories[0].base_oid.as_deref(),
        Some(started.as_str())
    );

    assert_eq!(head_of(&apps.clone), committed);
    assert_eq!(head_of(&repository), canonical);
    headless.run_until_time_passes("the landed branch to be pushed", STEP, |_| {
        let remote = std::process::Command::new("git")
            .arg("-C")
            .arg(&apps.clone)
            .args(["ls-remote", "origin", "refs/heads/main"])
            .output()
            .expect("ask the remote");
        String::from_utf8_lossy(&remote.stdout).starts_with(&committed)
    });
}

fn head_of(checkout: &Path) -> String {
    test_git_stdout(checkout, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned()
}

fn commit_all(checkout: &Path, message: &str) {
    run_git(checkout, &["add", "-A"]);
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

fn repository_with_an_accepting_gate(extra: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let (temporary, repository) = test_repository_with_providers();
    seeddesk_atomic_file::write(
        repository.join("Makefile"),
        "check flake-gate:\n\
         \t@mkdir -p target/seeddesk-app-preview-catalog/seeddesk-app-catalog\n\
         \t@cp fixture-app-catalog.json target/seeddesk-app-preview-catalog/seeddesk-app-catalog/catalog.json\n\
         \t@echo app-gate-fixture-completed\n",
    )
    .unwrap();
    // A successful app gate hands its catalog to the protected proof.
    seeddesk_atomic_file::write(repository.join("fixture-app-catalog.json"), "{}\n").unwrap();
    for (path, contents) in extra {
        let path = repository.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, contents).unwrap();
    }
    commit_all(&repository, "an accepting gate");
    (temporary, repository)
}

fn make_check(headless: &mut HeadlessMutator, identity: &str) {
    let record = crate::frontend::headless::hosted::ProviderDoubles::input_log(
        &headless.hosted().home,
        Backend::Codex,
    )
    .with_file_name("seeddesk-mutator-make-check");
    let _ = fs::remove_file(&record);
    say(headless, identity, "MakeCheck", false);
    let outcome: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&record).expect("make check's outcome")).unwrap();
    assert_eq!(outcome["status"], 0, "{}", outcome["output"]);
}

fn proposal_of(
    headless: &HeadlessMutator,
    identity: &str,
) -> Option<seeddesk_workflow::merge_manager_protocol::ProposalRecord> {
    headless
        .mutator
        .merge_manager_model
        .snapshot
        .as_deref()?
        .proposals
        .iter()
        .find(|proposal| {
            crate::manager::chat_identity_in_proposal(&proposal.chat_id) == Some(identity)
        })
        .cloned()
}

fn try_and_approve(
    headless: &mut HeadlessMutator,
    identity: &str,
) -> seeddesk_workflow::merge_manager_protocol::ProposalRecord {
    let index = index_of(headless, identity);
    let failures = |headless: &HeadlessMutator| {
        headless.mutator.chats[index]
            .chat
            .messages
            .iter()
            .filter(|message| message.speaker == Speaker::Failure)
            .map(|message| message.text.clone())
            .collect::<Vec<_>>()
    };
    let earlier = failures(headless).len();
    let refuse_failures = |headless: &HeadlessMutator| {
        if let Some(failure) = failures(headless).get(earlier) {
            panic!(
                "the window reported a failure: {failure}\n{}",
                headless.merge_manager_daemon().log()
            );
        }
    };
    let offered = |headless: &HeadlessMutator, action: CandidateAction| {
        refuse_failures(headless);
        headless.mutator.chats[index].candidate_action() == Some(action)
    };
    // The host reads the chat's worktrees again on its refresh cadence,
    // which runs on the session's clock.
    headless.run_until_time_passes("the window to offer Try this version", STEP, |headless| {
        offered(headless, CandidateAction::Try)
    });
    // The offer and the host's mutation fence are separate observations.
    // Finish the host's file checks before sending either revision-bound press.
    headless.settle_answered_host(identity, STEP);
    let control = crate::header_action_area(headless.mutator.sidebar_width, headless.mutator.width);
    headless.focus();
    headless.draw();
    headless.click_area(control);
    headless.run_until_time_passes(
        "the preview to run and Approve to be offered",
        STEP,
        |headless| offered(headless, CandidateAction::Approve),
    );
    headless.settle_answered_host(identity, STEP);
    headless.draw();
    headless.click_area(control);
    headless.run_until_time_passes("the merge manager to take the approval", STEP, |headless| {
        refuse_failures(headless);
        proposal_of(headless, identity).is_some_and(|proposal| proposal.approved_unix_ms.is_some())
    });
    proposal_of(headless, identity).expect("the chat's proposal")
}

#[test]
fn a_preview_of_one_asset_repository_s_apps_is_approved_and_landed() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = repository_with_an_accepting_gate(&[]);
    let canonical = head_of(&repository);
    let mut headless =
        HeadlessMutator::open_hosted_beside_a_landing_merge_manager(temporary, repository.clone());
    let _broker = PreviewBroker::for_hosted(headless.hosted(), crate::GENERATION_CONTROL_VERSION);
    let fixture = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::under_home(
        &headless.hosted().home,
    );
    let apps = fixture.add(
        "our-apps",
        &[
            ("hello/seeddesk-app.toml", "id = \"hello\"\n"),
            ("hello/src/main.rs", "fn main() {}\n"),
        ],
    );
    let identity = codex_chat(&mut headless);
    say(
        &mut headless,
        &identity,
        "OpenWorktree our-apps and commit",
        false,
    );
    let worktree = headless.mutator.chats[index_of(&headless, &identity)]
        .shared
        .directory
        .join("our-apps");
    let committed = head_of(&worktree);
    make_check(&mut headless, &identity);

    let proposal = try_and_approve(&mut headless, &identity);
    assert_eq!(
        proposal.commit_oid, canonical,
        "SeedDesk's side is canonical"
    );
    assert_eq!(proposal.repositories.len(), 1);
    assert_eq!(proposal.repositories[0].commit_oid, committed);
    assert!(proposal.hot_reloadable && !proposal.approved_unreviewed);
    assert_eq!(
        proposal.approval_candidate_id.as_deref(),
        Some(crate::application_preview_id(&canonical, &["hello".to_owned()]).as_str()),
        "the approval names the exact preview"
    );
    assert!(proposal.approval_activation_token.is_some());

    headless.run_until_time_passes("the approved work to land", STEP, |headless| {
        proposal_of(headless, &identity).is_some_and(|proposal| {
            matches!(
                proposal.status,
                seeddesk_workflow::merge_manager_protocol::ProposalStatus::Landed { .. }
            )
        })
    });
    assert_eq!(head_of(&apps.clone), committed);
    assert_eq!(head_of(&repository), canonical);
}

#[test]
fn a_moved_out_app_s_preview_is_approved() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = repository_with_an_accepting_gate(&[
        ("apps/mover/seeddesk-app.toml", "id = \"mover\"\n"),
        ("apps/mover/src/main.rs", "fn main() {}\n"),
    ]);
    let mut headless =
        HeadlessMutator::open_hosted_beside_a_landing_merge_manager(temporary, repository.clone());
    let _broker = PreviewBroker::for_hosted(headless.hosted(), crate::GENERATION_CONTROL_VERSION);
    let fixture = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::under_home(
        &headless.hosted().home,
    );
    fixture.add("our-apps", &[("README.md", "apps\n")]);
    let identity = codex_chat(&mut headless);
    say(&mut headless, &identity, "OpenWorktree SeedDesk", false);
    say(&mut headless, &identity, "OpenWorktree our-apps", false);
    let directory = headless.mutator.chats[index_of(&headless, &identity)]
        .shared
        .directory
        .clone();

    let seeddesk = directory.join("SeedDesk");
    let app_worktree = directory.join("our-apps");
    run_git(&seeddesk, &["rm", "-q", "-r", "apps/mover"]);
    commit_all(&seeddesk, "Move mover out of SeedDesk");
    for (path, contents) in [
        ("mover/seeddesk-app.toml", "id = \"mover\"\n"),
        ("mover/src/main.rs", "fn main() {}\n"),
    ] {
        let path = app_worktree.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, contents).unwrap();
    }
    commit_all(&app_worktree, "Move mover in");
    let (moved_out, moved_in) = (head_of(&seeddesk), head_of(&app_worktree));
    make_check(&mut headless, &identity);

    let proposal = try_and_approve(&mut headless, &identity);
    assert_eq!(proposal.commit_oid, moved_out);
    assert_eq!(proposal.repositories.len(), 1);
    assert_eq!(proposal.repositories[0].commit_oid, moved_in);
    assert!(proposal.hot_reloadable && !proposal.approved_unreviewed);
    assert_eq!(
        proposal.approval_candidate_id.as_deref(),
        Some(crate::application_preview_id(&moved_out, &["mover".to_owned()]).as_str()),
        "the approval names the exact preview"
    );
}

fn remote_main(clone: &Path) -> Option<String> {
    let listed = test_git_stdout(clone, &["ls-remote", "origin", "refs/heads/main"]).unwrap();
    listed.split_whitespace().next().map(ToOwned::to_owned)
}

#[test]
fn a_moved_out_app_lands_as_the_first_commit_of_an_empty_repository() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = repository_with_an_accepting_gate(&[
        ("apps/mover/seeddesk-app.toml", "id = \"mover\"\n"),
        ("apps/mover/src/main.rs", "fn main() {}\n"),
    ]);
    let mut headless =
        HeadlessMutator::open_hosted_beside_a_landing_merge_manager(temporary, repository.clone());
    let _broker = PreviewBroker::for_hosted(headless.hosted(), crate::GENERATION_CONTROL_VERSION);
    headless
        .mutator
        .settings_store
        .set_push_landed_work_to_origin(true)
        .unwrap();
    let fixture = crate::workspace::app_worktrees_tests::AssetRepositoryFixture::under_home(
        &headless.hosted().home,
    );
    let apps = fixture.add("our-apps", &[]);
    assert_eq!(crate::existing_commit(&apps.clone, "HEAD").unwrap(), None);
    assert_eq!(remote_main(&apps.clone), None);
    let identity = codex_chat(&mut headless);
    say(&mut headless, &identity, "OpenWorktree SeedDesk", false);
    say(&mut headless, &identity, "OpenWorktree our-apps", false);
    let directory = headless.mutator.chats[index_of(&headless, &identity)]
        .shared
        .directory
        .clone();

    let seeddesk = directory.join("SeedDesk");
    let app_worktree = directory.join("our-apps");
    run_git(&seeddesk, &["rm", "-q", "-r", "apps/mover"]);
    commit_all(&seeddesk, "Move mover out of SeedDesk");
    for (path, contents) in [
        ("mover/seeddesk-app.toml", "id = \"mover\"\n"),
        ("mover/src/main.rs", "fn main() {}\n"),
    ] {
        let path = app_worktree.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, contents).unwrap();
    }
    commit_all(&app_worktree, "Move mover in");
    let (moved_out, moved_in) = (head_of(&seeddesk), head_of(&app_worktree));
    assert_eq!(
        test_git_stdout(&app_worktree, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap()
            .trim(),
        moved_in,
        "the repository's first commit has no parent"
    );
    make_check(&mut headless, &identity);

    let proposal = try_and_approve(&mut headless, &identity);
    assert_eq!(proposal.commit_oid, moved_out);
    assert_eq!(proposal.repositories.len(), 1);
    assert_eq!(proposal.repositories[0].commit_oid, moved_in);
    assert_eq!(
        proposal.repositories[0].base_oid, None,
        "the repository had no commit to start on"
    );

    headless.run_until_time_passes("the move to land", STEP, |headless| {
        // A blocked manager waits for a person, so it is a failure now rather
        // than once the hang guard runs out.
        if let Some(seeddesk_workflow::merge_manager_protocol::ManagerPhase::Blocked {
            reason,
            ..
        }) = headless
            .mutator
            .merge_manager_model
            .snapshot
            .as_deref()
            .map(|snapshot| &snapshot.phase)
        {
            panic!(
                "the merge manager blocked: {reason}\n{}",
                headless.merge_manager_daemon().log()
            );
        }
        proposal_of(headless, &identity).is_some_and(|proposal| {
            matches!(
                proposal.status,
                seeddesk_workflow::merge_manager_protocol::ProposalStatus::Landed { .. }
            )
        })
    });
    let seeddesk_workflow::merge_manager_protocol::ProposalStatus::Landed { canonical_oid } =
        proposal_of(&headless, &identity).unwrap().status
    else {
        unreachable!("the proposal landed");
    };

    assert_eq!(head_of(&repository), canonical_oid);
    assert!(
        git_ok(
            &repository,
            &["merge-base", "--is-ancestor", &moved_out, &canonical_oid]
        ),
        "canonical holds the commit that moved mover out\n{}",
        headless.merge_manager_daemon().log()
    );
    assert!(!repository.join("apps/mover").exists());

    assert_eq!(
        checkout_git_stdout(
            &apps.clone,
            &["symbolic-ref", "--short", "HEAD"],
            "read the clone's branch"
        )
        .unwrap()
        .trim(),
        "main"
    );
    assert_eq!(head_of(&apps.clone), moved_in);
    assert!(apps.clone.join("mover/seeddesk-app.toml").is_file());

    // Once the push releases the clone, the manager retires integration and drops the landing hold,
    // and the clone's next fetch sees the upstream commit.
    let landing_held = |locations| {
        seeddesk_asset_repositories::holds::holds(locations, &apps.name)
            .unwrap()
            .iter()
            .any(|hold| {
                hold.record.as_ref().is_some_and(|record| {
                    record.kind == seeddesk_asset_repositories::holds::HoldKind::Landing
                })
            })
    };
    headless.run_until_time_passes(
        "the integration and its landing hold to retire",
        STEP,
        |headless| {
            headless
                .mutator
                .merge_manager_model
                .snapshot
                .as_deref()
                .is_some_and(|snapshot| snapshot.integration.repositories.is_empty())
                && !landing_held(&fixture.locations)
        },
    );
    assert_eq!(remote_main(&apps.clone), Some(moved_in.clone()));
    let fetch_due = u64::try_from(crate::asset_repositories::FETCH_INTERVAL.as_millis()).unwrap();
    crate::asset_repositories::keep_clones(
        &fixture.locations,
        None,
        crate::now_unix_ms() + fetch_due,
    );
    assert_eq!(
        crate::existing_commit(&apps.clone, "refs/remotes/origin/main").unwrap(),
        Some(moved_in.clone())
    );
    let status = seeddesk_asset_repositories::status::read(&fixture.locations).unwrap();
    let repository_status = &status.repositories[&apps.name];
    assert_eq!(
        repository_status.upstream.as_deref(),
        Some(moved_in.as_str()),
        "the Asset Repositories page reads the fetched commit"
    );
    assert!(
        repository_status
            .reports
            .get(seeddesk_asset_repositories::landing::PUSH_REPORT)
            .is_some_and(|report| !report.failed),
        "the Asset Repositories page says the landed work was pushed: {repository_status:?}"
    );
}

#[test]
fn a_dependency_approval_question_lands_on_press_without_a_second_gate() {
    use std::os::unix::fs::PermissionsExt;

    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = repository_with_an_accepting_gate(&[
        ("apps/hello/seeddesk-app.toml", "id = \"hello\"\n"),
        ("apps/hello/src/main.rs", "fn main() {}\n"),
    ]);
    let sha = "a".repeat(64);
    let judge_script = temporary.path().join("dependency-judge");
    let judge_json = serde_json::json!({
        "schema": 1,
        "releases": [{
            "kind": "young_release",
            "ecosystem": "crates.io",
            "name": "pin-project-lite",
            "version": "0.2.19",
            "sha256": sha,
            "reason": "Fixes withdrawn release.",
            "eligible_date": "2027-01-01",
            "listed": true,
            "criteria": []
        }],
        "refusals": []
    });
    seeddesk_atomic_file::write(
        &judge_script,
        format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{judge_json}'\n"),
    )
    .unwrap();
    fs::set_permissions(&judge_script, fs::Permissions::from_mode(0o755)).unwrap();

    let gate_counter = temporary.path().join("merge-manager-gate-runs.log");
    let mut headless =
        HeadlessMutator::open_hosted_beside_a_landing_merge_manager_with_dependency_judge(
            temporary,
            repository.clone(),
            &judge_script,
        );
    let _broker = PreviewBroker::for_hosted(headless.hosted(), crate::GENERATION_CONTROL_VERSION);
    let approvals_csv =
        seeddesk_core::sandbox::dependency_approvals_path_in(&headless.hosted().home)
            .join("young-release-approvals.csv");

    let identity = codex_chat(&mut headless);
    say(&mut headless, &identity, "OpenWorktree SeedDesk", false);
    let seeddesk = headless.mutator.chats[index_of(&headless, &identity)]
        .shared
        .directory
        .join("SeedDesk");
    seeddesk_atomic_file::write(
        seeddesk.join("apps/hello/src/main.rs"),
        "fn main() { let _ = 1; }\n",
    )
    .unwrap();
    commit_all(&seeddesk, "dependency test commit");
    let committed = head_of(&seeddesk);
    make_check(&mut headless, &identity);

    let proposal = try_and_approve(&mut headless, &identity);
    assert_eq!(proposal.commit_oid, committed);

    headless.run_until_time_passes(
        "the merge manager to hold on dependency approval",
        STEP,
        |headless| {
            if let Some(seeddesk_workflow::merge_manager_protocol::ManagerPhase::Blocked {
                reason,
                ..
            }) = headless
                .mutator
                .merge_manager_model
                .snapshot
                .as_deref()
                .map(|snapshot| &snapshot.phase)
            {
                panic!(
                    "the merge manager blocked instead of holding on dependency approval: {reason}\n{}",
                    headless.merge_manager_daemon().log()
                );
            }
            headless
                .mutator
                .merge_manager_model
                .dependency_approval()
                .is_some_and(|question| question.holding && question.releases.len() == 1)
        },
    );
    let gate_runs_before_approve = fs::read_to_string(&gate_counter)
        .map(|text| text.lines().count())
        .unwrap_or(0);
    assert!(
        gate_runs_before_approve >= 1,
        "expected the merge manager gate to have run before holding on dependency approval"
    );

    headless.focus();
    headless.click_area(crate::merge_manager_button_area(
        headless.mutator.sidebar_width,
        headless.mutator.height,
        headless.mutator.settings.maintainer_mode,
    ));
    assert!(
        headless.mutator.manager_open,
        "Merge Manager view should open"
    );
    headless.draw();
    let question = headless
        .mutator
        .merge_manager_model
        .dependency_approval()
        .cloned()
        .expect("dependency approval question open");
    let layout = crate::manager_dependency_layout(
        headless.mutator.sidebar_width,
        headless.mutator.width as i32,
        headless.mutator.content_page_height() as i32,
        headless.mutator.content_top(),
        &question,
    );
    let approve_area = layout.rows[0]
        .approve
        .expect("listed release has Approve button");
    headless.click_area(approve_area);

    headless.run_until_time_passes(
        "the approved dependency landing to finish without a second gate",
        STEP,
        |headless| {
            if let Some(seeddesk_workflow::merge_manager_protocol::ManagerPhase::Blocked {
                reason,
                ..
            }) = headless
                .mutator
                .merge_manager_model
                .snapshot
                .as_deref()
                .map(|snapshot| &snapshot.phase)
            {
                panic!(
                    "the merge manager blocked after dependency approval: {reason}\n{}",
                    headless.merge_manager_daemon().log()
                );
            }
            proposal_of(headless, &identity).is_some_and(|proposal| {
                matches!(
                    proposal.status,
                    seeddesk_workflow::merge_manager_protocol::ProposalStatus::Landed { .. }
                )
            })
        },
    );
    assert_eq!(head_of(&repository), committed);
    let csv_contents = fs::read_to_string(&approvals_csv).unwrap();
    assert!(
        csv_contents.starts_with("ecosystem,name,version,sha256,approved_at\n"),
        "{csv_contents}"
    );
    assert!(
        csv_contents.contains(&format!("crates.io,pin-project-lite,0.2.19,{sha},")),
        "{csv_contents}"
    );
    let gate_runs = fs::read_to_string(&gate_counter)
        .map(|text| text.lines().count())
        .unwrap_or(0);
    assert_eq!(
        gate_runs, gate_runs_before_approve,
        "expected no second gate or preflight run after approving the dependency release (before={gate_runs_before_approve}, after={gate_runs})"
    );
}
