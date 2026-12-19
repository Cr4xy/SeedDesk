//! Guest-acknowledged text entry, chords, and keyboard sequences.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde_json::json;

use super::super::guest::Guest;
use super::super::input::{InputCancellation, InputDelivery};
use super::super::request::VmRequestStop;
use crate::vm_bridge::{
    chord_key, keyboard_key, named_key, VmKeyAction, VmKeyboardStep, VmPortalOutcome, VmPortalReply,
};

/// German xkb layout positions (alt_r for brackets, dead keys + spc); kept in sync with
/// tests/vm/vm_test.py via test_vm_interactive.py.
pub(in super::super) fn typed_key_name(character: char) -> Option<String> {
    let named = match character {
        ' ' => "spc",
        '!' => "shift-1",
        '"' => "shift-2",
        '#' => "backslash",
        '$' => "shift-4",
        '%' => "shift-5",
        '&' => "shift-6",
        '\'' => "shift-backslash",
        '(' => "shift-8",
        ')' => "shift-9",
        '*' => "shift-bracket_right",
        '+' => "bracket_right",
        ',' => "comma",
        '-' => "slash",
        '.' => "dot",
        '/' => "shift-7",
        ':' => "shift-dot",
        ';' => "shift-comma",
        '<' => "less",
        '=' => "shift-0",
        '>' => "shift-less",
        '?' => "shift-minus",
        '@' => "alt_r-q",
        '[' => "alt_r-8",
        '\\' => "alt_r-minus",
        ']' => "alt_r-9",
        '^' => "grave_accent spc",
        '_' => "shift-slash",
        '`' => "shift-equal spc",
        '{' => "alt_r-7",
        '|' => "alt_r-less",
        '}' => "alt_r-0",
        '~' => "alt_r-bracket_right",
        'y' => "z",
        'Y' => "shift-z",
        'z' => "y",
        'Z' => "shift-y",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_owned());
    }
    if !character.is_ascii() {
        return None;
    }
    if character.is_ascii_uppercase() {
        return Some(format!("shift-{}", character.to_ascii_lowercase()));
    }
    (character.is_ascii_lowercase() || character.is_ascii_digit()).then(|| character.to_string())
}
pub(in super::super) fn type_text(
    guest: &mut Guest,
    text: &str,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    // Every character is named before any key is sent, so a run this layout
    // cannot type leaves the guest exactly as it was rather than half typed.
    enum TextInput {
        Physical(String),
        Unicode(char),
    }
    let mut input = Vec::with_capacity(text.chars().count());
    for character in text.chars() {
        ensure!(
            !character.is_control(),
            "text contains a control character; use a named physical key instead"
        );
        if let Some(key) = typed_key_name(character) {
            input.push(TextInput::Physical(key));
        } else {
            input.push(TextInput::Unicode(character));
        }
    }
    ensure!(!input.is_empty(), "text is empty");
    ensure_nothing_is_held(guest)?;
    let mut delivery = InputDelivery::default();
    let mut physical_characters = 0_usize;
    let mut unicode_characters = 0_usize;
    for item in &input {
        stop.ensure_running("while text was being entered")
            .map_err(|error| delivery.cancelled(error))?;
        match item {
            TextInput::Physical(keys) => {
                for key in keys.split_whitespace() {
                    press_qcode_chord(
                        guest,
                        &key.split('-').collect::<Vec<_>>(),
                        Duration::from_millis(KEY_PRESS_HOLD_MS),
                        Some(stop),
                        &mut delivery,
                    )?;
                }
                physical_characters += 1;
            }
            TextInput::Unicode(character) => {
                unicode_hex_input(guest, *character, stop, &mut delivery)?;
                unicode_characters += 1;
            }
        }
    }
    let transport = match (physical_characters, unicode_characters) {
        (_, 0) => "physical_key_positions",
        (0, _) => "linux_unicode_hex_input",
        _ => "mixed_physical_and_unicode_hex_input",
    };
    let method = match (physical_characters, unicode_characters) {
        (_, 0) => "physical key positions",
        (0, _) => "Linux Unicode input",
        _ => "physical key positions and Linux Unicode input",
    };
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Sent {} character(s) to the guest keyboard using {method}.",
            input.len()
        ),
        json!({
            "typed": input.len(),
            "physical_characters": physical_characters,
            "unicode_characters": unicode_characters,
            "transport": transport,
            "unicode_input_method_required": unicode_characters > 0,
            "input_delivery": delivery.fields(),
        }),
    ))
}

