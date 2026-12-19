//! A held key acting again, without a timer.
//!
//! A Wayland compositor sends one event for a key press and announces the
//! delay and rate at which the client should repeat it. Smithay Client
//! Toolkit can put that work in a calloop timer, but that timer owns a clone
//! of the keyboard data which owns the timer's registration token in turn.
//! If a compositor withdraws the keyboard capability — SeedDesk replaces the
//! keyboard on reload — the timer can become the last owner and try to
//! unregister itself while calloop is already removing it, from inside a
//! Wayland event.
//!
//! The shell therefore keeps repetition as ordinary state and uses the main
//! loop's timeout to wake when the next repeat is due. No keyboard object owns
//! an event source, so losing the keyboard is just a synchronous cancel.
//!
//! Repeats are taken at the instant the turn's dispatch began: a scheduling
//! pause after the input poll must not invent repeat debt while a release is
//! still queued for the next turn.

use std::time::{Duration, Instant};

use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keymap, RepeatInfo};
use xkbcommon::xkb;

/// A compositor cannot make one held key monopolise a window's loop.
const MAXIMUM_RATE: u32 = 100;
/// Ancient repeat debt is interactive input, not an event log.
const MAXIMUM_REPEATS_PER_TURN: u32 = 8;

#[derive(Clone, Copy)]
struct Schedule {
    delay: Duration,
    interval: Duration,
}

struct HeldKey {
    event: KeyEvent,
    pressed: Instant,
    delivered: u32,
}

#[derive(Default)]
pub(super) struct KeyRepeat {
    keymap: Option<xkb::Keymap>,
    schedule: Option<Schedule>,
    held: Option<HeldKey>,
    /// The compositor repeats held keys itself (the keyboard's tenth
    /// edition), so the window must not repeat them a second time.
    by_compositor: bool,
}

