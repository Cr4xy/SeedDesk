//! Drive the production arrival-restoration scheduler with the session clock.
//! Device readback and attempted writes are independent, so a recorded write
//! is never enough to pass. Kernel/libinput and real VT delivery remain VM work.

use super::*;

struct Fixture {
    _directory: tempfile::TempDir,
    clock: &'static crate::clock::harness::HarnessClock,
    seat: Seat<VirtualDevice>,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(directory.path());
        Self {
            _directory: directory,
            clock,
            seat: Seat::new(Led::CAPSLOCK, PointerPolicy::DeviceDefaults),
        }
    }

    fn add(&mut self, id: &str, device: &VirtualDevice) -> u64 {
        assert!(self.seat.added(id.into(), device.clone(), &mut Vec::new()));
        self.seat.keyboard_led_restoration().unwrap().0
    }

    fn next(&self) -> Instant {
        self.seat.keyboard_led_restoration().unwrap().1
    }

    fn advance_to(&self, instant: Instant) {
        self.clock
            .advance(instant.duration_since(crate::clock::behaviour()));
    }

    fn dispatch(&mut self, serial: u64) -> Option<Instant> {
        self.seat.restore_keyboard_leds_due(serial)
    }
}

#[test]
fn resets_and_lost_writes_are_restored_by_the_actual_arrival_schedule() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new();
    let keyboard = VirtualDevice::keyboard("same display name");
    keyboard.lose_led_writes(2);
    let serial = fixture.add("event-keyboard", &keyboard);
    assert_eq!(keyboard.led_writes(), [Led::CAPSLOCK]);
    assert_eq!(keyboard.leds(), Led::empty(), "a request is not readback");

    let first_due = fixture.next();
    fixture.advance_to(first_due - Duration::from_nanos(1));
    assert_eq!(fixture.dispatch(serial), Some(first_due));
    assert_eq!(
        keyboard.led_writes().len(),
        1,
        "a retry ran before its due time"
    );
    fixture.advance_to(first_due);
    assert!(fixture.dispatch(serial).is_some());
    assert_eq!(keyboard.led_writes().len(), 2);
    assert_eq!(
        keyboard.leds(),
        Led::empty(),
        "the withheld retry was credited"
    );

    while fixture.seat.keyboard_led_restoration().is_some() {
        keyboard.set_leds_elsewhere(Led::SCROLLLOCK);
        fixture.advance_to(fixture.next());
        fixture.dispatch(serial);
        assert_eq!(keyboard.leds(), Led::CAPSLOCK);
    }
    assert_eq!(keyboard.led_writes().len(), LED_RESTORE_DELAYS.len() + 1);

    // This mechanism is bounded. A reset after its final attempt stays visible;
    // a longer assertion timeout cannot turn it into proven restoration.
    keyboard.set_leds_elsewhere(Led::empty());
    fixture.clock.advance(Duration::from_secs(60));
    assert_eq!(fixture.dispatch(serial), None);
    assert_eq!(keyboard.leds(), Led::empty());
    assert_eq!(keyboard.led_writes().len(), LED_RESTORE_DELAYS.len() + 1);
}

#[test]
fn late_delivery_writes_the_current_lock_state_once_and_preserves_future_retries() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new();
    let keyboard = VirtualDevice::keyboard("Keyboard");
    let serial = fixture.add("event-keyboard", &keyboard);
    fixture
        .seat
        .command(SeatCommand::SetKeyboardLeds(Led::NUMLOCK), &mut Vec::new());
    keyboard.set_leds_elsewhere(Led::empty());
    let writes = keyboard.led_writes().len();

    fixture.clock.advance(LED_RESTORE_DELAYS[2]);
    assert!(fixture.dispatch(serial).is_some());
    assert_eq!(
        keyboard.leds(),
        Led::NUMLOCK,
        "a delayed callback replayed Caps Lock"
    );
    assert_eq!(
        keyboard.led_writes().len(),
        writes + 1,
        "late retries burst"
    );
    fixture.dispatch(serial);
    assert_eq!(
        keyboard.led_writes().len(),
        writes + 1,
        "duplicate delivery wrote again"
    );

    fixture
        .seat
        .command(SeatCommand::SetKeyboardLeds(Led::empty()), &mut Vec::new());
    keyboard.set_leds_elsewhere(Led::CAPSLOCK | Led::SCROLLLOCK);
    fixture.advance_to(fixture.next());
    assert_eq!(fixture.dispatch(serial), None);
    assert_eq!(
        keyboard.leds(),
        Led::empty(),
        "the final retry did not clear old lights"
    );
}

