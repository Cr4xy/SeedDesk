//! Headless whole-conversation tests on real chat hosts and the Codex double (see
//! `frontend/headless/hosted.rs`). Covers window, host, provider, and durable-record invariants
//! from VM suites; controller start/stop, VT switches, cgroup roles, and pixels stay in VM tests.

use super::*;
use crate::frontend::headless::{newest_exchanged, HeadlessMutator, URI_LIST_MIME_TYPE};
use crate::questions::QuestionCard;

pub(super) fn codex_answer(said: &str) -> String {
    format!("Hello from Codex. You sent {said}.")
}

pub(super) fn transcript(headless: &HeadlessMutator, identity: &str) -> Vec<serde_json::Value> {
    let path = headless.mutator.chat_store.log_path(identity);
    transcript_records(&path)
}

pub(super) fn transcript_records(path: &Path) -> Vec<serde_json::Value> {
    fs::read(path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .split_inclusive(|byte| *byte == b'\n')
        // The real recorder may be midway through write_all. Its trailing
        // bytes are unpublished, including a partly written UTF-8 character.
        .filter(|line| line.last() == Some(&b'\n'))
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        .map(|line| serde_json::from_slice(line).expect("a transcript record"))
        .collect()
}

pub(super) fn texts(records: &[serde_json::Value], kind: &str) -> Vec<String> {
    records
        .iter()
        .filter(|record| record["kind"] == kind)
        .map(|record| record["text"].as_str().expect("a text").to_owned())
        .collect()
}

pub(super) fn parent_of(pid: u32) -> u32 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).expect("a live process");
    let after_name = &stat[stat.rfind(')').expect("a process name") + 2..];
    after_name
        .split_whitespace()
        .nth(1)
        .expect("a parent pid")
        .parse()
        .expect("a numeric parent pid")
}

/// The children of `pid`, or none once it has exited: a process tree read
/// while it runs may lose a short-lived member between two reads.
pub(super) fn children_of(pid: u32) -> Vec<u32> {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .filter_map(Result::ok)
        .map(|task| fs::read_to_string(task.path().join("children")).unwrap_or_default())
        .flat_map(|children| {
            children
                .split_whitespace()
                .map(|child| child.parse::<u32>().expect("a child pid"))
                .collect::<Vec<_>>()
        })
        .collect()
}

pub(super) fn descendants_of(pid: u32) -> Vec<u32> {
    let mut found = Vec::new();
    let mut frontier = vec![pid];
    while let Some(parent) = frontier.pop() {
        for child in children_of(parent) {
            found.push(child);
            frontier.push(child);
        }
    }
    found
}

pub(super) fn provider_pid(headless: &HeadlessMutator, identity: &str) -> u32 {
    let host = headless
        .hosted()
        .host_pid(identity)
        .expect("a running host");
    provider_pid_of(host).expect("the host runs the provider double")
}

pub(super) fn provider_pid_of(host: u32) -> Option<u32> {
    descendants_of(host).into_iter().find(|pid| {
        fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| {
            let mut arguments = cmdline.split(|byte| *byte == 0);
            // Bubblewrap's mount arguments name the same source file. Only
            // the Python interpreter is the provider inside that sandbox.
            arguments.next().is_some_and(|program| {
                Path::new(std::str::from_utf8(program).unwrap_or_default())
                    .file_name()
                    .is_some_and(|name| name == "python3")
            }) && arguments.any(|argument| {
                Path::new(std::str::from_utf8(argument).unwrap_or_default())
                    .file_name()
                    .is_some_and(|name| name == "fake_codex.py")
            })
        })
    })
}

pub(super) fn projection(headless: &HeadlessMutator, identity: &str) -> Vec<(Speaker, String)> {
    let path = headless.mutator.chat_store.log_path(identity);
    open_chat_log(&path)
        .expect("read the chat's log")
        .expect("the chat has a log")
        .messages
        .into_iter()
        .map(|message| (message.speaker, message.text))
        .collect()
}

pub(super) fn picker_codex_model() -> AgentModel {
    AgentModel::first_offered(Backend::Codex)
}

