//! Typing through an input method, end to end on a headless session: the
//! choice made on Settings' keyboard page reaching the generation, the generation naming the engine
//! and starting its launch, the broker showing the input-method protocol to
//! that launch's connection alone, and an engine composing text into an
//! ordinary program's field — its keyboard grab, its preedit and committed
//! text, its candidate popup beside the text cursor, and the keys it hands
//! back through a virtual keyboard. Super+Space then takes the engine out of
//! the way and puts it back.
//!
//! The engine here is a probe speaking `zwp_input_method_v2` the way Fcitx5
//! does: it takes the keyboard when it is activated and lets go of it when it
//! is deactivated. The program is a probe speaking `zwp_text_input_v3` the way
//! a toolkit's text field does.

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::private_bus::launch_terminal;
use super::probe::*;
use super::*;
use ::wayland_client::{protocol::wl_surface, WEnum};
use serde_json::{json, Value};
use smithay::wayland::input_method::InputMethodSeat;
use smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use smithay_client_toolkit::reexports::protocols_misc::{
    zwp_input_method_v2::client::{
        zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
        zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
        zwp_input_method_v2::{self, ZwpInputMethodV2},
        zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
    },
    zwp_virtual_keyboard_v1::client::{
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    },
};

const SETTINGS: &str = "settings";
pub(super) const INPUT_METHOD: &str = "input-method";
const TEXT_INPUT_GLOBAL: &str = "zwp_text_input_manager_v3";
const INPUT_METHOD_GLOBAL: &str = "zwp_input_method_manager_v2";
const VIRTUAL_KEYBOARD_GLOBAL: &str = "zwp_virtual_keyboard_manager_v1";
const SPACE: u32 = 57;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TextInputEvent {
    Enter,
    Leave,
    Preedit(Option<String>),
    Commit(Option<String>),
    Delete(u32, u32),
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EngineEvent {
    Activate,
    Deactivate,
    Done,
    Unavailable,
}

#[derive(Default)]
pub(super) struct ProbeInputMethod {
    pub(super) text_input: Vec<TextInputEvent>,
    pub(super) engine: Vec<EngineEvent>,
    /// How many `done` events the input method was sent: the serial its
    /// next `commit` names.
    pub(super) engine_serial: u32,
    pub(super) surrounding: Option<(String, u32, u32)>,
    pub(super) grabbed_keys: Vec<(u32, bool)>,
    pub(super) grab_keymap: Option<String>,
    /// The text cursor within the candidate popup, as the compositor last
    /// placed it: x, y, width, height.
    pub(super) popup_cursor: Option<(i32, i32, i32, i32)>,
}

pub(super) struct TextField {
    text_input: ZwpTextInputV3,
}

impl TextField {
    pub(super) fn new(program: &Probe) -> Self {
        let manager: ZwpTextInputManagerV3 = program.bind_global(TEXT_INPUT_GLOBAL, 1);
        Self {
            text_input: manager.get_text_input(program.seat(), &program.handle(), ()),
        }
    }

    /// Enables the field with the text cursor at `cursor`, in the window's
    /// surface coordinates, as a toolkit does when a field takes focus.
    pub(super) fn enable(
        &self,
        session: &mut HeadlessSession,
        program: &mut Probe,
        cursor: (i32, i32),
    ) {
        self.text_input.enable();
        self.move_cursor(session, program, cursor);
    }

    fn move_cursor(&self, session: &mut HeadlessSession, program: &mut Probe, cursor: (i32, i32)) {
        self.state_cursor(session, program, (cursor.0, cursor.1, 2, 20));
    }

    /// States the text cursor as `(x, y, width, height)` in the window's
    /// surface coordinates.
    fn state_cursor(
        &self,
        session: &mut HeadlessSession,
        program: &mut Probe,
        cursor: (i32, i32, i32, i32),
    ) {
        self.text_input
            .set_cursor_rectangle(cursor.0, cursor.1, cursor.2, cursor.3);
        self.text_input.commit();
        session.roundtrip(program);
    }
}

pub(super) struct Engine {
    input_method: ZwpInputMethodV2,
    grab: Option<ZwpInputMethodKeyboardGrabV2>,
    pub(super) popup: Option<(wl_surface::WlSurface, ZwpInputPopupSurfaceV2)>,
}

impl Engine {
    pub(super) fn new(session: &mut HeadlessSession, engine: &mut Probe) -> Self {
        let manager: ZwpInputMethodManagerV2 = engine.bind_global(INPUT_METHOD_GLOBAL, 1);
        let input_method = manager.get_input_method(engine.seat(), &engine.handle(), ());
        session.roundtrip(engine);
        Self {
            input_method,
            grab: None,
            popup: None,
        }
    }

    pub(super) fn grab_keyboard(&mut self, session: &mut HeadlessSession, engine: &mut Probe) {
        self.grab = Some(self.input_method.grab_keyboard(&engine.handle(), ()));
        session.roundtrip(engine);
    }

    fn release_keyboard(&mut self, session: &mut HeadlessSession, engine: &mut Probe) {
        if let Some(grab) = self.grab.take() {
            grab.release();
        }
        session.roundtrip(engine);
    }

    pub(super) fn compose(&self, session: &mut HeadlessSession, engine: &mut Probe, preedit: &str) {
        let end = i32::try_from(preedit.len()).expect("a short preedit");
        self.input_method
            .set_preedit_string(preedit.to_owned(), end, end);
        self.input_method
            .commit(engine.state.input_method.engine_serial);
        session.roundtrip(engine);
    }

    pub(super) fn commit(&self, session: &mut HeadlessSession, engine: &mut Probe, text: &str) {
        self.input_method.commit_string(text.to_owned());
        self.input_method
            .commit(engine.state.input_method.engine_serial);
        session.roundtrip(engine);
    }

    pub(super) fn show_candidates(
        &mut self,
        session: &mut HeadlessSession,
        engine: &mut Probe,
        size: (i32, i32),
    ) {
        let surface = engine.create_surface();
        let popup = self
            .input_method
            .get_input_popup_surface(&surface, &engine.handle(), ());
        let pixels = vec![200u8; usize::try_from(size.0 * size.1 * 4).expect("a small popup")];
        engine.paint_whole_surface(&surface, size, &pixels);
        self.popup = Some((surface, popup));
        session.roundtrip(engine);
    }
}

::wayland_client::delegate_noop!(ProbeState: ignore ZwpTextInputManagerV3);
::wayland_client::delegate_noop!(ProbeState: ignore ZwpInputMethodManagerV2);
::wayland_client::delegate_noop!(ProbeState: ignore ZwpVirtualKeyboardManagerV1);
::wayland_client::delegate_noop!(ProbeState: ignore ZwpVirtualKeyboardV1);

probe_dispatch!(ZwpTextInputV3, () => |state, _, event, _| {
    let recorded = match event {
        zwp_text_input_v3::Event::Enter { .. } => TextInputEvent::Enter,
        zwp_text_input_v3::Event::Leave { .. } => TextInputEvent::Leave,
        zwp_text_input_v3::Event::PreeditString { text, .. } => TextInputEvent::Preedit(text),
        zwp_text_input_v3::Event::CommitString { text } => TextInputEvent::Commit(text),
        zwp_text_input_v3::Event::DeleteSurroundingText {
            before_length,
            after_length,
        } => TextInputEvent::Delete(before_length, after_length),
        zwp_text_input_v3::Event::Done { .. } => TextInputEvent::Done,
        _ => return,
    };
    state.input_method.text_input.push(recorded);
});

probe_dispatch!(ZwpInputMethodV2, () => |state, _, event, _| {
    let recorded = match event {
        zwp_input_method_v2::Event::SurroundingText {
            text,
            cursor,
            anchor,
        } => {
            state.input_method.surrounding = Some((text, cursor, anchor));
            return;
        }
        zwp_input_method_v2::Event::Activate => EngineEvent::Activate,
        zwp_input_method_v2::Event::Deactivate => EngineEvent::Deactivate,
        zwp_input_method_v2::Event::Done => {
            state.input_method.engine_serial += 1;
            EngineEvent::Done
        }
        zwp_input_method_v2::Event::Unavailable => EngineEvent::Unavailable,
        _ => return,
    };
    state.input_method.engine.push(recorded);
});

probe_dispatch!(ZwpInputMethodKeyboardGrabV2, () => |state, _, event, _| {
    match event {
        zwp_input_method_keyboard_grab_v2::Event::Keymap { fd, size, .. } => {
            // Compositor shares one open keymap fd across keyboards so a prior reader may have
            // moved its offset; read from offset 0 (real clients mmap it).
            use std::os::unix::fs::FileExt as _;
            let mut bytes = vec![0; usize::try_from(size).expect("a keymap that fits")];
            std::fs::File::from(fd)
                .read_exact_at(&mut bytes, 0)
                .expect("the grab's keymap is readable");
            let text = String::from_utf8(bytes).expect("the grab's keymap is XKB text");
            state.input_method.grab_keymap = Some(text.trim_end_matches('\0').to_owned());
        }
        zwp_input_method_keyboard_grab_v2::Event::Key {
            key,
            state: pressed,
            ..
        } => {
            state.input_method.grabbed_keys.push((
                key,
                matches!(
                    pressed,
                    WEnum::Value(::wayland_client::protocol::wl_keyboard::KeyState::Pressed)
                ),
            ));
        }
        _ => {}
    }
});

probe_dispatch!(ZwpInputPopupSurfaceV2, () => |state, _, event, _| {
    if let zwp_input_popup_surface_v2::Event::TextInputRectangle {
        x,
        y,
        width,
        height,
    } = event
    {
        state.input_method.popup_cursor = Some((x, y, width, height));
    }
});

pub(super) fn keyboard(
    session: &mut HeadlessSession,
    launch: &StartedLaunch,
    request: Value,
) -> Value {
    session.ask_desktop_service(launch, &request)
}

pub(super) fn open_settings(session: &mut HeadlessSession) -> StartedLaunch {
    session.tap(keys::LEFT_META);
    session.type_text("settings");
    match session.launch_start_menu_entry("Settings") {
        HeadlessLaunch::Started(launch) if launch.application_id == SETTINGS => launch,
        other => panic!("the Start menu did not open Settings: {other:?}"),
    }
}

pub(super) fn engine_launches(session: &HeadlessSession, before: usize) -> Vec<StartedLaunch> {
    session.launches()[before..]
        .iter()
        .filter_map(HeadlessLaunch::started)
        .filter(|launch| launch.application_id == INPUT_METHOD)
        .cloned()
        .collect()
}

pub(super) fn engine_events_since(engine: &Probe, from: usize) -> Vec<EngineEvent> {
    engine.state.input_method.engine[from..].to_vec()
}

fn text_input_events_since(program: &Probe, from: usize) -> Vec<TextInputEvent> {
    program.state.input_method.text_input[from..].to_vec()
}

#[test]
fn an_input_method_composes_text_into_the_focused_field_and_super_space_turns_it_over() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::generation(INPUT_METHOD))
            .application(StandIn::settings()),
    );

    // Before anybody chose an input method, not even a launch of the
    // registry entry may see the engine's half of the protocol.
    let early = session.connect_as(ProbeIdentity::new(INPUT_METHOD, 77));
    assert!(early.advertises(TEXT_INPUT_GLOBAL));
    assert!(!early.advertises(INPUT_METHOD_GLOBAL));
    assert!(!early.advertises(VIRTUAL_KEYBOARD_GLOBAL));
    drop(early);

    let control = open_settings(&mut session);
    let before = session.launches().len();
    let chosen = keyboard(
        &mut session,
        &control,
        json!({"operation": "set_input_method", "service": "keyboard", "version": 1,
               "engine": "fcitx5"}),
    );
    assert_eq!(
        (&chosen["input_method"], &chosen["input_method_active"]),
        (&json!("fcitx5"), &json!(true)),
        "{chosen}"
    );
    let engine_launch = match engine_launches(&session, before).as_slice() {
        [launch] => launch.clone(),
        other => panic!("the desktop did not start the engine once: {other:?}"),
    };
    assert_eq!(
        engine_launch.activation_source,
        LaunchActivationSource::Background,
        "the engine opens no window and is owed no focus"
    );

    // An ordinary program is shown text input and nothing that reads keys.
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    assert!(program.advertises(TEXT_INPUT_GLOBAL));
    assert!(
        !program.advertises(INPUT_METHOD_GLOBAL) && !program.advertises(VIRTUAL_KEYBOARD_GLOBAL),
        "a program that is not the input method was shown the keyboard"
    );
    program.create_window(&mut session, "SeedTerm", (940, 620), None);
    session.roundtrip(&mut program);
    let field = TextField::new(&program);
    session.roundtrip(&mut program);

    let mut engine_probe = session.connect_launch(&engine_launch);
    assert!(engine_probe.advertises(INPUT_METHOD_GLOBAL));
    assert!(engine_probe.advertises(VIRTUAL_KEYBOARD_GLOBAL));
    let mut engine = Engine::new(&mut session, &mut engine_probe);
    session.roundtrip(&mut program);
    assert!(
        session
            .runtime
            .wayland
            .desktop_keyboard
            .input_method
            .connected,
        "the broker did not report the engine connected"
    );
    assert_eq!(
        program.state.input_method.text_input.last(),
        Some(&TextInputEvent::Enter),
        "the focused program's field was not told an input method is there"
    );

    field.enable(&mut session, &mut program, (100, 200));
    session.roundtrip(&mut engine_probe);
    assert_eq!(
        engine_events_since(&engine_probe, 0),
        [EngineEvent::Activate, EngineEvent::Done],
        "the engine was not activated for the focused field"
    );
    engine.grab_keyboard(&mut session, &mut engine_probe);
    assert!(
        engine_probe
            .state
            .input_method
            .grab_keymap
            .as_deref()
            .is_some_and(|keymap| keymap.contains("xkb_keymap")),
        "the grab was not handed the seat's keymap"
    );

    let program_keys = program.keys().len();
    session.tap(keys::A);
    session.roundtrip(&mut engine_probe);
    session.roundtrip(&mut program);
    assert_eq!(
        engine_probe.state.input_method.grabbed_keys,
        [(keys::A, true), (keys::A, false)],
        "the key did not reach the engine's grab"
    );
    assert_eq!(
        program.keys().len(),
        program_keys,
        "a key the engine holds the keyboard for reached the program as well"
    );

    let shown = program.state.input_method.text_input.len();
    engine.compose(&mut session, &mut engine_probe, "ni");
    session.roundtrip(&mut program);
    engine.commit(&mut session, &mut engine_probe, "你");
    session.roundtrip(&mut program);
    assert_eq!(
        text_input_events_since(&program, shown),
        [
            TextInputEvent::Preedit(Some("ni".to_owned())),
            TextInputEvent::Done,
            TextInputEvent::Commit(Some("你".to_owned())),
            TextInputEvent::Done,
        ]
    );

    engine.show_candidates(&mut session, &mut engine_probe, (200, 100));
    assert_eq!(
        engine_probe.state.input_method.popup_cursor,
        Some((0, -20, 2, 20)),
        "the candidate list was not placed directly below the text cursor"
    );
    // A cursor near the bottom of the display puts it above instead.
    let window = session.client_rectangle(session.window_id("SeedTerm"));
    let near_bottom = 800 - window.y - 30;
    field.move_cursor(&mut session, &mut program, (100, near_bottom));
    session.roundtrip(&mut engine_probe);
    assert_eq!(
        engine_probe.state.input_method.popup_cursor,
        Some((0, 100, 2, 20)),
        "a candidate list with no room below the cursor was not put above it"
    );

    let virtual_keyboard: ZwpVirtualKeyboardV1 = {
        let manager: ZwpVirtualKeyboardManagerV1 =
            engine_probe.bind_global(VIRTUAL_KEYBOARD_GLOBAL, 1);
        manager.create_virtual_keyboard(engine_probe.seat(), &engine_probe.handle(), ())
    };
    let keymap = engine_probe
        .state
        .input_method
        .grab_keymap
        .clone()
        .expect("the grab's keymap");
    let mut file = tempfile::tempfile().expect("a keymap file");
    file.write_all(keymap.as_bytes())
        .and_then(|()| file.write_all(&[0]))
        .expect("write the keymap");
    virtual_keyboard.keymap(
        1,
        file.as_fd(),
        u32::try_from(keymap.len() + 1).expect("a keymap of bounded size"),
    );
    virtual_keyboard.key(0, keys::Q, 1);
    virtual_keyboard.key(0, keys::Q, 0);
    session.roundtrip(&mut engine_probe);
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys()[program_keys..],
        [(keys::Q, true), (keys::Q, false)],
        "the key the engine handed back did not reach the program"
    );

    let engine_seen = engine_probe.state.input_method.engine.len();
    let field_seen = program.state.input_method.text_input.len();
    session.chord(&[keys::LEFT_META], SPACE);
    session.roundtrip(&mut engine_probe);
    session.roundtrip(&mut program);
    assert_eq!(
        engine_events_since(&engine_probe, engine_seen),
        [EngineEvent::Deactivate, EngineEvent::Done],
        "Super+Space did not take the engine out of the way"
    );
    assert_eq!(
        text_input_events_since(&program, field_seen),
        [TextInputEvent::Leave, TextInputEvent::Enter]
    );
    assert!(
        !session
            .runtime
            .wayland
            .desktop_keyboard
            .input_method
            .policy
            .enabled
    );
    let stale_grab = engine.grab.take().unwrap();
    // The engine keeps its old resource and even tries to reacquire while suspended.
    let inert_grab = engine
        .input_method
        .grab_keyboard(&engine_probe.handle(), ());
    engine.commit(&mut session, &mut engine_probe, "ignored while suspended");
    session.roundtrip(&mut program);
    assert_eq!(
        text_input_events_since(&program, field_seen),
        [TextInputEvent::Leave, TextInputEvent::Enter]
    );
    let grabbed = engine_probe.state.input_method.grabbed_keys.len();
    let program_keys = program.keys().len();
    session.tap(keys::A);
    session.roundtrip(&mut engine_probe);
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys()[program_keys..],
        [(keys::A, true), (keys::A, false)],
        "with the input method off, the program was not typed into directly"
    );
    assert_eq!(engine_probe.state.input_method.grabbed_keys.len(), grabbed);
    // A field enabling itself meanwhile does not wake the engine.
    field.enable(&mut session, &mut program, (100, 200));
    session.roundtrip(&mut engine_probe);
    assert_eq!(
        engine_events_since(&engine_probe, engine_seen),
        [EngineEvent::Deactivate, EngineEvent::Done],
        "a field reached an engine that was switched off"
    );

    // And back: the field is told the input method is there again, and the
    // engine is activated once the field enables itself.
    let engine_seen = engine_probe.state.input_method.engine.len();
    let field_seen = program.state.input_method.text_input.len();
    session.chord(&[keys::LEFT_META], SPACE);
    session.roundtrip(&mut program);
    assert_eq!(
        text_input_events_since(&program, field_seen),
        [TextInputEvent::Leave, TextInputEvent::Enter]
    );
    field.enable(&mut session, &mut program, (100, 200));
    session.roundtrip(&mut engine_probe);
    assert_eq!(
        engine_events_since(&engine_probe, engine_seen),
        [EngineEvent::Activate, EngineEvent::Done]
    );

    engine.grab_keyboard(&mut session, &mut engine_probe);
    stale_grab.release();
    inert_grab.release();
    session.roundtrip(&mut engine_probe);
    let grabbed = engine_probe.state.input_method.grabbed_keys.len();
    session.tap(keys::Q);
    session.roundtrip(&mut engine_probe);
    assert_eq!(
        engine_probe.state.input_method.grabbed_keys[grabbed..],
        [(keys::Q, true), (keys::Q, false)],
        "stale releases revoked the fresh grab"
    );

    drop(engine);
    drop(engine_probe);
    session.roundtrip(&mut program);
    assert!(
        !session
            .runtime
            .wayland
            .desktop_keyboard
            .input_method
            .connected,
        "the broker still reports an engine that disconnected"
    );
}