#[test]
fn replacing_a_device_retires_old_callbacks_and_never_writes_the_old_incarnation() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new();
    let old = VirtualDevice::keyboard("Keyboard");
    let stale = fixture.add("event-keyboard", &old);
    let stale_due = fixture.next();
    fixture
        .seat
        .removed("event-keyboard".into(), &old, &mut Vec::new());
    let replacement = VirtualDevice::keyboard("Keyboard");
    fixture.clock.advance(Duration::from_millis(1));
    replacement.lose_led_writes(1);
    let current = fixture.add("event-keyboard", &replacement);
    assert_ne!(current, stale);
    let due = fixture.next();
    fixture.advance_to(stale_due);
    assert_eq!(fixture.dispatch(stale), None);
    assert_eq!(replacement.led_writes().len(), 1);
    assert_eq!(replacement.leds(), Led::empty());
    assert_eq!(old.led_writes(), [Led::CAPSLOCK]);

    fixture.advance_to(due);
    assert_eq!(fixture.dispatch(stale), None);
    assert_eq!(
        replacement.leds(),
        Led::empty(),
        "a stale wake consumed the new schedule"
    );
    assert_eq!(fixture.next(), due);
    fixture.dispatch(current);
    assert_eq!(replacement.leds(), Led::CAPSLOCK);
    assert_eq!(old.led_writes(), [Led::CAPSLOCK]);
}

#[test]
fn exhausting_the_schedule_cannot_credit_writes_the_device_did_not_keep() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new();
    let keyboard = VirtualDevice::keyboard("Keyboard");
    keyboard.lose_led_writes(LED_RESTORE_DELAYS.len() + 1);
    let serial = fixture.add("event-keyboard", &keyboard);
    let arrival = crate::clock::behaviour();
    for delay in LED_RESTORE_DELAYS {
        fixture.advance_to(arrival + delay);
        fixture.dispatch(serial);
        assert_eq!(keyboard.leds(), Led::empty());
    }
    assert_eq!(fixture.seat.keyboard_led_restoration(), None);
    assert_eq!(
        keyboard.led_writes(),
        vec![Led::CAPSLOCK; LED_RESTORE_DELAYS.len() + 1]
    );
}

#[test]
fn suspension_cancels_restoration_even_if_a_callback_arrives_after_resume() {
    seeddesk_test_seal::seal_test!();
    let mut fixture = Fixture::new();
    let keyboard = VirtualDevice::keyboard("Keyboard");
    let stale = fixture.add("event-keyboard", &keyboard);
    fixture.seat.suspend();
    keyboard.set_leds_elsewhere(Led::SCROLLLOCK);
    fixture.clock.advance(*LED_RESTORE_DELAYS.last().unwrap());
    assert_eq!(fixture.dispatch(stale), None);
    assert_eq!(keyboard.leds(), Led::SCROLLLOCK);
    assert_eq!(keyboard.led_writes(), [Led::CAPSLOCK]);

    fixture.seat.suspended = false;
    let current = fixture.add("event-keyboard", &keyboard);
    keyboard.set_leds_elsewhere(Led::empty());
    fixture.advance_to(fixture.next());
    assert_eq!(fixture.dispatch(stale), None);
    assert_eq!(keyboard.leds(), Led::empty());
    fixture.dispatch(current);
    assert_eq!(keyboard.leds(), Led::CAPSLOCK);
}
