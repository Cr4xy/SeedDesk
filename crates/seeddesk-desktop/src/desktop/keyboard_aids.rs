//! The keyboard aids: bounce, slow and sticky keys. Each is the person's
//! choice in Settings' Accessibility page, and the choices stand across
//! sessions.
//!
//! Bounce keys: “Only the key just let go” measures from the keyboard’s last
//! release; letting another key go ends that interval. “Each key on its own”
//! measures from that key’s own last release, whatever keys came between.
//! A press within the chosen moment reaches nothing — not
//! a program, not the shell, not a shortcut — and neither does its release.
//! The keyboard's own clock measures it, as the broker stamps each key, so how
//! long the desktop took to answer does not shorten it.
//!
//! Slow keys: a press counts only once the key has been held for a moment.
//! Until then it reaches nothing; let go sooner, it never happened. Once it
//! counts, it is answered as any key just pressed — a shortcut, a field of the
//! shell's own — and when nothing of the desktop's takes it, the broker hands
//! the focused program the press it kept (`DesktopAction::DeliverHeldKey`).
//!
//! Sticky keys are the broker's to carry out, because the keymap holding a
//! modifier is the broker's; the desktop only declares them
//! (`DesktopState::input_access`), and stops a lone Super from opening the
//! Start menu while they are on, since that tap is what makes Super sticky.
//!
//! Modifier and lock keys are never held back by bounce or slow keys: the
//! seat's keymap state is the broker's, and a modifier the desktop ignored
//! would still be held there.

use super::*;
use seeddesk_ui::accessibility::service::{BounceBehavior, BOUNCE_DELAYS_MS, SLOW_DELAYS_MS};

/// The modifier and lock keys bounce keys leave alone: both Controls, both
/// Shifts, both Alts, both Supers, Caps Lock and Num Lock.
pub(super) const MODIFIER_EVDEV_CODES: [u32; 10] = [29, 42, 54, 56, 58, 69, 97, 100, 125, 126];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BounceKeys {
    pub(super) on: bool,
    /// How long after a key is let go another press of it is a bounce, kept
    /// while bounce keys are off.
    pub(super) delay_ms: u32,
    #[serde(default)]
    pub(super) behavior: BounceBehavior,
}