/// What one turn of the Codex double costs on [`picker_codex_model`]: it
/// reports 10,000 input tokens — 6,000 of them cached — and 1,000 output
/// tokens.
pub(super) fn codex_turn_usd() -> f64 {
    let rates = picker_codex_model()
        .token_rates()
        .expect("a Codex model is priced");
    (4000.0 * rates.input + 6000.0 * rates.cached_input + 1000.0 * rates.output) / 1e6
}

pub(super) fn new_codex_chat(headless: &mut HeadlessMutator) -> (usize, String) {
    headless.focus();
    headless.click_area(crate::new_chat_button_area(headless.mutator.sidebar_width));
    headless.settle_filesystem();
    let grid = headless.mutator.picker_grid();
    assert_eq!(
        headless.mutator.picker,
        Some(grid.first()),
        "New chat offered no picker"
    );
    let (rows, columns) = grid
        .cell(PickerChoice::Single(picker_codex_model()))
        .expect("the picker offers the Codex model");
    for _ in 0..rows {
        headless.press_key(Keysym::Down, None);
    }
    for _ in 0..columns {
        headless.press_key(Keysym::Right, None);
    }
    assert_eq!(
        headless.mutator.picker,
        Some(PickerChoice::Single(picker_codex_model()))
    );
    headless.press_key(Keysym::Return, None);
    headless.run_until("the new chat to be created", |headless| {
        headless.mutator.active_chat.is_some() && headless.mutator.workers.filesystem.is_idle()
    });
    let index = headless.mutator.active_chat.expect("the new chat is open");
    let identity = headless.mutator.chats[index].identity().to_owned();
    (index, identity)
}

#[track_caller]
pub(super) fn say_in_chat(headless: &mut HeadlessMutator, identity: &str, text: &str) -> usize {
    // Pressing the row of the chat already open starts renaming it, so only
    // select another chat (or one whose record has not settled yet).
    let already_active = headless
        .mutator
        .active_chat
        .and_then(|active| headless.mutator.chats.get(active))
        .is_some_and(|entry| {
            entry.identity() == identity
                && !matches!(
                    entry.shared.liveness,
                    SharedLiveness::PreparedChatPending { .. }
                )
        });
    if !already_active {
        select(headless, identity);
    }
    headless.focus();
    headless.type_text(text);
    headless.press_key(Keysym::Return, None);
    await_message_taken(headless, identity, text);
    headless.chat_index_of(identity)
}

#[track_caller]
pub(super) fn continuations_from(headless: &HeadlessMutator, marker: &str) -> Vec<String> {
    headless
        .hosted()
        .provider_input_log()
        .split(marker)
        .skip(1)
        .map(str::to_owned)
        .collect()
}

#[track_caller]
pub(super) fn codex_tool_record_path(headless: &HeadlessMutator, file_name: &str) -> PathBuf {
    crate::frontend::headless::hosted::ProviderDoubles::input_log(
        &headless.hosted().home,
        Backend::Codex,
    )
    .with_file_name(file_name)
}

#[track_caller]
fn send_opening(headless: &mut HeadlessMutator, index: usize, text: &str, expected_answer: &str) {
    headless.type_text(text);
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    send_and_await(headless, index, expected_answer);
}

/// Direct Cargo and Test Jobs both run this nested provider. The runtime
/// replaces inherited compiler state, and sealing replaces the runtime's
/// /tmp again, so all state still names real private directories here.
#[test]
fn a_hosted_provider_uses_private_toolchain_homes_after_sealing() {
    seeddesk_test_seal::seal_test!();
    for variable in [
        "CARGO_HOME",
        "RUSTUP_HOME",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
    ] {
        let state = PathBuf::from(std::env::var_os(variable).expect("isolated state"));
        assert!(
            state.starts_with(seeddesk_test_seal::SEALED_HOME),
            "{variable}: {}",
            state.display()
        );
        assert!(state.is_dir() && !state.is_symlink());
        assert!(fs::read_dir(&state).unwrap().next().is_none());
    }
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let (index, _) = new_codex_chat(&mut headless);
    send_opening(&mut headless, index, "Smoke", &codex_answer("Smoke"));
    assert_eq!(headless.hosted().provider_inputs(), ["Smoke"]);
}

