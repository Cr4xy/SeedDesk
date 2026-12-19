//! Typing kept for a launch whose window does not exist yet.
//!
//! A generation declares a [`KeyboardHold`] naming one launch context, and the
//! broker carries it out here. The policy — which launch, when it starts, what
//! withdraws it — is the generation's. What is the broker's is the part only
//! the owner of the seat can do: keep a key out of whatever holds the keyboard
//! now, and hand it over later exactly as it was typed.
//!
//! "Exactly as it was typed" is the modifier state. A key arrives at a client
//! as a bare code, and what it types is decided by the modifiers the client was
//! last told about. The seat's own state has moved on by the time a hold is
//! delivered — Shift pressed for one letter was let go many keys ago — so each
//! kept key carries the state the seat held when it was pressed, and delivery
//! restates that state wherever it changes before ending on the state the seat
//! holds now.
//!
//! Kept keys are user content. They live in this process's memory and nowhere
//! else: nothing here logs a code, counts one into the performance record, or
//! hands one to a generation.
use super::*;
use crate::desktop_protocol::{KeyboardHold, MAX_HELD_KEYS, MAX_KEYBOARD_HOLD_MICROS};
use smithay::backend::input::Keycode;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HeldKey {
    pub(super) keycode: Keycode,
    pub(super) state: KeyState,
    pub(super) time: u32,
    /// The seat's modifiers as this key found them, which is the state a
    /// client works out what the key types from.
    pub(super) before: ModifiersState,
    /// The seat's modifiers once this key had been applied to them, which is
    /// the state a client is told after the key itself.
    pub(super) after: ModifiersState,
}

/// Why kept keys were thrown away rather than delivered. Content-free, so it
/// may be logged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HoldDiscard {
    Withdrawn,
    Replaced,
    TooManyKeys,
    TooOld,
    KeyboardChanged,
    SessionProtected,
}

impl HoldDiscard {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Withdrawn => "withdrawn",
            Self::Replaced => "replaced",
            Self::TooManyKeys => "too_many_keys",
            Self::TooOld => "too_old",
            Self::KeyboardChanged => "keyboard_changed",
            Self::SessionProtected => "session_protected",
        }
    }
}

/// The seat's account of one declared hold, kept free of Wayland types (except key/modifier values)
/// so hold decisions can be tested without a display.
#[derive(Debug, Default)]
pub(super) struct KeyboardHoldQueue {
    /// What the generation last declared, echoed back to it unchanged.
    declared: Option<KeyboardHold>,
    /// The context of a hold that has ended, by delivery or by discard. A
    /// generation that goes on declaring it is not given a second queue.
    spent: Option<u64>,
    first_key: Option<Instant>,
    keys: Vec<HeldKey>,
    pressed: HashSet<Keycode>,
}

impl KeyboardHoldQueue {
    pub(super) fn declared(&self) -> Option<KeyboardHold> {
        self.declared
    }

    pub(super) fn is_holding(&self) -> bool {
        self.holding().is_some()
    }

    fn holding(&self) -> Option<u64> {
        self.declared
            .map(|hold| hold.launch_context)
            .filter(|context| self.spent != Some(*context))
    }

    /// Adopts what the generation now declares. Returns the presses that were
    /// kept and will never be delivered, when that ends a hold with keys in it.
    pub(super) fn declare(
        &mut self,
        declared: Option<KeyboardHold>,
    ) -> Option<(HoldDiscard, Vec<Keycode>)> {
        if declared == self.declared {
            return None;
        }
        let reason = if declared.is_some() {
            HoldDiscard::Replaced
        } else {
            HoldDiscard::Withdrawn
        };
        let was_holding = self.holding().is_some();
        let undelivered = self.clear();
        self.declared = declared;
        // A new declaration is a new hold even when an earlier one for another
        // launch was spent; the same context declared again stays spent.
        if declared.map(|hold| hold.launch_context) != self.spent {
            self.spent = None;
        }
        was_holding.then_some((reason, undelivered))
    }