/// A second engine connecting while the seat has one is told it is
/// unavailable, and the standing engine keeps the seat.
#[test]
fn a_second_input_method_is_told_the_seat_already_has_one() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::generation(INPUT_METHOD))
            .application(StandIn::settings()),
    );
    let control = open_settings(&mut session);
    let before = session.launches().len();
    keyboard(
        &mut session,
        &control,
        json!({"operation": "set_input_method", "service": "keyboard", "version": 1,
               "engine": "fcitx5"}),
    );
    let launch = engine_launches(&session, before)
        .pop()
        .expect("the desktop started the engine");
    let mut first_probe = session.connect_launch(&launch);
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "SeedTerm", (940, 620), None);
    let field = TextField::new(&program);
    let mut first = Engine::new(&mut session, &mut first_probe);
    field.enable(&mut session, &mut program, (100, 200));
    session.roundtrip(&mut first_probe);
    first.grab_keyboard(&mut session, &mut first_probe);
    first.show_candidates(&mut session, &mut first_probe, (200, 100));
    let mut second_probe = session.connect_launch(&launch);
    let mut second = Engine::new(&mut session, &mut second_probe);
    session.roundtrip(&mut first_probe);
    assert_eq!(
        second_probe.state.input_method.engine,
        [EngineEvent::Unavailable]
    );
    assert!(
        !first_probe
            .state
            .input_method
            .engine
            .contains(&EngineEvent::Unavailable),
        "the engine holding the seat was told it is unavailable"
    );
    assert!(
        session
            .runtime
            .wayland
            .desktop_keyboard
            .input_method
            .connected
    );
    let field_events = program.state.input_method.text_input.len();
    let popup = first.popup.as_ref().unwrap().0.clone();
    second.grab_keyboard(&mut session, &mut second_probe);
    second.input_method.commit_string("refused".into());
    second
        .input_method
        .set_preedit_string("refused".into(), 0, 0);
    second.input_method.delete_surrounding_text(1, 1);
    second
        .input_method
        .commit(first_probe.state.input_method.engine_serial);
    second.show_candidates(&mut session, &mut second_probe, (50, 50));
    session.roundtrip(&mut program);
    assert_eq!(program.state.input_method.text_input.len(), field_events);
    assert!(second_probe.state.input_method.popup_cursor.is_none());
    // Inert popup creation assigned no role: the surface can become a subsurface.
    let rejected_surface = &second.popup.as_ref().unwrap().0;
    let parent = second_probe.create_surface();
    let _role = second_probe.subsurface(rejected_surface, &parent);
    session.roundtrip(&mut second_probe);
    second.release_keyboard(&mut session, &mut second_probe);
    let grabbed = first_probe.state.input_method.grabbed_keys.len();
    session.tap(keys::A);
    session.roundtrip(&mut first_probe);
    session.roundtrip(&mut second_probe);
    assert_eq!(
        first_probe.state.input_method.grabbed_keys[grabbed..],
        [(keys::A, true), (keys::A, false)]
    );
    assert!(second_probe.state.input_method.grabbed_keys.is_empty());
    field.move_cursor(&mut session, &mut program, (150, 250));
    session.roundtrip(&mut first_probe);
    assert_eq!(first.popup.as_ref().unwrap().0, popup);

    // The refused engine going away takes nothing with it.
    drop(second);
    drop(second_probe);
    session.roundtrip(&mut first_probe);
    assert!(
        session
            .runtime
            .wayland
            .desktop_keyboard
            .input_method
            .connected,
        "a refused engine leaving ended the standing engine's hold on the seat"
    );
}