/// Missing git user.name/email refuses the opening naming the missing fields and the two config
/// commands, sends nothing to the provider, and returns the opening. Once both are set, resending
/// starts the chat without restarting anything.
#[test]
fn a_chat_without_a_git_identity_is_refused_in_plain_words_until_one_is_set() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    super::provider_setup::forget_git_identity(&repository);
    let mut headless = HeadlessMutator::open_hosted(temporary, repository);
    let git_config = headless.hosted().home.join(".gitconfig");
    assert!(!git_config.exists());
    let (index, _) = new_codex_chat(&mut headless);
    headless.type_text("Smoke");
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    headless.press_key(Keysym::Return, None);
    headless.run_until("the refusal of the chat's start", |headless| {
        headless
            .mutator
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Git does not know"))
    });
    let notice = headless.mutator.notice.as_deref().unwrap().to_owned();
    for expected in [
        "Git does not know your name and email address yet.",
        "Every commit you keep records your name and email address.",
        "git config --global user.name \"Your Name\"",
        "git config --global user.email \"you@example.com\", then try again.",
    ] {
        assert!(
            notice.contains(expected),
            "{expected:?} missing from {notice}"
        );
    }
    assert!(!notice.contains("resume dormant"), "{notice}");
    assert!(!notice.contains("Please tell me who you are"), "{notice}");
    assert!(headless.hosted().provider_inputs().is_empty());
    headless.settle_filesystem();
    assert_eq!(
        headless.mutator.chats[index].chat.prepared,
        ["Smoke".to_owned()]
    );

    seeddesk_atomic_file::write(
        &git_config,
        "[user]\n\tname = Ada Lovelace\n\temail = ada@example.invalid\n",
    )
    .unwrap();
    send_and_await(&mut headless, index, &codex_answer("Smoke"));
    assert_eq!(headless.hosted().provider_inputs(), ["Smoke"]);
}

#[test]
fn a_first_codex_turn_materializes_the_chat_streams_its_answer_and_prices_it() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let mut headless = HeadlessMutator::open_hosted(temporary, repository.clone());
    let (index, identity) = new_codex_chat(&mut headless);
    let store = headless.mutator.chat_store.clone();
    let branch = headless.mutator.chats[index].shared.branch.clone();
    assert!(
        branch.starts_with(&format!("mutator/{identity}/chat-")),
        "the chat's branch is {branch}"
    );

    headless.type_text("Smoke");
    headless.press_key(Keysym::Return, None);
    headless.settle_filesystem();
    assert_eq!(
        store.read_chat_prepared(&identity),
        vec!["Smoke".to_owned()]
    );
    assert!(
        headless.mutator.chats[index].shared.host.is_none()
            && headless.hosted().host_pid(&identity).is_none(),
        "preparing an opening started a host"
    );
    assert!(
        !store.read_chat_workspace_materialized(&identity).unwrap(),
        "preparing an opening made the chat's worktree"
    );

    headless.press_key(Keysym::Return, None);
    headless.await_submission(
        &identity,
        "the agent's whole answer and the end of its turn",
        |headless| {
            texts(&transcript(headless, &identity), "delta").concat() == codex_answer("Smoke")
                && !headless.mutator.chats[index].agent_is_running()
                && !headless
                    .mutator
                    .chat_store
                    .read_chat_spend(&identity)
                    .loaded_or_missing()
                    .codex_usd
                    .is_empty()
        },
    );

    assert_eq!(headless.hosted().provider_inputs(), ["Smoke"]);
    let records = transcript(&headless, &identity);
    assert_eq!(texts(&records, "user"), ["Smoke"]);
    let deltas = texts(&records, "delta");
    assert_eq!(
        deltas,
        ["Hello from Codex", ". You sent Smoke."],
        "the answer did not arrive in the pieces the provider streamed"
    );

    // Sending retires the prepared opening and materializes the chat's workspace, which starts with
    // no worktree or branch until the chat opens one.
    assert!(
        store.read_chat_prepared(&identity).is_empty(),
        "the sent opening is still prepared"
    );
    assert!(store.read_chat_workspace_materialized(&identity).unwrap());
    assert!(headless.mutator.chats[index].shared.directory.is_dir());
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
        "the chat made branch {branch} without opening a worktree"
    );

    let spend = store.read_chat_spend(&identity).loaded_or_missing();
    assert_eq!(spend.codex_usd.len(), 1, "{spend:?}");
    let priced = spend.codex_usd[picker_codex_model().context_key()];
    assert!(
        (priced - codex_turn_usd()).abs() < 1e-9,
        "the turn was priced at {priced}"
    );
    assert_eq!(spend.claude_usd, 0.0);

    let host = headless
        .hosted()
        .host_pid(&identity)
        .expect("a running host");
    assert_eq!(
        parent_of(host),
        std::process::id(),
        "the host is not the guardian's child"
    );
    assert!(!children_of(host).is_empty(), "the host runs no provider");
}