    pub(super) fn discard(&mut self, reason: HoldDiscard) -> Option<(HoldDiscard, Vec<Keycode>)> {
        let context = self.holding()?;
        self.spent = Some(context);
        Some((reason, self.clear()))
    }

    fn clear(&mut self) -> Vec<Keycode> {
        self.keys.clear();
        self.first_key = None;
        self.pressed.drain().collect()
    }

    /// Returns whether this key is kept (and queues it): a release is kept iff its press was kept,
    /// so pre-hold presses still release on the prior client instead of a window that never saw the
    /// press.
    pub(super) fn keep(&mut self, key: HeldKey, now: Instant) -> Result<bool, HoldDiscard> {
        if self.holding().is_none() {
            return Ok(false);
        }
        if let Some(first) = self.first_key {
            if now.saturating_duration_since(first)
                > Duration::from_micros(MAX_KEYBOARD_HOLD_MICROS)
            {
                return Err(HoldDiscard::TooOld);
            }
        }
        match key.state {
            KeyState::Pressed => {
                if self.keys.len() >= MAX_HELD_KEYS {
                    return Err(HoldDiscard::TooManyKeys);
                }
                self.pressed.insert(key.keycode);
            }
            KeyState::Released => {
                if !self.pressed.remove(&key.keycode) {
                    return Ok(false);
                }
            }
        }
        self.first_key.get_or_insert(now);
        self.keys.push(key);
        Ok(true)
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        self.holding().is_some()
            && self.first_key.is_some_and(|first| {
                now.saturating_duration_since(first)
                    > Duration::from_micros(MAX_KEYBOARD_HOLD_MICROS)
            })
    }

    /// Takes every kept key for the window of `launch_context` that has just
    /// taken the keyboard, ending the hold. `None` when the hold is for another
    /// launch, which leaves it standing.
    pub(super) fn deliver_to(&mut self, launch_context: u64) -> Option<Vec<HeldKey>> {
        if self.holding() != Some(launch_context) {
            return None;
        }
        self.spent = Some(launch_context);
        self.first_key = None;
        // Presses still down were delivered as presses, so their releases are
        // the new window's to hear and are forwarded to it as they arrive.
        self.pressed.clear();
        Some(std::mem::take(&mut self.keys))
    }
}

impl WaylandState {
    pub(super) fn declare_keyboard_hold(&mut self, declared: Option<KeyboardHold>) {
        if declared != self.keyboard_hold.declared() {
            // Retry delivery before discarding in case the client bound its keyboard object after
            // the window appeared.
            self.deliver_keyboard_hold(self.focused_window);
        }
        let ended = self.keyboard_hold.declare(declared);
        self.finish_discarded_hold(ended);
    }

    pub(super) fn discard_keyboard_hold(&mut self, reason: HoldDiscard) {
        let ended = self.keyboard_hold.discard(reason);
        self.finish_discarded_hold(ended);
    }

    /// Records discarded kept presses beside desktop-consumed keys so no client receives a stray
    /// release for an undelivered press, while still reporting the release to the desktop.
    fn finish_discarded_hold(&mut self, ended: Option<(HoldDiscard, Vec<Keycode>)>) {
        let Some((reason, undelivered)) = ended else {
            return;
        };
        for keycode in undelivered {
            self.intercepted_keys.entry(keycode).or_insert(false);
        }
        info!(event = "keyboard_hold_discarded", reason = reason.name());
    }

    pub(super) fn keep_key_for_launch(
        &mut self,
        keycode: Keycode,
        state: KeyState,
        time: u32,
        before: ModifiersState,
        after: ModifiersState,
    ) -> bool {
        let kept = self.keyboard_hold.keep(
            HeldKey {
                keycode,
                state,
                time,
                before,
                after,
            },
            crate::clock::behaviour(),
        );
        match kept {
            Ok(kept) => kept,
            Err(reason) => {
                self.discard_keyboard_hold(reason);
                // The key that found the hold over is a key nobody can see
                // going anywhere either, so it goes nowhere.
                if state == KeyState::Pressed {
                    self.intercepted_keys.entry(keycode).or_insert(false);
                }
                true
            }
        }
    }

