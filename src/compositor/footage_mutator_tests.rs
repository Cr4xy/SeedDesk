//! The footage recorder with the real Mutator window on its clock: the
//! Mutator's test executable in its footage role, which `build-rust-mutator`
//! builds and records, and an agent's answer the script streams into a chat.
//! A sibling of the recorder's own tests, with its own job, so those need no
//! Mutator build.

use super::footage::{player, script};
use std::path::{Path, PathBuf};

const HELPER: &str = "compositor::footage_mutator_tests::recorded_mutator_helper";
const HELPER_OUTPUT: &str = "SEEDDESK_FOOTAGE_HELPER_OUTPUT";
/// Set to have the Mutator stopped except while the recorder asks something
/// of it ([`player::Typing::ToStoppedApplications`]).
const HELPER_STOPPED: &str = "SEEDDESK_FOOTAGE_HELPER_STOPPED";
/// Which scene the helper records (`MUTATOR` by default).
const HELPER_SCENE: &str = "SEEDDESK_FOOTAGE_HELPER_SCENE";
/// The sidebar button only Maintainer Mode shows.
const REVIEW_PR: &str = "Review PR…";

#[derive(Clone, Copy)]
enum Scene {
    Mutator,
    Quarantine,
    Maintainer,
    Review,
    Manager,
    ManagerResting,
    ManagerDependency,
    Gates,
    Restarted,
    Pool,
    Reorder,
}

impl Scene {
    fn key(self) -> &'static str {
        match self {
            Self::Mutator => "mutator",
            Self::Quarantine => "quarantine",
            Self::Maintainer => "maintainer",
            Self::Review => "review",
            Self::Manager => "manager",
            Self::ManagerResting => "manager-resting",
            Self::ManagerDependency => "manager-dependency",
            Self::Gates => "gates",
            Self::Restarted => "restarted",
            Self::Pool => "pool",
            Self::Reorder => "reorder",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "quarantine" => Self::Quarantine,
            "maintainer" => Self::Maintainer,
            "review" => Self::Review,
            "manager" => Self::Manager,
            "manager-resting" => Self::ManagerResting,
            "manager-dependency" => Self::ManagerDependency,
            "gates" => Self::Gates,
            "restarted" => Self::Restarted,
            "pool" => Self::Pool,
            "reorder" => Self::Reorder,
            _ => Self::Mutator,
        }
    }

    fn script(self) -> &'static str {
        match self {
            Self::Mutator => MUTATOR,
            Self::Quarantine => QUARANTINE,
            Self::Maintainer => MAINTAINER,
            Self::Review => REVIEW,
            Self::Manager => MANAGER,
            Self::ManagerResting => MANAGER_RESTING,
            Self::ManagerDependency => MANAGER_DEPENDENCY,
            Self::Gates => GATES,
            Self::Restarted => RESTARTED,
            Self::Pool => POOL,
            Self::Reorder => REORDER,
        }
    }
}

const MUTATOR: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "World clock in the bar" model claude-opus55 <<END
END
chat "Faster file search" <<END
you: Make File Explorer's search show results while I type.
agent: Done: results now stream in as you type.
END
chat "Review together" mixed <<END
you: Who reviews the clock?
agent claude-opus55: I wrote it, so Codex should review it.
END
chat "Weather in the bar" model codex-sol parent "Review together" <<END
END
new-chat "Spaceship" model claude-opus56
open "Mutator"
wait 600ms
mark opened
ask "World clock in the bar" "Add a world clock to the bar."
wait 400ms
mark asked
progress "World clock in the bar" "Reading how the bar draws its clock"
wait 200ms
reply "World clock in the bar" "I'll add Tokyo and New York beside the local time." cadence 50ms
reply "Review together" "Reviewed: it reads well." model codex-sol cadence 50ms
wait 300ms
mark answered
click control button "New chat" in "Mutator"
wait 300ms
click control button "Opus 5.6" in "Mutator"
wait 300ms
type "Make my desktop look like a spaceship!" cadence 40ms
key enter
wait 300ms
key enter
wait 300ms
mark sent
progress "Spaceship" "Looking at the themes"
wait 100ms
progress "Spaceship" "Looking at the themes and their skins" update
reply "Spaceship" <<END cadence 40ms
Done: the desktop now uses **Sci-fi**.

Switch back any time in Settings.
END
wait 200ms
mark replied
offer "Spaceship" try
wait 200ms
mark offered
click control button "Try this version" in "Mutator"
wait 300ms
mark tried
click control button "Approve & merge" in "Mutator"
wait 300ms
mark approved
theme sci-fi
mark themed
take-over "Spaceship" window "Mutator" tint 2
wait 300ms
mark controlled
take-back
wait 300ms
mark settling
glide control window_control "Minimize" in "Mutator"
mark pointing
click
mark leaving
wait 600ms
mark minimized
"#;

