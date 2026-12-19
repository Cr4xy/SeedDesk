//! Native group application and live-window policy through the real session.
use super::probe::*;
use super::*;
use serde_json::json;

fn start(memory: bool) -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
            .host_keyboard("us,ru", "", "grp:alt_shift_toggle")
            .store(
                serde_json::to_vec(&json!({"schema":2,"displays":[],"generation":{
                    "hidden_bars":[],"pinned":[],"full_window_buttons":false,
                    "keyboard_layout_mode":if memory { "per_window" } else { "global" }
                }}))
                .unwrap(),
            ),
    )
}

fn group_action(session: &mut HeadlessSession, window: u64, epoch: u64, group: u32) {
    session.runtime.handle_desktop_action_with_resources(
        DesktopAction::SetKeyboardGroup {
            window,
            epoch,
            group,
        },
        &mut PreparedPreferenceWrite::untagged(),
        &mut PreparedExecutableResponse::empty(),
    );
    session.settle();
}

#[test]
fn native_group_action_uses_compiled_count_preserves_modifiers_and_rejects_invalid_targets() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(false);
    let mut client = session.connect();
    client.create_window(&mut session, "Group target", (400, 300), None);
    session.raise("Group target");
    session.roundtrip(&mut client);
    let window = session.window_id("Group target");
    let epoch = session.runtime.wayland.desktop_keyboard.epoch;
    let map_epoch = session.runtime.wayland.desktop_keyboard.map_epoch;
    assert_eq!(session.runtime.wayland.desktop_keyboard.group_count, 2);
    let context = smithay::input::keyboard::xkb::Context::new(
        smithay::input::keyboard::xkb::CONTEXT_NO_FLAGS,
    );
    let compiled = smithay::input::keyboard::xkb::Keymap::new_from_string(
        &context,
        client.state.keymaps.last().unwrap().clone(),
        smithay::input::keyboard::xkb::KEYMAP_FORMAT_TEXT_V1,
        smithay::input::keyboard::xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    assert_eq!(
        session.runtime.wayland.desktop_keyboard.group_count,
        compiled.num_layouts()
    );
    let keymaps = client.state.keymaps.len();
    session.tap(58); // Caps Lock: retain its locked mask as well as Shift.
    session.key(keys::LEFT_SHIFT, true);
    session.roundtrip(&mut client);
    let before = client.modifiers().unwrap();
    assert_ne!(before.0, 0);
    assert_ne!(before.2, 0);
    let keys_before = client.keys().len();
    group_action(&mut session, window, epoch, 1);
    session.roundtrip(&mut client);
    let after = client.modifiers().unwrap();
    assert_eq!((after.0, after.1, after.2), (before.0, before.1, before.2));
    assert_eq!(after.3, 1);
    assert_eq!(
        client.state.keymaps.len(),
        keymaps,
        "group changes do not replace maps"
    );
    assert_eq!(
        client.keys().len(),
        keys_before,
        "group selection synthesizes no keys"
    );
    let current_epoch = epoch.checked_add(1).unwrap();
    assert_eq!(
        session.runtime.wayland.desktop_keyboard.epoch,
        current_epoch
    );
    assert_eq!(
        session.runtime.wayland.desktop_keyboard.map_epoch,
        map_epoch
    );
    // Selecting the already effective group does not retire another lease.
    group_action(&mut session, window, current_epoch, 1);
    assert_eq!(
        session.runtime.wayland.desktop_keyboard.epoch,
        current_epoch
    );
    assert_eq!(
        session.runtime.wayland.desktop_keyboard.map_epoch,
        map_epoch
    );
    session.key(keys::LEFT_SHIFT, false);
    session.tap(58);
    for (target, target_epoch, group) in [
        (window, epoch, 0), // The formerly current epoch is now stale.
        (window, current_epoch.checked_add(1).unwrap(), 0),
        (window, current_epoch, 2),
        (u64::MAX, current_epoch, 0),
    ] {
        group_action(&mut session, target, target_epoch, group);
        assert_eq!(session.runtime.wayland.desktop_keyboard.group, 1);
        assert_eq!(
            session.runtime.wayland.desktop_keyboard.epoch,
            current_epoch
        );
        assert_eq!(
            session.runtime.wayland.desktop_keyboard.map_epoch,
            map_epoch
        );
    }
    client.create_window(&mut session, "Other group target", (300, 200), None);
    session.raise("Other group target");
    assert_ne!(session.runtime.wayland.focused_window, Some(window));
    group_action(&mut session, window, current_epoch, 0);
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, 1);
    session.raise("Group target");
    // A local-only shell owner can retain canonical focus beneath its modal
    // art. The ownership declaration, rather than that art's plane, protects it.
    session.runtime.wayland.desktop_appearance.scene_plane = ScenePlane::Modal;
    session.runtime.wayland.input_access.local_only = true;
    group_action(&mut session, window, current_epoch, 0);
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, 1);
    session.runtime.wayland.input_access.local_only = false;
    session.runtime.wayland.desktop_appearance.scene_plane = ScenePlane::Chrome;
    session.chord(&[keys::LEFT_META], keys::L);
    group_action(&mut session, window, current_epoch, 0);
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, 1);
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    client.close_window(&mut session, 0);
    group_action(&mut session, window, current_epoch, 0);
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, 1);
}

