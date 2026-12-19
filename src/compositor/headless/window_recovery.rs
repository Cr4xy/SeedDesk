//! Real xdg ping/pong, canonical target and manual-deadline recovery paths.
use super::probe::*;
use super::*;
use crate::desktop_protocol::{
    WindowForceQuitOutcome, WindowProbeOutcome, WindowRecoveryUnavailable,
};

fn start() -> HeadlessSession {
    HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
}

fn phase(session: &mut HeadlessSession) -> String {
    session.generation_state()["window_recovery"]["windows"][0]["phase"]["phase"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_close_probes_once_and_only_the_matching_pong_completes_recovery() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("editor", 1));
    client.state.answer_pings = false;
    let view = client.create_window(&mut session, "Editor", (500, 300), None);
    session.chord(&[keys::ALT], keys::F4);
    session.roundtrip(&mut client);
    assert!(client.state.windows[view].close_requested);
    assert_eq!(client.state.pings.len(), 1);
    assert_eq!(phase(&mut session), "checking");
    let serial = client.state.pings[0];
    client.reply_to_ping(serial.wrapping_add(1));
    session.roundtrip(&mut client);
    assert_eq!(phase(&mut session), "checking");
    session.chord(&[keys::ALT], keys::F4);
    session.roundtrip(&mut client);
    assert_eq!(
        client.state.pings.len(),
        1,
        "another close cannot replace an outstanding ping"
    );
    client.reply_to_ping(serial);
    session.roundtrip(&mut client);
    session.settle();
    assert_eq!(phase(&mut session), "responded");
    session.advance(Duration::from_secs(20));
    assert_eq!(
        phase(&mut session),
        "responded",
        "lack of redraws is no recovery evidence"
    );
}

#[test]
fn an_unanswered_protocol_ping_crosses_its_deadline_only_on_the_manual_clock() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("editor", 1));
    client.state.answer_pings = false;
    client.create_window(&mut session, "Editor", (500, 300), None);
    session.chord(&[keys::ALT], keys::F4);
    session.roundtrip(&mut client);
    // Deliver earlier wakes on time; a single late jump would ask for the
    // broker's minimum next wake with only one microsecond left to wait.
    session.advance_through_wakes(Duration::from_micros(4_999_999));
    assert_eq!(phase(&mut session), "checking");
    session.advance(Duration::from_micros(1));
    assert_eq!(phase(&mut session), "no_reply");
    let serial = client.state.pings[0];
    client.reply_to_ping(serial);
    session.roundtrip(&mut client);
    session.settle();
    assert_eq!(
        phase(&mut session),
        "responded",
        "a late real reply clears missed-reply recovery"
    );
}

#[test]
fn pending_pings_keep_their_original_window_and_force_quit_refuses_stale_targets() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut client = session.connect_as(ProbeIdentity::new("editor", 1));
    client.state.answer_pings = false;
    let first = client.create_window(&mut session, "First", (500, 300), None);
    client.create_window(&mut session, "Second", (500, 300), None);
    let original = session.window_id("First");
    let other = session.window_id("Second");
    let connection = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|w| w.id == original)
        .unwrap()
        .client_connection;
    session.runtime.probe_window(original, 11);
    session.runtime.probe_window(other, 12);
    assert_eq!(session.runtime.wayland.window_probes.len(), 1);
    let events = session.runtime.wayland.pending_client_events.take_events();
    assert!(events.iter().any(|e| matches!(e, DesktopEvent::WindowProbe { window, token: 12, outcome: WindowProbeOutcome::Unavailable { reason: WindowRecoveryUnavailable::ProbePending }, .. } if *window == other)));
    session.roundtrip(&mut client);
    let window = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == original)
        .unwrap();
    let WindowShell::Xdg(surface) = &window.shell else {
        unreachable!("the probe created an xdg window")
    };
    let shell = surface.client();
    assert_eq!(shell, session.runtime.wayland.window_probes[0].client);
    client.close_window(&mut session, first);
    // Exercise the matched-pong callback before its event queue is drained,
    // so absence here cannot be confused with an already-forwarded event.
    session.runtime.wayland.pending_client_events.clear();
    session.runtime.wayland.window_probe_pong(shell);
    assert!(session.runtime.wayland.pending_client_events.is_empty());
    client.reply_to_ping(*client.state.pings.last().unwrap());
    session.roundtrip(&mut client);
    assert!(session.runtime.wayland.window_probes.is_empty());

    session.runtime.force_quit_window(original, connection);
    session.runtime.force_quit_window(other, connection + 1);
    // In-process probe clients must never be allowed to terminate the broker.
    session.runtime.force_quit_window(other, connection);
    let outcomes = session.runtime.wayland.pending_client_events.take_events();
    for reason in [
        WindowRecoveryUnavailable::WindowGone,
        WindowRecoveryUnavailable::ConnectionChanged,
        WindowRecoveryUnavailable::ProcessUnavailable,
    ] {
        assert!(outcomes.iter().any(|e| matches!(e, DesktopEvent::WindowForceQuit { outcome: WindowForceQuitOutcome::Unavailable { reason: actual }, .. } if *actual == reason)), "missing refusal {reason:?}: {outcomes:?}");
    }
    session.roundtrip(&mut client);
}