/// A retained manager and keyboard lose injection authority as soon as their
/// application is withdrawn or disabled; re-enabling admits a fresh epoch.
#[test]
fn virtual_keyboards_recheck_application_authority_after_withdrawal() {
    seeddesk_test_seal::seal_test!();
    virtual_keyboard_authority_case(None);
}

#[test]
fn virtual_keyboards_recheck_application_authority_after_replacement() {
    seeddesk_test_seal::seal_test!();
    virtual_keyboard_authority_case(Some("replacement-engine"));
}

fn virtual_keyboard_authority_case(replacement: Option<&str>) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::generation(INPUT_METHOD))
            .application(StandIn::settings()),
    );
    let control = open_settings(&mut session);
    let before = session.launches().len();
    keyboard(
        &mut session,
        &control,
        json!({"operation":"set_input_method", "service":"keyboard", "version":1, "engine":"fcitx5"}),
    );
    let launch = engine_launches(&session, before).pop().unwrap();
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "SeedTerm", (940, 620), None);
    let mut probe = session.connect_launch(&launch);
    let mut engine = Engine::new(&mut session, &mut probe);
    engine.grab_keyboard(&mut session, &mut probe);
    let keymap = probe.state.input_method.grab_keymap.clone().unwrap();
    engine.release_keyboard(&mut session, &mut probe);
    let manager: ZwpVirtualKeyboardManagerV1 = probe.bind_global(VIRTUAL_KEYBOARD_GLOBAL, 1);
    let vk = manager.create_virtual_keyboard(probe.seat(), &probe.handle(), ());
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(keymap.as_bytes()).unwrap();
    file.write_all(&[0]).unwrap();
    let send = |vk: &ZwpVirtualKeyboardV1| {
        vk.keymap(1, file.as_fd(), u32::try_from(keymap.len() + 1).unwrap());
        vk.modifiers(1, 0, 0, 0);
        vk.key(0, keys::Q, 1);
        vk.key(0, keys::Q, 0);
        vk.modifiers(0, 0, 0, 0);
    };
    for enabled in [true, false, true] {
        let policy = crate::desktop_protocol::InputMethodPolicy {
            application_id: Some(INPUT_METHOD.to_owned()),
            enabled,
            ..Default::default()
        };
        session.runtime.wayland.configure_input_method(policy);
        session.roundtrip(&mut program);
        let from = program.state.events.len();
        let keys_before = program.keys().len();
        let keymaps_before = program.state.keymaps.len();
        send(&vk);
        session.roundtrip(&mut probe);
        session.roundtrip(&mut program);
        if enabled {
            assert_eq!(
                program.keys()[keys_before..],
                [(keys::Q, true), (keys::Q, false)]
            );
            assert!(program.state.events[from..]
                .iter()
                .any(|event| matches!(event, ProbeEvent::Modifiers { depressed: 1, .. })));
        } else {
            assert_eq!(program.state.events.len(), from);
            assert_eq!(program.state.keymaps.len(), keymaps_before);
        }
    }
    if replacement.is_none() {
        keyboard(
            &mut session,
            &control,
            json!({"operation":"set_input_method", "service":"keyboard", "version":1, "engine":null}),
        );
    } else {
        session.runtime.wayland.configure_input_method(
            crate::desktop_protocol::InputMethodPolicy {
                application_id: replacement.map(str::to_owned),
                enabled: true,
                ..Default::default()
            },
        );
    }
    session.roundtrip(&mut program);
    let events = program.state.events.len();
    let keymaps = program.state.keymaps.len();
    send(&vk);
    let inert = manager.create_virtual_keyboard(probe.seat(), &probe.handle(), ());
    send(&inert);
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert_eq!(program.state.events.len(), events);
    assert_eq!(program.state.keymaps.len(), keymaps);
    // An object refused at creation never becomes usable on re-admission.
    session
        .runtime
        .wayland
        .configure_input_method(crate::desktop_protocol::InputMethodPolicy {
            application_id: Some(INPUT_METHOD.to_owned()),
            enabled: true,
            ..Default::default()
        });
    session.roundtrip(&mut program);
    let events = program.state.events.len();
    send(&inert);
    inert.destroy();
    vk.destroy();
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert_eq!(program.state.events.len(), events);
}

fn active_engine_fixture() -> (HeadlessSession, Probe, Engine, Probe, TextField) {
    active_engine_fixture_on(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
}

fn active_engine_fixture_on(
    displays: &[VirtualDisplay],
) -> (HeadlessSession, Probe, Engine, Probe, TextField) {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(displays)
            .application(StandIn::seedterm())
            .application(StandIn::generation(INPUT_METHOD))
            .application(StandIn::settings()),
    );
    let control = open_settings(&mut session);
    let before = session.launches().len();
    keyboard(
        &mut session,
        &control,
        json!({"operation":"set_input_method","service":"keyboard","version":1,"engine":"fcitx5"}),
    );
    let launch = engine_launches(&session, before).pop().unwrap();
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "SeedTerm", (940, 620), None);
    let field = TextField::new(&program);
    let mut probe = session.connect_launch(&launch);
    let mut engine = Engine::new(&mut session, &mut probe);
    field.enable(&mut session, &mut program, (100, 200));
    session.roundtrip(&mut probe);
    engine.grab_keyboard(&mut session, &mut probe);
    (session, probe, engine, program, field)
}

#[test]
fn authority_withdrawal_revokes_a_held_keyboard_and_a_retained_manager_cannot_take_the_replacement()
{
    seeddesk_test_seal::seal_test!();
    let (mut session, mut old, mut engine, mut program, field) = active_engine_fixture();
    let manager: ZwpInputMethodManagerV2 = old.bind_global(INPUT_METHOD_GLOBAL, 1);
    let mut replacement = session.connect_as(ProbeIdentity::new("seedterm", 90));
    session.key(keys::A, true);
    session.roundtrip(&mut old);
    let grabbed = old.state.input_method.grabbed_keys.len();
    session
        .runtime
        .wayland
        .configure_input_method(crate::desktop_protocol::InputMethodPolicy {
            application_id: Some("seedterm".into()),
            enabled: true,
            ..Default::default()
        });
    session.key(keys::A, false);
    session.tap(keys::Q);
    session.roundtrip(&mut old);
    session.roundtrip(&mut program);
    assert_eq!(old.state.input_method.grabbed_keys.len(), grabbed);
    assert!(program
        .keys()
        .ends_with(&[(keys::Q, true), (keys::Q, false)]));
    // Hold the fixture's replacement declaration while the desktop generation
    // still remembers its configured Fcitx engine. Exercise the seat primitive
    // directly below, as a keyboard request dispatcher does.
    let _stopped = session.stop_generation();
    session
        .runtime
        .wayland
        .configure_input_method(crate::desktop_protocol::InputMethodPolicy {
            application_id: Some("seedterm".into()),
            enabled: true,
            ..Default::default()
        });
    // Retire the old accepted object; the new named engine then owns the seat.
    engine.input_method.destroy();
    session.roundtrip_without_the_generation(&mut old);
    replacement.refresh_globals_without_the_generation(&mut session);
    let new_manager: ZwpInputMethodManagerV2 = replacement.bind_global(INPUT_METHOD_GLOBAL, 1);
    let new_engine = new_manager.get_input_method(replacement.seat(), &replacement.handle(), ());
    session.roundtrip_without_the_generation(&mut replacement);
    field.text_input.enable();
    field.text_input.set_cursor_rectangle(100, 200, 2, 20);
    field.text_input.commit();
    session.roundtrip_without_the_generation(&mut program);
    session.roundtrip_without_the_generation(&mut replacement);
    let _new_grab = new_engine.grab_keyboard(&replacement.handle(), ());
    session.roundtrip_without_the_generation(&mut replacement);
    let refused = manager.get_input_method(old.seat(), &old.handle(), ());
    session.roundtrip_without_the_generation(&mut old);
    assert_eq!(
        old.state.input_method.engine.last(),
        Some(&EngineEvent::Unavailable)
    );
    let inert = refused.grab_keyboard(&old.handle(), ());
    let seen = program.state.input_method.text_input.len();
    refused.commit_string("withdrawn".into());
    refused.set_preedit_string("withdrawn".into(), 0, 0);
    refused.delete_surrounding_text(1, 1);
    refused.commit(replacement.state.input_method.engine_serial);
    let surface = old.create_surface();
    let popup = refused.get_input_popup_surface(&surface, &old.handle(), ());
    session.roundtrip_without_the_generation(&mut old);
    session.roundtrip_without_the_generation(&mut program);
    assert_eq!(program.state.input_method.text_input.len(), seen);
    inert.release();
    engine.grab.take().unwrap().release();
    popup.destroy();
    refused.destroy();
    let grabbed = replacement.state.input_method.grabbed_keys.len();
    let keyboard = session.runtime.wayland.seat.get_keyboard().unwrap();
    for state in [
        smithay::backend::input::KeyState::Pressed,
        smithay::backend::input::KeyState::Released,
    ] {
        keyboard.input::<(), _>(
            &mut session.runtime.wayland,
            smithay::backend::input::Keycode::new(keys::Q + 8),
            state,
            SERIAL_COUNTER.next_serial(),
            0,
            |_, _, _| smithay::input::keyboard::FilterResult::Forward,
        );
    }
    session.roundtrip_without_the_generation(&mut old);
    session.roundtrip_without_the_generation(&mut replacement);
    session.roundtrip_without_the_generation(&mut program);
    assert_eq!(
        replacement.state.input_method.grabbed_keys[grabbed..],
        [(keys::Q, true), (keys::Q, false)]
    );
    assert_eq!(program.state.input_method.text_input.len(), seen);
    assert!(!program.state.input_method.text_input.iter().any(|e| matches!(e,TextInputEvent::Commit(Some(s))|TextInputEvent::Preedit(Some(s)) if s=="withdrawn")));
}

struct ForeignKeyboardGrab<D: smithay::input::SeatHandler> {
    start_data: smithay::input::keyboard::GrabStartData<D>,
}
impl<D: smithay::input::SeatHandler + 'static> smithay::input::keyboard::KeyboardGrab<D>
    for ForeignKeyboardGrab<D>
{
    fn input(
        &mut self,
        data: &mut D,
        handle: &mut smithay::input::keyboard::KeyboardInnerHandle<'_, D>,
        key: smithay::backend::input::Keycode,
        pressed: smithay::backend::input::KeyState,
        modifiers: Option<smithay::input::keyboard::ModifiersState>,
        serial: Serial,
        time: u32,
    ) {
        handle.input(data, key, pressed, modifiers, serial, time);
    }
    fn set_focus(
        &mut self,
        data: &mut D,
        handle: &mut smithay::input::keyboard::KeyboardInnerHandle<'_, D>,
        focus: Option<D::KeyboardFocus>,
        serial: Serial,
    ) {
        handle.set_focus(data, focus, serial);
    }
    fn start_data(&self) -> &smithay::input::keyboard::GrabStartData<D> {
        &self.start_data
    }
    fn unset(&mut self, _: &mut D) {}
}
#[test]
fn suspending_and_destroying_the_engine_preserve_an_unrelated_compositor_grab() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, engine, mut program, _) = active_engine_fixture();
    let keyboard = session.runtime.wayland.seat.get_keyboard().unwrap();
    let token = SERIAL_COUNTER.next_serial();
    keyboard.set_grab(
        &mut session.runtime.wayland,
        ForeignKeyboardGrab {
            start_data: smithay::input::keyboard::GrabStartData { focus: None },
        },
        token,
    );
    session
        .runtime
        .wayland
        .configure_input_method(crate::desktop_protocol::InputMethodPolicy {
            application_id: Some(INPUT_METHOD.into()),
            enabled: false,
            ..Default::default()
        });
    assert!(keyboard.has_grab(token));
    engine.input_method.destroy();
    session.roundtrip(&mut probe);
    assert!(keyboard.has_grab(token));
    keyboard.unset_grab(&mut session.runtime.wayland);
    session.tap(keys::A);
    session.roundtrip(&mut program);
    assert!(program
        .keys()
        .ends_with(&[(keys::A, true), (keys::A, false)]));
}