fn unicode_hex_input(
    guest: &mut Guest,
    character: char,
    stop: &VmRequestStop<'_>,
    delivery: &mut InputDelivery,
) -> Result<()> {
    // Uses Linux's conventional Ctrl+Shift+U, hex scalar, then Enter via real key transitions; not
    // every client/IME implements it, and no physical key position is claimed.
    press_qcode_chord(
        guest,
        &["ctrl", "shift", "u"],
        Duration::from_millis(KEY_PRESS_HOLD_MS),
        Some(stop),
        delivery,
    )?;
    for digit in format!("{:x}", u32::from(character)).chars() {
        press_qcode(
            guest,
            &digit.to_string(),
            Duration::from_millis(KEY_PRESS_HOLD_MS),
            Some(stop),
            delivery,
        )?;
    }
    press_qcode(
        guest,
        "ret",
        Duration::from_millis(KEY_PRESS_HOLD_MS),
        Some(stop),
        delivery,
    )
}

/// Preserve the familiar key cadence after Linux has acknowledged the down.
const KEY_PRESS_HOLD_MS: u64 = 20;
/// Give shortcut modifiers the same standing time they had before delivery
/// became guest-acknowledged.
const KEY_CHORD_HOLD_MS: u64 = 100;

pub(in super::super) fn ensure_nothing_is_held(guest: &Guest) -> Result<()> {
    ensure!(
        guest.held_keys.is_empty(),
        "a previous keyboard gesture is still held"
    );
    Ok(())
}

pub(in super::super) fn press_key(
    guest: &mut Guest,
    key: &str,
    times: u32,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let name = named_key(key).context("that key has no name on this keyboard")?;
    ensure_nothing_is_held(guest)?;
    let mut delivery = InputDelivery::default();
    for _ in 0..times {
        press_qcode(
            guest,
            name,
            Duration::from_millis(KEY_PRESS_HOLD_MS),
            Some(stop),
            &mut delivery,
        )?;
    }
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!("Pressed {key} {times} time(s)."),
        json!({
            "key": key,
            "times": times,
            "input_delivery": delivery.fields(),
        }),
    ))
}

pub(in super::super) fn key_chord(
    guest: &mut Guest,
    keys: &[String],
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let positions = keys
        .iter()
        .map(|key| chord_key(key).context("that key has no chord position"))
        .collect::<Result<Vec<_>>>()?;
    ensure_nothing_is_held(guest)?;
    let mut delivery = InputDelivery::default();
    press_qcode_chord(
        guest,
        &positions,
        Duration::from_millis(KEY_CHORD_HOLD_MS),
        Some(stop),
        &mut delivery,
    )?;
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!("Pressed {} together.", keys.join(" + ")),
        json!({
            "keys": keys,
            "input_delivery": delivery.fields(),
        }),
    ))
}

pub(in super::super) fn press_qcode(
    guest: &mut Guest,
    qcode: &str,
    duration: Duration,
    stop: Option<&VmRequestStop<'_>>,
    delivery: &mut InputDelivery,
) -> Result<()> {
    press_qcode_chord(guest, &[qcode], duration, stop, delivery)
}