pub(super) fn send_and_await(headless: &mut HeadlessMutator, index: usize, answer: &str) {
    let identity = headless.mutator.chats[index].identity().to_owned();
    let users_before = projection(headless, &identity)
        .iter()
        .filter(|(speaker, _)| *speaker == Speaker::User)
        .count();
    headless.press_key(Keysym::Return, None);
    await_submission(
        headless,
        &identity,
        "the agent's answer and the end of its turn",
        |headless| {
            let messages = projection(headless, &identity);
            messages
                .iter()
                .filter(|(speaker, _)| *speaker == Speaker::User)
                .count()
                == users_before + 1
                && newest_exchanged(&messages) == Some(&(Speaker::Agent, answer.to_owned()))
                && !headless.mutator.chats[index].agent_is_running()
                && spend_is_stored(headless, index)
                && window_settled_its_submission(headless, &identity)
        },
    );
}

/// Wait for the window to observe host acceptance, not just the transcript record, or the next send
/// is refused.
pub(super) fn window_settled_its_submission(headless: &HeadlessMutator, identity: &str) -> bool {
    headless
        .mutator
        .chats
        .iter()
        .find(|entry| entry.identity() == identity)
        .is_none_or(|entry| entry.shared.pending_submission.is_none())
}

/// Wait until the host of `identity` has taken the message `text` just sent
/// to it, and the window has settled that submission, so the next message to
/// the chat is admitted ([`window_settled_its_submission`]).
pub(super) fn await_message_taken(headless: &mut HeadlessMutator, identity: &str, text: &str) {
    await_submission(
        headless,
        identity,
        "the host to take the message",
        |headless| {
            projection(headless, identity)
                .iter()
                .any(|(speaker, said)| *speaker == Speaker::User && said == text)
                && window_settled_its_submission(headless, identity)
        },
    );
}

/// Turn cost is written to the sidecar on the next chat-store observation after the turn ends.
fn spend_is_stored(headless: &HeadlessMutator, index: usize) -> bool {
    let entry = &headless.mutator.chats[index];
    let mut stored = headless
        .mutator
        .chat_store
        .read_chat_spend(entry.identity())
        .loaded_or_missing();
    !stored.absorb(&entry.chat.spend)
}

/// Await a pressed decision without spending its retry budget on startup or
/// worker scheduling. An observed retry on an unfenced, answered host moves
/// to its own deadline; the common host wait also drives settings restarts.
pub(super) fn await_person_decision(
    headless: &mut HeadlessMutator,
    identity: &str,
    what: &str,
    mut done: impl FnMut(&mut HeadlessMutator) -> bool,
) {
    headless.run_until_answered(identity, what, |headless| {
        if done(headless) {
            return true;
        }
        let shared = &headless
            .mutator
            .chats
            .iter()
            .find(|entry| entry.identity() == identity)
            .expect("the chat remains open")
            .shared;
        if !shared.host_start_pending
            && !shared.pending_host_snapshot
            && matches!(
                shared.liveness,
                SharedLiveness::Live {
                    submission_fenced: false,
                    ..
                }
            )
        {
            if let Some(next) = shared
                .busy_decisions
                .iter()
                .filter_map(|retry| retry.deadline())
                .min()
            {
                let now = seeddesk_core::clock::behaviour();
                if next > now {
                    headless.advance(next.duration_since(now));
                }
            }
        }
        false
    });
}

/// A busy reply retains the submission behind a fresh snapshot and retry deadline; wait for that
/// readiness before tracking the observed deadline. Also drives settings restarts; post-turn
/// workspace work keeps the clock frozen.
pub(super) fn await_submission(
    headless: &mut HeadlessMutator,
    identity: &str,
    what: &str,
    done: impl FnMut(&mut HeadlessMutator) -> bool,
) {
    headless.await_submission(identity, what, done);
}