fn shell_query(session: &HeadlessSession) -> &str {
    &session
        .runtime
        .wayland
        .input_method
        .local
        .as_ref()
        .expect("local field")
        .context
        .surrounding
        .as_ref()
        .expect("nonsensitive surrounding")
        .text
}

fn open_shell_search(session: &mut HeadlessSession, probe: &mut Probe, engine: &mut Engine) {
    session.tap(keys::LEFT_META);
    session.roundtrip(probe);
    assert!(session.runtime.wayland.input_method.local.is_some());
    engine.grab_keyboard(session, probe);
}

fn local_virtual_keyboard(probe: &Probe, distinguish: bool) -> ZwpVirtualKeyboardV1 {
    let manager: ZwpVirtualKeyboardManagerV1 = probe.bind_global(VIRTUAL_KEYBOARD_GLOBAL, 1);
    let keyboard = manager.create_virtual_keyboard(probe.seat(), &probe.handle(), ());
    let original = probe.state.input_method.grab_keymap.as_ref().unwrap();
    let keymap = if distinguish {
        let keymap = original.replace("xkb_symbols \"", "xkb_symbols \"local_");
        assert_ne!(&keymap, original);
        keymap
    } else {
        original.clone()
    };
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(keymap.as_bytes()).unwrap();
    file.write_all(&[0]).unwrap();
    keyboard.keymap(1, file.as_fd(), u32::try_from(keymap.len() + 1).unwrap());
    keyboard
}

/// Only virtual-keyboard keys handed back open the program's menu, and menus cannot grab while the
/// engine holds the keyboard; the engine-taken key is tested first because any returned key becomes
/// the program's latest key.
#[test]
fn a_key_an_input_method_hands_back_opens_the_programs_menu_and_one_it_took_does_not() {
    seeddesk_test_seal::seal_test!();
    const F10: u32 = 68;
    const MENU: (i32, i32) = (200, 120);
    let (mut session, mut engine_probe, mut engine, mut program, _field) = active_engine_fixture();
    let window = 0;
    let virtual_keyboard = local_virtual_keyboard(&engine_probe, false);
    virtual_keyboard.key(0, keys::Q, 1);
    virtual_keyboard.key(0, keys::Q, 0);
    session.roundtrip(&mut engine_probe);
    session.roundtrip(&mut program);
    let before = program
        .last_key_serial(keys::Q, false)
        .expect("the program heard the engine's earlier key");

    let grabbed = engine_probe.state.input_method.grabbed_keys.len();
    session.tap(F10);
    session.roundtrip(&mut engine_probe);
    session.roundtrip(&mut program);
    assert_eq!(
        engine_probe.state.input_method.grabbed_keys[grabbed..],
        [(F10, true), (F10, false)],
        "the key did not reach the engine's grab"
    );
    assert!(
        !program.keys().contains(&(F10, true)),
        "a key the engine took reached the program as well"
    );
    engine.release_keyboard(&mut session, &mut engine_probe);
    // A click on the program's window, which no key slot records, closes the
    // run of serials the taken key's lie in.
    session.click_window_titled("SeedTerm");
    session.roundtrip(&mut program);
    let after = program
        .last_press()
        .expect("the program received the click");

    let entered = |program: &Probe, menu: usize| {
        program
            .state
            .surface_events
            .contains(&ProbeSurfaceEvent::KeyboardEnter(ProbeSurface::Popup(menu)))
    };
    let menu_on = |session: &mut HeadlessSession, program: &mut Probe, serial: u32| {
        program.create_popup_on(
            session,
            ProbeSurface::Window(window),
            Rect {
                x: 10,
                y: 10,
                width: 1,
                height: 1,
            },
            MENU,
            Some(serial),
        )
    };
    // Every serial the seat gave out between the program's earlier key and
    // the click, those of the key the engine took among them, opens nothing.
    assert!(
        (2..32).contains(&after.wrapping_sub(before)),
        "the seat gave out {} serials around one key",
        after.wrapping_sub(before)
    );
    for serial in before.wrapping_add(1)..after {
        let menu = menu_on(&mut session, &mut program, serial);
        assert!(
            !entered(&program, menu) && program.state.popups[menu].dismissed,
            "serial {serial}, which the program never received, opened its menu"
        );
    }

    virtual_keyboard.key(0, F10, 1);
    virtual_keyboard.key(0, F10, 0);
    session.roundtrip(&mut engine_probe);
    session.roundtrip(&mut program);
    let handed_back = program
        .last_key_serial(F10, true)
        .expect("the key the engine handed back reached the program");
    let menu = menu_on(&mut session, &mut program, handed_back);
    assert!(
        entered(&program, menu) && !program.state.popups[menu].dismissed,
        "the key the engine handed back did not open the program's menu"
    );
}

#[test]
fn retired_local_engine_up_allows_a_fresh_native_virtual_key() {
    seeddesk_test_seal::seal_test!();
    retired_local_engine_native_coholds(false);
}

#[test]
fn fresh_native_virtual_key_before_old_engine_up_keeps_its_own_delivery() {
    seeddesk_test_seal::seal_test!();
    retired_local_engine_native_coholds(true);
}