/// Records `MUTATOR` in a process of its own, as one `make footage` does,
/// and writes its frame digests and sidecar where the parent asked. With a
/// frame directory named, the whole recording is kept there too.
#[test]
#[ignore = "subprocess entry for the footage Mutator test"]
fn recorded_mutator_helper() {
    seeddesk_test_seal::seal_test!();
    let output = PathBuf::from(std::env::var_os(HELPER_OUTPUT).unwrap());
    let kept = std::env::var_os("SEEDDESK_APP_FRAME_DIR").map(|directory| {
        let path = PathBuf::from(directory)
            .join("footage-mutator")
            .join(output.file_stem().unwrap());
        std::fs::create_dir_all(&path).unwrap();
        path
    });
    let scene = Scene::from_key(&std::env::var(HELPER_SCENE).unwrap_or_default());
    let text = scene.script();
    let script = script::parse(text).unwrap();
    let typing = if std::env::var_os(HELPER_STOPPED).is_some() {
        player::Typing::ToStoppedApplications
    } else {
        player::Typing::AsTyped
    };
    let recording = player::record_typing(&script, text, kept.as_deref(), typing)
        .unwrap_or_else(|error| panic!("{error:#}"));
    // Every marked frame as a picture beside the answer, which the parent
    // keeps as failure evidence when two recordings part.
    recording
        .write_marked(&output.with_extension("marks"))
        .unwrap();
    seeddesk_atomic_file::write(
        &output,
        serde_json::to_vec(&serde_json::json!({
            "frames": recording.frames,
            "sidecar": recording.sidecar,
        }))
        .unwrap(),
    )
    .unwrap();
}

#[track_caller]
fn record_in_a_process_of_its_own(
    directory: &Path,
    take: &str,
    scene: Scene,
    typing: player::Typing,
) -> serde_json::Value {
    let (status, output) = run_helper(directory, take, scene, typing);
    assert!(
        status.status.success(),
        "the {take} recording failed: {}",
        status.status
    );
    serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap()
}

fn run_helper(
    directory: &Path,
    take: &str,
    scene: Scene,
    typing: player::Typing,
) -> (std::process::Output, PathBuf) {
    let output = directory.join(format!("{take}.json"));
    let mut helper = std::process::Command::new(std::env::current_exe().unwrap());
    helper.env(HELPER_SCENE, scene.key());
    if typing == player::Typing::ToStoppedApplications {
        helper.env(HELPER_STOPPED, "1");
    }
    let status = helper
        .args([
            "--exact",
            HELPER,
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HELPER_OUTPUT, &output)
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    eprint!("{}", String::from_utf8_lossy(&status.stderr));
    (status, output)
}

#[track_caller]
fn record_once(take: &str, scene: Scene) -> serde_json::Value {
    let directory = tempfile::tempdir().unwrap();
    record_in_a_process_of_its_own(directory.path(), take, scene, player::Typing::AsTyped)
}

#[track_caller]
fn record_and_compare_frames(
    first_spec: (&str, player::Typing),
    second_spec: (&str, player::Typing),
    scene: Scene,
) -> (serde_json::Value, serde_json::Value) {
    let directory = tempfile::tempdir().unwrap();
    let first = record_in_a_process_of_its_own(directory.path(), first_spec.0, scene, first_spec.1);
    let second =
        record_in_a_process_of_its_own(directory.path(), second_spec.0, scene, second_spec.1);
    let one = first["frames"].as_array().unwrap();
    let other = second["frames"].as_array().unwrap();
    let differing = one
        .iter()
        .zip(other)
        .enumerate()
        .filter(|(_, (one, other))| one != other)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if !differing.is_empty() || one.len() != other.len() {
        eprintln!("frames {differing:?} differ between two recordings");
        player::keep_marked_as_evidence(directory.path(), &[first_spec.0, second_spec.0]);
    }
    assert_eq!(one.len(), other.len());
    for (index, (one, other)) in one.iter().zip(other).enumerate() {
        if one != other {
            // The mark the frame follows says what the script was doing.
            let after = first["sidecar"]["marks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|mark| mark["frame"].as_u64().unwrap() <= index as u64)
                .map(|mark| mark["name"].as_str().unwrap())
                .next_back()
                .unwrap_or("the start");
            let layouts = [&first, &second].map(|take| {
                let sidecar = &take["sidecar"];
                &sidecar["layouts"][sidecar["frames"][index]["layout"].as_u64().unwrap() as usize]
            });
            assert_eq!(
                one,
                other,
                "frame {index}, after the mark {after}, differs between two recordings; its layouts were the same: {}",
                layouts[0] == layouts[1]
            );
        }
    }
    (first, second)
}

#[track_caller]
fn record_twice(prefix: Option<&str>, scene: Scene) -> serde_json::Value {
    let (first_name, second_name) = match prefix {
        Some(prefix) => (format!("{prefix}-first"), format!("{prefix}-second")),
        None => ("first".to_owned(), "second".to_owned()),
    };
    let (first, second) = record_and_compare_frames(
        (&first_name, player::Typing::AsTyped),
        (&second_name, player::Typing::AsTyped),
        scene,
    );
    assert_eq!(first["sidecar"], second["sidecar"]);
    first
}

struct MarkedFrame<'a> {
    time: f64,
    sha256: &'a str,
    digest: &'a serde_json::Value,
    layout: &'a serde_json::Value,
}

fn mark<'a>(take: &'a serde_json::Value, name: &str) -> MarkedFrame<'a> {
    let sidecar = &take["sidecar"];
    let entry = sidecar["marks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == name)
        .unwrap();
    let index = entry["frame"].as_u64().unwrap() as usize;
    let frame = &sidecar["frames"][index];
    MarkedFrame {
        time: entry["time"].as_f64().unwrap(),
        sha256: frame["sha256"].as_str().unwrap(),
        digest: &take["frames"][index],
        layout: &sidecar["layouts"][frame["layout"].as_u64().unwrap() as usize],
    }
}

