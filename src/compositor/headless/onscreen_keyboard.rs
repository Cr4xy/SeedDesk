//! Committed semantic controls, registered device contacts and real generation
//! replies. Geometry and source tokens come only from product code. Credentials
//! use the harness's scripted exchange, not a PAM stack or scanout fixture.
use super::input_probe::InputAdmission;
use super::launches::{HeadlessLaunch, StandIn};
use super::probe::*;
use super::*;
use crate::desktop_protocol::{KeyInputTarget, ShortcutKeyState, VirtualKeyOrigin};
use crate::model::Point;
use crate::widget_inspection::{
    WidgetAuthentication, WidgetAuthenticationPhase, WidgetAuthenticationResult,
};

const TOUCH: &str = "keyboard-touch";

fn start(passphrase: &str) -> HeadlessSession {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .host_keyboard("us", "", "")
            .passphrase(passphrase)
            .application(StandIn::seedterm())
            .capture_logs(),
    );
    session.plug(TOUCH, &VirtualDevice::touch("Keyboard touchscreen"));
    session.enable_software_rendering();
    session
}

fn controls(session: &mut HeadlessSession, ids: &[String]) -> Vec<Point> {
    let inventory = session.inventory();
    let shell = inventory
        .inventory
        .sources
        .iter()
        .find(|source| source.window.is_none())
        .expect("the actual shell inventory source");
    assert_eq!(
        shell.status,
        crate::widget_inspection::UiInventorySourceStatus::Complete
    );
    assert!(shell.nodes_complete);
    assert_eq!(shell.nodes_total, Some(shell.nodes.len()));
    ids.iter()
        .map(|id| {
            let (_, node) =
                inventory.one(id, |node| node.control_id.as_deref() == Some(id.as_str()));
            assert!(
                node.interaction.enabled && node.interaction.supports_press,
                "the committed control {id} must accept a contact"
            );
            centre(node)
        })
        .collect()
}

fn keys_at(session: &mut HeadlessSession, codes: &[u32]) -> Vec<Point> {
    controls(
        session,
        &codes
            .iter()
            .map(|code| format!("onscreen-keyboard.key.{code}"))
            .collect::<Vec<_>>(),
    )
}

/// One real device frame, through the ordinary input queue. Positions come
/// from published controls. No region, key action or delivery token is injected.
fn frame(session: &mut HeadlessSession, position: Point, pressed: bool) -> Vec<InputMessage> {
    frame_in_slot(session, 0, position, pressed)
}

fn frame_in_slot(
    session: &mut HeadlessSession,
    slot: u32,
    position: Point,
    pressed: bool,
) -> Vec<InputMessage> {
    let device = session.virtual_seat().connections[TOUCH];
    let (time, source_time) = session.input_time();
    let input = if pressed {
        InputMessage::TouchDown {
            slot: Some(slot).into(),
            position,
            time,
            press_sequence: session.runtime.wayland.physical_activity.number_press(),
        }
    } else {
        InputMessage::TouchUp {
            slot: Some(slot).into(),
            time,
        }
    };
    [input, InputMessage::TouchFrame]
        .into_iter()
        .map(|input| InputMessage::TouchSource {
            device,
            time: source_time,
            input: Box::new(input),
        })
        .collect()
}

fn closed_frames(session: &mut HeadlessSession, points: &[Point]) -> Vec<InputMessage> {
    points
        .iter()
        .flat_map(|position| {
            let mut messages = frame(session, *position, true);
            messages.extend(frame(session, *position, false));
            messages
        })
        .collect()
}

fn tap_at(session: &mut HeadlessSession, position: Point) {
    let messages = closed_frames(session, &[position]);
    session.inject_frame(messages);
}