fn retired_local_engine_native_coholds(virtual_before_up: bool) {
    use crate::desktop_protocol::{
        InputRoutingAction, KeyInputTarget, VirtualKeyInput, VirtualKeyOrigin,
    };

    // Each sealed entry owns one session: its manual clock remains alive for
    // the whole native/client/engine exchange.
    let (mut session, mut probe, mut engine, mut program, field) = active_engine_fixture();
    engine.release_keyboard(&mut session, &mut probe);
    program.forget_events(&mut session);
    session.key(keys::A, true);
    session.roundtrip(&mut program);
    assert_eq!(program.keys(), [(keys::A, true)]);
    let focus = session.runtime.wayland.keyboard.current_focus().unwrap();

    open_shell_search(&mut session, &mut probe, &mut engine);
    let grabbed = probe.state.input_method.grabbed_keys.len();
    session.key(keys::Q, true);
    session.roundtrip(&mut probe);
    assert_eq!(
        probe.state.input_method.grabbed_keys[grabbed..],
        [(keys::Q, true)]
    );
    assert_eq!(shell_query(&session), "");
    session.tap(1); // Escape retires the actual generation's local field.
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.input_method.local.is_none());
    engine.release_keyboard(&mut session, &mut probe);
    field.text_input.disable();
    field.text_input.commit();
    session.roundtrip(&mut program);
    assert_eq!(
        session.runtime.wayland.keyboard.current_focus(),
        Some(focus)
    );
    assert!(session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(keys::Q + 8)));

    session.runtime.refresh_input_routing();
    let target = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert!(matches!(target.target, KeyInputTarget::Window { .. }));
    assert!(
        session
            .runtime
            .wayland
            .keyboard
            .is_key_forwarded(Keycode::new(keys::A + 8)),
        "the pre-engine native hold keeps its delivery"
    );
    assert!(
        !session
            .runtime
            .wayland
            .keyboard
            .is_key_forwarded(Keycode::new(keys::Q + 8)),
        "an engine-only press cannot be inherited by a native keyboard enter"
    );
    let native_key = |session: &mut HeadlessSession, source, code, pressed| {
        // Test native transport with an explicit generation policy answer;
        // no model token or keyboard presentation is invented here.
        session
            .runtime
            .headless_virtual_key_policy(
                VirtualKeyInput {
                    source,
                    origin: VirtualKeyOrigin::Local,
                    target,
                    code,
                    state: if pressed {
                        ShortcutKeyState::Pressed
                    } else {
                        ShortcutKeyState::Released
                    },
                },
                false,
            )
            .unwrap();
    };
    // This hold began in the native seat before local focus and must retain
    // normal seat continuity independently of the engine-only Q.
    native_key(&mut session, 11, keys::A, true);
    let q_events = |program: &Probe| {
        program
            .keys()
            .into_iter()
            .filter(|(code, _)| *code == keys::Q)
            .collect::<Vec<_>>()
    };
    if virtual_before_up {
        native_key(&mut session, 12, keys::Q, true);
        session.roundtrip(&mut program);
        assert_eq!(q_events(&program), [(keys::Q, true)]);
        assert!(session
            .runtime
            .input_routing
            .physical
            .contains(&Keycode::new(keys::Q + 8)));
    }
    session.key(keys::Q, false);
    session.roundtrip(&mut probe);
    assert!(!session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(keys::Q + 8)));
    session.roundtrip(&mut program);
    assert_eq!(
        q_events(&program),
        if virtual_before_up {
            vec![(keys::Q, true)]
        } else {
            vec![]
        }
    );
    assert_eq!(
        session
            .runtime
            .wayland
            .keyboard
            .is_key_forwarded(Keycode::new(keys::Q + 8)),
        virtual_before_up,
        "the old physical Up must preserve exactly the fresh native source's delivery"
    );
    if !virtual_before_up {
        native_key(&mut session, 12, keys::Q, true);
    }
    assert!(session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(keys::Q + 8)));
    native_key(&mut session, 12, keys::Q, false);
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 12 })
        .unwrap();
    session.roundtrip(&mut program);
    assert_eq!(q_events(&program), [(keys::Q, true), (keys::Q, false)]);
    assert!(!session
        .runtime
        .wayland
        .input_method
        .routed_keys
        .contains(&Keycode::new(keys::Q + 8)));
    assert!(!session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(keys::Q + 8)));
    assert_eq!(
        probe.state.input_method.grabbed_keys[grabbed..]
            .iter()
            .filter(|(code, _)| *code == keys::Q)
            .copied()
            .collect::<Vec<_>>(),
        [(keys::Q, true)],
        "the old engine receives no release after its context ended"
    );
    session.tap(keys::Q);
    session.roundtrip(&mut program);
    assert_eq!(
        q_events(&program),
        [
            (keys::Q, true),
            (keys::Q, false),
            (keys::Q, true),
            (keys::Q, false)
        ]
    );

    session.key(keys::A, false);
    session.roundtrip(&mut program);
    assert_eq!(
        program
            .keys()
            .into_iter()
            .filter(|(code, _)| *code == keys::A)
            .collect::<Vec<_>>(),
        [(keys::A, true)]
    );
    assert!(session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(keys::A + 8)));
    native_key(&mut session, 11, keys::A, false);
    session
        .runtime
        .handle_input_routing(InputRoutingAction::ReleaseVirtualKeys { source: 11 })
        .unwrap();
    session.roundtrip(&mut program);
    assert_eq!(
        program
            .keys()
            .into_iter()
            .filter(|(code, _)| *code == keys::A)
            .collect::<Vec<_>>(),
        [(keys::A, true), (keys::A, false)]
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn retired_local_engine_modifier_up_updates_a_native_hold_without_releasing_its_coholds() {
    use crate::desktop_protocol::{KeyInputTarget, VirtualKeyInput, VirtualKeyOrigin};
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, field) = active_engine_fixture();
    engine.release_keyboard(&mut session, &mut probe);
    program.forget_events(&mut session);
    session.key(keys::A, true);
    session.roundtrip(&mut program);
    let focus = session.runtime.wayland.keyboard.current_focus();
    open_shell_search(&mut session, &mut probe, &mut engine);
    let grabbed = probe.state.input_method.grabbed_keys.len();
    session.key(keys::LEFT_SHIFT, true);
    session.roundtrip(&mut probe);
    assert_eq!(
        probe.state.input_method.grabbed_keys[grabbed..],
        [(keys::LEFT_SHIFT, true)]
    );
    session.tap(1); // Retire the actual local editor, retaining native focus.
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.input_method.local.is_none());
    engine.release_keyboard(&mut session, &mut probe);
    field.text_input.disable();
    field.text_input.commit();
    session.roundtrip(&mut program);
    assert_eq!(session.runtime.wayland.keyboard.current_focus(), focus);
    let target = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert!(matches!(target.target, KeyInputTarget::Window { .. }));
    let native_key = |session: &mut HeadlessSession, source, code, state| {
        // Only the native transport policy answer is supplied here; no OSK
        // model token, editor authority or GUI acknowledgement is invented.
        session
            .runtime
            .headless_virtual_key_policy(
                VirtualKeyInput {
                    source,
                    origin: VirtualKeyOrigin::Local,
                    target,
                    code,
                    state,
                },
                false,
            )
            .unwrap();
    };
    native_key(&mut session, 21, keys::A, ShortcutKeyState::Pressed);
    native_key(&mut session, 22, keys::Q, ShortcutKeyState::Pressed);
    session.roundtrip(&mut program);
    let ordinary = |program: &Probe| {
        program
            .keys()
            .into_iter()
            .filter(|(code, _)| matches!(*code, keys::A | keys::Q | keys::LEFT_SHIFT))
            .collect::<Vec<_>>()
    };
    assert_eq!(ordinary(&program), [(keys::A, true), (keys::Q, true)]);
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert_ne!(program.modifiers().unwrap().0 & 1, 0);
    assert!(!session
        .runtime
        .wayland
        .keyboard
        .is_key_forwarded(Keycode::new(keys::LEFT_SHIFT + 8)));
    let observed = program.state.events.len();
    session.key(keys::LEFT_SHIFT, false);
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert!(!session.runtime.wayland.keyboard.modifier_state().shift);
    assert_eq!(program.modifiers().unwrap().0 & 1, 0);
    assert_eq!(
        program.state.events[observed..]
            .iter()
            .filter_map(|event| match event {
                ProbeEvent::Modifiers { depressed, .. } => Some(*depressed & 1),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [0],
        "one accepted modifier-only update balances the retired engine source"
    );
    assert_eq!(ordinary(&program), [(keys::A, true), (keys::Q, true)]);
    assert_eq!(
        probe.state.input_method.grabbed_keys[grabbed..]
            .iter()
            .filter(|(code, _)| *code == keys::LEFT_SHIFT)
            .copied()
            .collect::<Vec<_>>(),
        [(keys::LEFT_SHIFT, true)],
        "the retired engine gets no new source's release"
    );
    assert!(session
        .runtime
        .input_routing
        .physical
        .contains(&Keycode::new(keys::A + 8)));
    assert!(session
        .runtime
        .wayland
        .keyboard
        .is_key_forwarded(Keycode::new(keys::A + 8)));
    assert!(session
        .runtime
        .wayland
        .keyboard
        .is_key_forwarded(Keycode::new(keys::Q + 8)));
    assert!(session
        .runtime
        .virtual_key_source_current(22, VirtualKeyOrigin::Local, target));
    session.key(keys::A, false);
    session.roundtrip(&mut program);
    assert!(session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(keys::A + 8)));
    assert_eq!(ordinary(&program), [(keys::A, true), (keys::Q, true)]);
    native_key(&mut session, 21, keys::A, ShortcutKeyState::Released);
    native_key(&mut session, 22, keys::Q, ShortcutKeyState::Released);
    session.roundtrip(&mut program);
    assert_eq!(
        ordinary(&program),
        [
            (keys::A, true),
            (keys::Q, true),
            (keys::A, false),
            (keys::Q, false)
        ]
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
    assert!(session.runtime.input_routing.physical.is_empty());
}

#[test]
fn an_ended_engine_grab_gets_fresh_native_modifiers_without_changing_the_window_lease() {
    use crate::desktop_protocol::{KeyInputTarget, VirtualKeyInput, VirtualKeyOrigin};
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, _field) = active_engine_fixture();
    let target = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert!(matches!(target.target, KeyInputTarget::Window { .. }));
    let focus = session.runtime.wayland.keyboard.current_focus();
    let grab = session
        .runtime
        .wayland
        .keyboard
        .with_grab(|serial, _| serial);
    assert!(grab.is_some());
    let grabbed = probe.state.input_method.grabbed_keys.len();
    program.forget_events(&mut session);
    let before = program.modifiers();
    session.key(keys::LEFT_SHIFT, true);
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert_eq!(
        probe.state.input_method.grabbed_keys[grabbed..],
        [(keys::LEFT_SHIFT, true)]
    );
    assert!(session.runtime.wayland.keyboard.modifier_state().shift);
    assert_eq!(
        program.modifiers(),
        before,
        "the Shift notification belonged to the real engine grab"
    );
    engine.release_keyboard(&mut session, &mut probe);
    assert_eq!(
        session
            .runtime
            .wayland
            .keyboard
            .with_grab(|serial, _| serial),
        None
    );
    assert_eq!(session.runtime.wayland.keyboard.current_focus(), focus);
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_input_routing
            .keyboard_target,
        Some(target)
    );
    let letter = VirtualKeyInput {
        source: 31,
        origin: VirtualKeyOrigin::Local,
        target,
        code: keys::A,
        state: ShortcutKeyState::Pressed,
    };
    // Native policy transport only. The real grab/focus protocol owns the
    // recipient transition; no fabricated generation delivery token is used.
    session
        .runtime
        .headless_virtual_key_policy(letter, false)
        .unwrap();
    session.roundtrip(&mut program);
    assert_eq!(program.keys(), [(keys::A, true)]);
    assert_ne!(program.modifiers().unwrap().0 & 1, 0);
    assert!(session.runtime.virtual_key_source_current(
        letter.source,
        letter.origin,
        letter.target
    ));
    session.key(keys::LEFT_SHIFT, false);
    session.roundtrip(&mut program);
    assert_eq!(program.modifiers().unwrap().0 & 1, 0);
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_input_routing
            .keyboard_target,
        Some(target)
    );
    session
        .runtime
        .headless_virtual_key_policy(
            VirtualKeyInput {
                state: ShortcutKeyState::Released,
                ..letter
            },
            false,
        )
        .unwrap();
    session.roundtrip(&mut program);
    assert_eq!(
        program
            .keys()
            .into_iter()
            .filter(|(code, _)| *code == keys::A)
            .collect::<Vec<_>>(),
        [(keys::A, true), (keys::A, false)]
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn local_text_input_orders_commit_and_returned_keys_within_one_wayland_flush() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, _) = active_engine_fixture();
    open_shell_search(&mut session, &mut probe, &mut engine);
    session.roundtrip(&mut program);
    let app_keys = program.keys().len();
    let vk = local_virtual_keyboard(&probe, false);
    let serial = probe.state.input_method.engine_serial;
    engine.input_method.commit_string("你".into());
    engine.input_method.commit(serial);
    for key in [keys::Q, keys::W] {
        vk.key(0, key, 1);
        vk.key(0, key, 0);
    }
    // One flush contains the complete commit and both returned key pairs.
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "你qw");
    let serial = probe.state.input_method.engine_serial;
    engine.input_method.delete_surrounding_text(u32::MAX, 0);
    engine.input_method.commit_string("invalid".into());
    engine.input_method.commit(serial);
    vk.key(0, keys::Q, 1);
    vk.key(0, keys::Q, 0);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "你qwq");
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys().len(),
        app_keys,
        "local returned keys stay out of retained app focus"
    );
    let retired = session
        .runtime
        .wayland
        .input_method
        .local
        .as_ref()
        .unwrap()
        .context
        .target;
    session.tap(keys::LEFT_META);
    session.roundtrip(&mut probe);
    open_shell_search(&mut session, &mut probe, &mut engine);
    session.roundtrip(&mut program);
    let app_keys = program.keys().len();
    let serial = probe.state.input_method.engine_serial;
    let launches = session.launches().len();
    engine.input_method.commit_string("SeedTerm".into());
    engine.input_method.commit(serial);
    vk.key(0, 28, 1);
    vk.key(0, 28, 0);
    session.roundtrip(&mut probe);
    assert_eq!(
        session.launches().len(),
        launches + 1,
        "commit+Enter launches exactly once"
    );
    assert!(
        matches!(&session.launches()[launches], HeadlessLaunch::Started(launch) if launch.application_id == "seedterm")
    );
    assert!(session.runtime.wayland.input_method.local.is_none());
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys().len(),
        app_keys,
        "commit+Enter stays in its local field"
    );
    let keys = program.keys().len();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::TextInputKey {
            target: retired,
            after_transaction: Some(1),
            key: KeyPress {
                press_serial: 0,
                physical_modifiers: None,
                evdev_code: keys::Q,
                keysym: 0,
                state: ShortcutKeyState::Pressed,
                modifiers: ShortcutModifiers::default(),
                other_modifiers: false,
                broker_owned: false,
                remote: true,
                text: Some('q'),
            },
        });
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert_eq!(program.keys().len(), keys);
    assert_eq!(session.launches().len(), launches + 1);
}

#[test]
fn local_virtual_keyboard_shift_cleanup_preserves_retained_physical_keymap_and_modifiers() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, _) = active_engine_fixture();
    open_shell_search(&mut session, &mut probe, &mut engine);
    let vk = local_virtual_keyboard(&probe, true);
    vk.modifiers(1, 0, 0, 0);
    vk.key(0, keys::LEFT_SHIFT, 1);
    vk.key(0, keys::Q, 1);
    vk.key(0, u32::MAX, 1);
    vk.key(0, u32::MAX, 0);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "Q");
    session.key(keys::LEFT_SHIFT, true);
    session.tap(1); // Escape closes the local field, including under Shift.
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert!(session.runtime.wayland.input_method.local.is_none());
    let keymaps = program.state.keymaps.len();
    let modifiers = program.modifiers();
    let keys = program.keys().len();
    vk.key(0, keys::Q, 0);
    vk.key(0, keys::LEFT_SHIFT, 0);
    vk.modifiers(0, 0, 0, 0);
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert_eq!(
        program.state.keymaps.len(),
        keymaps,
        "local cleanup installs no virtual keymap"
    );
    assert_eq!(
        program.modifiers(),
        modifiers,
        "local cleanup clears no physical modifiers"
    );
    assert_eq!(program.keys().len(), keys);
    session.key(keys::LEFT_SHIFT, false);
    session.roundtrip(&mut program);
    assert_eq!(program.modifiers().unwrap().0 & 1, 0);
    // Once cleanup drained, a fresh app epoch still uses the ordinary VK path.
    vk.key(0, keys::Q, 1);
    vk.key(0, keys::Q, 0);
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert!(program
        .keys()
        .ends_with(&[(keys::Q, true), (keys::Q, false)]));
    assert!(program.state.keymaps.len() > keymaps);
}

#[test]
fn local_virtual_keyboard_plain_release_allows_fresh_app_modifiers_without_reset() {
    seeddesk_test_seal::seal_test!();
    local_plain_release_modifier_epoch(false);
}

#[test]
fn local_virtual_keyboard_plain_release_cleanup_preserves_physical_app_modifiers() {
    seeddesk_test_seal::seal_test!();
    local_plain_release_modifier_epoch(true);
}

fn local_plain_release_modifier_epoch(delayed_cleanup: bool) {
    let (mut session, mut probe, mut engine, mut program, _) = active_engine_fixture();
    let physical_map = program.state.keymaps.last().cloned().unwrap();
    open_shell_search(&mut session, &mut probe, &mut engine);
    let vk = local_virtual_keyboard(&probe, true);
    vk.key(0, keys::Q, 1);
    vk.key(0, keys::Q, 0);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "q");
    session.tap(1);
    session.roundtrip(&mut probe);
    session.key(keys::LEFT_SHIFT, true);
    session.roundtrip(&mut program);
    assert!(session.runtime.wayland.input_method.local.is_none());
    assert_eq!(program.state.keymaps.last(), Some(&physical_map));
    assert_eq!(program.modifiers().unwrap().0 & 1, 1);
    let keymaps = program.state.keymaps.len();
    let keys = program.keys().len();
    let modifiers = program.modifiers();
    if delayed_cleanup {
        vk.modifiers(0, 0, 0, 0);
        session.roundtrip(&mut probe);
        session.roundtrip(&mut program);
        assert_eq!(program.state.keymaps.len(), keymaps);
        assert_eq!(program.modifiers(), modifiers);
        assert_eq!(program.keys().len(), keys);
    }
    // In the first case no redundant zero separates the drained local
    // key from this fresh application modifier/key epoch.
    vk.modifiers(1, 0, 0, 0);
    vk.key(0, keys::Q, 1);
    vk.key(0, keys::Q, 0);
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert_eq!(program.keys()[keys..], [(keys::Q, true), (keys::Q, false)]);
    assert_eq!(program.modifiers().unwrap().0 & 1, 1);
    assert!(program.state.keymaps.len() > keymaps);
    vk.modifiers(0, 0, 0, 0);
    session.roundtrip(&mut probe);
    session.key(keys::LEFT_SHIFT, false);
    session.roundtrip(&mut program);
}