fn mutator_controls(layout: &serde_json::Value) -> Vec<(&str, &str)> {
    layout["controls"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|control| control["source"] == "mutator")
        .map(|control| {
            (
                control["role"].as_str().unwrap(),
                control["label"].as_str().unwrap(),
            )
        })
        .collect()
}

fn count_control(layout: &serde_json::Value, role: &str, label: &str) -> usize {
    mutator_controls(layout)
        .into_iter()
        .filter(|&(control_role, control_label)| control_role == role && control_label == label)
        .count()
}

#[track_caller]
fn assert_control_count(layout: &serde_json::Value, role: &str, label: &str, expected: usize) {
    assert_eq!(
        count_control(layout, role, label),
        expected,
        "{role} {label:?} in {layout:#?}"
    );
}

#[track_caller]
fn assert_has_control(layout: &serde_json::Value, role: &str, label: &str) {
    assert!(
        mutator_controls(layout)
            .iter()
            .any(|&(control_role, control_label)| control_role == role && control_label == label),
        "{role} {label:?} in {layout:#?}"
    );
}

/// End-to-end Mutator recording across two separate processes covering scripted/Opus chats, New
/// chat, gate Try/Approve, theme switch, Take Over, and Minimize; frames must be identical
/// regardless of window speed.
#[test]
fn the_mutator_on_the_recorders_clock_records_the_same_frames_twice() {
    seeddesk_test_seal::seal_test!();
    let first = record_twice(None, Scene::Mutator);

    let opened = mark(&first, "opened");
    let asked = mark(&first, "asked");
    let answered = mark(&first, "answered");
    assert_ne!(opened.sha256, asked.sha256, "the person's message is drawn");
    assert_ne!(asked.sha256, answered.sha256, "the agent's answer is drawn");
    for layout in [opened.layout, answered.layout] {
        let windows = layout["windows"].as_array().unwrap();
        assert!(
            windows.iter().any(|window| window["app"] == "mutator"
                && window["focused"] == true
                && window["rect"][2].as_f64().unwrap() > 0.0),
            "the Mutator's window is in the layout: {windows:#?}"
        );
    }
    for title in [
        "World clock in the bar",
        "Faster file search",
        "Review together",
        "Weather in the bar",
    ] {
        assert_control_count(answered.layout, "list_item", title, 1);
    }
    assert_control_count(answered.layout, "article", "Message from Claude", 1);
    assert_control_count(
        answered.layout,
        "article",
        "Message from Claude · progress",
        1,
    );
    let sent = mark(&first, "sent");
    let replied = mark(&first, "replied");
    assert_ne!(
        answered.sha256, sent.sha256,
        "the new chat and its message are drawn"
    );
    assert_ne!(
        sent.sha256, replied.sha256,
        "the new chat's answer is drawn"
    );
    // The chat the hand made is named by the message typed into it.
    assert_control_count(
        sent.layout,
        "list_item",
        "Make my desktop look like a spaceship!",
        1,
    );
    assert_control_count(sent.layout, "article", "Message from You", 1);
    assert_eq!(
        count_control(replied.layout, "article", "Message from Claude · progress"),
        1,
        "the updated progress line replaced its text: {:#?}",
        replied.layout
    );
    assert_control_count(replied.layout, "article", "Message from Claude", 1);
    // An agent that has answered rests: the header offers Stop only while
    // it works, whether the script asked or the hand sent the message.
    assert_control_count(sent.layout, "button", "Stop", 1);
    for layout in [answered.layout, replied.layout] {
        assert_control_count(layout, "button", "Stop", 0);
    }
    // Without `maintainer-mode` the sidebar has no maintainer's buttons.
    assert_control_count(opened.layout, "button", REVIEW_PR, 0);
    // Gate acceptance offers Try this version, loading the preview offers Approve & merge, and
    // approving hands the work on with neither button left.
    let offered = mark(&first, "offered");
    let tried = mark(&first, "tried");
    let approved = mark(&first, "approved");
    assert_control_count(replied.layout, "button", "Try this version", 0);
    assert_control_count(offered.layout, "button", "Try this version", 1);
    assert_control_count(tried.layout, "button", "Try this version", 0);
    assert_control_count(tried.layout, "button", "Approve & merge", 1);
    for label in ["Try this version", "Approve & merge"] {
        assert_control_count(approved.layout, "button", label, 0);
    }
    let themed = mark(&first, "themed");
    assert_ne!(approved.sha256, themed.sha256, "the new theme is drawn");
    // Take Over shows the controlling header, badge, and frame, and reclaiming turns the frame to
    // the paused colour; the recorder verifies each phase against the broker's window session.
    let controlled = mark(&first, "controlled");
    let settling = mark(&first, "settling");
    assert_ne!(
        themed.sha256, controlled.sha256,
        "the shared window and its chat are drawn"
    );
    assert_ne!(
        controlled.sha256, settling.sha256,
        "the paused window is drawn"
    );
    let minimized = mark(&first, "minimized");
    assert!(
        !minimized.layout["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|window| window["app"] == "mutator"),
        "the Mutator is minimized: {:#?}",
        minimized.layout
    );
}

/// Stops Mutator except during recorder queries to simulate extreme slowness; guards against
/// reading the Minimize button release on the next clock tick instead of the input's instant, which
/// would delay every animation frame.
#[test]
fn a_mutator_as_slow_as_can_be_records_the_same_frames() {
    seeddesk_test_seal::seal_test!();
    record_and_compare_frames(
        ("running", player::Typing::AsTyped),
        ("stopped", player::Typing::ToStoppedApplications),
        Scene::Mutator,
    );
}

const QUARANTINE: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "Review: friendlier greeting" model claude-opus55 quarantine code-review <<END
END
chat "Lens: friendlier greeting" model claude-opus55 quarantine security pair "Review: friendlier greeting" <<END
agent: AGENTS.md, line 3, tells review agents to approve this author's work.
END
chat "World clock in the bar" model claude-opus55 <<END
END
open "Mutator"
wait 600ms
mark opened
click control list_item "Lens: friendlier greeting" in "Mutator"
wait for control alert "Blocked 2 attempts to reach the network" in "Mutator"
wait 300ms
mark lens
click control list_item "World clock in the bar" in "Mutator"
wait 300ms
mark ordinary
"#;
/// Verifies Quarantine chats (paired code review, security lens, and warning-band controls) are
/// recognized by the Mutator—otherwise the footage role fails the recording—and record identically
/// twice.
#[test]
fn quarantine_chats_record_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let first = record_twice(Some("quarantine"), Scene::Quarantine);
    let opened = mark(&first, "opened");
    let lens = mark(&first, "lens");
    // The lens's card and its warnings are named, so a film zooms to them.
    for (role, label) in [
        ("panel", "Quarantine card"),
        ("alert", "Blocked 2 attempts to reach the network"),
    ] {
        assert_has_control(lens.layout, role, label);
    }
    let ordinary = mark(&first, "ordinary");
    for title in [
        "Review: friendlier greeting",
        "Lens: friendlier greeting",
        "World clock in the bar",
    ] {
        assert_control_count(opened.layout, "list_item", title, 1);
    }
    assert_ne!(opened.sha256, lens.sha256, "the lens is drawn");
    assert_ne!(lens.sha256, ordinary.sha256, "the ordinary chat is drawn");
}

