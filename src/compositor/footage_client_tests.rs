//! The footage recorder with a real application on its clock: Calculator's
//! build made for footage (the shared toolkit's `footage` feature), which
//! `build-calculator-footage` builds. A sibling of the recorder's own
//! tests, with its own job, so those need no app build.

use super::footage::{audio::tests::Heard, player, script};
use std::path::{Path, PathBuf};

const HELPER: &str = "compositor::footage_client_tests::recorded_calculator_helper";
const HELPER_OUTPUT: &str = "SEEDDESK_FOOTAGE_HELPER_OUTPUT";
/// Set to have the helper tell the application the time between the key
/// events of every typed character ([`player::Typing::EachAnswered`]).
const HELPER_EACH_KEY_ANSWERED: &str = "SEEDDESK_FOOTAGE_HELPER_EACH_KEY_ANSWERED";

/// Which scene the helper records: Calculator's own by default.
const HELPER_SCENE: &str = "SEEDDESK_FOOTAGE_HELPER_SCENE";

const GERMAN_SCENE: &str = "german";
const GERMAN: &str = r#"
display 960x720@30
lead-in 300ms
keyboard de
app calculator
open "Calculator"
wait for control text-field "the line being typed, still empty" in calculator
mark empty
type "Größer" cadence 70ms
wait 300ms
mark typed
wait 100ms
"#;

const REPOSITORY_SCENE: &str = "repository";
const REPOSITORY: &str = r#"
display 960x720@30
lead-in 300ms
app repository:demo:demo-sums
open "Demo sums"
wait for control text-field "the line being typed, still empty" in demo-sums
type "6*7" cadence 70ms
key enter
wait 300ms
mark answer
wait 100ms
"#;

const TAKE_OVER_SCENE: &str = "take-over";
const TAKE_OVER: &str = r#"
display 960x720@30
lead-in 300ms
app calculator
open "Calculator"
wait for control text-field "the line being typed, still empty" in calculator
take-over "Rechnen" window "Calculator" tint 3
agent-click control text-field "the line being typed, still empty" in calculator
agent-type "6*7" cadence 60ms
wait 200ms
mark typed
agent-key enter
wait 300ms
mark answered
take-back
wait 200ms
mark taken
wait 100ms
"#;

/// The scene in which SeedTerm, opened from the Start menu, runs `make build`
/// in the recording's sealed shell: no program starts, and the script's
/// output appears line by line on the recorder's clock.
const SEEDTERM_SCENE: &str = "seedterm";
const SEEDTERM: &str = r#"
display 960x720@30
lead-in 300ms
app seedterm
file SeedDesk/README.md <<END
SeedDesk
END
shell in SeedDesk
shell "make build" <<END cadence 200ms
Dependency supply-chain precheck passed: 303 exact crates.io versions are at least 30 days old
\wait 600ms
    Finished `release` profile [optimized] target(s) in 41.38s
END
open "SeedTerm"
wait 500ms
mark prompt
type "make build" cadence 60ms
key enter
mark typed
wait 300ms
mark precheck
wait 700ms
mark finished
wait 200ms
"#;

/// The same, typing a command the script gives no output for, which fails
/// the recording naming it: nothing of the machine's runs instead.
const SEEDTERM_UNSCRIPTED_SCENE: &str = "seedterm-unscripted";
const SEEDTERM_UNSCRIPTED: &str = r#"
display 960x720@30
lead-in 300ms
app seedterm
open "SeedTerm"
wait 500ms
type "sudo make run-fast\n" cadence 60ms
wait 500ms
"#;

const SPACE_TURN_SCENE: &str = "space-turn";
const SPACE_TURN: &str = r#"
display 960x720@30
lead-in 300ms
pointer hidden
app calculator
open "Calculator"
wait for control text-field "the line being typed, still empty" in calculator
click control button "Maximize" in "Calculator"
wait 100ms
type "3d: escape((a^2 - b^2 + x, 2 a b + y, c^2 + z), (a, b, c), (x, y, z), 10)" cadence 10ms
key enter
wait 200ms
move 480,300
mark shown
press
move 500,300
mark turned
move 520,300
mark turned_again
wait 1s
mark held
release
wait 100ms
"#;