impl Default for BounceKeys {
    fn default() -> Self {
        Self {
            on: false,
            delay_ms: 500,
            behavior: BounceBehavior::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SlowKeys {
    pub(super) on: bool,
    /// How long a key is held before it counts, kept while slow keys are off.
    pub(super) delay_ms: u32,
}

impl Default for SlowKeys {
    fn default() -> Self {
        Self {
            on: false,
            delay_ms: 300,
        }
    }
}

/// Tracks last release and suppressed-bounce keys (whose matching releases are also dropped). Kept
/// outside `GenerationState` like `key_repeat` so a generation reload clears transient state and
/// lets the next press through.
#[derive(Default)]
struct Bounce {
    released: Option<(u32, u64)>,
    releases: BTreeMap<u32, u64>,
    swallowed: Vec<u32>,
}

/// Tracks keys waiting for slow-keys acceptance and already-counted keys (so their releases follow
/// their presses). Kept outside `GenerationState` so a generation reload drops pending holds
/// without falsely accepting them.
#[derive(Default)]
struct Slow {
    waiting: Vec<WaitingSlowKey>,
    counted: Vec<u32>,
}

#[derive(Clone, Copy)]
struct WaitingSlowKey {
    key: KeyPress,
    /// The broker's number of this press.
    press: Option<u64>,
    since: Instant,
    repeat: Option<KeyRepeatSchedule>,
    context: SlowKeyContext,
}

/// Identity only: no keymap, window title or editable text is copied per hold.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SlowKeyContext {
    epoch: u64,
    group: u32,
    delivery_epoch: u64,
    delivery_request: Option<u64>,
    modifiers: ShortcutModifiers,
    other_modifiers: bool,
    caps_lock: bool,
    num_lock: bool,
    sticky_keys: bool,
    focus: Option<u64>,
    owner: InteractionOwner,
    menu: Option<usize>,
}

impl SlowKeyContext {
    fn of(state: &DesktopState) -> Self {
        Self {
            epoch: state.keyboard.epoch,
            group: state.keyboard.group,
            delivery_epoch: state.keyboard_delivery_state.epoch,
            delivery_request: state.keyboard_delivery_state.active,
            modifiers: held_modifiers(),
            other_modifiers: state.keyboard.other_modifiers,
            caps_lock: state.keyboard.caps_lock,
            num_lock: state.keyboard.num_lock,
            sticky_keys: persistent_state(state).sticky_keys,
            focus: state.focused_window,
            owner: InteractionRoute::of(state).keyboard(),
            menu: open_menu_output(state).map(|(index, _)| index),
        }
    }
}

thread_local! {
    static BOUNCE: RefCell<Bounce> = RefCell::new(Bounce::default());
    static SLOW: RefCell<Slow> = RefCell::new(Slow::default());
}

fn is_modifier(evdev_code: u32) -> bool {
    MODIFIER_EVDEV_CODES.contains(&evdev_code)
}

/// Filters have admitted this stroke. The broker validates its exact local
/// identity and context before using it for a latch or local shell action.
pub(super) fn accepted_local_key(key: KeyPress) -> DesktopAction {
    if key.state == ShortcutKeyState::Pressed
        && !key.remote
        && !key.broker_owned
        && key.press_serial != 0
        && !is_modifier(key.evdev_code)
    {
        DesktopAction::AcceptKey {
            evdev_code: key.evdev_code,
            press_serial: key.press_serial,
        }
    } else {
        DesktopAction::None
    }
}

pub(super) fn input_access(state: &DesktopState) -> seeddesk_core::desktop_protocol::InputAccess {
    let persistent = persistent_state(state);
    seeddesk_core::desktop_protocol::InputAccess {
        local_only: InteractionRoute::of(state).local_only(),
        sticky_keys: persistent.sticky_keys,
        slow_keys: persistent.slow_keys.on,
        mouse_keys: persistent.mouse_keys,
        pointer_assistance: persistent.dwell.on,
    }
}

pub(super) fn choose_slow_keys(state: &mut DesktopState, on: bool, delay_ms: u32) {
    let delay_ms = SLOW_DELAYS_MS
        .into_iter()
        .min_by_key(|delay| delay.abs_diff(delay_ms))
        .expect("there are delays");
    update_persistent_state(state, |persistent| {
        persistent.slow_keys = SlowKeys { on, delay_ms };
    });
    if !on {
        cancel_pending_slow_key();
    }
}

pub(super) fn choose_sticky_keys(state: &mut DesktopState, on: bool) {
    update_persistent_state(state, |persistent| persistent.sticky_keys = on);
}

/// Retire a press that has not yet counted when input enters or leaves a
/// protected prompt, or the lock curtain goes up.
/// Already counted keys keep their release bookkeeping.
pub(super) fn cancel_pending_slow_key() {
    SLOW.with(|slow| slow.borrow_mut().waiting.clear());
}

pub(super) fn slow_key(
    state: &DesktopState,
    key: &KeyPress,
    repeat: Option<KeyRepeatSchedule>,
) -> Option<(DesktopAction, bool)> {
    let choice = persistent_state(state).slow_keys;
    SLOW.with(|slow| {
        let mut slow = slow.borrow_mut();
        if !choice.on {
            *slow = Slow::default();
            return None;
        }
        if key.broker_owned
            || is_modifier(key.evdev_code)
            || (key.state == ShortcutKeyState::Pressed && slow.counted.contains(&key.evdev_code))
        {
            return None;
        }
        match key.state {
            ShortcutKeyState::Pressed => {
                // Only physically held keys are retained. A neighboring
                // brush cannot erase a sustained hold, and duplicate press
                // reports cannot restart its acceptance delay.
                if !slow
                    .waiting
                    .iter()
                    .any(|waiting| waiting.key.evdev_code == key.evdev_code)
                {
                    slow.waiting.push(WaitingSlowKey {
                        key: *key,
                        press: answered_press(),
                        since: keyboard_now(),
                        repeat,
                        context: SlowKeyContext::of(state),
                    });
                }
                Some((DesktopAction::None, true))
            }
            ShortcutKeyState::Released => {
                if let Some(index) = slow
                    .waiting
                    .iter()
                    .position(|waiting| waiting.key.evdev_code == key.evdev_code)
                {
                    // Let go too soon: the key never counted, and neither
                    // does its release.
                    slow.waiting.remove(index);
                    return Some((DesktopAction::None, true));
                }
                if let Some(index) = slow.counted.iter().position(|code| *code == key.evdev_code) {
                    slow.counted.remove(index);
                    return None;
                }
                // The release of a press made before slow keys came on, or
                // one retired while it waited.
                Some((DesktopAction::None, true))
            }
        }
    })
}

pub(super) fn slow_keys_waiting() -> bool {
    SLOW.with(|slow| !slow.borrow().waiting.is_empty())
}

pub(super) fn settle_slow_keys(state: &mut DesktopState) {
    let delay = u64::from(persistent_state(state).slow_keys.delay_ms) * 1_000;
    let context = SlowKeyContext::of(state);
    let since = SLOW.with(|slow| {
        let mut slow = slow.borrow_mut();
        slow.waiting.retain(|waiting| waiting.context == context);
        slow.waiting.first().map(|waiting| waiting.since)
    });
    if let Some(since) = since {
        let held = u64::try_from(keyboard_now().saturating_duration_since(since).as_micros())
            .unwrap_or(u64::MAX);
        request_wake(
            state,
            delay.saturating_sub(held).max(MIN_DESKTOP_WAKE_MICROS),
        );
    }
}

fn counted_slow_key(state: &DesktopState) -> Option<WaitingSlowKey> {
    let choice = persistent_state(state).slow_keys;
    let context = SlowKeyContext::of(state);
    SLOW.with(|slow| {
        let mut slow = slow.borrow_mut();
        slow.waiting.retain(|waiting| waiting.context == context);
        let waiting = *slow.waiting.first()?;
        if !choice.on
            || keyboard_now().saturating_duration_since(waiting.since)
                < Duration::from_millis(u64::from(choice.delay_ms))
        {
            return None;
        }
        slow.waiting.remove(0);
        slow.counted.push(waiting.key.evdev_code);
        Some(waiting)
    })
}

/// Answer the key slow keys just counted, as the request that noticed it
/// was answered: the desktop's own answer to it, and the broker's delivery of
/// its press when nothing of the desktop's took it.
pub(super) fn finish_slow_key(response: DesktopResponse) -> DesktopResponse {
    amend_answer(response, |state, action| {
        let Some(waiting) = counted_slow_key(state) else {
            return action;
        };
        let key = waiting.key;
        // Start the normal repeat delay at acceptance, with no repetitions
        // owed from the time the key was still being filtered.
        let (answered, consumed) =
            with_key_press(waiting.press, || handle_key(state, key, waiting.repeat));
        // The scene was composed before the key counted; what the key did
        // is drawn in this same answer.
        refresh_scene(state);
        desktop_actions([
            action,
            answered,
            if consumed {
                DesktopAction::None
            } else {
                DesktopAction::DeliverHeldKey {
                    evdev_code: key.evdev_code,
                    press_serial: key.press_serial,
                }
            },
        ])
    })
}

pub(super) fn amend_answer(
    response: DesktopResponse,
    amend: impl FnOnce(&mut DesktopState, DesktopAction) -> DesktopAction,
) -> DesktopResponse {
    match response {
        DesktopResponse::Key {
            mut state,
            action,
            consumed,
            samples,
        } => {
            let action = amend(&mut state, action);
            DesktopResponse::Key {
                state,
                action,
                consumed,
                samples,
            }
        }
        DesktopResponse::Updated {
            mut state,
            action,
            samples,
        } => {
            let action = amend(&mut state, action);
            DesktopResponse::Updated {
                state,
                action,
                samples,
            }
        }
        other => other,
    }
}

pub(super) fn choose_bounce_keys(state: &mut DesktopState, on: bool, delay_ms: u32) {
    let delay_ms = BOUNCE_DELAYS_MS
        .into_iter()
        .min_by_key(|delay| delay.abs_diff(delay_ms))
        .expect("there are delays");
    update_persistent_state(state, |persistent| {
        persistent.bounce_keys.on = on;
        persistent.bounce_keys.delay_ms = delay_ms;
    });
}

pub(super) fn choose_bounce_behavior(state: &mut DesktopState, behavior: BounceBehavior) {
    update_persistent_state(state, |persistent| {
        persistent.bounce_keys.behavior = behavior
    });
}

/// Whether this key is a bounce, or the release of one, and reaches nothing.
pub(super) fn bounced(state: &DesktopState, key: &KeyPress) -> bool {
    let choice = persistent_state(state).bounce_keys;
    let now = state.keyboard.timestamp_millis;
    BOUNCE.with(|bounce| {
        let mut bounce = bounce.borrow_mut();
        if !choice.on {
            *bounce = Bounce::default();
            return false;
        }
        // Keep history at the largest offered delay, so lengthening the
        // delay does not discard a release still relevant to the new choice.
        let max_delay = u64::from(*BOUNCE_DELAYS_MS.iter().max().expect("delays offered"));
        bounce
            .releases
            .retain(|_, at| now.saturating_sub(*at) < max_delay);
        if key.broker_owned || is_modifier(key.evdev_code) {
            bounce.released = None;
            return false;
        }
        match key.state {
            ShortcutKeyState::Pressed => {
                let at = match choice.behavior {
                    BounceBehavior::LastReleased => bounce
                        .released
                        .filter(|(code, _)| *code == key.evdev_code)
                        .map(|(_, at)| at),
                    BounceBehavior::EachKey => bounce.releases.get(&key.evdev_code).copied(),
                };
                let bounced = bounce.swallowed.contains(&key.evdev_code)
                    || at.is_some_and(|at| now.saturating_sub(at) < u64::from(choice.delay_ms));
                if bounced && !bounce.swallowed.contains(&key.evdev_code) {
                    bounce.swallowed.push(key.evdev_code);
                }
                bounced
            }
            ShortcutKeyState::Released => {
                if let Some(index) = bounce
                    .swallowed
                    .iter()
                    .position(|code| *code == key.evdev_code)
                {
                    bounce.swallowed.remove(index);
                    return true;
                }
                bounce.released = Some((key.evdev_code, now));
                bounce.releases.insert(key.evdev_code, now);
                false
            }
        }
    })
}