fn show(session: &mut HeadlessSession, label: &str) {
    let access = controls(
        session,
        &["output:Virtual-1:onscreen-keyboard.access".into()],
    )[0];
    tap_at(session, access);
    let points = keys_at(session, &[58, 30]);
    let panel = session.runtime.input_routing.shell.target_at(points[0]);
    assert!(
        matches!(
            panel,
            Some(crate::desktop_protocol::ShellInputTarget::Region { .. })
        ),
        "the visible keyboard must publish its real broker region in the same response"
    );
    assert_eq!(
        session.runtime.input_routing.shell.target_at(points[1]),
        panel
    );
    let submitted = session.submit_render("Virtual-1");
    let frame = session.complete_render(submitted);
    assert_eq!(
        frame.identity.scene_revision,
        session.runtime.wayland.desktop_scene_revision
    );
    if let Some(directory) = std::env::var_os(seeddesk_test_seal::FRAME_DIRECTORY) {
        seeddesk_atomic_file::write(
            PathBuf::from(directory).join(format!("onscreen-keyboard-{label}.png")),
            crate::png::encode_rgba(frame.identity.width, frame.identity.height, &frame.pixels)
                .unwrap(),
        )
        .unwrap();
    }
}

fn callbacks(session: &mut HeadlessSession) -> Vec<InputAdmission> {
    std::mem::take(session.runtime.headless_input_events.as_mut().unwrap())
}

fn ended(session: &HeadlessSession, events: &[InputAdmission]) {
    let mut sources = BTreeMap::new();
    let mut ended = BTreeSet::new();
    for event in events {
        match *event {
            InputAdmission::VirtualKey {
                source,
                origin,
                target,
                ..
            } => {
                assert_eq!(origin, VirtualKeyOrigin::Local);
                sources.insert(source, (origin, target));
            }
            InputAdmission::VirtualSourceEnded {
                source,
                origin,
                target,
            } => {
                assert_eq!(origin, VirtualKeyOrigin::Local);
                assert!(ended.insert(source), "a source ends once");
                assert_eq!(sources.get(&source), Some(&(origin, target)));
            }
            _ => {}
        }
    }
    assert!(
        !sources.is_empty(),
        "real contacts must mint real keyboard sources"
    );
    assert_eq!(sources.keys().copied().collect::<BTreeSet<_>>(), ended);
    for (source, (origin, target)) in sources {
        assert!(!session
            .runtime
            .virtual_key_source_current(source, origin, target));
    }
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

/// Freeze the real worker while both closed contacts are drained. It cannot
/// refresh captions/render or answer Caps before the next physical contact.
fn closed_caps_letter_burst(session: &mut HeadlessSession) {
    let points = keys_at(session, &[58, 30]);
    let scene = session.runtime.wayland.desktop_scene_revision;
    session.runtime.headless_input_events = Some(Vec::new());
    let stopped = session.stop_generation();
    let messages = closed_frames(session, &points);
    session.runtime.wayland.physical_activity.note_headless();
    for message in messages {
        session.input.send(message).unwrap();
    }
    session.turn(Some(Duration::ZERO));
    assert_eq!(session.runtime.wayland.desktop_scene_revision, scene);
    assert!(!session.runtime.wayland.keyboard.modifier_state().caps_lock);
    assert!(session
        .runtime
        .headless_input_events
        .as_ref()
        .unwrap()
        .is_empty());
    drop(stopped);
    session.settle();
    let events = callbacks(session);
    let keys = events
        .iter()
        .filter_map(|event| match event {
            InputAdmission::VirtualKey {
                code,
                state,
                target,
                ..
            } => {
                assert_eq!(target.target, KeyInputTarget::Generation);
                Some((*code, *state))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            (58, ShortcutKeyState::Pressed),
            (58, ShortcutKeyState::Released),
            (30, ShortcutKeyState::Pressed),
            (30, ShortcutKeyState::Released),
        ]
    );
    ended(session, &events);
    assert!(session.runtime.wayland.keyboard.modifier_state().caps_lock);
}

fn search(session: &mut HeadlessSession) -> String {
    let inventory = session.inventory();
    let (_, field) = inventory.one("the real Start search", |node| {
        node.role == "text_field" && node.label == "Search programs"
    });
    assert_eq!(field.interaction.focused, Some(true));
    match &field.value {
        Some(WidgetValue::Text {
            text,
            complete: true,
            ..
        }) => text.clone(),
        _ => panic!("the actual local field must publish its complete text"),
    }
}

fn authentication(session: &mut HeadlessSession) -> WidgetAuthentication {
    session
        .ui_inventory()
        .sources
        .into_iter()
        .find(|source| source.window.is_none())
        .and_then(|source| source.authentication)
        .expect("the real lock observer")
}

#[test]
fn closed_gui_caps_touch_types_once_in_local_search_and_lock_retires_its_old_contact() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(HEADLESS_PASSPHRASE);
    let mut client = session.connect();
    client.create_window(&mut session, "Behind local input", (640, 400), None);
    session.tap(keys::LEFT_META);
    assert_eq!(search(&mut session), "");
    show(&mut session, "local-search");
    client.forget_events(&mut session);
    closed_caps_letter_burst(&mut session);
    assert_eq!(
        search(&mut session),
        "A",
        "the broker's queued Caps affects the next real contact once"
    );
    assert!(session.runtime.wayland.input_method.local.is_some());
    let b = keys_at(&mut session, &[48])[0];
    session.runtime.headless_input_events = Some(Vec::new());
    let down = frame(&mut session, b, true);
    session.inject_frame(down);
    assert_eq!(search(&mut session), "AB");
    session.chord(&[keys::LEFT_META], keys::L);
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert!(session.runtime.wayland.input_method.local.is_none());
    assert!(session.runtime.authentication.password().active.is_none());
    assert_eq!(
        authentication(&mut session).phase,
        WidgetAuthenticationPhase::Idle
    );
    let up = frame(&mut session, b, false);
    session.inject_frame(up);
    assert!(
        session.runtime.authentication.password().active.is_none(),
        "the old local field's Up cannot begin a secret answer"
    );
    session.roundtrip(&mut client);
    assert!(client.keys().is_empty());
    assert!(!client
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::TouchDown { .. })));
    let events = callbacks(&mut session);
    ended(&session, &events);
}