pub(super) fn chat_after_a_first_turn(headless: &mut HeadlessMutator) -> (usize, String) {
    let (index, identity) = new_codex_chat(headless);
    send_opening(headless, index, "Smoke", &codex_answer("Smoke"));
    (index, identity)
}

pub(super) fn open_the_worktree(headless: &mut HeadlessMutator, index: usize) {
    headless.focus();
    headless.type_text("OpenWorktree SeedDesk");
    send_and_await(headless, index, &codex_answer("OpenWorktree SeedDesk"));
    headless.run_until(
        "the window to learn the chat's worktree is open",
        |headless| headless.mutator.chats[index].shared.worktree_open,
    );
}

pub(super) fn chat_with_an_open_worktree(headless: &mut HeadlessMutator) -> (usize, String) {
    let (index, identity) = chat_after_a_first_turn(headless);
    open_the_worktree(headless, index);
    (index, identity)
}

/// Verifies test isolation: neither the hosted window, its chat host, nor child processes can reach
/// the real host's journal or service manager. The chat host shares the test's namespace seal and
/// the sandboxed provider runs in the test's PID namespace.
#[test]
fn a_hosted_window_and_everything_it_starts_stay_inside_the_tests_seal() {
    use seeddesk_test_seal::proof::{host_reach_in_child, host_reach_in_process, HostWitness};
    seeddesk_test_seal::seal_test!(with HostWitness::open());
    assert_eq!(
        host_reach_in_process(),
        Vec::<String>::new(),
        "a hosted window's test can reach the host"
    );
    assert_eq!(
        host_reach_in_child(),
        Vec::<String>::new(),
        "a program a hosted window's test starts can reach the host"
    );
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let (_, identity) = chat_after_a_first_turn(&mut headless);
    let host = headless
        .hosted()
        .host_pid(&identity)
        .expect("a running host");
    for namespace in ["user", "mnt", "net", "pid", "ipc"] {
        assert_eq!(
            fs::read_link(format!("/proc/{host}/ns/{namespace}")).expect("the host's namespace"),
            fs::read_link(format!("/proc/self/ns/{namespace}")).expect("the test's namespace"),
            "the chat host left the test's {namespace} namespace"
        );
    }
    // Visible here at all, it runs in this PID namespace or one below it.
    let provider = provider_pid(&headless, &identity);
    assert!(provider > 2, "the provider is process {provider}");
}

fn uri_list(path: &Path) -> Vec<u8> {
    format!(
        "file://{}\n",
        path.display().to_string().replace(' ', "%20")
    )
    .into_bytes()
}

fn over_conversation(headless: &HeadlessMutator) -> (f64, f64) {
    let sidebar = f64::from(headless.mutator.sidebar_width);
    (
        (sidebar + f64::from(headless.mutator.width)) / 2.0,
        f64::from(headless.mutator.height) / 2.0,
    )
}

