//! Local controller tests use model-minted closed contacts, without a GUI.
use super::*;
use seeddesk_core::desktop_protocol::{InputRoutingEvent, KeyInputTarget};
use seeddesk_ui::composition::{Preedit, Transaction, Update};

fn state() -> DesktopState {
    reset_onscreen_keyboard();
    reset_direct_input();
    reset_menu_session();
    set_desktop_rename(None);
    clear_lock_conversation();
    set_held_key(None);
    let mut state = super::super::tests::click_focus_state();
    state.keyboard.policy = Some(desktop_policy().keyboard);
    state.input_routing.keyboard_target = Some(KeyInputLease {
        target: KeyInputTarget::Generation,
        epoch: 1,
        keyboard_epoch: 1,
    });
    settle_shell_text_input(&state);
    update_generation_state(&mut state, |g| {
        g.menu_output = Some(0);
        g.onscreen_keyboard_visible = true;
    });
    KEYBOARD.with(|runtime| runtime.borrow_mut().model = super::tests::ready());
    settle_onscreen_keyboard(&mut state);
    assert!(shell_text_input_target(&state).is_some());
    state
}

fn rename_state() -> (tempfile::TempDir, DesktopState) {
    let mut state = state();
    state.windows.clear();
    state.focused_window = None;
    update_generation_state(&mut state, |g| g.menu_output = None);
    let home = tempfile::tempdir().unwrap();
    let desktop = home.path().join(DESKTOP_DIRECTORY_NAME);
    fs::create_dir(&desktop).unwrap();
    seeddesk_atomic_file::write(desktop.join("notes.txt"), b"contents").unwrap();
    adopt_session_home(home.path().to_str().unwrap()).unwrap();
    DESKTOP.with(|cell| {
        let mut directory = cell.borrow_mut();
        let directory = directory.as_mut().unwrap();
        let listing = read_desktop_snapshot(&directory.path, &mut None, true);
        directory.accept(DesktopReadResult {
            epoch: directory.epoch,
            listing,
        });
    });
    begin_desktop_rename(&state, Some(b"notes.txt"));
    settle_onscreen_keyboard(&mut state);
    assert!(shell_text_input_target(&state).is_some());
    (home, state)
}

fn mint(state: &mut DesktopState, code: u32) -> Vec<InputRoutingAction> {
    settle_onscreen_keyboard(state);
    KEYBOARD.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let contact = super::adapter_tests::contact(7, None);
        let region = ShellInputTarget::Region {
            id: 0x4f534b,
            epoch: runtime.model.surface_epoch,
        };
        let mut actions = runtime.model.press(contact, region, code);
        assert!(!actions.is_empty(), "the real model must mint a contact");
        actions.extend(runtime.model.release(contact, region, false));
        actions
    })
}

fn translated(
    input: VirtualKeyInput,
    keysym: u32,
    text: Option<char>,
    modifiers: ShortcutModifiers,
) -> KeyPress {
    KeyPress {
        press_serial: 0,
        physical_modifiers: None,
        remote: matches!(input.origin, VirtualKeyOrigin::Remote { .. }),
        evdev_code: input.code,
        state: input.state,
        modifiers,
        other_modifiers: modifiers.alt,
        keysym,
        text: (input.state == ShortcutKeyState::Pressed)
            .then_some(text)
            .flatten(),
        broker_owned: false,
    }
}

fn deliver(
    state: &mut DesktopState,
    actions: &[InputRoutingAction],
    keysym: u32,
    text: Option<char>,
    modifiers: ShortcutModifiers,
) {
    let first = actions
        .iter()
        .find_map(|action| match action {
            InputRoutingAction::VirtualKey { input } => Some(*input),
            _ => None,
        })
        .unwrap();
    for action in actions {
        let event = match *action {
            InputRoutingAction::VirtualKey { input } => InputRoutingEvent::VirtualKey {
                source: input.source,
                origin: input.origin,
                target: input.target,
                key: translated(input, keysym, text, modifiers),
            },
            InputRoutingAction::ReleaseVirtualKeys { source } => {
                InputRoutingEvent::VirtualSourceEnded {
                    source,
                    origin: first.origin,
                    target: first.target,
                }
            }
            _ => panic!("unexpected model action {action:?}"),
        };
        receive_input_routing(state, event);
    }
}