#[test]
fn actual_gui_touch_unlocks_one_masked_scripted_attempt_without_echo_or_client_delivery() {
    seeddesk_test_seal::seal_test!();
    const SECRET: &str = "Abacus8";
    let mut session = start(SECRET);
    let mut client = session.connect();
    client.create_window(&mut session, "Behind the secret", (640, 400), None);
    session.chord(&[keys::LEFT_META], keys::L);
    session.advance(Duration::from_millis(500));
    show(&mut session, "masked-lock");
    client.forget_events(&mut session);
    closed_caps_letter_burst(&mut session);
    session.wait_for(
        "the real masked prompt after its first keyboard contact",
        |session| authentication(session).phase == WidgetAuthenticationPhase::Prompt,
    );
    let asked = authentication(&mut session);
    assert!(asked.input_ready && asked.prompt.unwrap().masked);
    let active = session
        .runtime
        .authentication
        .password()
        .active
        .as_ref()
        .unwrap();
    assert_eq!(Some(active.attempt), asked.attempt);
    assert!(!active.cancelled);
    // Caps is still locked. These real positions select lower-case bacus8
    // after releasing it, without waiting for or reconstructing any caption.
    let tail = keys_at(&mut session, &[58, 48, 30, 46, 22, 31, 9]);
    session.runtime.headless_input_events = Some(Vec::new());
    let messages = closed_frames(&mut session, &tail);
    session.inject_frame(messages);
    assert_eq!(authentication(&mut session), asked);
    assert!(session.runtime.wayland.input_method.local.is_none());
    session.roundtrip(&mut client);
    assert!(client.keys().is_empty());
    assert!(!client.state.events.iter().any(|event| matches!(
        event,
        ProbeEvent::KeyboardEnter { .. } | ProbeEvent::TouchDown { .. }
    )));
    let events = callbacks(&mut session);
    ended(&session, &events);
    assert!(!session.runtime.wayland.keyboard.modifier_state().caps_lock);
    let generation = session.generation_state();
    let inventory = session.ui_inventory();
    let public = format!(
        "{}{}{:?}{}{}",
        generation,
        session.runtime.wayland.desktop_persistent_state,
        inventory,
        session.captured_logs(),
        session.stored().unwrap_or_default()
    );
    assert!(
        !public.contains(SECRET),
        "the protected answer must stay out of public state, inventory, logs and storage"
    );
    let enter = keys_at(&mut session, &[28])[0];
    tap_at(&mut session, enter);
    session.wait_for(
        "the scripted check to accept the actual GUI answer",
        |session| !session.runtime.wayland.desktop_appearance.lock_screen,
    );
    let completed = authentication(&mut session).completion.unwrap();
    assert_eq!(Some(completed.attempt), asked.attempt);
    assert_eq!(completed.prompt, asked.prompt.map(|prompt| prompt.serial));
    assert_eq!(completed.result, WidgetAuthenticationResult::Accepted);
    assert!(session.runtime.authentication.password().active.is_none());
    session.roundtrip(&mut client);
    assert!(
        client.keys().is_empty(),
        "unlock cannot replay the submitted GUI key into the restored client"
    );
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn actual_gui_window_keys_balance_native_coholds_and_use_the_existing_desktop_shortcut() {
    seeddesk_test_seal::seal_test!();
    window_shortcut(true);
}

#[test]
fn actual_gui_closed_latch_shortcut_balances_its_sources_at_the_launch_lease_boundary() {
    seeddesk_test_seal::seal_test!();
    window_shortcut(false);
}

// A session owns the process-wide manual clock until this sealed case ends.
fn window_shortcut(held: bool) {
    let mut session = start(HEADLESS_PASSPHRASE);
    let mut client = session.connect();
    client.create_window(
        &mut session,
        "Native keyboard destination",
        (640, 400),
        None,
    );
    session.click_window_titled("Native keyboard destination");
    let focus = session.runtime.wayland.keyboard.current_focus();
    let target = session
        .runtime
        .wayland
        .desktop_input_routing
        .keyboard_target
        .unwrap();
    assert!(matches!(target.target, KeyInputTarget::Window { .. }));
    show(&mut session, "native-window");
    assert_eq!(session.runtime.wayland.keyboard.current_focus(), focus);
    assert_eq!(
        session
            .runtime
            .wayland
            .desktop_input_routing
            .keyboard_target,
        Some(target)
    );
    let letter = keys_at(&mut session, &[30])[0];
    client.forget_events(&mut session);
    session.runtime.headless_input_events = Some(Vec::new());
    let intents = session.runtime.wayland.recent_user_intents.len();
    let down = frame(&mut session, letter, true);
    session.inject_frame(down);
    session.advance(Duration::from_secs(2));
    session.roundtrip(&mut client);
    assert_eq!(
        client.keys(),
        [(30, true)],
        "native repeat belongs to the client toolkit"
    );
    assert_eq!(session.runtime.wayland.recent_user_intents.len(), intents);
    assert!(!client.state.events.iter().any(|event| matches!(
        event,
        ProbeEvent::TouchDown { .. } | ProbeEvent::Button { pressed: true, .. }
    )));
    session.key(30, true);
    let up = frame(&mut session, letter, false);
    session.inject_frame(up);
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), [(30, true)]);
    assert!(session
        .runtime
        .wayland
        .keyboard
        .pressed_keys()
        .contains(&Keycode::new(38)));
    session.key(30, false);
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), [(30, true), (30, false)]);
    let events = callbacks(&mut session);
    ended(&session, &events);
    assert_eq!(session.runtime.wayland.keyboard.current_focus(), focus);
    let chord = keys_at(&mut session, &[125, 16]);
    client.forget_events(&mut session);
    let before = session.launches().len();
    if held {
        let messages = frame_in_slot(&mut session, 0, chord[0], true);
        session.inject_frame(messages);
    } else {
        tap_at(&mut session, chord[0]);
    }
    let primary_slot = u32::from(held);
    let messages = frame_in_slot(&mut session, primary_slot, chord[1], true);
    session.inject_frame(messages);
    session.roundtrip(&mut client);
    assert!(
        matches!(&session.launches()[before..], [HeadlessLaunch::Started(launch)] if launch.application_id == "seedterm"),
        "GUI Super+Q must use the same existing terminal shortcut policy"
    );
    assert!(
        !client.keys().iter().any(|(code, _)| *code == 16),
        "the consumed shortcut must not type Q into its old client"
    );
    let native_super = client
        .keys()
        .into_iter()
        .filter(|(code, _)| *code == 125)
        .collect::<Vec<_>>();
    let pair = [(125, true), (125, false)];
    assert_eq!(native_super, pair.repeat(if held { 1 } else { 2 }));
    assert_eq!(
        session.runtime.wayland.recent_user_intents.len(),
        intents,
        "synthetic keys cannot mint physical launch evidence"
    );
    let launch = session.launches()[before].started().unwrap();
    let current = session.runtime.wayland.desktop_snapshot();
    assert_eq!(current.focused_window, None);
    assert_eq!(session.runtime.wayland.keyboard.current_focus(), None);
    assert_eq!(
        current.keyboard_hold.unwrap().launch_context,
        launch.launch_context
    );
    let next = current.input_routing.keyboard_target.unwrap();
    assert_eq!(next.target, KeyInputTarget::Generation);
    assert_ne!(
        next, target,
        "the intentional launch retires the client lease"
    );
    let events = callbacks(&mut session);
    let mut selectors = Vec::new();
    let mut primary = Vec::new();
    for event in &events {
        if let InputAdmission::VirtualKey {
            source,
            target: delivered,
            code,
            state,
            ..
        } = event
        {
            assert_eq!(*delivered, target);
            if *code == 125 {
                selectors.push((*source, *state));
            } else {
                assert_eq!(*code, 16);
                primary.push((*source, *state));
            }
        }
    }
    use ShortcutKeyState::{Pressed, Released};
    let states = selectors
        .iter()
        .map(|(_, state)| *state)
        .collect::<Vec<_>>();
    if held {
        assert_eq!(states, [Pressed]);
        assert_ne!(selectors[0].0, primary[0].0);
    } else {
        // The original tap ends; the fresh latch stays held while the
        // primary takes ownership. The launch then cancels the old lease,
        // so cancellation ends sources without normal Release callbacks.
        assert_eq!(states, [Pressed, Released, Pressed, Pressed]);
        assert_eq!(selectors[0].0, selectors[1].0);
        assert_eq!(selectors[3].0, primary[0].0);
        assert_eq!(
            selectors
                .iter()
                .map(|(source, _)| *source)
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
    }
    assert_eq!(
        primary.iter().map(|(_, state)| *state).collect::<Vec<_>>(),
        [Pressed]
    );
    ended(&session, &events);
    let native_before_up = client.keys();
    let messages = frame_in_slot(&mut session, primary_slot, chord[1], false);
    session.inject_frame(messages);
    if held {
        let messages = frame_in_slot(&mut session, 0, chord[0], false);
        session.inject_frame(messages);
    }
    session.roundtrip(&mut client);
    assert_eq!(client.keys(), native_before_up);
    assert!(
        callbacks(&mut session).is_empty(),
        "old contacts cannot target the opening terminal"
    );
    assert_eq!(session.launches().len(), before + 1);
    assert!(session.runtime.wayland.keyboard.pressed_keys().is_empty());
}