impl KeyRepeat {
    pub(super) fn keymap_changed(&mut self, keymap: &Keymap<'_>) {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        self.keymap = xkb::Keymap::new_from_string(
            &context,
            keymap.as_string(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
        // A held key's symbol and text belonged to the old keymap.
        self.cancel();
    }

    pub(super) fn info_changed(&mut self, info: RepeatInfo) {
        self.schedule = match info {
            RepeatInfo::Repeat { rate, delay } => Some(Schedule {
                delay: Duration::from_millis(u64::from(delay)),
                interval: Duration::from_secs(1) / rate.get().min(MAXIMUM_RATE),
            }),
            RepeatInfo::Disable => None,
        };
        // A schedule change has no unambiguous deadline for an existing press.
        self.cancel();
    }

    /// The compositor sent a repeated key itself; from now on every repeat is
    /// its.
    pub(super) fn repeated_by_compositor(&mut self) {
        self.by_compositor = true;
        self.cancel();
    }

    pub(super) fn pressed(&mut self, event: &KeyEvent, now: Instant) {
        let repeats = event
            .raw_code
            .checked_add(8)
            .map(xkb::Keycode::new)
            .is_some_and(|code| {
                self.keymap
                    .as_ref()
                    .is_some_and(|keymap| keymap.key_repeats(code))
            });
        self.pressed_if(event, repeats, now);
    }

    fn pressed_if(&mut self, event: &KeyEvent, repeats: bool, now: Instant) {
        // The last press always takes repetition over. In particular, a
        // non-repeating modifier must not leave an older character running.
        self.held = (repeats && self.schedule.is_some() && !self.by_compositor).then(|| HeldKey {
            event: event.clone(),
            pressed: now,
            delivered: 0,
        });
    }

    /// Release the matching held key without disturbing a later press.
    pub(super) fn released(&mut self, raw_code: u32) {
        if self
            .held
            .as_ref()
            .is_some_and(|held| held.event.raw_code == raw_code)
        {
            self.cancel();
        }
    }

    pub(super) fn cancel(&mut self) {
        self.held = None;
    }

    pub(super) fn timeout(&self, now: Instant) -> Option<Duration> {
        let (schedule, held) = (self.schedule?, self.held.as_ref()?);
        let elapsed = schedule
            .delay
            .saturating_add(schedule.interval.saturating_mul(held.delivered));
        held.pressed
            .checked_add(elapsed)
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    pub(super) fn take_due(&mut self, now: Instant) -> Vec<KeyEvent> {
        let (Some(schedule), Some(held)) = (self.schedule, self.held.as_mut()) else {
            return Vec::new();
        };
        let owed = repetitions_owed(schedule, now.saturating_duration_since(held.pressed));
        // If the process was suspended, discard ancient debt and deliver only
        // one small burst this turn.
        held.delivered = held
            .delivered
            .max(owed.saturating_sub(MAXIMUM_REPEATS_PER_TURN));
        let mut events = Vec::new();
        while held.delivered < owed {
            held.delivered += 1;
            events.push(held.event.clone());
        }
        events
    }
}

fn repetitions_owed(schedule: Schedule, held: Duration) -> u32 {
    let Some(repeating) = held.checked_sub(schedule.delay) else {
        return 0;
    };
    let interval = schedule.interval.as_nanos().max(1);
    u32::try_from(repeating.as_nanos() / interval + 1).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::time::{Duration, Instant};

    use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, RepeatInfo};

    use super::{KeyRepeat, MAXIMUM_REPEATS_PER_TURN};

    fn letter() -> KeyEvent {
        KeyEvent {
            time: 17,
            raw_code: 30,
            keysym: Keysym::a,
            utf8: Some("a".to_owned()),
        }
    }

    fn repeating() -> KeyRepeat {
        let mut repeat = KeyRepeat::default();
        repeat.info_changed(RepeatInfo::Repeat {
            rate: NonZeroU32::new(25).expect("a non-zero rate"),
            delay: 600,
        });
        repeat
    }

    #[test]
    fn a_scheduling_pause_after_input_poll_does_not_repeat_a_queued_release() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);
        // The loop takes repeats at the instant its dispatch began. Input was
        // polled at 599 ms, then the process was descheduled for a second;
        // the release that arrived meanwhile belongs to the next dispatch.
        let began = pressed + Duration::from_millis(599);
        assert!(repeat.take_due(began).is_empty());
        let next = began + Duration::from_secs(1);
        repeat.released(letter().raw_code);
        assert!(repeat.take_due(next).is_empty());
        assert_eq!(repeat.timeout(next), None);
    }

    #[test]
    fn a_still_held_key_repeats_after_the_due_input_poll() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);
        let timeout = repeat.timeout(pressed).expect("a repeat is due later");
        let woke = pressed + timeout;
        assert_eq!(repeat.timeout(woke), Some(Duration::ZERO));
        assert_eq!(repeat.take_due(woke).len(), 1);
    }

    #[test]
    fn repetition_starts_after_the_announced_delay_and_keeps_the_rate() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);

        assert_eq!(repeat.timeout(pressed), Some(Duration::from_millis(600)));
        assert!(repeat
            .take_due(pressed + Duration::from_millis(599))
            .is_empty());
        assert_eq!(
            repeat.take_due(pressed + Duration::from_millis(600)).len(),
            1
        );
        assert_eq!(
            repeat.timeout(pressed + Duration::from_millis(600)),
            Some(Duration::from_millis(40))
        );
        assert_eq!(
            repeat.take_due(pressed + Duration::from_millis(680)).len(),
            2
        );
    }

    #[test]
    fn a_held_backspace_repeats_its_editing_key_and_stops_at_release() {
        let pressed = Instant::now();
        let backspace = KeyEvent {
            time: 17,
            raw_code: 14,
            keysym: Keysym::BackSpace,
            utf8: None,
        };
        let mut repeat = repeating();
        repeat.pressed_if(&backspace, true, pressed);
        assert!(repeat
            .take_due(pressed + Duration::from_millis(599))
            .is_empty());
        let first = repeat.take_due(pressed + Duration::from_millis(600));
        assert_eq!(first.len(), 1);
        let subsequent = repeat.take_due(pressed + Duration::from_millis(680));
        assert_eq!(subsequent.len(), 2);
        for event in first.iter().chain(&subsequent) {
            assert_eq!(event.raw_code, backspace.raw_code);
            assert_eq!(event.keysym, Keysym::BackSpace);
            assert_eq!(event.utf8, None);
        }
        repeat.released(backspace.raw_code);
        assert_eq!(repeat.timeout(pressed + Duration::from_secs(2)), None);
        assert!(
            repeat.take_due(pressed + Duration::from_secs(2)).is_empty(),
            "a released Backspace would erase the next command"
        );
    }

    #[test]
    fn replacing_the_keyboard_cancels_a_pending_repeat_synchronously() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);

        // Keyboard-capability removal calls this directly. There is no
        // calloop registration left to remove after the Wayland callback.
        repeat.cancel();

        assert_eq!(repeat.timeout(pressed), None);
        assert!(repeat.take_due(pressed + Duration::from_secs(1)).is_empty());
    }

    #[test]
    fn a_different_release_does_not_cancel_the_last_pressed_key() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);
        repeat.released(31);
        assert_eq!(repeat.timeout(pressed), Some(Duration::from_millis(600)));
        repeat.released(30);
        assert_eq!(repeat.timeout(pressed), None);
    }

    #[test]
    fn a_non_repeating_press_stops_the_previous_key() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);
        repeat.pressed_if(&letter(), false, pressed + Duration::from_millis(10));
        assert_eq!(repeat.timeout(pressed), None);
    }

    #[test]
    fn one_turn_discards_ancient_repeat_debt() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);
        let events = repeat.take_due(pressed + Duration::from_secs(30));
        assert_eq!(events.len(), MAXIMUM_REPEATS_PER_TURN as usize);
    }

    #[test]
    fn disabling_repetition_cancels_the_held_key() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);
        repeat.info_changed(RepeatInfo::Disable);
        assert_eq!(repeat.timeout(pressed), None);
    }

    #[test]
    fn a_compositor_that_repeats_keys_itself_is_not_repeated_again() {
        let pressed = Instant::now();
        let mut repeat = repeating();
        repeat.pressed_if(&letter(), true, pressed);
        repeat.repeated_by_compositor();
        assert_eq!(repeat.timeout(pressed), None, "the held key is let go");
        repeat.pressed_if(&letter(), true, pressed + Duration::from_secs(1));
        assert_eq!(
            repeat.timeout(pressed + Duration::from_secs(1)),
            None,
            "and no later press is repeated by the window either"
        );
    }
}