/// Initial release separates adjacent identical presses; downs wait for Linux ack before
/// reverse-order independent releases. Cleanup is uncancellable once a down may have reached QEMU.
pub(in super::super) fn press_qcode_chord(
    guest: &mut Guest,
    qcodes: &[&str],
    duration: Duration,
    stop: Option<&VmRequestStop<'_>>,
    delivery: &mut InputDelivery,
) -> Result<()> {
    let cancellation = stop.map_or(InputCancellation::None, |stop| {
        InputCancellation::Request(*stop)
    });
    let releases = qcodes
        .iter()
        .map(|qcode| (*qcode, false))
        .collect::<Vec<_>>();
    guest.acknowledge_key_states(&releases, cancellation, delivery)?;

    let presses = qcodes
        .iter()
        .map(|qcode| (*qcode, true))
        .collect::<Vec<_>>();
    let gesture = guest
        .acknowledge_key_states(&presses, cancellation, delivery)
        .and_then(|()| {
            interruptible_input_wait(duration, stop).map_err(|error| delivery.cancelled(error))
        });
    let final_releases = qcodes
        .iter()
        .rev()
        .map(|qcode| (*qcode, false))
        .collect::<Vec<_>>();
    let release = guest.acknowledge_key_states(&final_releases, InputCancellation::None, delivery);
    match (gesture, release) {
        (Err(error), _) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

pub(in super::super) fn interruptible_input_wait(
    duration: Duration,
    stop: Option<&VmRequestStop<'_>>,
) -> Result<()> {
    let deadline = seeddesk_core::clock::behaviour() + duration;
    while seeddesk_core::clock::behaviour() < deadline {
        if let Some(stop) = stop {
            stop.ensure_running("during the input gesture")?;
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt an input gesture lasting this long is the request itself, which only
        // time ends; the request's stop is a flag looked at every 20 ms
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
            deadline
                .saturating_duration_since(seeddesk_core::clock::behaviour())
                .min(Duration::from_millis(20)),
        ));
    }
    Ok(())
}

pub(in super::super) fn keyboard_sequence(
    guest: &mut Guest,
    steps: &[VmKeyboardStep],
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    ensure!(!steps.is_empty(), "the keyboard sequence is empty");
    ensure_nothing_is_held(guest)?;
    let started = seeddesk_core::clock::measurement();
    let mut repeat_duration_ms = 0_u64;
    let mut delivery = InputDelivery::default();
    let cancellation = InputCancellation::Request(*stop);
    for step in steps {
        stop.ensure_running("during the keyboard gesture")
            .map_err(|error| delivery.cancelled(error))?;
        let qcode = keyboard_key(&step.key).context("that key has no sequence position")?;
        match step.action {
            VmKeyAction::Down => {
                guest.acknowledge_key_states(&[(qcode, false)], cancellation, &mut delivery)?;
                guest.acknowledge_key_states(&[(qcode, true)], cancellation, &mut delivery)?;
            }
            VmKeyAction::Up => guest.acknowledge_key_states(
                &[(qcode, false)],
                InputCancellation::None,
                &mut delivery,
            )?,
            VmKeyAction::Press => press_qcode(
                guest,
                qcode,
                Duration::from_millis(step.duration_ms.context("press duration is missing")?),
                Some(stop),
                &mut delivery,
            )?,
            VmKeyAction::Repeat => {
                let duration = step.duration_ms.context("repeat duration is missing")?;
                repeat_duration_ms = repeat_duration_ms.saturating_add(duration);
                press_qcode(
                    guest,
                    qcode,
                    Duration::from_millis(duration),
                    Some(stop),
                    &mut delivery,
                )?;
            }
        }
    }
    ensure!(
        guest.held_keys.is_empty(),
        "the keyboard sequence ended with a key held"
    );
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Sent {} balanced physical-key step(s); no key remains held.",
            steps.len()
        ),
        json!({
            "steps": steps.iter().map(|step| json!({
                "key": step.key,
                "action": step.action.wire(),
                "duration_ms": step.duration_ms,
            })).collect::<Vec<_>>(),
            "transport": "qemu_input_event",
            "repeat_policy": if repeat_duration_ms > 0 { "guest" } else { "not_used" },
            "repeat_hold_ms": repeat_duration_ms,
            "elapsed_ms": u64::try_from(seeddesk_core::clock::measured_since(started).as_millis()).unwrap_or(u64::MAX),
            "held_keys": [],
            "input_delivery": delivery.fields(),
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_budget;
    use crate::{
        vm_bridge::{VmKeyAction, VmKeyboardStep, VmPortalOutcome, VmToolRequest},
        vm_lease::VmAuthority,
    };

    use crate::vm_controller::request::VmRequestStop;
    use crate::vm_controller::worker::serve_vm_requests;
    use crate::vm_controller::worker::VmWorkJob;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        time::Duration,
    };

    use crate::vm_controller::guest::test_support::keyboard_guest;
    use crate::vm_controller::guest::test_support::qmp_recorder;
    use crate::vm_controller::guest::test_support::qmp_test_directory;
    use crate::vm_controller::input::InputStateObserver;

    #[test]
    fn typed_characters_are_named_for_where_they_are_on_the_declared_layout() {
        // The generation declares a German layout, so these two trade places.
        assert_eq!(typed_key_name('y').as_deref(), Some("z"));
        assert_eq!(typed_key_name('z').as_deref(), Some("y"));
        assert_eq!(typed_key_name('Y').as_deref(), Some("shift-z"));
        assert_eq!(typed_key_name('a').as_deref(), Some("a"));
        assert_eq!(typed_key_name('A').as_deref(), Some("shift-a"));
        assert_eq!(typed_key_name('7').as_deref(), Some("7"));
        assert_eq!(typed_key_name(' ').as_deref(), Some("spc"));
        // The three positions a US keyboard would name for these type
        // something else entirely here: `minus` types ß, `slash` types -, and
        // `shift-minus` types ?.
        assert_eq!(typed_key_name('-').as_deref(), Some("slash"));
        assert_eq!(typed_key_name('/').as_deref(), Some("shift-7"));
        assert_eq!(typed_key_name('_').as_deref(), Some("shift-slash"));
        assert_eq!(typed_key_name('?').as_deref(), Some("shift-minus"));
        // Everything a path or an expression needs, including the positions
        // that are only reachable behind the right Alt key.
        assert_eq!(typed_key_name('+').as_deref(), Some("bracket_right"));
        assert_eq!(typed_key_name('(').as_deref(), Some("shift-8"));
        assert_eq!(typed_key_name('@').as_deref(), Some("alt_r-q"));
        assert_eq!(typed_key_name('{').as_deref(), Some("alt_r-7"));
        assert_eq!(typed_key_name('|').as_deref(), Some("alt_r-less"));
        assert_eq!(typed_key_name('\\').as_deref(), Some("alt_r-minus"));
        // A dead key prints nothing on its own, so a bare accent is the
        // accent and then a space, which composes into the character itself.
        assert_eq!(typed_key_name('^').as_deref(), Some("grave_accent spc"));
        assert_eq!(typed_key_name('`').as_deref(), Some("shift-equal spc"));
        assert_eq!(typed_key_name('\u{e4}'), None);
        assert_eq!(typed_key_name('\u{1}'), None);
    }

    #[test]
    fn every_printable_ascii_character_has_a_position_to_type_it_from() {
        for code in 0x20..=0x7e_u8 {
            let character = char::from(code);
            assert!(
                typed_key_name(character).is_some(),
                "{character:?} is printable, so type_text has to be able to send it"
            );
        }
    }

    #[test]
    fn a_press_cannot_release_before_the_guest_observes_its_down_state() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 4);
        let authority = VmAuthority {
            epoch: 1,
            incarnation: 9,
        };
        let mut guest = keyboard_guest(temporary.path(), qmp_path, authority);
        let (observer_reader, mut observer_writer) =
            std::os::unix::net::UnixStream::pair().unwrap();
        guest.input_state_observer =
            Some(InputStateObserver::from_stream(observer_reader).unwrap());
        let (observed_sender, observed) = crate::events::mpsc::sync_channel(0);

        let observer = std::thread::spawn(move || {
            let initial_release = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(
                initial_release["arguments"]["events"][0]["data"]["down"],
                json!(false)
            );
            writeln!(
                observer_writer,
                r#"{{"code":30,"available":true,"held":false}}"#
            )
            .unwrap();

            let down = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(down["arguments"]["events"][0]["data"]["down"], json!(true));

            let retry = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(retry["arguments"]["events"][0]["data"]["down"], json!(true));
            assert_eq!(
                retry["arguments"]["events"][0]["data"]["key"]["data"],
                json!("a")
            );
            assert!(
                requests.recv_timeout(Duration::from_millis(75)).is_err(),
                "the one bounded level resubmission must not become an early release"
            );
            writeln!(
                observer_writer,
                r#"{{"code":30,"available":true,"held":true}}"#
            )
            .unwrap();

            let release = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(
                release["arguments"]["events"][0]["data"]["down"],
                json!(false)
            );
            writeln!(
                observer_writer,
                r#"{{"code":30,"available":true,"held":false}}"#
            )
            .unwrap();
            observed
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
        });

        let mut delivery = InputDelivery::default();
        press_qcode(
            &mut guest,
            "a",
            Duration::from_millis(1),
            None,
            &mut delivery,
        )
        .unwrap();
        assert_eq!(
            delivery.fields()["guest_observation"]["boundaries_observed"],
            json!(3)
        );
        assert_eq!(
            delivery.fields()["transport"]["operations_accepted"],
            json!(4)
        );
        assert!(guest.held_keys.is_empty());

        observed_sender.send(()).unwrap();
        observer.join().unwrap();
        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn a_keyboard_error_releases_every_transition_qemu_already_accepted() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (requests_sender, requests) = crate::events::mpsc::channel();
        let qmp_server = std::thread::spawn(move || {
            for exchange in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                writeln!(stream, "{}", json!({"QMP": {}})).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                writeln!(stream, "{}", json!({"return": {}})).unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                requests_sender
                    .send(serde_json::from_str::<serde_json::Value>(&line).unwrap())
                    .unwrap();
                if exchange == 1 {
                    writeln!(
                        stream,
                        "{}",
                        json!({"error": {"class": "GenericError", "desc": "injected"}})
                    )
                    .unwrap();
                } else {
                    writeln!(stream, "{}", json!({"return": {}})).unwrap();
                }
            }
        });

        let authority = VmAuthority {
            epoch: 2,
            incarnation: 3,
        };
        let mut guest = keyboard_guest(temporary.path(), qmp_path, authority);
        let (jobs_sender, jobs) = crate::events::mpsc::sync_channel(1);
        let (reply_sender, reply) = crate::events::mpsc::sync_channel(1);
        jobs_sender
            .send(VmWorkJob {
                authority,
                request: VmToolRequest::KeyboardSequence {
                    steps: vec![
                        VmKeyboardStep {
                            key: "ctrl".to_owned(),
                            action: VmKeyAction::Down,
                            duration_ms: None,
                        },
                        VmKeyboardStep {
                            key: "a".to_owned(),
                            action: VmKeyAction::Press,
                            duration_ms: Some(30),
                        },
                        VmKeyboardStep {
                            key: "ctrl".to_owned(),
                            action: VmKeyAction::Up,
                            duration_ms: None,
                        },
                    ],
                },
                reply: reply_sender,
                call: None,
            })
            .unwrap();
        drop(jobs_sender);
        let (events_sender, _events) = crate::events::mpsc::channel();
        serve_vm_requests(
            &mut guest,
            authority,
            &jobs,
            &events_sender,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let reply = reply.recv().unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Failed);
        assert_eq!(reply.data["input_released"], json!(true));
        assert!(guest.held_keys.is_empty());

        let requests = (0..3)
            .map(|_| {
                requests
                    .recv_timeout(test_budget(Duration::from_secs(1)))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(requests[0]["arguments"]["events"][0]["data"]["down"], false);
        assert_eq!(
            requests[0]["arguments"]["events"][0]["data"]["key"]["data"],
            "ctrl"
        );
        assert_eq!(requests[1]["arguments"]["events"][0]["data"]["down"], true);
        assert_eq!(requests[2]["arguments"]["events"][0]["data"]["down"], false);
        assert_eq!(
            requests[2]["arguments"]["events"][0]["data"]["key"]["data"],
            "ctrl"
        );

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn a_held_modifier_composes_with_the_press_that_follows_it() {
        // All four transitions must share the same QMP input path: QEMU monitor sendkey uses its
        // own keycode list and unordered timer release, which drops held modifiers (U arrives as
        // bare u).
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 6);

        let authority = VmAuthority {
            epoch: 5,
            incarnation: 1,
        };
        let mut guest = keyboard_guest(temporary.path(), qmp_path, authority);
        let (jobs_sender, jobs) = crate::events::mpsc::sync_channel(1);
        let (reply_sender, reply) = crate::events::mpsc::sync_channel(1);
        jobs_sender
            .send(VmWorkJob {
                authority,
                request: VmToolRequest::KeyboardSequence {
                    steps: vec![
                        VmKeyboardStep {
                            key: "ctrl".to_owned(),
                            action: VmKeyAction::Down,
                            duration_ms: None,
                        },
                        VmKeyboardStep {
                            key: "u".to_owned(),
                            action: VmKeyAction::Press,
                            duration_ms: Some(30),
                        },
                        VmKeyboardStep {
                            key: "ctrl".to_owned(),
                            action: VmKeyAction::Up,
                            duration_ms: None,
                        },
                    ],
                },
                reply: reply_sender,
                call: None,
            })
            .unwrap();
        drop(jobs_sender);
        let (events_sender, _events) = crate::events::mpsc::channel();
        serve_vm_requests(
            &mut guest,
            authority,
            &jobs,
            &events_sender,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let reply = reply.recv().unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        assert_eq!(reply.data["transport"], json!("qemu_input_event"));
        assert_eq!(reply.data["held_keys"], json!([]));
        assert!(guest.held_keys.is_empty());

        let sent = (0..6)
            .map(|_| {
                requests
                    .recv_timeout(test_budget(Duration::from_secs(1)))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let transitions = sent
            .iter()
            .map(|request| {
                assert_eq!(
                    request["execute"],
                    json!("input-send-event"),
                    "a held gesture may not reach the monitor: {request}"
                );
                let event = &request["arguments"]["events"][0]["data"];
                (
                    event["key"]["data"].as_str().unwrap().to_owned(),
                    event["down"].as_bool().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            transitions,
            vec![
                ("ctrl".to_owned(), false),
                ("ctrl".to_owned(), true),
                ("u".to_owned(), false),
                ("u".to_owned(), true),
                ("u".to_owned(), false),
                ("ctrl".to_owned(), false),
            ]
        );
        assert!(
            requests.recv_timeout(Duration::from_millis(200)).is_err(),
            "the gesture sent nothing beyond its acknowledged transitions"
        );

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn an_acknowledged_press_is_refused_while_a_gesture_is_still_held() {
        // Verifies a press establishes release and acks down/up on one QMP path, and still refuses
        // if a residual key remains held (which only happens as residue, since failures release
        // all).
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 3);

        let authority = VmAuthority {
            epoch: 6,
            incarnation: 1,
        };
        let mut guest = keyboard_guest(temporary.path(), qmp_path, authority);
        let lease = std::sync::atomic::AtomicBool::new(false);
        let running = VmRequestStop {
            deadline: None,
            lease: &lease,
            call: None,
        };
        let pressed = press_key(&mut guest, "enter", 1, &running).unwrap();
        assert_eq!(pressed.outcome, VmPortalOutcome::Ok, "{pressed:?}");
        assert_eq!(
            pressed.data["input_delivery"]["guest_observation"]["boundaries_observed"],
            json!(3)
        );
        let sent = (0..3)
            .map(|_| {
                requests
                    .recv_timeout(test_budget(Duration::from_secs(1)))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            sent.iter()
                .map(|request| request["arguments"]["events"][0]["data"]["down"]
                    .as_bool()
                    .unwrap())
                .collect::<Vec<_>>(),
            vec![false, true, false]
        );

        guest.held_keys.insert("ctrl".to_owned());
        let held = "a previous keyboard gesture is still held";
        for refused in [
            press_key(&mut guest, "enter", 1, &running).unwrap_err(),
            key_chord(&mut guest, &["ctrl".to_owned(), "a".to_owned()], &running).unwrap_err(),
            type_text(&mut guest, "u", &running).unwrap_err(),
        ] {
            assert_eq!(format!("{refused:#}"), held, "{refused:#}");
        }
        assert!(
            requests.recv_timeout(Duration::from_millis(200)).is_err(),
            "a refused press sends the guest nothing at all"
        );

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }
}