fn deliver_a(state: &mut DesktopState, actions: &[InputRoutingAction]) {
    deliver(state, actions, 0x61, Some('a'), Default::default());
}

fn tap(state: &mut DesktopState, code: u32, keysym: u32, text: Option<char>) {
    let actions = mint(state, code);
    deliver(state, &actions, keysym, text, ShortcutModifiers::default());
}

fn tap_compose_e(state: &mut DesktopState) {
    tap(state, 30, 0xfe51, None);
    tap(state, 30, 0x65, Some('e'));
}

fn physical_key(evdev_code: u32, keysym: u32, text: Option<char>) -> KeyPress {
    KeyPress {
        press_serial: 0,
        physical_modifiers: None,
        remote: false,
        evdev_code,
        state: ShortcutKeyState::Pressed,
        modifiers: Default::default(),
        other_modifiers: false,
        keysym,
        text,
        broker_owned: false,
    }
}

fn compose_table(state: &DesktopState, text: &str) {
    let scope = ShellComposeScope {
        lease: state.input_routing.keyboard_target,
        field: shell_text_input_target(state).unwrap(),
        group: state.keyboard.group,
        origin: VirtualKeyOrigin::Local,
    };
    let table = format!("<dead_acute> <e> : \"{text}\"\n");
    SHELL_COMPOSE.with(|held| {
        *held.borrow_mut() = Some((scope, super::compose_tests::compose(table.as_bytes())))
    });
}

fn external_engine(state: &mut DesktopState) {
    update_persistent_state(state, |p| {
        p.input_method = Some(InputMethodChoice {
            engine: InputMethodEngine::Fcitx5,
            active: true,
        })
    });
    state.keyboard.input_method.connected = true;
    state.keyboard.input_method.grabbed = true;
}

#[test]
fn start_and_rename_closed_contacts_type_and_publish_actual_field_contexts() {
    let mut start = state();
    let before = shell_text_input_target(&start).unwrap();
    tap(&mut start, 30, 0x61, Some('a'));
    assert_eq!(menu_session().query(), "a");
    let context = shell_text_input_context().unwrap();
    assert_eq!(context.context.target.identity, before.identity);
    assert!(context.context.target.revision > before.revision);
    assert_eq!(context.context.surrounding.unwrap().text, "a");
    let (_home, mut rename) = rename_state();
    tap(&mut rename, 30, 0x61, Some('a'));
    assert_eq!(desktop_rename().unwrap().editor.text(), "a.txt");
    assert_eq!(
        shell_text_input_context()
            .unwrap()
            .context
            .surrounding
            .unwrap()
            .text,
        "a.txt"
    );
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.deliveries.is_empty()));
}

#[test]
fn compose_across_closed_contacts_commits_whole_utf8_and_nosymbol_never_leaks() {
    let mut state = state();
    update_menu_query(|editor| {
        editor.insert_str("replace");
        editor.select_all();
    });
    settle_onscreen_keyboard(&mut state);
    compose_table(&state, "e\\314\\201");
    tap(&mut state, 30, 0xfe51, None);
    tap(&mut state, 30, 0, Some('x'));
    assert_eq!(menu_session().query(), "replace");
    assert!(menu_session().editor.selected_text().is_some());
    tap(&mut state, 30, 0x65, Some('e'));
    assert_eq!(menu_session().query(), "e\u{301}");
    assert_eq!(menu_session().editor.caret(), "e\u{301}".len());
    let (_home, mut rename) = rename_state();
    compose_table(&rename, "e\\314\\201");
    tap_compose_e(&mut rename);
    assert_eq!(desktop_rename().unwrap().editor.text(), "e\u{301}.txt");
}

