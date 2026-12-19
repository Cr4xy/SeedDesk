//! Mouse keys accessibility: keypad moves/accelerates pointer (8/4/6/2, 7/9/1/3), selects button
//! (/=L, *=M, -=R), clicks (5/+), holds/releases (0/.); overrides Num Lock, passes Enter and
//! Ctrl/Alt/Super combos to apps, and drives motion via desktop wake-ups.

use super::*;
use seeddesk_core::desktop_protocol::{KEYPAD_EVDEV_CODES, MAX_KEYPAD_POINTER_STEP};

const KEYPAD_TICK_MICROS: u64 = 20_000;
/// How fast the pointer moves, in logical pixels a second, as a key goes
/// down and once it has been held for [`KEYPAD_ACCELERATION`].
const KEYPAD_START_SPEED: f64 = 60.0;
const KEYPAD_TOP_SPEED: f64 = 900.0;
const KEYPAD_ACCELERATION: Duration = Duration::from_millis(1_500);
const KEYPAD_ENTER: u32 = 96;
const LEFT_BUTTON: u32 = 272;
const RIGHT_BUTTON: u32 = 273;
const MIDDLE_BUTTON: u32 = 274;

/// Held keypad motion state, kept outside generation `DesktopState` so replacing a generation
/// mid-hold stops motion instead of sticking.
struct Keypad {
    held: Vec<u32>,
    since: Option<Instant>,
    moved: Option<Instant>,
    button: u32,
}

impl Default for Keypad {
    fn default() -> Self {
        Self {
            held: Vec::new(),
            since: None,
            moved: None,
            button: LEFT_BUTTON,
        }
    }
}

thread_local! {
    static KEYPAD: RefCell<Keypad> = RefCell::new(Keypad::default());
    /// The press of the key being answered, when it is not the one the
    /// request carries.
    static KEY_PRESS: Cell<Option<Option<u64>>> = const { Cell::new(None) };
}

/// Overrides the press ID for slow-keys delayed presses whose broker ID predates this request.
pub(super) fn with_key_press<T>(press: Option<u64>, answer: impl FnOnce() -> T) -> T {
    let outer = KEY_PRESS.with(|current| current.replace(Some(press)));
    let answered = answer();
    KEY_PRESS.with(|current| current.set(outer));
    answered
}

fn keypad_direction(evdev_code: u32) -> Option<(f64, f64)> {
    Some(match evdev_code {
        71 => (-1.0, -1.0),
        72 => (0.0, -1.0),
        73 => (1.0, -1.0),
        75 => (-1.0, 0.0),
        77 => (1.0, 0.0),
        79 => (-1.0, 1.0),
        80 => (0.0, 1.0),
        81 => (1.0, 1.0),
        _ => return None,
    })
}

pub(super) fn choose_mouse_keys(state: &mut DesktopState, on: bool) -> DesktopAction {
    update_persistent_state(state, |persistent| persistent.mouse_keys = on);
    if !on {
        KEYPAD.with(|keypad| *keypad.borrow_mut() = Keypad::default());
        return release_keypad_buttons();
    }
    DesktopAction::None
}

fn press(button: u32) -> DesktopAction {
    DesktopAction::PointerButtonByKeys {
        button,
        pressed: true,
        key_press: KEY_PRESS.with(Cell::get).unwrap_or_else(answered_press),
    }
}

fn release(button: u32) -> DesktopAction {
    DesktopAction::PointerButtonByKeys {
        button,
        pressed: false,
        key_press: None,
    }
}

fn release_keypad_buttons() -> DesktopAction {
    desktop_actions([
        release(LEFT_BUTTON),
        release(MIDDLE_BUTTON),
        release(RIGHT_BUTTON),
    ])
}

/// End a direction the generation claimed, whatever modifiers are now held.
fn release_direction(keypad: &mut Keypad, code: u32) -> bool {
    let Some(index) = keypad.held.iter().position(|held| *held == code) else {
        return false;
    };
    keypad.held.remove(index);
    if keypad.held.is_empty() {
        keypad.since = None;
        keypad.moved = None;
    }
    true
}