/// A dragged file is accepted as a copy off the drag pipe into the chat's private attachment
/// directory, which the already-running sandboxed agent can read once sent.
#[test]
fn a_file_dropped_into_a_running_chat_reaches_its_agent_as_a_private_copy() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = test_repository_with_providers();
    let payload = b"dropped context\nsecond line\n";
    let source = temporary.path().join("seeddesk-dnd payload.txt");
    seeddesk_atomic_file::write(&source, payload).expect("write the dragged file");
    let mut headless = HeadlessMutator::open_hosted(temporary, repository);
    let (index, identity) = chat_after_a_first_turn(&mut headless);
    let agent = provider_pid(&headless, &identity);

    let uri = uri_list(&source);
    headless.drag_over(&uri, (10.0, 300.0));
    let refused = headless.drags();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].accepted, None, "the sidebar accepted a file");
    assert_eq!(refused[0].actions, Some((0, 0)));
    headless.release_drag();
    assert!(
        !headless.drags()[0].dropped,
        "the desk dropped a refused drag"
    );

    let position = over_conversation(&headless);
    headless.drag_over(&uri, position);
    let offered = &headless.drags()[1];
    assert_eq!(offered.accepted.as_deref(), Some(URI_LIST_MIME_TYPE));
    assert_eq!(
        offered.actions,
        Some((1, 1)),
        "the window negotiated more than a copy"
    );
    headless.release_drag();

    let attachments = headless
        .mutator
        .chat_store
        .attachment_directory(&identity)
        .expect("the chat's attachment directory");
    headless.run_until(
        "the dropped file to become a sendable attachment",
        |headless| {
            headless.drags()[1].finished
                && headless.mutator.pending_attachment_chats.is_empty()
                && headless.mutator.chats[index]
                    .chat
                    .input
                    .text()
                    .contains(&attachments.display().to_string())
        },
    );
    let drag = &headless.drags()[1];
    assert!(drag.dropped);
    assert_eq!(
        drag.received,
        [URI_LIST_MIME_TYPE],
        "the window read the drop other than once"
    );

    let path = PathBuf::from(headless.mutator.chats[index].chat.input.text().trim());
    assert_eq!(
        path.parent(),
        Some(attachments.as_path()),
        "the attachment is {path:?}"
    );
    let name = path.file_name().unwrap().to_string_lossy();
    assert!(
        name.ends_with("-seeddesk-dnd_payload.txt"),
        "the attachment lost its recognizable name: {name}"
    );
    assert!(!path.exists(), "the unsent dropped file stays private");
    assert_eq!(
        fs::read(crate::attachments::draft_attachment_source(&path).unwrap())
            .expect("read the private attachment"),
        payload
    );
    assert!(
        headless.mutator.draft_checkpoint.chats[&identity]
            .text
            .contains(&path.display().to_string()),
        "the private attachment is not in the durable draft"
    );
    // The agent was started before the file existed. Send publishes it for
    // that same agent, which cannot read it while it is still a draft.
    let inside = PathBuf::from(format!("/proc/{agent}/root")).join(path.strip_prefix("/").unwrap());
    assert!(!inside.exists(), "the agent cannot read the unsent file");
    send_and_await(
        &mut headless,
        index,
        &codex_answer(&path.display().to_string()),
    );
    assert_eq!(fs::read(&path).expect("read the sent attachment"), payload);
    assert_eq!(
        fs::read(&inside).expect("the running agent reads the dropped file"),
        payload
    );
    assert_eq!(
        headless.hosted().provider_inputs(),
        ["Smoke".to_owned(), path.display().to_string()]
    );
    assert_eq!(
        provider_pid(&headless, &identity),
        agent,
        "the second turn restarted the agent"
    );
}

#[track_caller]
pub(super) fn chat_row(headless: &HeadlessMutator, index: usize) -> (f64, f64) {
    headless.chat_row_center(index)
}

pub(super) fn select(headless: &mut HeadlessMutator, identity: &str) -> usize {
    // A requested chat's row stands as a placeholder, which a press does not
    // open, until the window reads the chat's durable record. Its record
    // being on disk does not mean the window has read it yet.
    headless.run_until("the window to read the chat's record", |headless| {
        headless.mutator.chats.iter().any(|entry| {
            entry.identity() == identity
                && !matches!(
                    entry.shared.liveness,
                    SharedLiveness::PreparedChatPending { .. }
                )
        })
    });
    // An earlier press can have left the pointer on the sidebar, which holds
    // back the rows of chats that arrived since.
    headless.point_away();
    let index = headless.chat_index_of(identity);
    let row = chat_row(headless, index);
    headless.click(row);
    // A record the window adopts once the press is over can move the chat in
    // the list, as a coordinator's child moves under its coordinator, so the
    // wait follows the chat rather than the place it stood in.
    let opened = identity.to_owned();
    headless.run_until("the chat to open", |headless| {
        headless
            .mutator
            .active_chat
            .and_then(|active| headless.mutator.chats.get(active))
            .is_some_and(|entry| entry.identity() == opened)
    });
    headless.mutator.active_chat.expect("the chat is open")
}