    /// Delivers a standing hold to the launch's first showable window with keyboard focus: a newly
    /// focused window may not have drawn or created its wl_keyboard yet, so waiting until showable
    /// prevents dropping keys.
    pub(super) fn deliver_keyboard_hold(&mut self, focused_window: Option<u64>) {
        // Asked on every applied desktop state, nearly all of which find no
        // hold standing.
        if !self.keyboard_hold.is_holding() {
            return;
        }
        if self.keyboard_hold.expired(crate::clock::behaviour()) {
            self.discard_keyboard_hold(HoldDiscard::TooOld);
            return;
        }
        let Some((launch_context, surface)) = focused_window.and_then(|focused| {
            self.windows
                .iter()
                .find(|window| {
                    window.id == focused
                        && window.presented()
                        && window.arrival == WindowArrival::Launched
                        && !self.window_client_is_controlled(window.id)
                })
                .and_then(|window| {
                    window
                        .shell
                        .keyboard_focus_target()
                        .map(|target| (window.launch_context, target.surface().clone()))
                })
        }) else {
            return;
        };
        if self.client_keyboards(&surface).is_empty() {
            return;
        }
        let Some(keys) = self.keyboard_hold.deliver_to(launch_context) else {
            return;
        };
        // Focus enter announced current modifiers, so bracket each replayed key with its
        // before/after modifiers whenever they differ from told (e.g., so a letter typed under an
        // already-released Shift stays uppercase).
        let mut told = self.keyboard.modifier_state().serialized;
        for key in &keys {
            if key.before.serialized != told {
                self.deliver_keyboard_modifiers(&surface, key.before, SERIAL_COUNTER.next_serial());
                told = key.before.serialized;
            }
            let serial = SERIAL_COUNTER.next_serial();
            self.deliver_keyboard_key(&surface, key.keycode, key.state, serial, key.time);
            // A kept key is the person's as surely as one delivered at once,
            // and the menu key among them may open the window's menu.
            note_seat_press(
                &self.seat,
                key_press_source(key.state),
                serial,
                Some(&surface),
            );
            if key.after.serialized != told {
                self.deliver_keyboard_modifiers(&surface, key.after, SERIAL_COUNTER.next_serial());
                told = key.after.serialized;
            }
        }
        let now = self.keyboard.modifier_state();
        if now.serialized != told {
            self.deliver_keyboard_modifiers(&surface, now, SERIAL_COUNTER.next_serial());
        }
        info!(event = "keyboard_hold_delivered");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: u32, state: KeyState) -> HeldKey {
        HeldKey {
            keycode: Keycode::new(code),
            state,
            time: 0,
            before: ModifiersState::default(),
            after: ModifiersState::default(),
        }
    }

    fn hold(launch_context: u64) -> Option<KeyboardHold> {
        Some(KeyboardHold { launch_context })
    }

    #[test]
    fn nothing_is_kept_until_a_hold_is_declared() {
        let mut queue = KeyboardHoldQueue::default();
        assert_eq!(
            queue.keep(key(38, KeyState::Pressed), crate::clock::behaviour()),
            Ok(false)
        );
        assert_eq!(queue.deliver_to(7), None);
    }

    #[test]
    fn kept_keys_are_delivered_in_order_to_the_held_launch_and_to_no_other() {
        let mut queue = KeyboardHoldQueue::default();
        assert_eq!(queue.declare(hold(7)), None);
        let now = crate::clock::behaviour();
        for event in [
            key(46, KeyState::Pressed),
            key(46, KeyState::Released),
            key(39, KeyState::Pressed),
        ] {
            assert_eq!(queue.keep(event, now), Ok(true));
        }
        assert_eq!(
            queue.deliver_to(8),
            None,
            "another launch's window is owed nothing"
        );
        let delivered = queue.deliver_to(7).expect("the held launch's window");
        assert_eq!(
            delivered
                .iter()
                .map(|key| (key.keycode.raw(), key.state))
                .collect::<Vec<_>>(),
            vec![
                (46, KeyState::Pressed),
                (46, KeyState::Released),
                (39, KeyState::Pressed)
            ]
        );
        // The key still down was delivered as a press, so its release is the
        // new window's to hear and is forwarded rather than kept.
        assert_eq!(queue.keep(key(39, KeyState::Released), now), Ok(false));
    }