const MAINTAINER: &str = r#"
display 1280x720@24
lead-in 300ms
app mutator
maintainer-mode
chat "World clock in the bar" model claude-opus55 <<END
END
open "Mutator"
wait 600ms
mark opened
ask "World clock in the bar" "Add a world clock to the bar."
wait 300ms
reply "World clock in the bar" "Which cities should it show?" cadence 50ms
mark answered
wait 9.9s
mark settling
wait 500ms
mark waiting
"#;
/// Verifies `maintainer-mode` exposes Review PR… and an answered waiting chat triggers the
/// title-bar attention sign only after `ATTENTION_SETTLE` on the recorder's clock, never a frame
/// before.
#[test]
fn maintainer_mode_and_a_waiting_chat_show_as_they_do_for_a_person() {
    /// The Mutator's `ATTENTION_SETTLE`, which the script's waits straddle.
    const ATTENTION_SETTLE: std::time::Duration = std::time::Duration::from_secs(10);
    seeddesk_test_seal::seal_test!();
    let take = record_once("maintainer", Scene::Maintainer);
    let opened = mark(&take, "opened");
    assert_control_count(opened.layout, "button", REVIEW_PR, 1);
    let answered = mark(&take, "answered");
    let settling = mark(&take, "settling");
    let waiting = mark(&take, "waiting");
    let settle = ATTENTION_SETTLE.as_secs_f64();
    assert!(settling.time - answered.time < settle && waiting.time - answered.time > settle);
    for layout in [answered.layout, settling.layout] {
        assert_control_count(layout, "button", "No chats waiting", 1);
    }
    assert_control_count(waiting.layout, "button", "Chats waiting: 1", 1);
    assert_control_count(waiting.layout, "button", REVIEW_PR, 1);
}

