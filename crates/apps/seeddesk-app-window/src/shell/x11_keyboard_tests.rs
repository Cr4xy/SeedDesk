//! Fixed keymap and compose table; no server, locale files or environment writes.
use super::*;

fn keyboard() -> Keyboard {
    let context = keyboard::Context::new(keyboard::CONTEXT_NO_FLAGS);
    let keymap = keyboard::Keymap::new_from_string(&context, r#"
        xkb_keymap {
            xkb_keycodes { minimum = 8; maximum = 255; <Q> = 24; <E> = 26; <DEAD> = 48; <SHIFT> = 50; <CTRL> = 37; <CAPS> = 66; };
            xkb_types {
                type "ONE_LEVEL" { modifiers = None; map[None] = Level1; };
                type "ALPHABETIC" { modifiers = Shift+Lock; map[Shift] = Level2; map[Lock] = Level2; map[Shift+Lock] = Level1; };
            };
            xkb_compatibility { };
            xkb_symbols {
                key <Q> { type = "ALPHABETIC", symbols[Group1] = [q,Q], symbols[Group2] = [a,A] };
                key <E> { type = "ALPHABETIC", [e,E] };
                key <DEAD> { [dead_acute] };
                key <SHIFT> { [Shift_L] }; modifier_map Shift { <SHIFT> };
                key <CTRL> { [Control_L] }; modifier_map Control { <CTRL> };
                key <CAPS> { [Caps_Lock] }; modifier_map Lock { <CAPS> };
            };
        };
    "#.to_owned(), keyboard::KEYMAP_FORMAT_TEXT_V1, keyboard::KEYMAP_COMPILE_NO_FLAGS).unwrap();
    let state = keyboard::State::new(&keymap);
    let table = compose::Table::new_from_buffer(
        &context,
        "<dead_acute> <e> : \"é\" eacute\n".as_bytes(),
        "C",
        compose::FORMAT_TEXT_V1,
        compose::COMPILE_NO_FLAGS,
    )
    .unwrap();
    let compose = Some(compose::State::new(&table, compose::STATE_NO_FLAGS));
    Keyboard {
        keymap,
        state,
        compose,
        _library: None,
        pressed: [false; 256],
    }
}

#[test]
fn server_masks_choose_caps_shift_and_the_actual_second_layout_without_toggling_locks() {
    let mut keyboard = keyboard();
    assert_eq!(keyboard.key(24, 1, 0, true).0.utf8.as_deref(), Some("q"));
    assert_eq!(keyboard.key(24, 2, 1, true).0.utf8.as_deref(), Some("Q"));
    assert_eq!(keyboard.key(24, 3, 2, true).0.utf8.as_deref(), Some("Q"));
    assert!(keyboard.modifiers().0.caps_lock);
    assert_eq!(keyboard.key(24, 4, 3, true).0.utf8.as_deref(), Some("q"));
    assert_eq!(
        keyboard.key(24, 5, 1 << 13, true).0.utf8.as_deref(),
        Some("a")
    );
    assert_eq!(keyboard.modifiers().1, 1);
    assert_eq!(
        keyboard.key(24, 6, (1 << 13) | 1, true).0.utf8.as_deref(),
        Some("A")
    );
}

#[test]
fn dead_keys_compose_and_focus_loss_cancels_composition_and_repeat() {
    let mut keyboard = keyboard();
    assert!(keyboard.key(48, 1, 0, true).0.utf8.is_none());
    let (key, repeated) = keyboard.key(26, 2, 0, true);
    assert_eq!(key.utf8.as_deref(), Some("é"));
    assert_eq!(key.raw_code, 18);
    assert!(!repeated);
    assert!(keyboard.key(26, 3, 0, true).1);
    assert!(!keyboard.key(26, 4, 0, false).1);
    keyboard.key(48, 5, 0, true);
    keyboard.focus_lost();
    let (key, repeated) = keyboard.key(26, 6, 0, true);
    assert_eq!(key.utf8.as_deref(), Some("e"));
    assert!(!repeated);
}

#[test]
fn x11_composed_and_layout_text_reaches_the_real_fields_and_focus_blocks_input() {
    use super::super::Window;
    use crate::test_harness::{open_app, SingleField, TestApp, TestHost, MONO_8};
    let mut seat = keyboard();
    let mut window = open_app(
        "x11-field-probe",
        Window::new("Probe", 200, 40),
        TestApp::new(
            SingleField::new(crate::geom::Rect::new(0, 0, 200, 20), 12.0, &MONO_8).active(true),
        )
        .on_fields(|f, _| TestHost::Single(f)),
    );
    window.focus(true);
    for (code, mask) in [(48, 0), (26, 0), (24, 1 << 13), (24, 1)] {
        let (event, repeated) = seat.key(code, 10, mask, true);
        let (mods, layout) = seat.modifiers();
        window.seat_key(&event, mods, layout, true, repeated);
    }
    assert_eq!(window.app().field.text(), "éaQ");
    window.focus(false);
    let (event, repeated) = seat.key(26, 11, 0, true);
    let (mods, layout) = seat.modifiers();
    window.seat_key(&event, mods, layout, true, repeated);
    assert_eq!(window.app().field.text(), "éaQ");
}
