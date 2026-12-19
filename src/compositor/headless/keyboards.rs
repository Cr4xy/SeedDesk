//! Several keyboards on one seat, end to end on a headless session: the lock
//! lights every keyboard shows, keys held on a keyboard that goes away, a
//! session that gives its devices up while another VT is in front and takes
//! them back, and one that starts while another VT is in front.
//!
//! This is what the full VM layer's `keyboard-leds` case asserted with uinput
//! keyboards and `EVIOCGLED`, less what only a kernel has. The keyboards here
//! are virtual devices in the broker's own seat (`VirtualDevice`): their keys
//! reach the broker as the input thread reports a keyboard's, naming the
//! keyboard they came from, and their lights are what the seat wrote to them,
//! kept on the device across everything the session does, as a keyboard's
//! are. The arrival restoration scheduler is shared too, with controlled lost
//! writes and resets. Only the VM case proves actual libinput delivery, kernel
//! LED readback and VT handling.

use super::*;
use smithay::reexports::input::Led;

const CAPS_LOCK: u32 = 58;
const NUM_LOCK: u32 = 69;
const A: u32 = 30;

fn start() -> HeadlessSession {
    HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)])
}

fn press_on(session: &mut HeadlessSession, device: &str, code: u32) {
    session.key_on(device, code, true);
    session.key_on(device, code, false);
    session.settle_input();
}

fn lights(keyboards: &[&VirtualDevice]) -> Vec<Led> {
    keyboards.iter().map(|keyboard| keyboard.leds()).collect()
}

/// An arrival's initial write and first retry can be lost. The production
/// scheduler runs from the session's shared clock and repairs the current
/// locks after real broker key handling, without waiting for wall time.
#[test]
fn arrival_retries_follow_the_shared_clock_and_current_broker_lock_state() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let first = VirtualDevice::keyboard("Keyboard 1");
    session.plug("event-keyboard-1", &first);
    press_on(&mut session, "event-keyboard-1", CAPS_LOCK);
    let arriving = VirtualDevice::keyboard("Keyboard 2");
    arriving.lose_led_writes(2);
    session.plug("event-keyboard-2", &arriving);
    assert_eq!(arriving.leds(), Led::empty());
    session.advance(Duration::from_millis(50));
    session.settle_input();
    assert_eq!(arriving.leds(), Led::empty());
    assert_eq!(arriving.led_writes(), [Led::CAPSLOCK; 2]);

    press_on(&mut session, "event-keyboard-1", NUM_LOCK);
    arriving.set_leds_elsewhere(Led::empty());
    first.set_leds_elsewhere(Led::SCROLLLOCK);
    session.advance(Duration::from_millis(200));
    session.settle_input();
    assert_eq!(
        lights(&[&first, &arriving]),
        [Led::CAPSLOCK | Led::NUMLOCK; 2]
    );
}

#[test]
fn the_lock_lights_follow_the_seat_on_every_keyboard_one_plugged_in_later_included() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let first = VirtualDevice::keyboard("Keyboard 1");
    let second = VirtualDevice::keyboard("Keyboard 2");
    let third = VirtualDevice::keyboard("Keyboard 3");
    session.plug("event-keyboard-1", &first);
    assert_eq!(first.leds(), Led::empty());
    assert_eq!(session.virtual_seat().keyboard_leds, Led::empty());

    press_on(&mut session, "event-keyboard-1", CAPS_LOCK);
    assert_eq!(
        session.virtual_seat().keyboard_leds,
        Led::CAPSLOCK,
        "the seat did not take Caps Lock"
    );
    assert_eq!(first.leds(), Led::CAPSLOCK);

    session.plug("event-keyboard-2", &second);
    assert_eq!(
        lights(&[&first, &second]),
        [Led::CAPSLOCK; 2],
        "a keyboard connected while Caps Lock is on did not start lit"
    );
    press_on(&mut session, "event-keyboard-2", CAPS_LOCK);
    assert_eq!(lights(&[&first, &second]), [Led::empty(); 2]);
    press_on(&mut session, "event-keyboard-1", NUM_LOCK);
    assert_eq!(lights(&[&first, &second]), [Led::NUMLOCK; 2]);
    press_on(&mut session, "event-keyboard-2", CAPS_LOCK);
    assert_eq!(
        lights(&[&first, &second]),
        [Led::NUMLOCK | Led::CAPSLOCK; 2]
    );

    session.unplug("event-keyboard-1");
    session.plug("event-keyboard-3", &third);
    assert_eq!(
        lights(&[&second, &third]),
        [Led::NUMLOCK | Led::CAPSLOCK; 2],
        "the replacement keyboard does not show the seat's locks"
    );
    press_on(&mut session, "event-keyboard-3", NUM_LOCK);
    assert_eq!(
        lights(&[&second, &third]),
        [Led::CAPSLOCK; 2],
        "Num Lock turned off took Caps Lock with it"
    );
    assert_eq!(
        first.leds(),
        Led::NUMLOCK | Led::CAPSLOCK,
        "a keyboard that went away was still written to"
    );
}