#[test]
fn whole_string_refusal_preserves_selection_and_existing_field_bytes() {
    let mut state = state();
    update_menu_query(|editor| {
        editor.insert_str("keep");
        editor.select_all();
    });
    settle_onscreen_keyboard(&mut state);
    let before = menu_session().editor;
    let target = shell_text_input_target(&state).unwrap();
    assert!(insert_shell_text(&mut state, target, "bad\nvalue").is_none());
    assert_eq!(menu_session().editor, before);
    compose_table(&state, &"x".repeat(MAX_MENU_QUERY + 1));
    tap_compose_e(&mut state);
    assert_eq!(menu_session().editor, before);
    let (_home, mut rename) = rename_state();
    let before = desktop_rename().unwrap().editor;
    compose_table(&rename, "bad/name");
    tap_compose_e(&mut rename);
    assert_eq!(desktop_rename().unwrap().editor, before);
}

#[test]
fn queued_own_typeahead_follows_only_its_synchronous_local_commits() {
    let mut state = state();
    let a = mint(&mut state, 30);
    let b = mint(&mut state, 48);
    let c = mint(&mut state, 46);
    for (actions, character) in [(&a, 'a'), (&b, 'b'), (&c, 'c')] {
        deliver(
            &mut state,
            actions,
            u32::from(character),
            Some(character),
            Default::default(),
        );
    }
    assert_eq!(menu_session().query(), "abc");
    // The same closed contact is one-use, even after local fence advancement.
    deliver_a(&mut state, &a);
    assert_eq!(menu_session().query(), "abc");
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.deliveries.is_empty()));
}

#[test]
fn caret_field_hide_layout_reload_and_device_changes_reject_queued_callbacks() {
    for fence in [
        "caret", "field", "hide", "layout", "reload", "device", "lease", "protect",
    ] {
        let mut state = state();
        update_menu_query(|editor| editor.insert_str("keep"));
        settle_onscreen_keyboard(&mut state);
        let actions = mint(&mut state, 30);
        match fence {
            "caret" => move_menu_caret(|editor| editor.move_to_start(false)),
            "field" => {
                update_generation_state(&mut state, |g| g.menu_output = None);
                settle_onscreen_keyboard(&mut state);
                update_generation_state(&mut state, |g| g.menu_output = Some(0));
            }
            "hide" => {
                keyboard_action(&mut state, KeyboardAction::Hide);
                keyboard_action(&mut state, KeyboardAction::Show);
            }
            "layout" => state.keyboard.group += 1,
            "reload" => reset_onscreen_keyboard(),
            "device" => {
                receive_input_routing(&mut state, InputRoutingEvent::DeviceRemoved { device: 7 });
            }
            "lease" => state.input_routing.keyboard_target.as_mut().unwrap().epoch += 1,
            "protect" => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            _ => unreachable!(),
        }
        let before = menu_session().editor;
        deliver_a(&mut state, &actions);
        assert_eq!(menu_session().editor, before, "{fence}");
        assert_eq!(lock_secret_length(), 0, "{fence}");
    }
    clear_lock_conversation();
}

#[test]
fn manual_nonprinting_edits_bypass_engine_while_physical_input_keeps_its_grab() {
    let mut state = state();
    external_engine(&mut state);
    tap(&mut state, 30, 0x61, Some('a'));
    tap(&mut state, 48, 0x62, Some('b'));
    tap(&mut state, LEFT_EVDEV_CODE, 0xff51, None);
    tap(&mut state, DELETE_EVDEV_CODE, 0xffff, None);
    assert_eq!(menu_session().query(), "a");
    tap(&mut state, BACKSPACE_EVDEV_CODE, 0xff08, None);
    assert_eq!(menu_session().query(), "");
    let key = physical_key(30, 0x61, Some('a'));
    assert!(shell_engine_takes_key(&state, &key));
    assert!(!handle_key(&mut state, key, None).1);
    assert_eq!(menu_session().query(), "");
    assert!(held_key().is_none());
}