#[test]
fn per_window_layout_restores_before_queued_text_and_survives_reload_without_disk_history() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(true);
    let mut client = session.connect();
    let first = client.create_window(&mut session, "First layout", (400, 300), None);
    client.create_window(&mut session, "Second layout", (400, 300), None);
    session.raise("First layout");
    session.chord(&[keys::ALT], keys::LEFT_SHIFT);
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, 1);
    session.raise("Second layout");
    session.roundtrip(&mut client);
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, 0);
    let keys_from = client.state.events.len();
    // Admit the focus gesture and the next letter as one input batch. The
    // release dismisses the switcher; A must be interpreted on group 1 even
    // though it was already queued while the focus answer was on its way.
    session.runtime.wayland.physical_activity.note_headless();
    for (code, pressed) in [
        (keys::ALT, true),
        (keys::TAB, true),
        (keys::TAB, false),
        (keys::ALT, false),
        (keys::A, true),
        (keys::A, false),
    ] {
        let (time, _) = session.input_time();
        session
            .input
            .send(InputMessage::Key {
                device: HEADLESS_KEYBOARD.to_owned(),
                key: Keycode::new(code + 8),
                state: if pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                },
                time,
                press_sequence: 0,
            })
            .unwrap();
    }
    session.settle();
    session.roundtrip(&mut client);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(session.window_id("First layout"))
    );
    let mut group = 0;
    let mut letters = Vec::new();
    for event in &client.state.events[keys_from..] {
        match event {
            ProbeEvent::Modifiers { group: now, .. } => group = *now,
            ProbeEvent::Key {
                key, pressed: true, ..
            } if *key == keys::A => letters.push(group),
            _ => {}
        }
    }
    assert_eq!(
        letters,
        [1],
        "the first letter used the previous window's layout"
    );
    assert!(client.state.surface_events.iter().any(|event| matches!(event,
        ProbeSurfaceEvent::Key { surface: Some(ProbeSurface::Window(window)), key, pressed: true }
            if *window == first && *key == keys::A
    )));
    let epoch = session.runtime.wayland.desktop_keyboard.epoch;
    session.reload_canonical_generation("window-layout-memory", "window-layout-memory");
    assert_eq!(session.runtime.wayland.desktop_keyboard.epoch, epoch);
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, 1);
    session.raise("Second layout");
    assert_eq!(session.runtime.wayland.desktop_keyboard.group, 0);
    let retired = session.window_id("First layout").to_string();
    client.close_window(&mut session, first);
    let generation = session.generation_state();
    assert!(generation["keyboard_layout_memory"]["groups"]
        .get(&retired)
        .is_none());
    let stored = session.stored().unwrap();
    assert_eq!(stored["generation"]["keyboard_layout_mode"], "per_window");
    assert!(stored["generation"].get("keyboard_layout_memory").is_none());
}
