//! Complementary session activation coverage: a new application's first
//! window redeems its token, and a focused parent's transient receives and
//! returns the keyboard. Token refusal, expiry and replay are activation.rs's.

use super::probe::*;
use super::*;

fn focused(session: &HeadlessSession) -> Option<u64> {
    session.runtime.wayland.focused_window
}

fn press(session: &mut HeadlessSession, probe: &mut Probe, title: &str) -> u32 {
    let window = session.window_id(title);
    session.raise(title);
    probe.forget_events(session);
    session.click_window(window);
    session.roundtrip(probe);
    assert_eq!(
        focused(session),
        Some(window),
        "a press on {title} did not give it the keyboard"
    );
    probe.last_press().expect("the press reached the program")
}

#[test]
fn a_started_program_redeems_its_token_and_a_focused_programs_dialog_returns_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut source, source_window) =
        session.open_window_as(ProbeIdentity::new("desktop-entry", 1), "Source", (500, 360));
    let source_id = session.window_id("Source");
    press(&mut session, &mut source, "Source");

    let serial = press(&mut session, &mut source, "Source");
    let started =
        source.activation_token_for(&mut session, source_window, serial, "org.seeddesk.New");
    let (mut new, new_window) =
        session.open_window_as(ProbeIdentity::new("desktop-entry", 3), "New", (360, 240));
    let new_id = session.window_id("New");
    assert_eq!(
        focused(&session),
        Some(source_id),
        "a window took the keyboard before it redeemed its token"
    );
    new.activate(&mut session, new_window, &started);
    assert_eq!(
        focused(&session),
        Some(new_id),
        "a program started with a token did not take the keyboard"
    );
    session.chord(&[keys::ALT], keys::F4);
    session.roundtrip(&mut new);
    assert!(new.state.windows[new_window].close_requested);
    new.close_window(&mut session, new_window);

    // A dialog the focused program opens over its window takes the keyboard
    // and gives it back when it closes; Alt+F4 asks the dialog, not its
    // parent.
    press(&mut session, &mut source, "Source");
    let dialog = source.create_window(
        &mut session,
        "Source dialog",
        (300, 200),
        Some(source_window),
    );
    let dialog_id = session.window_id("Source dialog");
    assert_eq!(
        focused(&session),
        Some(dialog_id),
        "a dialog over the focused window did not take the keyboard"
    );
    session.chord(&[keys::ALT], keys::F4);
    session.roundtrip(&mut source);
    assert!(source.state.windows[dialog].close_requested);
    assert!(
        !source.state.windows[source_window].close_requested,
        "Alt+F4 on the dialog asked its parent to close"
    );
    source.close_window(&mut session, dialog);
    assert_eq!(
        focused(&session),
        Some(source_id),
        "the keyboard did not come back to the dialog's parent"
    );
}