#[test]
fn local_text_input_batches_edits_and_preedit_and_rejects_stale_or_invalid_contexts() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, _) = active_engine_fixture();
    let program_events = program.state.input_method.text_input.len();
    open_shell_search(&mut session, &mut probe, &mut engine);
    session.roundtrip(&mut program);
    assert!(
        program.state.input_method.text_input[program_events..].contains(&TextInputEvent::Leave)
    );
    assert_eq!(probe.state.input_method.surrounding.as_ref().unwrap().0, "");
    let serial = probe.state.input_method.engine_serial;
    engine.compose(&mut session, &mut probe, "ni");
    engine.compose(&mut session, &mut probe, "你");
    assert_eq!(
        probe.state.input_method.engine_serial, serial,
        "preedit updates share the current context serial"
    );
    assert_eq!(shell_query(&session), "");
    engine.input_method.commit_string("你好".into());
    engine.input_method.set_preedit_string("ma".into(), 2, 2);
    engine.input_method.commit(serial);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "你好");
    let current_serial = probe.state.input_method.engine_serial;
    assert_ne!(serial, current_serial);
    engine.input_method.commit_string("stale".into());
    engine.input_method.commit(serial);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "你好");
    // One byte would cut through the preceding UTF-8 scalar. Nothing in the
    // whole invalid batch, including its otherwise valid commit, may land.
    engine.input_method.delete_surrounding_text(1, 0);
    engine.input_method.commit_string("invalid".into());
    engine.input_method.commit(current_serial);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "你好");
    engine.input_method.delete_surrounding_text(3, 0);
    engine.input_method.commit_string("们".into());
    engine.input_method.commit(current_serial);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "你们");
    let retired = session
        .runtime
        .wayland
        .input_method
        .local
        .as_ref()
        .unwrap()
        .context
        .target;
    session.tap(keys::LEFT_META);
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.input_method.local.is_none());
    open_shell_search(&mut session, &mut probe, &mut engine);
    let fresh = shell_query(&session).to_owned();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::TextInput {
            sequence: 1,
            transaction: seeddesk_ui::composition::Transaction {
                target: retired,
                serial: current_serial,
                update: seeddesk_ui::composition::Update {
                    commit: Some("retired".into()),
                    ..Default::default()
                },
            },
        });
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), fresh);
}

#[test]
fn local_text_input_anchor_deltas_keep_pending_batches_and_engine_serials() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, _, _) = active_engine_fixture();
    open_shell_search(&mut session, &mut probe, &mut engine);
    engine.show_candidates(&mut session, &mut probe, (300, 120));
    let original = session.runtime.wayland.input_method.local.clone().unwrap();
    let serial = probe.state.input_method.engine_serial;
    engine.input_method.commit_string("你".into());
    session.roundtrip(&mut probe);
    let mut moved = original.clone();
    moved.context.cursor_rectangle.x += 30;
    session
        .runtime
        .wayland
        .set_local_text_input(Some(moved.clone()));
    session.roundtrip(&mut probe);
    assert_eq!(
        session.runtime.wayland.input_method.local.as_ref(),
        Some(&moved)
    );
    assert_eq!(probe.state.input_method.engine_serial, serial);
    let popup = session.runtime.wayland.local_input_popup().unwrap();
    let output = session.runtime.wayland.desktop_outputs[moved.output];
    assert_eq!(
        popup.rectangle.x,
        (output.x + moved.context.cursor_rectangle.x)
            .min(output.right() - 300)
            .max(output.x)
    );
    let mut invalid = moved.clone();
    invalid.context.surrounding.as_mut().unwrap().text = "unversioned".into();
    session.runtime.wayland.set_local_text_input(Some(invalid));
    assert_eq!(
        session.runtime.wayland.input_method.local.as_ref(),
        Some(&moved)
    );
    session.runtime.wayland.set_local_text_input(Some(original));
    engine.input_method.commit(serial);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "你");
}

#[test]
fn local_text_input_routes_grabs_and_reinjection_without_typing_into_retained_app_focus() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, field) = active_engine_fixture();
    let focus = session.runtime.wayland.keyboard.current_focus().unwrap();
    let app_lease = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert!(matches!(
        app_lease.target,
        crate::desktop_protocol::KeyInputTarget::Window { .. }
    ));
    open_shell_search(&mut session, &mut probe, &mut engine);
    assert_eq!(
        session.runtime.wayland.keyboard.current_focus(),
        Some(focus.clone())
    );
    let local_lease = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert_eq!(
        local_lease.target,
        crate::desktop_protocol::KeyInputTarget::Generation
    );
    assert_ne!(local_lease.epoch, app_lease.epoch);
    let keys_before = program.keys().len();
    let grabbed = probe.state.input_method.grabbed_keys.len();
    session.tap(keys::Q);
    session.roundtrip(&mut probe);
    assert_eq!(
        probe.state.input_method.grabbed_keys[grabbed..],
        [(keys::Q, true), (keys::Q, false)]
    );
    assert_eq!(shell_query(&session), "");
    let manager: ZwpVirtualKeyboardManagerV1 = probe.bind_global(VIRTUAL_KEYBOARD_GLOBAL, 1);
    let vk = manager.create_virtual_keyboard(probe.seat(), &probe.handle(), ());
    let map = probe.state.input_method.grab_keymap.as_ref().unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(map.as_bytes()).unwrap();
    file.write_all(&[0]).unwrap();
    vk.keymap(1, file.as_fd(), u32::try_from(map.len() + 1).unwrap());
    vk.key(0, keys::Q, 1);
    session.roundtrip(&mut probe);
    session.advance(Duration::from_secs(1));
    assert_eq!(
        shell_query(&session),
        "q",
        "reinjection starts no second repeat"
    );
    vk.key(0, keys::Q, 0);
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert_eq!(shell_query(&session), "q");
    assert_eq!(program.keys().len(), keys_before);
    // Plain-layout fallback edits the same field once, with no engine grab.
    session.chord(&[keys::LEFT_META], SPACE);
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_input_routing
            .keyboard_target,
        Some(local_lease),
        "the local target does not depend on an engine grab"
    );
    session.tap(keys::A);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "qa");
    assert_eq!(program.keys().len(), keys_before);
    session.chord(&[keys::LEFT_META], SPACE);
    // Hold an engine-reinjected key across the local-to-application switch.
    vk.key(0, keys::Q, 1);
    session.roundtrip(&mut probe);
    session.tap(keys::LEFT_META);
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.input_method.local.is_none());
    assert_eq!(
        session.runtime.wayland.keyboard.current_focus(),
        Some(focus)
    );
    let resumed_lease = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert_eq!(resumed_lease.target, app_lease.target);
    assert_ne!(resumed_lease.epoch, local_lease.epoch);
    session.roundtrip(&mut program);
    let before_release = program.keys().len();
    vk.key(0, keys::Q, 0);
    session.roundtrip(&mut probe);
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys().len(),
        before_release,
        "a local release never reaches retained app focus"
    );
    field.enable(&mut session, &mut program, (100, 200));
    session.roundtrip(&mut probe);
    let events = program.state.input_method.text_input.len();
    engine.commit(&mut session, &mut probe, "application");
    session.roundtrip(&mut program);
    assert!(program.state.input_method.text_input[events..]
        .contains(&TextInputEvent::Commit(Some("application".into()))));
}

#[test]
fn local_text_input_commit_then_engine_destroy_resets_the_resulting_preedit_epoch() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, _, _) = active_engine_fixture();
    open_shell_search(&mut session, &mut probe, &mut engine);
    let original = session
        .runtime
        .wayland
        .input_method
        .local
        .as_ref()
        .unwrap()
        .context
        .target;
    engine.input_method.commit_string("你".into());
    engine.input_method.set_preedit_string("ma".into(), 2, 2);
    engine
        .input_method
        .commit(probe.state.input_method.engine_serial);
    engine.input_method.destroy();
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), "你");
    let current = session
        .runtime
        .wayland
        .input_method
        .local
        .as_ref()
        .unwrap()
        .context
        .target;
    assert!(
        current.revision >= original.revision + 2,
        "commit and ordered destruction both advance the edit epoch"
    );
    assert!(
        !session
            .runtime
            .wayland
            .desktop_keyboard
            .input_method
            .connected
    );
    assert!(session.runtime.wayland.local_input_popup().is_none());
}

#[test]
fn local_text_input_popup_is_output_anchored_and_lock_withdraws_the_engine() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, _) = active_engine_fixture();
    open_shell_search(&mut session, &mut probe, &mut engine);
    engine.show_candidates(&mut session, &mut probe, (300, 120));
    let popup = session.runtime.wayland.local_input_popup().unwrap();
    let context = session.runtime.wayland.input_method.local.as_ref().unwrap();
    let cursor = context.context.cursor_rectangle;
    let output = session.runtime.wayland.desktop_outputs[context.output];
    assert_eq!(
        popup.rectangle.x,
        (output.x + cursor.x)
            .min(output.right() - 300)
            .max(output.x)
    );
    assert!(popup.rectangle.y >= output.y && popup.rectangle.bottom() <= output.bottom());
    assert_eq!(
        probe.state.input_method.popup_cursor,
        Some((
            output.x + cursor.x - popup.rectangle.x,
            output.y + cursor.y - popup.rectangle.y,
            cursor.width,
            cursor.height
        ))
    );
    engine.compose(&mut session, &mut probe, "transient");
    session.chord(&[keys::LEFT_META], keys::L);
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert!(session.runtime.wayland.seat.input_method().suspended());
    assert!(session.runtime.wayland.local_input_popup().is_none());
    session.roundtrip(&mut program);
    assert!(program
        .state
        .input_method
        .text_input
        .contains(&TextInputEvent::Leave));
    let before = program.state.input_method.text_input.len();
    engine.commit(&mut session, &mut probe, "credential must not escape");
    session.roundtrip(&mut program);
    assert_eq!(program.state.input_method.text_input.len(), before);
}

#[test]
fn local_text_input_survives_rejected_reload_and_retires_only_on_successful_replacement() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, field) = active_engine_fixture();
    open_shell_search(&mut session, &mut probe, &mut engine);
    engine.commit(&mut session, &mut probe, "検索");
    engine.compose(&mut session, &mut probe, "transient");
    let before = session.runtime.wayland.input_method.local.clone();
    let pid = session.generation_process_id();
    let refused = session.stage_program_as_generation("/bin/false");
    session.select_canonical(&refused);
    session.press_reload();
    session.roundtrip(&mut probe);
    assert_eq!(session.generation_process_id(), pid);
    assert_eq!(session.runtime.wayland.input_method.local, before);
    engine.commit(&mut session, &mut probe, "語");
    assert_eq!(shell_query(&session), "検索語");
    session.reload_canonical_generation("local-text-reload", "");
    session.roundtrip(&mut probe);
    assert_ne!(session.generation_process_id(), pid);
    assert_eq!(session.runtime.wayland.windows.len(), 1);
    // The existing shell migration keeps the panel, but its editor is transient.
    if session.runtime.wayland.input_method.local.is_some() {
        assert_eq!(shell_query(&session), "");
    }
    session.tap(keys::LEFT_META);
    session.roundtrip(&mut probe);
    field.enable(&mut session, &mut program, (100, 200));
    session.roundtrip(&mut probe);
    let events = program.state.input_method.text_input.len();
    engine.commit(&mut session, &mut probe, "client survived");
    session.roundtrip(&mut program);
    assert!(program.state.input_method.text_input[events..]
        .contains(&TextInputEvent::Commit(Some("client survived".into()))));
}