#[test]
fn a_modal_keyboard_panel_takes_pointer_focus_from_a_window_beneath_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(HEADLESS_PASSPHRASE);
    let mut probe_a = session.connect_as(ProbeIdentity::new("under-keyboard", 1));
    let win_a = probe_a.create_window(&mut session, "Under keyboard", (1100, 700), None);
    let id_a = session.window_id("Under keyboard");
    probe_a.maximize(&mut session, win_a);
    probe_a.draw(&mut session, win_a);

    let mut probe_b = session.connect_as(ProbeIdentity::new("capture-requester", 2));
    let win_b = probe_b.create_window(&mut session, "Capture requester", (240, 160), None);
    let id_b = session.window_id("Capture requester");
    session.raise("Capture requester");
    session.click_window(id_b);
    assert_eq!(session.runtime.wayland.focused_window, Some(id_b));
    let (_inhibitor, _capture_events) = super::keyboard_capture::request(&probe_b, win_b);
    session.roundtrip(&mut probe_b);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Modal,
        "a focused keyboard-capture request puts the scene on Modal while the shell holds the keyboard"
    );

    show(&mut session, "modal-under-window");
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Modal
    );

    let rect_a = session.client_rectangle(id_a);
    let frame_b = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id_b)
        .expect("capture requester record")
        .rectangle;
    let keys = keys_at(&mut session, &[30, 31]);
    for key in &keys {
        assert!(
            rect_a.contains(*key),
            "the large window A must reach under the keyboard panel key {key:?} (A={rect_a:?})"
        );
        assert!(
            !frame_b.contains(*key),
            "the smaller window B must not cover the keyboard panel key {key:?} (B={frame_b:?})"
        );
    }

    let outside_a = [
        point(f64::from(rect_a.x + 20), f64::from(rect_a.y + 260)),
        point(f64::from(rect_a.right() - 20), f64::from(rect_a.y + 260)),
        point(f64::from(rect_a.x + 20), f64::from(rect_a.y + 40)),
    ]
    .into_iter()
    .find(|candidate| {
        rect_a.contains(*candidate)
            && !frame_b.contains(*candidate)
            && session
                .runtime
                .input_routing
                .shell
                .target_at(*candidate)
                .is_none()
    })
    .expect("a point on A outside both B and the keyboard panel");
    session.move_pointer(outside_a);
    session.roundtrip(&mut probe_a);
    assert!(
        probe_a.state.events.iter().any(
            |event| matches!(event, ProbeEvent::PointerEnter { window, .. } if *window == win_a)
        ),
        "window A must receive pointer enter outside the panel"
    );

    let baseline = probe_a.state.events.len();
    session.move_pointer(keys[0]);
    session.move_pointer(keys[1]);
    session.roundtrip(&mut probe_a);
    let on_panel = &probe_a.state.events[baseline..];
    assert!(
        on_panel
            .iter()
            .any(|event| matches!(event, ProbeEvent::PointerLeave { window } if *window == win_a)),
        "moving onto the Modal keyboard panel must send pointer leave to A: {on_panel:?}"
    );
    assert!(
        on_panel
            .iter()
            .all(|event| !matches!(event, ProbeEvent::PointerAt { .. } | ProbeEvent::PointerEnter { .. })),
        "window A must receive no pointer motion or enter while the pointer is on the Modal keyboard panel: {on_panel:?}"
    );

    let after_panel = probe_a.state.events.len();
    session.move_pointer(outside_a);
    session.roundtrip(&mut probe_a);
    let back_on_a = &probe_a.state.events[after_panel..];
    assert!(
        back_on_a.iter().any(
            |event| matches!(event, ProbeEvent::PointerEnter { window, .. } if *window == win_a)
        ),
        "moving back onto A outside the panel must give A pointer enter again: {back_on_a:?}"
    );
}