const CALCULATOR: &str = r#"
display 960x720@30
lead-in 300ms
app calculator
open "Calculator"
wait for control text-field "the line being typed, still empty" in calculator
mark opened
type "12*(3+4)" cadence 70ms
key enter
wait 300ms
mark answer
wait 200ms
mark unthemed
theme sci-fi
mark themed
wait 200ms
click control button "Minimize" in "Calculator"
mark leaving
wait 500ms
mark minimized
"#;

/// Calculator typed into, then minimized and brought back a second later, in a
/// theme that gives each of the two a single note of its own.
const MINIMIZED_AND_BACK: &str = r#"
display 960x720@30
theme hourglass
appearance typing_sounds true
lead-in 300ms
app calculator
open "Calculator"
wait for control text-field "the line being typed, still empty" in calculator
wait 500ms
mark opened
type "6*7" cadence 200ms
key enter
wait 1s
mark typed
click control button "Minimize" in "Calculator"
wait 1s
click control window_button "Calculator window"
wait 1s
"#;

/// Records `CALCULATOR` in a process of its own, as one `make footage`
/// does, and writes its frame digests and sidecar where the parent asked.
/// With a frame directory named, the whole recording is kept there too.
#[test]
#[ignore = "subprocess entry for the footage application test"]
fn recorded_calculator_helper() {
    seeddesk_test_seal::seal_test!();
    let output = PathBuf::from(std::env::var_os(HELPER_OUTPUT).unwrap());
    let kept = std::env::var_os("SEEDDESK_APP_FRAME_DIR").map(|directory| {
        let path = PathBuf::from(directory)
            .join("footage-calculator")
            .join(output.file_stem().unwrap());
        std::fs::create_dir_all(&path).unwrap();
        path
    });
    let scene = std::env::var(HELPER_SCENE).unwrap_or_default();
    let text = match scene.as_str() {
        GERMAN_SCENE => GERMAN,
        REPOSITORY_SCENE => REPOSITORY,
        TAKE_OVER_SCENE => TAKE_OVER,
        SEEDTERM_SCENE => SEEDTERM,
        SEEDTERM_UNSCRIPTED_SCENE => SEEDTERM_UNSCRIPTED,
        SPACE_TURN_SCENE => SPACE_TURN,
        _ => CALCULATOR,
    };
    let script = script::parse(text).unwrap();
    let repository_apps = if scene == REPOSITORY_SCENE {
        demo_repository()
    } else {
        player::RepositoryApps::default()
    };
    let typing = if std::env::var_os(HELPER_EACH_KEY_ANSWERED).is_some() {
        player::Typing::EachAnswered
    } else {
        player::Typing::AsTyped
    };
    let recorded = player::record_with(&script, text, kept.as_deref(), typing, repository_apps);
    if scene == SEEDTERM_UNSCRIPTED_SCENE {
        // What failed the recording is the parent's to judge.
        let failure = format!("{:#}", recorded.err().expect("the recording fails"));
        seeddesk_atomic_file::write(
            &output,
            serde_json::to_vec(&serde_json::json!({ "failure": failure })).unwrap(),
        )
        .unwrap();
        return;
    }
    let recording = recorded.unwrap_or_else(|error| panic!("{error:#}"));
    // Every marked frame as a picture beside the answer, which the parent
    // keeps as failure evidence when two recordings part.
    recording
        .write_marked(&output.with_extension("marks"))
        .unwrap();
    seeddesk_atomic_file::write(
        &output,
        serde_json::to_vec(&serde_json::json!({
            "frames": recording.frames,
            "calculator": calculator_digests(&recording),
            "sidecar": recording.sidecar,
        }))
        .unwrap(),
    )
    .unwrap();
}