#[test]
fn local_compose_and_typeahead_reject_foreign_engine_edits_and_causal_proofs() {
    let mut state = state();
    let actions = mint(&mut state, 30);
    let target = shell_text_input_target(&state).unwrap();
    apply_shell_transaction(
        &state,
        Transaction {
            target,
            serial: 1,
            update: Update {
                commit: Some("foreign".into()),
                ..Default::default()
            },
        },
        77,
    );
    deliver_a(&mut state, &actions);
    assert_eq!(menu_session().query(), "foreign");
    // A new manual prefix ends external preedit and its reinjection chain.
    let target = shell_text_input_target(&state).unwrap();
    apply_shell_transaction(
        &state,
        Transaction {
            target,
            serial: 2,
            update: Update {
                preedit: Some(Preedit {
                    text: "pending".into(),
                    cursor_begin: 7,
                    cursor_end: 7,
                }),
                ..Default::default()
            },
        },
        78,
    );
    tap(&mut state, 30, 0xfe51, None);
    assert!(shell_preedit().is_none());
    assert_ne!(shell_text_input_target(&state), Some(target));
    let key = physical_key(30, 0x78, Some('x'));
    shell_reinjected_key(&mut state, target, key, Some(78));
    assert_eq!(menu_session().query(), "foreign");
}

#[test]
fn historical_iso_snapshot_types_locally_without_changing_current_modifiers() {
    let mut state = state();
    let actions = mint(&mut state, 30);
    state.input_routing.modifiers.shift = true;
    let current = state.input_routing;
    deliver(
        &mut state,
        &actions,
        0x40,
        Some('@'),
        ShortcutModifiers {
            alt: true,
            ..Default::default()
        },
    );
    assert_eq!(menu_session().query(), "@");
    assert_eq!(state.input_routing, current);
    assert_eq!(held_modifiers(), current.modifiers);
    assert!(!state.keyboard.other_modifiers);
}

#[test]
fn lock_secret_never_acquires_a_nonsensitive_field_or_wire_context() {
    let mut state = state();
    update_generation_state(&mut state, |g| g.lock = Some(Lock::default()));
    settle_onscreen_keyboard(&mut state);
    assert!(shell_text_input_target(&state).is_none());
    assert!(shell_text_input_context().is_none());
    tap(&mut state, 30, 0x61, Some('a'));
    assert_eq!(lock_secret_length(), 1);
    assert!(menu_session().query().is_empty());
    assert!(shell_text_input_context().is_none());
    assert!(SHELL_COMPOSE.with(|held| held.borrow().is_none()));
    assert_eq!(take_lock_secret().unwrap().as_str(), "a");
    clear_lock_conversation();
}

#[test]
fn compose_prefix_ends_on_hide_selection_or_field_replacement() {
    for fence in ["hide", "selection", "field"] {
        let mut state = state();
        update_menu_query(|editor| editor.insert_str("keep"));
        settle_onscreen_keyboard(&mut state);
        compose_table(&state, "e\\314\\201");
        tap(&mut state, 30, 0xfe51, None);
        match fence {
            "hide" => {
                keyboard_action(&mut state, KeyboardAction::Hide);
                keyboard_action(&mut state, KeyboardAction::Show);
            }
            "selection" => move_menu_caret(|editor| editor.select_all()),
            "field" => {
                update_generation_state(&mut state, |g| g.menu_output = None);
                settle_onscreen_keyboard(&mut state);
                update_generation_state(&mut state, |g| g.menu_output = Some(0));
            }
            _ => unreachable!(),
        }
        tap(&mut state, 30, 0x65, Some('e'));
        assert_eq!(
            menu_session().query(),
            if fence == "selection" { "e" } else { "keepe" },
            "{fence}"
        );
    }
}

#[test]
fn rename_identity_replacement_rejects_old_keys_and_manual_edits_keep_engine_separate() {
    let (_home, mut state) = rename_state();
    let old = shell_text_input_target(&state).unwrap();
    let queued = mint(&mut state, 30);
    begin_desktop_rename(&state, Some(b"notes.txt"));
    deliver_a(&mut state, &queued);
    assert_ne!(
        shell_text_input_target(&state).unwrap().identity,
        old.identity
    );
    assert_eq!(desktop_rename().unwrap().editor.text(), "notes.txt");
    external_engine(&mut state);
    tap(&mut state, 30, 0x61, Some('a'));
    tap(&mut state, BACKSPACE_EVDEV_CODE, 0xff08, None);
    assert_eq!(desktop_rename().unwrap().editor.text(), ".txt");
    assert!(held_key().is_none());
}