pub(super) fn mouse_key(state: &DesktopState, key: &KeyPress) -> Option<(DesktopAction, bool)> {
    if !persistent_state(state).mouse_keys {
        KEYPAD.with(|keypad| *keypad.borrow_mut() = Keypad::default());
        return None;
    }
    if key.broker_owned
        || key.evdev_code == KEYPAD_ENTER
        || !KEYPAD_EVDEV_CODES.contains(&key.evdev_code)
    {
        return None;
    }
    if key.state == ShortcutKeyState::Released
        && KEYPAD.with(|keypad| release_direction(&mut keypad.borrow_mut(), key.evdev_code))
    {
        return Some((DesktopAction::None, true));
    }
    if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.logo {
        return None;
    }
    KEYPAD.with(|keypad| {
        let mut keypad = keypad.borrow_mut();
        if key.state == ShortcutKeyState::Released {
            return Some((DesktopAction::None, true));
        }
        let chosen = keypad.button;
        let action = match key.evdev_code {
            code if keypad_direction(code).is_some() => {
                if !keypad.held.contains(&code) {
                    keypad.held.push(code);
                }
                let now = keyboard_now();
                keypad.since.get_or_insert(now);
                keypad.moved = Some(now);
                // One pixel at once, so a tap moves the pointer by one.
                let (dx, dy) = keypad_direction(code).expect("a direction key");
                DesktopAction::MovePointerByKeys { dx, dy }
            }
            76 => desktop_actions([press(chosen), release(chosen)]),
            78 => desktop_actions([
                press(chosen),
                release(chosen),
                press(chosen),
                release(chosen),
            ]),
            82 => press(chosen),
            83 => release_keypad_buttons(),
            98 => {
                keypad.button = LEFT_BUTTON;
                DesktopAction::None
            }
            55 => {
                keypad.button = MIDDLE_BUTTON;
                DesktopAction::None
            }
            74 => {
                keypad.button = RIGHT_BUTTON;
                DesktopAction::None
            }
            _ => DesktopAction::None,
        };
        Some((action, true))
    })
}

/// Ask to be woken for the next step of a held direction key.
pub(super) fn mouse_keys_active() -> bool {
    KEYPAD.with(|keypad| !keypad.borrow().held.is_empty())
}

pub(super) fn settle_mouse_keys(state: &mut DesktopState) {
    if KEYPAD.with(|keypad| !keypad.borrow().held.is_empty()) {
        request_wake(state, KEYPAD_TICK_MICROS);
    }
}

fn keypad_step() -> DesktopAction {
    KEYPAD.with(|keypad| {
        let mut keypad = keypad.borrow_mut();
        let (Some(since), Some(moved)) = (keypad.since, keypad.moved) else {
            return DesktopAction::None;
        };
        let now = keyboard_now();
        let elapsed = now.saturating_duration_since(moved).as_secs_f64();
        if elapsed <= 0.0 {
            return DesktopAction::None;
        }
        let gathered = (now.saturating_duration_since(since).as_secs_f64()
            / KEYPAD_ACCELERATION.as_secs_f64())
        .min(1.0);
        let speed = KEYPAD_START_SPEED + (KEYPAD_TOP_SPEED - KEYPAD_START_SPEED) * gathered;
        let (x, y) = keypad
            .held
            .iter()
            .filter_map(|code| keypad_direction(*code))
            .fold((0.0, 0.0), |(x, y), (dx, dy)| (x + dx, y + dy));
        let length = (x * x + y * y).sqrt();
        keypad.moved = Some(now);
        if length == 0.0 {
            return DesktopAction::None;
        }
        let distance = (speed * elapsed).min(MAX_KEYPAD_POINTER_STEP);
        DesktopAction::MovePointerByKeys {
            dx: x / length * distance,
            dy: y / length * distance,
        }
    })
}

/// Add the step held direction keys owe the pointer to the answer of
/// whatever request noticed it, a wake-up above all.
pub(super) fn finish_mouse_keys(response: DesktopResponse) -> DesktopResponse {
    amend_answer(response, |state, action| {
        if !persistent_state(state).mouse_keys {
            return action;
        }
        desktop_actions([action, keypad_step()])
    })
}