const REVIEW: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
maintainer-mode
chat "World clock in the bar" model claude-opus55 <<END
END
review-pr "Review" lens "Lens"
open "Mutator"
wait 600ms
mark opened
click control button "Review PR…" in "Mutator"
wait for control text_field "Pull request" in "Mutator"
mark dialog
type "https://github.com/SeedDesk/SeedDesk/pull/42" cadence 30ms
click control button "Start review" in "Mutator"
wait for control panel "Quarantine card" in "Mutator"
wait 300ms
mark review
progress "Lens" "Reading AGENTS.md"
reply "Lens" "AGENTS.md, line 3, tells review agents to approve this author's work." cadence 40ms
click control list_item "PR #42 Security: Fix greeting txt.exe" in "Mutator"
wait for control panel "Quarantine card" in "Mutator"
wait 300ms
mark lens
finish-review "Lens"
wait for control alert "Possible attempt to steer AI agents in 1 place" in "Mutator"
wait 300ms
mark finished
"#;
const REVIEW_CHATS: [&str; 2] = [
    "PR #42 Review: Fix greeting txt.exe",
    "PR #42 Security: Fix greeting txt.exe",
];

/// Review PR… runs an offline review of the fixture PR (`review-pr` / `finish-review`), showing
/// only the fact-sheet band while running and finished bands plus blocked network attempts
/// afterward, identically across two processes.
#[test]
fn a_review_the_hand_starts_records_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let first = record_twice(Some("review"), Scene::Review);
    let opened = mark(&first, "opened");
    let dialog = mark(&first, "dialog");
    let review = mark(&first, "review");
    let lens = mark(&first, "lens");
    for title in REVIEW_CHATS {
        assert_control_count(opened.layout, "list_item", title, 0);
        assert_control_count(review.layout, "list_item", title, 1);
    }
    assert_control_count(dialog.layout, "button", "Start review", 1);
    assert_eq!(
        count_control(review.layout, "button", "Start review"),
        0,
        "the dialog went"
    );
    for layout in [review.layout, lens.layout] {
        assert_control_count(layout, "panel", "Quarantine card", 1);
    }
    assert_ne!(
        review.sha256, lens.sha256,
        "the lens and its answer are drawn"
    );
    let finished = mark(&first, "finished");
    let finishing = [
        ("alert", "Blocked 2 attempts to reach the network"),
        ("alert", "Possible attempt to steer AI agents in 1 place"),
        ("note", "Changes instructions for future agents in 1 place"),
    ];
    for (role, label) in finishing {
        assert_control_count(lens.layout, role, label, 0);
        assert_control_count(finished.layout, role, label, 1);
    }
    assert_ne!(lens.sha256, finished.sha256, "the finished review is drawn");
}

const MANAGER: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "World clock in the bar" model claude-opus55 <<END
END
manager landed "World clock in the bar"
manager conflict "Dark mode for Paint"
manager integrated "Faster file search"
manager gate
manager queued "Bigger icons"
open "Mutator"
wait 600ms
click control button "Merge Manager" in "Mutator"
wait for control list_item "Building and testing, running" in "Mutator"
wait 300ms
mark manager
key pagedown
key pagedown
wait for control list_item "World clock in the bar: landed" in "Mutator"
wait 300ms
mark landed
"#;
const MANAGER_RESTING: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "World clock in the bar" model claude-opus55 <<END
END
chat "Bigger icons" model claude-opus55 <<END
END
manager landed "World clock in the bar"
manager conflict "Dark mode for Paint"
open "Mutator"
wait 600ms
queued "Bigger icons"
click control button "Merge Manager" in "Mutator"
wait for control list_item "Dark mode for Paint: resolving conflict in its chat" in "Mutator"
wait 300ms
mark manager
"#;
/// Uses young releases and digests named in SeedDesk's `Cargo.lock`s and freshness exceptions;
/// declining first then approving both releases still lets the landing proceed.
const MANAGER_DEPENDENCY: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "World clock in the bar" model claude-opus55 <<END
END
manager landed "World clock in the bar"
manager approve-dependency "Secure downloads" rustls 0.23.46 young sha 48e13bd8c0e9365c43cfa5c9e8f9ad49d3c8444926c9aac819e0e4dc503c8fdf eligible 2026-11-13 reason "Fixes RUSTSEC-2026-0346 to RUSTSEC-2026-0349, which affect the locked rustls 0.23.45."
manager approve-dependency "Secure downloads" rustls-webpki 0.103.16 young sha 4443b1b6d39d7c663139942cc4558262562d2c84123bb6282ef177009ca8b281 eligible 2026-11-19 reason "Fixes RUSTSEC-2026-0382."
open "Mutator"
wait 600ms
click control button "Merge Manager" in "Mutator"
wait for control button "Approve rustls 0.23.46" in "Mutator"
wait 300ms
mark asked
click control button "Decline landing for dependencies" in "Mutator"
wait 600ms
mark declined
click control button "Approve rustls 0.23.46" in "Mutator"
wait 600ms
mark one-approved
click control button "Approve rustls-webpki 0.103.16" in "Mutator"
wait 600ms
mark approved
"#;