#[test]
fn local_text_input_engine_withdrawal_revokes_pending_edits_and_retained_managers() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, mut program, _) = active_engine_fixture();
    let control = open_settings(&mut session);
    let manager: ZwpInputMethodManagerV2 = probe.bind_global(INPUT_METHOD_GLOBAL, 1);
    open_shell_search(&mut session, &mut probe, &mut engine);
    engine.compose(&mut session, &mut probe, "transient");
    session.key(keys::Q, true);
    session.roundtrip(&mut probe);
    engine
        .input_method
        .commit_string("pending must be discarded".into());
    session.roundtrip(&mut probe);
    keyboard(
        &mut session,
        &control,
        json!({"operation":"set_input_method", "service":"keyboard", "version":1, "engine":null}),
    );
    let query = shell_query(&session).to_owned();
    session.key(keys::Q, false);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), query);
    engine
        .input_method
        .commit(probe.state.input_method.engine_serial);
    engine.grab_keyboard(&mut session, &mut probe);
    session.roundtrip(&mut program);
    assert_eq!(shell_query(&session), query);
    assert!(
        !session
            .runtime
            .wayland
            .desktop_keyboard
            .input_method
            .grabbed
    );
    let refused = manager.get_input_method(probe.seat(), &probe.handle(), ());
    session.roundtrip(&mut probe);
    assert_eq!(
        probe.state.input_method.engine.last(),
        Some(&EngineEvent::Unavailable)
    );
    refused.commit_string("withdrawn".into());
    refused.commit(probe.state.input_method.engine_serial);
    session.tap(keys::Q);
    session.roundtrip(&mut probe);
    assert_eq!(shell_query(&session), format!("{query}q"));
    assert!(!program
        .state
        .input_method
        .text_input
        .iter()
        .any(|e| matches!(e, TextInputEvent::Commit(Some(s)) if s == "withdrawn")));
}

#[test]
fn local_text_input_popup_uses_the_selected_outputs_logical_origin() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut probe, mut engine, _, _) = active_engine_fixture_on(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1000, 700),
    ]);
    let output = session.runtime.wayland.desktop_outputs[1];
    session.move_pointer(crate::model::Point {
        x: f64::from(output.x + 100),
        y: f64::from(output.y + 100),
    });
    open_shell_search(&mut session, &mut probe, &mut engine);
    let context = session.runtime.wayland.input_method.local.as_ref().unwrap();
    assert_eq!(context.output, 1);
    let cursor = context.context.cursor_rectangle;
    engine.show_candidates(&mut session, &mut probe, (400, 200));
    let popup = session.runtime.wayland.local_input_popup().unwrap();
    assert!(popup.rectangle.x >= output.x && popup.rectangle.right() <= output.right());
    assert!(popup.rectangle.y >= output.y && popup.rectangle.bottom() <= output.bottom());
    assert_eq!(
        probe.state.input_method.popup_cursor,
        Some((
            output.x + cursor.x - popup.rectangle.x,
            output.y + cursor.y - popup.rectangle.y,
            cursor.width,
            cursor.height
        ))
    );
    session.tap(keys::LEFT_META);
    session.roundtrip(&mut probe);
    assert!(session.runtime.wayland.local_input_popup().is_none());
}

#[test]
fn magnifier_follows_committed_native_caret_without_an_engine_and_retires_it() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::TargetGeometry;
    use seeddesk_ui::accessibility::service::{Change, Request, ZoomFollow};
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::settings()),
    );
    let settings = open_settings(&mut session);
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "Caret", (940, 620), None);
    let field = TextField::new(&program);
    for change in [
        Change::Zoom {
            on: true,
            percent: 200,
        },
        Change::ZoomFollow {
            follow: ZoomFollow::TextCaret,
        },
    ] {
        let call = session.call_desktop_service_json(&settings, &Request::new(Some(change)));
        session.answer(&call);
    }
    field.enable(&mut session, &mut program, (100, 200));
    let first = session.runtime.wayland.desktop_snapshot();
    let TargetGeometry::Rectangle { rectangle } = first.target_geometry.caret else {
        panic!("actual native caret supplied geometry");
    };
    assert_eq!(first.appearance.zoom_anchor, Some(rectangle));
    assert!(
        !first.keyboard.input_method.connected,
        "no engine or reader is needed"
    );
    field.move_cursor(&mut session, &mut program, (300, 250));
    let moved = session.runtime.wayland.desktop_snapshot();
    assert_ne!(moved.appearance.zoom_anchor, first.appearance.zoom_anchor);
    field.text_input.disable();
    field.text_input.commit();
    session.roundtrip(&mut program);
    let ended = session.runtime.wayland.desktop_snapshot();
    assert_eq!(ended.target_geometry.caret, TargetGeometry::Unavailable);
    assert_eq!(ended.appearance.zoom_anchor, None);
}

#[test]
fn a_program_cannot_steer_the_magnified_view_away_from_the_microphones_sign() {
    seeddesk_test_seal::seal_test!();
    use super::sound_server::SoundServer;
    use seeddesk_ui::accessibility::service::{Change, Request, ZoomFollow};

    let server = SoundServer::start("SeedDeskStatusOutput", 40);
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::settings()),
    );
    session.enable_software_rendering();
    let settings = open_settings(&mut session);
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    let window = program.create_window(&mut session, "Steer", (940, 620), None);
    let field = TextField::new(&program);

    let set_accessibility = |session: &mut HeadlessSession, change: Change| {
        let call = session.call_desktop_service_json(&settings, &Request::new(Some(change)));
        session.answer(&call);
    };
    set_accessibility(
        &mut session,
        Change::Zoom {
            on: true,
            percent: 200,
        },
    );
    set_accessibility(
        &mut session,
        Change::ZoomFollow {
            follow: ZoomFollow::TextCaret,
        },
    );
    field.enable(&mut session, &mut program, (100, 100));

    let recording_rgba = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .recording
        .premultiplied();
    let recording = server.start_recording();
    session.wait_for("the magnified microphone sign to adopt", |session| {
        session
            .runtime
            .wayland
            .desktop_appearance
            .unmagnified
            .rasters
            .iter()
            .any(|raster| {
                raster
                    .image
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .contains(&recording_rgba)
            })
    });

    let frame_shows_red_dot = |session: &mut HeadlessSession| {
        let dot_rect = session
            .runtime
            .wayland
            .desktop_appearance
            .unmagnified
            .rasters
            .iter()
            .find(|raster| {
                raster
                    .image
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .contains(&recording_rgba)
            })
            .map(|raster| raster.rectangle);
        let Some(dot_rect) = dot_rect else {
            return false;
        };
        let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
        let frame = session.render_output("Virtual-1");
        let x0 = (dot_rect.x / unit).max(0) as u32;
        let y0 = (dot_rect.y / unit).max(0) as u32;
        let x1 = ((dot_rect.right() / i64::from(unit)) as i32)
            .min(frame.identity.width as i32)
            .max(0) as u32;
        let y1 = ((dot_rect.bottom() / i64::from(unit)) as i32)
            .min(frame.identity.height as i32)
            .max(0) as u32;
        (y0..y1).any(|y| {
            (x0..x1).any(|x| {
                frame
                    .pixel(x, y)
                    .iter()
                    .zip(recording_rgba)
                    .all(|(actual, expected)| actual.abs_diff(expected) <= 6)
            })
        })
    };

    assert!(
        frame_shows_red_dot(&mut session),
        "magnified view must show the microphone recording dot initially"
    );
    for caret in [(300, 250), (880, 560), (50, 560), (200, 150)] {
        field.move_cursor(&mut session, &mut program, caret);
        assert!(
            frame_shows_red_dot(&mut session),
            "moving the text cursor to {caret:?} must keep the red dot on screen"
        );
    }
    for target in [
        point(1240.0, 690.0),
        point(30.0, 690.0),
        point(640.0, 360.0),
    ] {
        session.move_pointer(target);
        assert!(
            frame_shows_red_dot(&mut session),
            "moving the pointer to {target:?} must keep the red dot on screen"
        );
    }

    set_accessibility(
        &mut session,
        Change::ZoomFollow {
            follow: ZoomFollow::Pointer,
        },
    );
    let win_rect = session.client_rectangle(session.window_id("Steer"));
    let locked_at = point(f64::from(win_rect.x + 120), f64::from(win_rect.y + 120));
    session.click(locked_at);
    session.roundtrip(&mut program);
    program.lock_pointer(&mut session, window);
    session.settle();
    session.roundtrip(&mut program);
    assert!(
        program.state.events.contains(&ProbeEvent::PointerLocked),
        "the program must hold the pointer lock"
    );
    let before_shove = session.runtime.wayland.physical_pointer.position();
    for (dx, dy) in [(400.0, 300.0), (-300.0, 200.0)] {
        session.move_pointer_by(dx, dy);
        session.roundtrip(&mut program);
        assert_eq!(
            session.runtime.wayland.physical_pointer.position(),
            before_shove,
            "the locked pointer must stay put while the hand moves"
        );
        assert!(
            frame_shows_red_dot(&mut session),
            "a locked pointer cannot keep the microphone dot off the magnified frame"
        );
    }

    server.stop_recording(recording);
    session.wait_for(
        "the magnified microphone sign to clear after recording ends",
        |session| {
            session.advance(Duration::from_millis(200));
            session
                .runtime
                .wayland
                .desktop_appearance
                .unmagnified
                .is_empty()
        },
    );
}

fn typing_sparks_session() -> (HeadlessSession, Probe, TextField) {
    use crate::desktop_protocol::TargetGeometry;
    use seeddesk_ui::appearance::{Preferences, Snapshot, TypingSparks};
    let chosen = Snapshot {
        preferences: Preferences {
            typing_sparks: TypingSparks {
                enabled: true,
                combo: true,
            },
            ..Preferences::default()
        },
        ..Snapshot::default()
    };
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .home_file(
                ".config/seeddesk/appearance/preferences.json",
                serde_json::to_vec(&chosen).expect("appearance preferences"),
            ),
    );
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "Sparks", (940, 620), None);
    let field = TextField::new(&program);
    field.enable(&mut session, &mut program, (100, 200));
    session.wait_for("the desktop to watch the caret for its sparks", |session| {
        let state = session.runtime.wayland.desktop_snapshot();
        state.appearance.observe_target_geometry
            && matches!(
                state.target_geometry.caret,
                TargetGeometry::Rectangle { .. }
            )
    });
    (session, program, field)
}

/// Where each spark flying now was born across, in scene units.
fn spark_origins(session: &HeadlessSession) -> Vec<i32> {
    use crate::desktop_protocol::{ParticleSpawn, ParticleSprite};
    session
        .runtime
        .wayland
        .desktop_snapshot()
        .appearance
        .gpu_scene
        .particles
        .iter()
        .filter(|emitter| emitter.sprite == ParticleSprite::Spark)
        .map(|emitter| match emitter.spawn {
            ParticleSpawn::Line { from, .. } => from[0],
            ref other => panic!("sparks are born along the caret: {other:?}"),
        })
        .collect()
}

/// The middle of the caret the broker sees, across, in scene units.
fn caret_middle(session: &HeadlessSession) -> i32 {
    use crate::desktop_protocol::{TargetGeometry, SCENE_UNITS_PER_PIXEL};
    let TargetGeometry::Rectangle { rectangle } = session
        .runtime
        .wayland
        .desktop_snapshot()
        .target_geometry
        .caret
    else {
        panic!("the program states its caret");
    };
    (rectangle.x * 2 + rectangle.width) * SCENE_UNITS_PER_PIXEL / 2
}