#[test]
fn a_modal_keyboard_panel_takes_pointer_focus_from_a_kept_above_windows_popup() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(HEADLESS_PASSPHRASE);
    let mut probe_a = session.connect_as(ProbeIdentity::new("focused-target", 1));
    let win_a = probe_a.create_window(&mut session, "Focused target", (1100, 700), None);
    let id_a = session.window_id("Focused target");
    probe_a.maximize(&mut session, win_a);
    probe_a.draw(&mut session, win_a);

    let mut probe_b = session.connect_as(ProbeIdentity::new("kept-above-peer", 2));
    let win_b = probe_b.create_window(&mut session, "Kept above peer", (240, 160), None);
    let id_b = session.window_id("Kept above peer");
    session.raise("Kept above peer");
    assert!(session.in_front(id_b));

    // Set B kept above other windows via its window menu so B stays the
    // frontmost window while A holds keyboard focus.
    let frame_b = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id_b)
        .expect("kept-above peer record")
        .rectangle;
    let client_b = session.client_rectangle(id_b);
    assert!(
        client_b.y > frame_b.y,
        "peer window must expose a server-drawn title bar"
    );
    let title_bar_b = point(
        f64::from(frame_b.x + frame_b.width / 2),
        f64::from(frame_b.y + (client_b.y - frame_b.y) / 2),
    );
    session.secondary_click(title_bar_b);
    let ui = session.inventory();
    let (menu, _) = ui.one("the peer window's menu", |node| {
        node.role == "menu" && node.label == "Window menu"
    });
    let keep_above = centre(
        ui.one("Keep above other windows", |node| {
            node.role == "menu_item"
                && node.label == "Keep above other windows"
                && ui.descends_from(node, menu)
        })
        .1,
    );
    session.click(keep_above);
    assert!(
        session
            .inventory()
            .all(|node| node.role == "menu")
            .is_empty(),
        "picking Keep above other windows must close the window menu"
    );

    // Focus A at a point outside kept-above B and have A ask for keyboard
    // capture, putting the scene on Modal with the shell holding the keyboard
    // while B stays frontmost.
    let rect_a = session.client_rectangle(id_a);
    let click_a = [
        point(f64::from(rect_a.right() - 40), f64::from(rect_a.y + 260)),
        point(f64::from(rect_a.x + 40), f64::from(rect_a.y + 260)),
    ]
    .into_iter()
    .find(|candidate| rect_a.contains(*candidate) && !frame_b.contains(*candidate))
    .expect("a point on A outside kept-above B");
    session.click(click_a);
    let (_inhibitor, _capture_events) = super::keyboard_capture::request(&probe_a, win_a);
    session.roundtrip(&mut probe_a);
    assert_eq!(session.runtime.wayland.focused_window, Some(id_a));
    assert!(
        session.in_front(id_b),
        "kept-above window B must remain the frontmost window while A is focused"
    );
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Modal
    );

    show(&mut session, "modal-kept-above-popup");
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Modal
    );

    let keys = keys_at(&mut session, &[30, 31]);
    let panel_top = session
        .runtime
        .input_routing
        .shell
        .regions
        .iter()
        .find(|region| region.rectangle.contains(keys[0]))
        .expect("visible keyboard panel region")
        .rectangle
        .y;
    let rect_b = session.client_rectangle(id_b);
    let popup_x = (keys[0].x as i32).min(keys[1].x as i32) - 40;
    let popup_y = panel_top - 40;
    let popup_height = (keys[0].y as i32 - popup_y + 40).max(160);
    let popup = probe_b.create_popup(
        &mut session,
        win_b,
        Rect {
            x: popup_x - rect_b.x,
            y: popup_y - rect_b.y,
            width: 1,
            height: 1,
        },
        (240, popup_height),
    );
    assert!(!probe_b.state.popups[popup].dismissed);
    let (px, py, pw, ph) = probe_b.state.popups[popup].placed.expect("popup placement");
    let popup_rect = Rect {
        x: rect_b.x + px,
        y: rect_b.y + py,
        width: pw,
        height: ph,
    };
    for key in &keys {
        assert!(
            popup_rect.contains(*key),
            "B's grabless popup {popup_rect:?} must lie under keyboard key {key:?}"
        );
    }

    let above_panel = point(f64::from(popup_rect.x + 20), f64::from(panel_top - 15));
    assert!(popup_rect.contains(above_panel));
    assert!(session
        .runtime
        .input_routing
        .shell
        .target_at(above_panel)
        .is_none());
    session.move_pointer(above_panel);
    session.roundtrip(&mut probe_b);
    assert!(
        probe_b
            .state
            .surface_events
            .contains(&ProbeSurfaceEvent::PointerEnter(ProbeSurface::Popup(popup))),
        "B's grabless popup must receive enter outside the keyboard panel"
    );

    let baseline = probe_b.state.surface_events.len();
    session.move_pointer(keys[0]);
    session.move_pointer(keys[1]);
    session.roundtrip(&mut probe_b);
    let on_panel = &probe_b.state.surface_events[baseline..];
    assert!(
        on_panel.contains(&ProbeSurfaceEvent::PointerLeave(ProbeSurface::Popup(popup))),
        "moving onto the Modal keyboard panel must leave B's grabless popup: {on_panel:?}"
    );
    assert!(
        on_panel.iter().all(|event| !matches!(
            event,
            ProbeSurfaceEvent::PointerEnter(ProbeSurface::Popup(p))
                | ProbeSurfaceEvent::PointerAt {
                    surface: ProbeSurface::Popup(p),
                    ..
                } if *p == popup
        )),
        "B's grabless popup must receive no enter or motion while the pointer is on the Modal keyboard panel: {on_panel:?}"
    );
}