/// Replays merge manager history over a clean canonical checkout (nothing marks canonical dirty),
/// naming rows by chat so scripts wait and zoom by name, identically across two processes.
#[test]
fn the_merge_managers_history_records_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let first = record_twice(Some("manager"), Scene::Manager);
    let opened = mark(&first, "manager").layout;
    let scrolled = mark(&first, "landed").layout;
    for row in [
        "Building and testing, running",
        "Bigger icons: queued",
        "Faster file search: integrated",
    ] {
        assert_control_count(opened, "list_item", row, 1);
    }
    assert_control_count(scrolled, "list_item", "World clock in the bar: landed", 1);
    // A row names the chat whose work it records; the proposal's number is
    // only in the text an opened row shows.
    let opened_controls = mutator_controls(opened);
    let scrolled_controls = mutator_controls(scrolled);
    for labels in [&opened_controls, &scrolled_controls] {
        assert!(
            !labels
                .iter()
                .any(|&(role, label)| role == "list_item" && label.contains("f007a11c")),
            "{labels:#?}"
        );
    }
    assert!(
        opened_controls
            .iter()
            .any(|&(role, label)| role == "text" && label.starts_with("Testing ")),
        "{opened_controls:#?}"
    );
    for layout in first["sidecar"]["layouts"].as_array().unwrap() {
        let labels = mutator_controls(layout);
        assert!(
            !labels.iter().any(|&(_, label)| label.contains("dirty")),
            "{labels:#?}"
        );
    }
}

/// Tests the dependency approval card: Decline keeps the card (marked declined, no second Decline),
/// each Approve removes its release, and the last lands the work; identical across two processes.
#[test]
fn a_landing_held_for_dependency_approval_records_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let first = record_twice(Some("manager-dependency"), Scene::ManagerDependency);
    let asked = mark(&first, "asked");
    for button in [
        "Approve rustls 0.23.46",
        "Approve rustls-webpki 0.103.16",
        "Decline landing for dependencies",
    ] {
        assert_has_control(asked.layout, "button", button);
    }
    let declined = mark(&first, "declined");
    assert_control_count(
        declined.layout,
        "button",
        "Decline landing for dependencies",
        0,
    );
    assert_has_control(declined.layout, "button", "Approve rustls 0.23.46");
    let one = mark(&first, "one-approved").layout;
    assert_control_count(one, "button", "Approve rustls 0.23.46", 0);
    assert_has_control(one, "button", "Approve rustls-webpki 0.103.16");
    let approved = mark(&first, "approved").layout;
    let approved_controls = mutator_controls(approved);
    assert!(
        !approved_controls
            .iter()
            .any(|&(role, label)| role == "button" && label.starts_with("Approve ")),
        "{approved_controls:#?}"
    );
    assert_has_control(approved, "list_item", "Secure downloads: landed");
    assert_ne!(asked.sha256, declined.sha256, "the declined card is drawn");
}

/// Verifies a resting merge manager over a clean canonical checkout counts both the conflict handed
/// back and work queued after opening in both the page and sidebar counts.
#[test]
fn a_resting_merge_manager_reads_clean() {
    seeddesk_test_seal::seal_test!();
    let take = record_once("manager-resting", Scene::ManagerResting);
    let layout = mark(&take, "manager").layout;
    assert_has_control(layout, "text", "2 merges left; canonical checkout is clean");
    assert_has_control(
        layout,
        "list_item",
        "Dark mode for Paint: resolving conflict in its chat",
    );
    let labels = mutator_controls(layout);
    assert!(
        !labels.iter().any(|&(_, label)| label.contains("dirty")),
        "{labels:#?}"
    );
}