    #[test]
    fn a_release_is_kept_only_when_its_press_was() {
        let mut queue = KeyboardHoldQueue::default();
        queue.declare(hold(7));
        // Return went down on the launcher before the hold began, and the
        // window that saw it go down is the one owed its release.
        assert_eq!(
            queue.keep(key(36, KeyState::Released), crate::clock::behaviour()),
            Ok(false)
        );
    }

    #[test]
    fn a_delivered_hold_is_spent_even_while_it_is_still_declared() {
        let mut queue = KeyboardHoldQueue::default();
        queue.declare(hold(7));
        let now = crate::clock::behaviour();
        assert_eq!(queue.keep(key(38, KeyState::Pressed), now), Ok(true));
        assert!(queue.deliver_to(7).is_some());
        // The generation withdraws one answer later. Until then a key typed
        // into the window must reach it, not a second queue.
        assert_eq!(queue.keep(key(40, KeyState::Pressed), now), Ok(false));
        assert_eq!(queue.declare(hold(7)), None);
        assert_eq!(queue.keep(key(40, KeyState::Pressed), now), Ok(false));
        queue.declare(hold(9));
        assert_eq!(queue.keep(key(40, KeyState::Pressed), now), Ok(true));
    }

    #[test]
    fn withdrawing_a_hold_names_the_presses_nobody_will_ever_hear() {
        let mut queue = KeyboardHoldQueue::default();
        queue.declare(hold(7));
        let now = crate::clock::behaviour();
        queue.keep(key(38, KeyState::Pressed), now).unwrap();
        queue.keep(key(38, KeyState::Released), now).unwrap();
        queue.keep(key(40, KeyState::Pressed), now).unwrap();
        let (reason, undelivered) = queue.declare(None).expect("a hold with keys in it ended");
        assert_eq!(reason, HoldDiscard::Withdrawn);
        assert_eq!(undelivered, vec![Keycode::new(40)]);
        assert_eq!(queue.deliver_to(7), None);
    }

    #[test]
    fn too_many_keys_and_too_much_time_each_end_the_hold() {
        let mut queue = KeyboardHoldQueue::default();
        queue.declare(hold(7));
        let now = crate::clock::behaviour();
        for index in 0..MAX_HELD_KEYS {
            let code = 10 + u32::try_from(index % 40).unwrap();
            let state = if index % 2 == 0 {
                KeyState::Pressed
            } else {
                KeyState::Released
            };
            let code = if state == KeyState::Released {
                code - 1
            } else {
                code
            };
            assert_eq!(queue.keep(key(code, state), now), Ok(true), "key {index}");
        }
        assert_eq!(
            queue.keep(key(200, KeyState::Pressed), now),
            Err(HoldDiscard::TooManyKeys)
        );
        assert!(queue.discard(HoldDiscard::TooManyKeys).is_some());
        assert_eq!(
            queue.deliver_to(7),
            None,
            "a discarded hold delivers nothing"
        );

        let mut queue = KeyboardHoldQueue::default();
        queue.declare(hold(8));
        queue.keep(key(38, KeyState::Pressed), now).unwrap();
        let later = now + Duration::from_micros(MAX_KEYBOARD_HOLD_MICROS + 1);
        assert!(queue.expired(later));
        assert_eq!(
            queue.keep(key(39, KeyState::Pressed), later),
            Err(HoldDiscard::TooOld)
        );
    }

    #[test]
    fn a_hold_with_no_key_in_it_never_grows_old() {
        let mut queue = KeyboardHoldQueue::default();
        queue.declare(hold(7));
        let much_later =
            crate::clock::behaviour() + Duration::from_micros(MAX_KEYBOARD_HOLD_MICROS * 4);
        assert!(!queue.expired(much_later));
        assert_eq!(queue.keep(key(38, KeyState::Pressed), much_later), Ok(true));
    }
}