pub(super) fn runs(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// What the chat's host has durably recorded about its questions, read
/// without opening the book, since opening it is what a new host does.
pub(super) fn question_book(headless: &HeadlessMutator, identity: &str) -> Vec<QuestionCard> {
    let path = headless
        .mutator
        .chat_store
        .directory
        .join(format!("{identity}.questions"));
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("a question book"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read {}: {error}", path.display()),
    }
}

/// Waits for the half-second presentation settle window (reset on card moves) before clicking so
/// the press is not ignored.
pub(super) fn press_question(headless: &mut HeadlessMutator, control: QuestionControl) {
    let guard = crate::tests_prelude::test_deadline(Duration::from_secs(120));
    headless.turn();
    headless.settle();
    loop {
        headless.advance(Duration::from_millis(500));
        headless.turn();
        let (_, _, area) = headless.mutator.question_geometry(control);
        let centre = middle(area);
        if headless.mutator.question_target(centre)
            != Some(ClickTarget::Question(QuestionControl::Inert))
        {
            headless.click_area(area);
            headless.turn();
            return;
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the card never took a press on {control:?}"
        );
    }
}

/// Must wait for the host's post-turn file-check fence to drop before sending a decision or reply.
pub(super) fn takes_decisions(headless: &HeadlessMutator, index: usize) -> bool {
    let chat = &headless.mutator.chats[index];
    !chat.agent_is_running()
        && matches!(
            chat.shared.liveness,
            SharedLiveness::Live {
                submission_fenced: false,
                ..
            }
        )
}

/// Presses Send or Cancel on a question card until taken, retrying across a race where the running
/// turn ends between readiness and press and the host atomically refuses the reply. Once timed out,
/// the card retains the reply for another user press within the hang guard.
pub(super) fn reply_on_card(
    headless: &mut HeadlessMutator,
    control: QuestionControl,
    what: &str,
    taken: impl Fn(&HeadlessMutator) -> bool,
) {
    let guard = crate::tests_prelude::test_deadline(Duration::from_secs(120));
    let index = headless.mutator.active_chat.expect("a chat is open");
    loop {
        // A reply to a question the running turn asked goes to that turn.
        headless.run_until("the chat to take a reply", |headless| {
            headless.mutator.chats[index].agent_is_running() || takes_decisions(headless, index)
        });
        // A card is put away as its answer goes; one whose answer the chat
        // did not take keeps it, and the person opens it again from its row.
        if headless.mutator.shown_question_panel().is_none() {
            let refused_card = headless
                .mutator
                .question_panels
                .iter()
                .find(|panel| panel.reply_unconfirmed())
                .map(|panel| (panel.card.key.clone(), panel.page));
            if let Some((key, page)) = refused_card {
                let card = headless.mutator.chats[index]
                    .shared
                    .questions
                    .iter()
                    .position(|card| card.key == key)
                    .expect("the card whose answer was refused still waits");
                press_question(headless, QuestionControl::Open(card, page));
            }
        }
        press_question(headless, control);
        let mut refused = false;
        headless.run_until_time_passes(what, Duration::from_millis(250), |headless| {
            refused = headless
                .mutator
                .question_panels
                .iter()
                .any(|panel| panel.reply_unconfirmed());
            taken(headless) || refused
        });
        if !refused || taken(headless) {
            return;
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the chat refused every reply to {what}"
        );
    }
}

fn say(headless: &mut HeadlessMutator, index: usize, text: &str) {
    headless.focus();
    headless.type_text(text);
    send_and_await(headless, index, &codex_answer(text));
}

#[test]
fn a_crashed_chat_host_is_rebuilt_alone_and_its_sibling_carries_on() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let (_, sibling) = chat_after_a_first_turn(&mut headless);
    let (crashing_index, crashing) = new_codex_chat(&mut headless);
    send_opening(
        &mut headless,
        crashing_index,
        "Second",
        &codex_answer("Second"),
    );
    let sibling_host = headless
        .hosted()
        .host_pid(&sibling)
        .expect("the sibling's host");
    let sibling_agent = provider_pid(&headless, &sibling);
    let crashed_host = headless
        .hosted()
        .host_pid(&crashing)
        .expect("the host to crash");
    let crashed_agent = provider_pid(&headless, &crashing);
    let crashed_tree = descendants_of(crashed_host);

    // SAFETY: a signal to one live child of this process.
    assert_eq!(unsafe { libc::kill(crashed_host as i32, libc::SIGKILL) }, 0);
    // The guardian notices the death on its reaping cadence and the window
    // retries its recovery on its own; both are the product's timers on the
    // session's clock, so the test lets time pass while it waits.
    headless.run_until_time_passes(
        "the crashed host to be rebuilt",
        Duration::from_millis(50),
        |headless| {
            headless
                .hosted()
                .host_pid(&crashing)
                .is_some_and(|host| host != crashed_host)
                && headless.mutator.chats.iter().any(|entry| {
                    entry.identity() == crashing
                        && entry
                            .shared
                            .host
                            .as_ref()
                            .is_some_and(|host| host.host_pid != crashed_host)
                })
        },
    );
    // The guardian signalled the crashed host's whole tree before it built
    // the new host; what is left is the kernel finishing those exits and the
    // guardian reaping them, which a tree it never signalled would outlast.
    headless.run_until_within(
        "the crashed host's provider and everything it started to exit",
        Duration::from_secs(10),
        |_| crashed_tree.iter().all(|pid| !runs(*pid)),
    );
    assert!(
        !runs(crashed_agent),
        "the crashed host's provider outlived it"
    );
    assert_eq!(
        (
            headless.hosted().host_pid(&sibling),
            provider_pid(&headless, &sibling)
        ),
        (Some(sibling_host), sibling_agent),
        "one host's crash replaced its sibling"
    );

    let sibling_index = select(&mut headless, &sibling);
    say(&mut headless, sibling_index, "Other");
    assert_eq!(provider_pid(&headless, &sibling), sibling_agent);

    let crashing_index = select(&mut headless, &crashing);
    let before = headless.hosted().provider_inputs();
    say(&mut headless, crashing_index, "Recovered");
    let resumed = provider_pid(&headless, &crashing);
    assert_ne!(
        resumed, crashed_agent,
        "the rebuilt chat answered from a dead provider"
    );
    assert_eq!(
        headless.hosted().provider_inputs()[before.len()..],
        ["Recovered".to_owned()],
        "the rebuilt chat's provider was handed more than the next message"
    );
    assert_eq!(
        headless.mutator.chats[crashing_index]
            .shared
            .host
            .as_ref()
            .map(|host| host.host_pid),
        headless.hosted().host_pid(&crashing)
    );
}