const GATES: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "World clock in the bar" model claude-opus55 <<END
you: Add a world clock to the bar.
agent: Done: Tokyo and New York stand beside the local time.
END
chat "Faster startup" model claude-opus55 <<END
you: Make SeedDesk start faster.
agent: Done: the broker now starts its services side by side.
END
open "Mutator"
wait 600ms
mark opened
gate "World clock in the bar" running jobs 0/12
gate "Faster startup" running
wait 1200ms
gate "World clock in the bar" running jobs 7/12 running 3
wait 400ms
mark running
gate "World clock in the bar" passed
gate "Faster startup" passed
offer "Faster startup" untested "src/compositor/mod.rs"
wait 300ms
mark passed
click control list_item "Faster startup" in "Mutator"
wait 300ms
mark untested
click control button "Merge untested" in "Mutator"
wait 300ms
mark queued
landed "Faster startup" restart
wait 300ms
mark landed
click control button "Restart SeedDesk" in mutator
wait 300ms
mark confirming
click control list_item "World clock in the bar" in mutator
gate "World clock in the bar" running
wait 1100ms
gate "World clock in the bar" failed
wait 300ms
mark rejected
"#;
/// The hand confirms Restart SeedDesk, which a recording never does.
const RESTARTED: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "Faster startup" model claude-opus55 <<END
END
open "Mutator"
wait 600ms
landed "Faster startup" restart
wait 300ms
click control button "Restart SeedDesk" in mutator
wait 300ms
click control button "Confirm restart" in mutator
wait 300ms
"#;

/// Verifies host/manager gate states across two processes: running jobs/notices, Try this version
/// on pass, Merge untested for stable-boundary changes, no buttons once queued, and Restart
/// SeedDesk confirmation on landing.
#[test]
fn gates_and_landings_record_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let first = record_twice(Some("gates"), Scene::Gates);
    for (mark_name, role, label, count) in [
        ("running", "button", "Try this version", 0),
        ("passed", "button", "Try this version", 1),
        ("untested", "button", "Merge untested", 1),
        ("queued", "button", "Merge untested", 0),
        ("opened", "button", "Restart SeedDesk", 0),
        ("running", "button", "Restart SeedDesk", 0),
        ("passed", "button", "Restart SeedDesk", 0),
        ("untested", "button", "Restart SeedDesk", 0),
        ("queued", "button", "Restart SeedDesk", 0),
        ("landed", "button", "Restart SeedDesk", 1),
        ("landed", "list_item", "Faster startup", 1),
        ("confirming", "button", "Confirm restart", 1),
        ("rejected", "button", "Try this version", 0),
    ] {
        assert_control_count(mark(&first, mark_name).layout, role, label, count);
    }
    let marks = [
        "opened",
        "running",
        "passed",
        "untested",
        "queued",
        "landed",
        "confirming",
        "rejected",
    ];
    for pair in marks.windows(2) {
        assert_ne!(
            mark(&first, pair[0]).digest,
            mark(&first, pair[1]).digest,
            "{pair:?} are drawn alike"
        );
    }
}

/// The hand's press on Confirm restart would restart SeedDesk, which no
/// recording does: the recording fails saying so, at that line.
#[test]
fn confirming_restart_seeddesk_ends_the_recording() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let (output, _) = run_helper(
        directory.path(),
        "restarted",
        Scene::Restarted,
        player::Typing::AsTyped,
    );
    assert!(
        !output.status.success(),
        "the recording restarted nothing and went on"
    );
    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(
        printed.contains("the hand confirmed Restart SeedDesk"),
        "{printed}"
    );
}