/// While another VT is active the session holds no devices; returning to the front reclaims every
/// keyboard and overwrites all LEDs, including clearing lights the returning session does not have
/// on.
#[test]
fn a_session_back_on_its_vt_puts_its_own_lights_over_what_another_left() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let first = VirtualDevice::keyboard("Keyboard 1");
    let second = VirtualDevice::keyboard("Keyboard 2");
    session.plug("event-keyboard-1", &first);
    session.plug("event-keyboard-2", &second);
    press_on(&mut session, "event-keyboard-1", CAPS_LOCK);
    assert_eq!(lights(&[&first, &second]), [Led::CAPSLOCK; 2]);

    session.switch_away(1);
    let away = session.virtual_seat();
    assert!(away.suspended, "the session did not give its devices up");
    assert!(
        away.devices.is_empty(),
        "the session still holds {:?} with another VT in front",
        away.devices
    );
    for keyboard in [&first, &second] {
        keyboard.set_leds_elsewhere(Led::NUMLOCK | Led::SCROLLLOCK);
    }

    session.switch_back();
    let back = session.virtual_seat();
    assert!(!back.suspended);
    assert_eq!(back.devices, ["event-keyboard-1", "event-keyboard-2"]);
    assert_eq!(
        lights(&[&first, &second]),
        [Led::CAPSLOCK; 2],
        "the lights another session left were not replaced by the seat's own"
    );
    press_on(&mut session, "event-keyboard-2", CAPS_LOCK);
    assert_eq!(lights(&[&first, &second]), [Led::empty(); 2]);
}

/// Starting from another VT's terminal receives input events before its VT comes forward;
/// forwarding them to a generation with no desktop yet would fail and leave a zombie desktop
/// unresponsive to input.
#[test]
fn input_before_a_session_first_comes_in_front_leaves_its_desktop_answering() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)]).awaiting_activation(),
    );
    session.plug("event-keyboard-1", &VirtualDevice::keyboard("Keyboard 1"));
    press_on(&mut session, "event-keyboard-1", A);
    assert_eq!(
        session.generation_failure(),
        None,
        "input before the session came in front failed the generation"
    );

    session.switch_back();
    assert_eq!(
        session.generation_failure(),
        None,
        "the session coming in front failed the generation"
    );
    let mut program = session.connect();
    program.create_window(&mut session, "Typing", (500, 400), None);
    session.roundtrip(&mut program);
    program.forget_events(&mut session);
    press_on(&mut session, "event-keyboard-1", A);
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys(),
        [(A, true), (A, false)],
        "the desktop did not pass a key to the program once in front"
    );
}

/// The VT in front is the harness's only in a headless session: a broker
/// without the harness reads it from the kernel, whatever the test switched
/// to, which is the path every broker built for a machine takes.
#[test]
fn a_broker_without_the_harness_reads_the_vt_in_front_from_the_kernel() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.harness().switch_to(3);
    assert_eq!(session.runtime.active_vt(), Some(3));
    let harness = session.runtime.application_session.harness.take();
    let production = session.runtime.active_vt();
    session.runtime.application_session.harness = harness;
    session.harness().switch_to(compositor_vt());
    assert_eq!(
        production,
        kernel_active_vt(),
        "a broker without the harness did not ask the kernel"
    );
}

#[test]
fn a_key_held_on_a_keyboard_that_goes_away_is_let_go_unless_another_still_holds_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.plug("event-keyboard-1", &VirtualDevice::keyboard("Keyboard 1"));
    session.plug("event-keyboard-2", &VirtualDevice::keyboard("Keyboard 2"));
    let mut program = session.connect();
    program.create_window(&mut session, "Typing", (500, 400), None);
    session.roundtrip(&mut program);
    program.forget_events(&mut session);

    session.key_on("event-keyboard-1", A, true);
    session.key_on("event-keyboard-2", A, true);
    session.key_on("event-keyboard-1", keys::LEFT_SHIFT, true);
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys(),
        [(A, true), (keys::LEFT_SHIFT, true)],
        "the program was not told of each key once"
    );

    session.unplug("event-keyboard-1");
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys(),
        [(A, true), (keys::LEFT_SHIFT, true), (keys::LEFT_SHIFT, false)],
        "the keyboard that went away did not let go of Shift, or let go of the letter the other still holds"
    );
    assert_eq!(
        program.modifiers().map(|(depressed, ..)| depressed),
        Some(0),
        "Shift is still held with no keyboard holding it"
    );

    session.unplug("event-keyboard-2");
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys(),
        [
            (A, true),
            (keys::LEFT_SHIFT, true),
            (keys::LEFT_SHIFT, false),
            (A, false)
        ],
        "the letter was not let go once no keyboard held it"
    );
}