/// A native program need not report a caret or use an input method for a
/// private field to protect its window. No card privileges are involved.
#[test]
fn private_fields_protect_the_window_and_pointer_without_any_caret_geometry() {
    use crate::compositor::{
        hardware_outputs::render_daemon_frame_request,
        rendering::daemon_host::tests::mock_daemon_importing,
        wayland_extensions::committed_host_card,
    };
    use crate::desktop_protocol::DesktopTargetGeometry;
    use zwp_text_input_v3::{ContentHint, ContentPurpose};

    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut program, _) =
        session.open_window_as(ProbeIdentity::new("text-editor", 1), "Field", (320, 240));
    let surface = session.window_surface("Field");
    let field = TextField::new(&program);
    let (mut daemon, _) = mock_daemon_importing(Vec::new());
    let output = session.layout()[0];
    let mut protected = false;
    field.text_input.enable();
    for (hint, purpose, private) in [
        (ContentHint::None, ContentPurpose::Password, true),
        (ContentHint::None, ContentPurpose::Normal, false),
        (ContentHint::None, ContentPurpose::Pin, true),
        (ContentHint::None, ContentPurpose::Email, false),
        (ContentHint::HiddenText, ContentPurpose::Normal, true),
        (ContentHint::None, ContentPurpose::Normal, false),
        (ContentHint::SensitiveData, ContentPurpose::Normal, true),
    ] {
        field.text_input.set_content_type(hint, purpose);
        session.roundtrip(&mut program);
        assert_eq!(
            session
                .runtime
                .wayland
                .observed_target_geometry()
                .caret_sensitive,
            protected
        );
        field.text_input.commit();
        session.roundtrip(&mut program);
        let runtime = &mut session.runtime;
        let wayland = &runtime.wayland;
        assert!(!wayland.desktop_appearance.observe_target_geometry);
        let windows = wayland.window_snapshots();
        // Only the protection and where the protected window stands, which
        // the desktop laid out itself, reach the desktop: no caret.
        let field_window = windows
            .iter()
            .find(|window| window.surface == surface)
            .expect("the field's window shows")
            .outer_rectangle;
        assert_eq!(
            wayland.observed_target_geometry(),
            DesktopTargetGeometry {
                caret_sensitive: private,
                focused_caret_sensitive: private,
                private_areas: if private {
                    vec![field_window]
                } else {
                    Vec::new()
                },
                ..DesktopTargetGeometry::default()
            }
        );
        assert!(!committed_host_card(&surface));
        for id in [1, 2] {
            let request = render_daemon_frame_request(
                wayland,
                &windows,
                runtime.model.pointer(),
                false,
                id,
                1,
            );
            assert_eq!(request.host_card_shown, private);
        }
        let placements = runtime
            .plan_headless_daemon_frame(&mut daemon, output)
            .unwrap();
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].shows_host_card, private);
        protected = private;
    }
    // Losing focus ends the field even if its client never disabled it.
    let (_other, _) =
        session.open_window_as(ProbeIdentity::new("calculator", 2), "Other", (300, 240));
    assert!(
        !session
            .runtime
            .wayland
            .observed_target_geometry()
            .caret_sensitive
    );
    assert!(session
        .runtime
        .wayland
        .window_snapshots()
        .iter()
        .all(|window| !window.private_input));
    daemon.shutdown();
}

/// Typing sparks fly from the caret a real program states for its focused
/// field, where it moved to after the key, and never from a field that says
/// it takes a password: the broker says so without a word of the text.
#[test]
fn typing_sparks_fly_from_a_native_caret_and_never_from_a_password_field() {
    seeddesk_test_seal::seal_test!();
    use zwp_text_input_v3::{ContentHint, ContentPurpose};
    let (mut session, mut program, field) = typing_sparks_session();
    session.tap(keys::A);
    field.move_cursor(&mut session, &mut program, (109, 200));
    let moved = caret_middle(&session);
    session.wait_for("sparks to fly from the moved caret", |session| {
        !spark_origins(session).is_empty()
    });
    assert_eq!(spark_origins(&session), [moved]);
    session.advance_through_wakes(Duration::from_secs(2));
    assert!(spark_origins(&session).is_empty(), "every spark has died");

    field
        .text_input
        .set_content_type(ContentHint::SensitiveData, ContentPurpose::Password);
    field.move_cursor(&mut session, &mut program, (300, 250));
    assert!(
        session
            .runtime
            .wayland
            .desktop_snapshot()
            .target_geometry
            .caret_sensitive
    );
    session.tap(keys::A);
    field.move_cursor(&mut session, &mut program, (309, 250));
    session.advance_through_wakes(Duration::from_millis(200));
    assert!(
        spark_origins(&session).is_empty(),
        "no sparks from a password field"
    );

    field
        .text_input
        .set_content_type(ContentHint::None, ContentPurpose::Normal);
    field.move_cursor(&mut session, &mut program, (400, 250));
    assert!(
        !session
            .runtime
            .wayland
            .desktop_snapshot()
            .target_geometry
            .caret_sensitive
    );
    session.tap(keys::A);
    field.move_cursor(&mut session, &mut program, (409, 250));
    let moved = caret_middle(&session);
    session.wait_for("sparks to fly from the ordinary field", |session| {
        !spark_origins(session).is_empty()
    });
    assert_eq!(spark_origins(&session), [moved]);
}

/// SeedDesk windows (between keystroke and paint) and the X11 bridge (when an app states no spot)
/// emit a zero-height caret; the broker treats it as absent so sparks wait for a real caret instead
/// of firing from a corner (and fire nothing if none arrives).
#[test]
fn typing_sparks_never_fly_from_a_caret_of_no_height() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::TargetGeometry;
    let (mut session, mut program, field) = typing_sparks_session();
    session.tap(keys::A);
    field.state_cursor(&mut session, &mut program, (0, 0, 0, 0));
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_snapshot()
            .target_geometry
            .caret,
        TargetGeometry::Unavailable,
        "a caret of no height is no caret"
    );
    assert!(spark_origins(&session).is_empty());
    field.move_cursor(&mut session, &mut program, (109, 200));
    let moved = caret_middle(&session);
    session.wait_for("sparks to fly from the stated caret", |session| {
        !spark_origins(session).is_empty()
    });
    assert_eq!(spark_origins(&session), [moved]);
    session.advance_through_wakes(Duration::from_secs(2));
    assert!(spark_origins(&session).is_empty(), "every spark has died");

    field.state_cursor(&mut session, &mut program, (0, 0, 0, 0));
    session.tap(keys::A);
    session.advance_through_wakes(Duration::from_millis(500));
    assert!(
        spark_origins(&session).is_empty(),
        "no sparks without a caret"
    );
}

/// An unfocused window showing sensitive input protects its area for external
/// themes (`caret_sensitive`) without marking the focused caret sensitive or
/// stopping typing sparks in another window; marking the focused window itself
/// sensitive pauses sparks immediately.
#[test]
fn typing_sparks_ignore_an_unfocused_sensitive_window_and_pause_for_a_focused_one() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut program, field) = typing_sparks_session();
    let (mut other, other_window) = session.open_window("Background", (320, 240));
    session.focus_window(&mut program, "Sparks");
    field.enable(&mut session, &mut program, (100, 200));
    session.wait_for("caret to return after refocusing Sparks", |session| {
        matches!(
            session
                .runtime
                .wayland
                .desktop_snapshot()
                .target_geometry
                .caret,
            crate::desktop_protocol::TargetGeometry::Rectangle { .. }
        )
    });

    other.set_sensitive_input(other_window, true);
    other.draw(&mut session, other_window);
    let geometry = session.runtime.wayland.desktop_snapshot().target_geometry;
    assert!(geometry.caret_sensitive);
    assert!(!geometry.focused_caret_sensitive);

    session.tap(keys::A);
    field.move_cursor(&mut session, &mut program, (109, 200));
    let moved = caret_middle(&session);
    session.wait_for(
        "sparks to fly despite an unfocused sensitive window",
        |session| !spark_origins(session).is_empty(),
    );
    assert_eq!(spark_origins(&session), [moved]);

    program.set_sensitive_input(0, true);
    program.draw(&mut session, 0);
    let geometry = session.runtime.wayland.desktop_snapshot().target_geometry;
    assert!(geometry.caret_sensitive);
    assert!(geometry.focused_caret_sensitive);
    assert!(
        spark_origins(&session).is_empty(),
        "marking the focused window sensitive withdraws sparks immediately"
    );
    session.tap(keys::A);
    field.move_cursor(&mut session, &mut program, (118, 200));
    session.advance_through_wakes(Duration::from_millis(200));
    assert!(
        spark_origins(&session).is_empty(),
        "no sparks while the focused window shows sensitive input"
    );
}

#[test]
fn magnifier_native_focus_geometry_is_opt_in_and_old_observations_cannot_return() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_ui::accessibility::{
        geometry::FocusGeometry,
        service::{Change, Request, ZoomFollow},
    };
    use seeddesk_ui::composition::CursorRectangle;
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::settings()),
    );
    let settings = open_settings(&mut session);
    let terminal = launch_terminal(&mut session);
    let mut program = session.connect_launch(&terminal);
    program.create_window(&mut session, "Focus", (940, 620), None);
    let change = |session: &mut HeadlessSession, value| {
        let call = session.call_desktop_service_json(&settings, &Request::new(Some(value)));
        session.answer(&call);
    };
    change(
        &mut session,
        Change::Zoom {
            on: true,
            percent: 200,
        },
    );
    change(
        &mut session,
        Change::ZoomFollow {
            follow: ZoomFollow::KeyboardFocus,
        },
    );
    let old = program.observe_geometry(&mut session, 0);
    let geometry = FocusGeometry::visible(
        "save",
        CursorRectangle {
            x: 40,
            y: 80,
            width: 100,
            height: 32,
        },
    );
    program.publish_geometry(&mut session, 0, old, 1, geometry.clone());
    let anchor = session.runtime.wayland.desktop_appearance.zoom_anchor;
    assert!(anchor.is_some());
    program.publish_geometry(&mut session, 0, old, 2, FocusGeometry::offscreen("save"));
    assert_eq!(session.runtime.wayland.desktop_appearance.zoom_anchor, None);
    change(
        &mut session,
        Change::ZoomFollow {
            follow: ZoomFollow::Pointer,
        },
    );
    session.roundtrip(&mut program);
    change(
        &mut session,
        Change::ZoomFollow {
            follow: ZoomFollow::KeyboardFocus,
        },
    );
    session.roundtrip(&mut program);
    let current = program.observe_geometry(&mut session, 0);
    assert_ne!(old, current);
    program.publish_geometry(&mut session, 0, old, 99, geometry.clone());
    assert_eq!(
        session.runtime.wayland.desktop_appearance.zoom_anchor, None,
        "an earlier observation stays retired"
    );
    program.publish_geometry(&mut session, 0, current, 3, geometry.clone());
    assert_eq!(
        session.runtime.wayland.desktop_appearance.zoom_anchor,
        anchor
    );
    // Focus loss and regain may coalesce in one loop turn; the old token must
    // still be retired before the same surface becomes eligible again.
    let window = session.window_id("Focus");
    session.runtime.wayland.synchronize_window_focus(None);
    session
        .runtime
        .wayland
        .synchronize_window_focus(Some(window));
    session.runtime.forward_target_geometry_change();
    session.roundtrip(&mut program);
    let regained = program.observe_geometry(&mut session, 0);
    assert_ne!(regained, current);
    program.publish_geometry(&mut session, 0, current, 4, geometry.clone());
    assert_eq!(session.runtime.wayland.desktop_appearance.zoom_anchor, None);
    program.publish_geometry(&mut session, 0, regained, 5, geometry);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.zoom_anchor,
        anchor
    );
}