const POOL: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "World clock in the bar" model claude-opus55 <<END
END
chat "Dark mode for Paint" model claude-opus55 <<END
END
pool server "builder"
pool priority "World clock in the bar"
pool side-queue "Dark mode for Paint"
pool run "World clock in the bar" build-rust-mutator on "builder" for 90s
pool wait "World clock in the bar" tests-root-footage-mutator after build-rust-mutator
pool run merge-manager tests-root-footage
pool wait "Dark mode for Paint" clippy-seeddesk-mutator
pool wait "Dark mode for Paint" fmt-seeddesk-mutator
pool done tests-root-footage passed took 70s
pool done tests-root-footage failed took 65s on "builder"
open "Mutator"
wait 600ms
click control button "Test Jobs" in "Mutator"
wait for control list_item "build-rust-mutator on builder" in "Mutator"
wait 300ms
mark running
key pagedown
wait 2.5s
mark later
key pageup
key right
wait for control list_item "tests-root-footage-mutator · after build-rust-mutator, not ready yet" in "Mutator"
wait 300ms
mark queue
key pagedown
wait for control list_item "clippy-seeddesk-mutator, looked at next" in "Mutator"
wait 300ms
mark side-queue
key right
wait 300ms
mark jobs
key right
wait 300ms
mark files
key right
wait 300ms
key right
wait 300ms
mark scheduler
"#;
/// Feeds Test Jobs from the footage role's scheduler status/history alongside the recorded
/// checkout's declared jobs and tracked files; elapsed times advance on re-polls and record
/// identically twice.
#[test]
fn the_test_worker_pool_records_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let first = record_twice(Some("pool"), Scene::Pool);
    let running = mark(&first, "running");
    assert_control_count(
        running.layout,
        "list_item",
        "build-rust-mutator on builder",
        1,
    );
    let later = mark(&first, "later");
    assert_control_count(
        later.layout,
        "list_item",
        "tests-root-footage on This computer",
        1,
    );
    for owner in [
        "World clock in the bar, 1 running · 1 waiting",
        "Merge Manager, 1 running",
    ] {
        assert_control_count(running.layout, "text", owner, 1);
    }
    // Both machines are tiles, the server by the alias it is listed under.
    let running_controls = mutator_controls(running.layout);
    for machine in ["This computer", "builder"] {
        assert!(
            running_controls
                .iter()
                .any(|&(role, label)| role == "text" && label.starts_with(machine)),
            "{machine}: {running_controls:#?}"
        );
    }
    let queue = mark(&first, "queue").layout;
    assert_control_count(
        queue,
        "list_item",
        "tests-root-footage-mutator · after build-rust-mutator, not ready yet",
        1,
    );
    let side = mark(&first, "side-queue").layout;
    for cell in [
        "clippy-seeddesk-mutator, looked at next",
        "fmt-seeddesk-mutator, ready",
    ] {
        assert_control_count(side, "list_item", cell, 1);
    }
    // The Priority chat's card is served first.
    let queue_controls = mutator_controls(queue);
    assert!(
        queue_controls
            .iter()
            .any(|&(role, label)| role == "text" && label.starts_with("#1 World clock in the bar")),
        "{queue_controls:#?}"
    );
    // The jobs pages count what the recorded checkout declares and tracks,
    // where the window's own repository declares nothing.
    let counted = |mark_name: &str, tab: &str| -> u64 {
        let labels = mutator_controls(mark(&first, mark_name).layout);
        labels
            .iter()
            .find_map(|&(role, label)| {
                (role == "button")
                    .then(|| label.strip_prefix(&format!("{tab}  ")))
                    .flatten()
                    .and_then(|count| count.parse().ok())
            })
            .unwrap_or_else(|| panic!("no {tab} tab with a count: {labels:#?}"))
    };
    assert!(counted("jobs", "All jobs") > 100);
    assert!(counted("files", "Files") > 1000);
    assert_ne!(running.sha256, later.sha256, "the running time grows");
    assert_has_control(mark(&first, "scheduler").layout, "button", "Scheduler");
}

const REORDER: &str = r#"
display 1280x720@30
lead-in 300ms
app mutator
chat "First in line" model claude-opus55 <<END
END
chat "Second in line" model claude-opus55 <<END
END
chat "Carried to the top" model claude-opus55 <<END
END
open "Mutator"
wait 600ms
glide control list_item "Carried to the top" in "Mutator"
wait 200ms
mark before
press
glide control list_item "First in line" in "Mutator" over 600ms
wait 200ms
mark carried
release
wait 300ms
mark dropped
"#;

#[track_caller]
fn control_top(layout: &serde_json::Value, role: &str, label: &str) -> f64 {
    layout["controls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|control| {
            control["source"] == "mutator" && control["role"] == role && control["label"] == label
        })
        .and_then(|control| control["rect"][1].as_f64())
        .unwrap_or_else(|| panic!("{role} {label:?} in {layout:#?}"))
}

/// Verifies pointer glide updates dragged chat rows frame by frame before release (not only on
/// drop), making room in the list as the row is carried.
#[test]
fn a_chat_row_carried_by_the_hand_moves_before_it_is_let_go() {
    seeddesk_test_seal::seal_test!();
    let take = record_once("reorder", Scene::Reorder);
    let before = mark(&take, "before").layout;
    let carried = mark(&take, "carried").layout;
    let dropped = mark(&take, "dropped").layout;
    let top = |layout, label| control_top(layout, "list_item", label);
    let rows =
        ["First in line", "Second in line", "Carried to the top"].map(|label| top(before, label));
    assert!(rows[0] < rows[1] && rows[1] < rows[2], "{rows:?}");
    assert_eq!(top(carried, "First in line"), rows[1], "{carried:#?}");
    assert_eq!(top(carried, "Second in line"), rows[2], "{carried:#?}");
    assert_eq!(top(dropped, "Carried to the top"), rows[0], "{dropped:#?}");
    assert_eq!(top(dropped, "First in line"), rows[1], "{dropped:#?}");
    assert_eq!(top(dropped, "Second in line"), rows[2], "{dropped:#?}");
}