const UNSHARED_WINDOW: u64 = 7;

/// A second chat without a shared window is refused a window snapshot over its MCP tool bridge
/// before querying the desktop, even while another chat holds a window. The provider receives
/// sharing instructions with no window state or image.
#[test]
fn a_chat_never_shared_a_window_is_refused_its_snapshot_over_its_own_tool_bridge() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    let (_, first) = chat_after_a_first_turn(&mut headless);
    let first_host = headless
        .hosted()
        .host_pid(&first)
        .expect("the first chat's host");
    let (index, second) = new_codex_chat(&mut headless);
    let request = serde_json::json!({"operation": "snapshot", "window": UNSHARED_WINDOW});
    let trigger = format!("WindowControl {request}");
    send_opening(
        &mut headless,
        index,
        &trigger,
        "Window control probe finished.",
    );
    assert_eq!(headless.hosted().provider_inputs().last(), Some(&trigger));

    let recorded = headless
        .hosted()
        .home
        .join(".seeddesk-provider-observations/codex/seeddesk-fake-window-control.json");
    let recorded: serde_json::Value = serde_json::from_slice(
        &fs::read(&recorded).expect("the provider recorded the tool's answer"),
    )
    .expect("a whole record");
    assert_eq!(recorded["request"], request);
    let call = &recorded["result"]["call"];
    assert_eq!(call["tool"], "window_control");
    assert_eq!(call["is_error"], true, "{call:#}");
    assert_eq!(call["structured"]["outcome"], "refused", "{call:#}");
    assert_eq!(call["structured"]["tool"], "window_control", "{call:#}");
    assert_eq!(call["structured"]["delivery_unknown"], false, "{call:#}");
    assert!(
        call["structured"].get("state").is_none() && call["structured"].get("captured").is_none(),
        "a refused chat was told of a window: {call:#}"
    );
    assert_eq!(call["image_bytes"], 0, "{call:#}");
    assert_eq!(
        call["content_types"],
        serde_json::json!(["text", "text"]),
        "{call:#}"
    );
    assert!(
        call["text"][0]
            .as_str()
            .is_some_and(|summary| summary.starts_with(
                "No window has been shared. The person reading this chat can use Take Over"
            )),
        "the refusal was not the host's own, before any desktop was asked: {call:#}"
    );

    assert_eq!(headless.hosted().host_pid(&first), Some(first_host));
    assert!(headless.hosted().host_pid(&second).is_some());
    assert!(!headless.mutator.chats[index].agent_is_running());
}