/// A temporary asset repository's one app, as `make footage` names it to the
/// recorder: the catalog entry of Calculator's under an id, title and
/// repository of its own, run by Calculator's footage build.
fn demo_repository() -> player::RepositoryApps {
    let mut application = player::catalog()
        .unwrap()
        .into_iter()
        .find(|application| application.id == "calculator")
        .expect("Calculator is in the built app catalog");
    application.id = "demo-sums".into();
    application.title = "Demo sums".into();
    application.locales.clear();
    application.artifact = "app-demo-sums".into();
    application.repository = Some("demo".into());
    application.open_types.clear();
    application.open_extensions.clear();
    let directory = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(
        directory.path().join(player::REPOSITORY_APPS_FILE),
        serde_json::to_vec(&serde_json::json!({
            "applications": [application],
            "executables": {"demo-sums": player::footage_executable("calculator")},
        }))
        .unwrap(),
    )
    .unwrap();
    player::RepositoryApps::beside(directory.path()).unwrap()
}

fn marked_frame<'a>(
    sidecar: &'a serde_json::Value,
    name: &str,
) -> (&'a serde_json::Value, &'a serde_json::Value) {
    let index = sidecar["marks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mark| mark["name"] == name)
        .unwrap()["frame"]
        .as_u64()
        .unwrap() as usize;
    let frame = &sidecar["frames"][index];
    let layout = &sidecar["layouts"][frame["layout"].as_u64().unwrap() as usize];
    (frame, layout)
}

/// The digest of what Calculator's window shows in each marked frame: the
/// part the app draws, as the frame's layout places it.
fn calculator_digests(recording: &player::Recording) -> serde_json::Value {
    use sha2::Digest;
    let sidecar = &recording.sidecar;
    let width = sidecar["video"]["width"].as_u64().unwrap() as usize;
    let mut digests = serde_json::Map::new();
    for (name, pixels) in &recording.marked {
        let (_, layout) = marked_frame(sidecar, name);
        let Some(window) = layout["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["app"] == "calculator")
        else {
            continue;
        };
        let [left, top, columns, rows] =
            [0, 1, 2, 3].map(|index| window["content"][index].as_f64().unwrap() as usize);
        let mut digest = sha2::Sha256::new();
        for row in top..top + rows {
            let start = (row * width + left) * 4;
            digest.update(&pixels[start..start + columns * 4]);
        }
        digests.insert(
            name.clone(),
            serde_json::Value::String(
                digest
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            ),
        );
    }
    serde_json::Value::Object(digests)
}

#[track_caller]
fn compare_two_takes(
    first: (&str, player::Typing),
    second: (&str, player::Typing),
    scene: &str,
    check_sidecar: bool,
    mismatch_context: &str,
) -> serde_json::Value {
    let directory = tempfile::tempdir().unwrap();
    let one_take = record_typing_in_a_process_of_its_own(directory.path(), first.0, first.1, scene);
    let other_take =
        record_typing_in_a_process_of_its_own(directory.path(), second.0, second.1, scene);
    let one = one_take["frames"].as_array().unwrap();
    let other = other_take["frames"].as_array().unwrap();
    let differing = one
        .iter()
        .zip(other)
        .enumerate()
        .filter(|(_, (one, other))| one != other)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if !differing.is_empty() || one.len() != other.len() {
        player::keep_marked_as_evidence(directory.path(), &[first.0, second.0]);
    }
    assert_eq!(one.len(), other.len());
    assert!(
        differing.is_empty(),
        "frames {differing:?} differ: {mismatch_context}"
    );
    if check_sidecar {
        assert_eq!(one_take["sidecar"], other_take["sidecar"]);
    }
    one_take
}

/// Two recordings of `scene`, each by a process of its own, whose frames
/// and sidecars must be the same.
#[track_caller]
fn record_twice(scene: &str) -> serde_json::Value {
    compare_two_takes(
        ("first", player::Typing::AsTyped),
        ("second", player::Typing::AsTyped),
        scene,
        true,
        "the frames part between two recordings",
    )
}

fn controls_at<'a>(
    sidecar: &'a serde_json::Value,
    mark: &str,
    source: &str,
) -> Vec<&'a serde_json::Value> {
    let (_, layout) = marked_frame(sidecar, mark);
    layout["controls"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|control| control["source"] == source)
        .collect()
}

#[track_caller]
fn assert_has_control(
    sidecar: &serde_json::Value,
    mark: &str,
    source: &str,
    role: &str,
    label: &str,
    message: &str,
) {
    let controls = controls_at(sidecar, mark, source);
    assert!(
        controls
            .iter()
            .any(|control| control["role"] == role && control["label"] == label),
        "{message}: {controls:#?}"
    );
}

fn record_typing_in_a_process_of_its_own(
    directory: &Path,
    take: &str,
    typing: player::Typing,
    scene: &str,
) -> serde_json::Value {
    let output = directory.join(format!("{take}.json"));
    let mut helper = std::process::Command::new(std::env::current_exe().unwrap());
    helper
        .args([
            "--exact",
            HELPER,
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HELPER_OUTPUT, &output)
        .env(HELPER_SCENE, scene);
    if typing == player::Typing::EachAnswered {
        helper.env(HELPER_EACH_KEY_ANSWERED, "1");
    }
    let status = helper.status().unwrap();
    assert!(status.success(), "the {take} recording failed: {status}");
    serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap()
}

/// Calculator reads the recorder's clock and every frame waits until drawn, so two separate-process
/// recordings produce identical frames regardless of speed.
#[test]
fn an_application_on_the_recorders_clock_records_the_same_frames_twice() {
    seeddesk_test_seal::seal_test!();
    let first = record_twice("");

    let sidecar = &first["sidecar"];
    let frame = |name: &str| {
        let (frame, layout) = marked_frame(sidecar, name);
        (frame["sha256"].as_str().unwrap(), layout)
    };
    let (opened, opened_layout) = frame("opened");
    let (answered, answer_layout) = frame("answer");
    assert_ne!(opened, answered, "the typed sum and its answer are drawn");
    for layout in [opened_layout, answer_layout] {
        let windows = layout["windows"].as_array().unwrap();
        assert!(
            windows.iter().any(|window| window["app"] == "calculator"
                && window["focused"] == true
                && window["rect"][2].as_f64().unwrap() > 0.0),
            "Calculator's window is in the layout: {windows:#?}"
        );
    }
    assert_has_control(
        sidecar,
        "answer",
        "calculator",
        "answer",
        "= 84",
        "Calculator's answer is in the layout",
    );
    // The theme changes as Settings changes it, and the running app shows
    // it in the very frame the desktop does, however fast it read it.
    let (unthemed, _) = frame("unthemed");
    let (themed, _) = frame("themed");
    assert_ne!(unthemed, themed, "the desktop shows the new theme");
    let calculator = &first["calculator"];
    assert_ne!(
        calculator["unthemed"], calculator["themed"],
        "Calculator shows the new theme in the frame the desktop does"
    );
    // What the desktop plays is named with its theme and its instant; the
    // theme is the one the script switched to, and the instant the hand's.
    let sounds = sidecar["sounds"].as_array().unwrap();
    let minimise = sounds
        .iter()
        .find(|sound| sound["event"] == "window_minimise")
        .unwrap_or_else(|| panic!("minimizing played a sound: {sounds:#?}"));
    assert_eq!(minimise["theme"], "sci-fi");
    let presses = sidecar["presses"].as_array().unwrap();
    let release = presses.last().unwrap()["released"].as_f64().unwrap();
    let minimised_at = minimise["time"].as_f64().unwrap();
    assert!(
        (minimised_at - release).abs() < 1e-6,
        "minimized when the button was let go: {minimised_at} and {release}"
    );
    let (_, minimized) = frame("minimized");
    assert!(
        !minimized["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|window| window["app"] == "calculator"),
        "Calculator is minimized: {minimized:#?}"
    );
}

/// What a person at the desktop would have heard is in `footage.wav`, as long
/// as the video: each key struck, and the window going and coming back, each at
/// its instant and its own pitch.
#[test]
fn typed_keys_and_a_minimized_window_are_heard_when_they_sound() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let script = script::parse(MINIMIZED_AND_BACK).unwrap();
    let recording = player::record_without_video(&script, MINIMIZED_AND_BACK, directory.path())
        .unwrap_or_else(|error| panic!("{error:#}"));
    let sidecar = &recording.sidecar;
    let heard = Heard::read(directory.path());
    assert_eq!(sidecar["audio"]["file"], "footage.wav");
    assert_eq!(heard.0.len(), recording.frames.len() * 48_000 / 30);

    let sounds = sidecar["sounds"].as_array().unwrap();
    let named = |prefix: &str| {
        sounds
            .iter()
            .filter(|sound| sound["event"].as_str().unwrap().starts_with(prefix))
            .map(|sound| sound["time"].as_f64().unwrap())
            .collect::<Vec<_>>()
    };
    let marked = |name| marked_frame(sidecar, name).0["time"].as_f64().unwrap();
    let typing = marked("opened")..marked("typed");
    let keys = sidecar["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["time"].as_f64().unwrap())
        .filter(|time| typing.contains(time))
        .collect::<Vec<_>>();
    assert_eq!(keys.len(), 4);
    let typed = named("typing_");
    assert_eq!(typed.len(), keys.len(), "one sound a key: {sounds:#?}");
    for (sound, key) in typed.iter().zip(&keys) {
        assert!((sound - key).abs() < 1e-6, "{typed:?} and {keys:?}");
        assert!(!heard.silent(*sound, sound + 0.02));
    }

    // Hourglass's B for a window minimized and F sharp for one brought back, each
    // as the button that did it was let go.
    let presses = sidecar["presses"].as_array().unwrap();
    let [minimize, restore] = presses.as_slice() else {
        panic!("two clicks: {presses:#?}");
    };
    for (event, press, note) in [
        ("window_minimise", minimize, 59),
        ("window_unminimise", restore, 66),
    ] {
        let heard_at = named(event);
        let [time] = heard_at[..] else {
            panic!("one {event}: {sounds:#?}");
        };
        let released = press["released"].as_f64().unwrap();
        assert!(
            (time - released).abs() < 1e-6,
            "{event} at {time}, let go at {released}"
        );
        assert!(heard.silent(time - 0.1, time - 0.001));
        assert!(!heard.silent(time, time + 0.02));
        assert_eq!(heard.note(time, time + 0.24), note);
    }
}

/// Calculator finishes rendering each 3D view while the recorder's clock pauses
/// (`docs/agents/reference/FOOTAGE.md`), so the second turned frame already matches a frame 1s
/// later regardless of software rendering speed.
#[test]
fn a_shape_in_space_is_finished_in_every_frame_it_is_turned_in() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let recorded = record_typing_in_a_process_of_its_own(
        directory.path(),
        "turned",
        player::Typing::AsTyped,
        SPACE_TURN_SCENE,
    );
    let sidecar = &recorded["sidecar"];
    let calculator = &recorded["calculator"];
    let at = |name: &str| marked_frame(sidecar, name).0["time"].as_f64().unwrap();
    // The clock moved one refresh between the two steps, whatever the card took.
    assert!(
        (at("turned_again") - at("turned") - 1.0 / 30.0).abs() < 1e-6,
        "one frame apart: {} and {}",
        at("turned"),
        at("turned_again")
    );
    let shown = calculator["shown"].as_str().unwrap();
    let turned = calculator["turned"].as_str().unwrap();
    let turned_again = calculator["turned_again"].as_str().unwrap();
    let held = calculator["held"].as_str().unwrap();
    if shown == turned || turned == turned_again || turned_again != held {
        player::keep_marked_as_evidence(directory.path(), &["turned"]);
    }
    assert_ne!(shown, turned, "the first step turns the shape");
    assert_ne!(turned, turned_again, "the second step turns it on");
    assert_eq!(
        turned_again, held,
        "the frame after the second step is the finished picture of that view"
    );
}

/// A German keyboard types `Größer`, its umlaut and its ß from the keys and
/// modifiers its keymap has them on, and Calculator shows exactly that line.
#[test]
fn a_german_keyboard_types_umlauts_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let recorded = record_twice(GERMAN_SCENE);
    let sidecar = &recorded["sidecar"];
    assert_has_control(
        sidecar,
        "typed",
        "calculator",
        "text-field",
        "Größer",
        "Calculator's line holds what was typed",
    );
    let caret = |mark: &str| {
        let (_, layout) = marked_frame(sidecar, mark);
        let caret: Vec<f64> = serde_json::from_value(layout["caret"].clone())
            .unwrap_or_else(|_| panic!("no caret at {mark}: {layout:#?}"));
        let window = layout["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["app"] == "calculator")
            .unwrap();
        let rect: Vec<f64> = serde_json::from_value(window["rect"].clone()).unwrap();
        assert!(
            caret[0] >= rect[0]
                && caret[0] + caret[2] <= rect[0] + rect[2]
                && caret[1] >= rect[1]
                && caret[1] + caret[3] <= rect[1] + rect[3],
            "the caret {caret:?} lies in Calculator's window {rect:?}"
        );
        caret
    };
    let (empty, typed) = (caret("empty"), caret("typed"));
    assert!(typed[0] > empty[0] + 20.0, "{empty:?} -> {typed:?}");
    assert_eq!(typed[1], empty[1], "the caret stays on its line");
    let typed: String = sidecar["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["key"].as_str().unwrap())
        .skip_while(|key| *key != "G")
        .collect();
    assert_eq!(typed, "Größer");
}

#[test]
fn a_repositorys_app_records_the_same_frames_twice() {
    seeddesk_test_seal::seal_test!();
    let recorded = record_twice(REPOSITORY_SCENE);
    assert_has_control(
        &recorded["sidecar"],
        "answer",
        "demo-sums",
        "answer",
        "= 42",
        "the app's answer is in the layout",
    );
    let sounds = recorded["sidecar"]["sounds"].as_array().unwrap();
    assert!(
        sounds.is_empty(),
        "Original has no sound for this: {sounds:?}"
    );
}

/// Tests Take Over via the broker's window-control session: the agent types and presses Enter in
/// Calculator, then the hand's click reclaims it and pauses the agent, identically across two runs.
#[test]
fn an_agent_given_a_window_through_take_over_types_into_it_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let recorded = record_twice(TAKE_OVER_SCENE);
    assert_has_control(
        &recorded["sidecar"],
        "typed",
        "calculator",
        "text-field",
        "6*7",
        "Calculator's line holds what the agent typed",
    );
}

/// SeedTerm talks to the recording's sealed shell (prompt naming session account and start folder)
/// and streams scripted `make build` output on the recorder's clock, identically across two runs.
#[test]
fn seedterm_plays_its_scripted_commands_the_same_twice() {
    seeddesk_test_seal::seal_test!();
    let recorded = record_twice(SEEDTERM_SCENE);
    let sidecar = &recorded["sidecar"];
    let controls = controls_at(sidecar, "prompt", "seedterm");
    assert!(
        controls
            .iter()
            .any(|control| control["label"] == "seeddesk@seeddesk: ~/SeedDesk"),
        "SeedTerm's window is named by its shell's prompt: {controls:#?}"
    );
    let shown = ["prompt", "typed", "precheck", "finished"].map(|mark| {
        marked_frame(sidecar, mark).0["sha256"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    for pair in shown.windows(2) {
        assert_ne!(pair[0], pair[1], "each mark shows more of the command");
    }
}

/// A command the script gives no output for fails the recording, naming it
/// and the line that would give it one.
#[test]
fn seedterm_fails_a_recording_at_a_command_the_script_does_not_name() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let recorded = record_typing_in_a_process_of_its_own(
        directory.path(),
        "unscripted",
        player::Typing::AsTyped,
        SEEDTERM_UNSCRIPTED_SCENE,
    );
    let failure = recorded["failure"].as_str().unwrap();
    assert!(
        failure.contains("`sudo make run-fast`")
            && failure.contains("shell \"sudo make run-fast\" <<END"),
        "{failure}"
    );
}

/// Guards against apps reading frame time on the Shift press alone and waiting for presentation
/// before redrawing, which would omit `(` from the next kept frame; `(` must appear in the first
/// frame after its instant regardless of key-read timing.
#[test]
fn a_character_typed_with_shift_is_drawn_in_the_next_frame_however_its_keys_are_read() {
    seeddesk_test_seal::seal_test!();
    compare_two_takes(
        ("as-typed", player::Typing::AsTyped),
        ("each-answered", player::Typing::EachAnswered),
        "",
        false,
        "when every key event is read with a time of its own",
    );
}
