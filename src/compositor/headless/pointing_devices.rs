//! A person's choices for each mouse and touchpad, end to end on a headless
//! session: Settings' mouse page asks the desktop what is plugged in and
//! changes one
//! device, the generation decides and remembers, the broker's input thread
//! applies the choice to exactly that device and reads it back, and the next
//! session, a reload, and the device coming back all put it on again.
//!
//! This is what the desktop VM layer's `mouse-control` case proved with a real
//! USB mouse, a fixture touchpad and an independent client watching buttons,
//! the wheel and the pointer's gain. What a real libinput device does with a
//! setting it confirmed is libinput's, not SeedDesk's: the broker reads every
//! setting back from the device before it calls a change done, and refuses one
//! the device did not keep. So these scenarios plug virtual devices into the
//! broker's own seat (`VirtualDevice`), whose configuration is what libinput
//! would hold, and read the readback itself.
//!
//! These scenarios do not run Settings. What stands in for its mouse page
//! is that page's half of the
//! conversation: the requests its `service` module sends over the service
//! relay, as a program of a Settings launch the Start menu made
//! ([`MousePage`]), and the answers the generation gives it.

use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::probe::middle;
use super::*;
use crate::desktop_protocol::{PointerAccelerationProfile, PointerSettings};
use crate::input_thread::VirtualSetting;
use serde_json::{json, Value};

/// The mouse and the touchpad these scenarios plug in, as libinput names
/// each device by its event node.
const MOUSE: &str = "event-mouse";
const TOUCHPAD: &str = "event-touchpad";

fn mouse() -> VirtualDevice {
    VirtualDevice::mouse("Headless USB Mouse")
        .usb(0x046d, 0xc077)
        .property("ID_SERIAL_SHORT", "MOUSE-0001")
        .property("ID_PATH", "pci-0000:00:14.0-usb-0:1:1.0")
        .property("ID_USB_INTERFACE_NUM", "00")
}

fn touchpad() -> VirtualDevice {
    VirtualDevice::touchpad("Headless Touchpad")
        .usb(0x06cb, 0x7e7e)
        .property("ID_SERIAL_SHORT", "PAD-0001")
        .property("ID_PATH", "platform-i8042-serio-1")
}

fn start() -> HeadlessSession {
    HeadlessSession::start_with(HeadlessStart::default_display().application(StandIn::settings()))
}

/// What the generation leaves a device on when nothing was chosen for it:
/// the flat profile at the middle speed its manifest declares, and whatever
/// else the device starts with.
fn inherited(tap: Option<bool>, disable_while_typing: Option<bool>) -> PointerSettings {
    PointerSettings {
        enabled: tap.map(|_| true),
        wheel_scroll_factor: None,
        speed: Some(0.0),
        acceleration: Some(PointerAccelerationProfile::Flat),
        left_handed: Some(false),
        natural_scroll: Some(false),
        tap,
        disable_while_typing,
    }
}

struct MousePage {
    launch: StartedLaunch,
}

#[derive(Debug)]
struct Listed {
    device: u64,
    name: String,
    kind: String,
    association: String,
    current: PointerSettings,
    configured: PointerSettings,
    problem: Option<String>,
}

#[derive(Debug)]
struct Listing {
    serial: u64,
    devices: Vec<Listed>,
}

impl Listing {
    fn named(&self, name: &str) -> &Listed {
        self.devices
            .iter()
            .find(|device| device.name == name)
            .unwrap_or_else(|| panic!("Settings was not told of {name}: {self:?}"))
    }

    fn names(&self) -> Vec<&str> {
        let mut names = self
            .devices
            .iter()
            .map(|device| device.name.as_str())
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    }
}

impl MousePage {
    fn open(session: &mut HeadlessSession) -> Self {
        session.move_pointer(middle(session.layout()[0]));
        session.tap(keys::LEFT_META);
        session.type_text("Settings");
        match session.launch_start_menu_entry("Settings") {
            HeadlessLaunch::Started(launch) if launch.application_id == "settings" => {
                Self { launch }
            }
            other => panic!("the Start menu did not launch Settings: {other:?}"),
        }
    }

    fn ask(&self, session: &mut HeadlessSession, request: &Value) -> Value {
        session.ask_desktop_service(&self.launch, request)
    }

    fn listing(answer: &Value) -> Listing {
        assert_eq!(
            answer["result"], "devices",
            "the desktop did not answer with the devices: {answer}"
        );
        let settings = |value: &Value| -> PointerSettings {
            serde_json::from_value(value.clone()).expect("a device's settings")
        };
        Listing {
            serial: answer["serial"].as_u64().expect("a device list's serial"),
            devices: answer["devices"]
                .as_array()
                .expect("a device list")
                .iter()
                .map(|device| Listed {
                    device: device["device"].as_u64().expect("a connection"),
                    name: device["name"].as_str().expect("a name").to_owned(),
                    kind: device["kind"].as_str().expect("a kind").to_owned(),
                    association: device["association"]
                        .as_str()
                        .expect("an association")
                        .to_owned(),
                    current: settings(&device["current"]),
                    configured: settings(&device["configured"]),
                    problem: device["problem"].as_str().map(str::to_owned),
                })
                .collect(),
        }
    }

    fn query(&self, session: &mut HeadlessSession) -> Listing {
        Self::listing(&self.ask(
            session,
            &json!({"operation": "query", "service": "pointer_devices", "version": 3}),
        ))
    }

    fn set(
        &self,
        session: &mut HeadlessSession,
        serial: u64,
        device: u64,
        settings: &PointerSettings,
    ) -> Value {
        let answer = self.ask(
            session,
            &json!({
                "operation": "set", "service": "pointer_devices", "version": 3,
                "serial": serial, "device": device, "settings": settings,
            }),
        );
        session.settle_input();
        answer
    }

    fn reset(&self, session: &mut HeadlessSession, serial: u64, device: u64) -> Value {
        let answer = self.ask(
            session,
            &json!({
                "operation": "reset", "service": "pointer_devices", "version": 3,
                "serial": serial, "device": device,
            }),
        );
        session.settle_input();
        answer
    }

    fn choose(
        &self,
        session: &mut HeadlessSession,
        name: &str,
        settings: &PointerSettings,
    ) -> Listing {
        let before = self.query(session);
        let device = before.named(name).device;
        let answer = self.set(session, before.serial, device, settings);
        Self::listing(&answer)
    }
}

fn remembered(session: &HeadlessSession) -> serde_json::Map<String, Value> {
    session
        .stored()
        .and_then(|stored| stored["generation"]["mouse_devices"].as_object().cloned())
        .unwrap_or_default()
}

/// Verifies querying devices mutates nothing, settings read back from the device and store once
/// under its identity, and the next session reapplies them on startup before Settings opens.
#[test]
fn a_choice_for_one_mouse_reaches_that_device_alone_and_the_next_session_puts_it_back() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mouse = mouse();
    let touchpad = touchpad();
    let keyboard = VirtualDevice::keyboard("Headless Keyboard");
    session.plug(MOUSE, &mouse);
    session.plug(TOUCHPAD, &touchpad);
    session.plug("event-keyboard", &keyboard);
    assert_eq!(mouse.settings(), inherited(None, None));
    assert_eq!(touchpad.settings(), inherited(Some(false), Some(true)));

    let app = MousePage::open(&mut session);
    let baseline = remembered(&session);
    let listing = app.query(&mut session);
    assert_eq!(
        listing.names(),
        ["Headless Touchpad", "Headless USB Mouse"],
        "a keyboard is not a pointing device"
    );
    let listed = listing.named("Headless USB Mouse");
    assert_eq!(listed.kind, "mouse");
    assert_eq!(
        listed.current,
        PointerSettings {
            wheel_scroll_factor: Some(1.0),
            ..inherited(None, None)
        },
        "a plain mouse offers no tapping and no typing suppression"
    );
    assert_eq!(listed.configured, PointerSettings::default());
    assert_eq!(listing.named("Headless Touchpad").kind, "touchpad");
    app.query(&mut session);
    assert_eq!(
        remembered(&session),
        baseline,
        "reading the devices changed what is remembered"
    );
    assert_eq!(mouse.settings(), inherited(None, None));

    let mut chosen = PointerSettings {
        wheel_scroll_factor: Some(0.25),
        left_handed: Some(true),
        ..PointerSettings::default()
    };
    let after = app.choose(&mut session, "Headless USB Mouse", &chosen);
    assert_eq!(
        after.named("Headless USB Mouse").current.left_handed,
        Some(true)
    );
    assert_eq!(mouse.settings().left_handed, Some(true));
    chosen.natural_scroll = Some(true);
    app.choose(&mut session, "Headless USB Mouse", &chosen);
    for notch in 1..=5 {
        chosen.speed = Some(f64::from(notch) / 10.0);
        let after = app.choose(&mut session, "Headless USB Mouse", &chosen);
        let listed = after.named("Headless USB Mouse");
        assert_eq!(listed.configured, chosen, "notch {notch}");
        assert_eq!(listed.current.speed, chosen.speed, "notch {notch}");
        assert_eq!(listed.current.wheel_scroll_factor, Some(0.25));
        assert_eq!(
            mouse.settings().wheel_scroll_factor,
            None,
            "native hardware readback never claims a wheel factor"
        );
        assert_eq!(mouse.settings().speed, chosen.speed, "notch {notch}");
    }
    let applied = PointerSettings {
        speed: Some(0.5),
        left_handed: Some(true),
        natural_scroll: Some(true),
        ..inherited(None, None)
    };
    assert_eq!(mouse.settings(), applied);
    assert_eq!(
        touchpad.settings(),
        inherited(Some(false), Some(true)),
        "a choice for the mouse reached the touchpad"
    );
    let kept = remembered(&session);
    assert_eq!(
        kept.len(),
        baseline.len() + 1,
        "one mouse's choices are not one remembered device: {kept:?}"
    );
    let (identity, record) = kept
        .iter()
        .find(|(identity, _)| !baseline.contains_key(*identity))
        .expect("the mouse's record");
    assert!(
        identity.contains("MOUSE-0001"),
        "the choices are not kept under the mouse's own serial: {identity}"
    );
    assert_eq!(
        serde_json::from_value::<PointerSettings>(record.clone()).expect("remembered settings"),
        chosen
    );

    // The next session finds the same devices plugged in, each with a
    // configuration fresh from its defaults, and puts the mouse's choices
    // back as it finds it: no settings window acts as a daemon.
    let mut session = session.restart();
    session.settle_input();
    assert_eq!(mouse.settings(), applied);
    assert_eq!(touchpad.settings(), inherited(Some(false), Some(true)));
    let app = MousePage::open(&mut session);
    let listed = app.query(&mut session);
    let listed = listed.named("Headless USB Mouse");
    assert_eq!(listed.configured, chosen);
    assert_eq!(
        listed.current,
        PointerSettings {
            wheel_scroll_factor: Some(0.25),
            ..applied
        }
    );
    assert_eq!(remembered(&session), kept);
}

/// Accepted reloads apply the new generation's pointer policy while keeping per-device user choices
/// on top; refused reloads leave live devices and the durable store unchanged.
#[test]
fn a_reload_keeps_every_device_choice_and_a_refused_one_changes_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mouse = mouse();
    session.plug(MOUSE, &mouse);
    let app = MousePage::open(&mut session);
    let chosen = PointerSettings {
        wheel_scroll_factor: Some(0.5),
        speed: Some(0.5),
        natural_scroll: Some(true),
        ..PointerSettings::default()
    };
    app.choose(&mut session, "Headless USB Mouse", &chosen);
    let applied = PointerSettings {
        speed: Some(0.5),
        natural_scroll: Some(true),
        ..inherited(None, None)
    };
    assert_eq!(mouse.settings(), applied);
    let kept = remembered(&session);

    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "pointer preferences",
        applications: "",
    });
    session.select_canonical(&candidate);
    let generation = session.generation_process_id();
    session.press_reload();
    session.settle_input();
    assert_ne!(
        session.generation_process_id(),
        generation,
        "the candidate was not activated"
    );
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_eq!(
        mouse.settings(),
        applied,
        "the reload lost the mouse's choices"
    );
    let listed = app.query(&mut session);
    assert_eq!(listed.named("Headless USB Mouse").configured, chosen);
    assert_eq!(
        listed
            .named("Headless USB Mouse")
            .current
            .wheel_scroll_factor,
        Some(0.5)
    );

    let damaged = session.stage_generation(super::generations::Bundle {
        desktop: "damaged pointer preferences",
        applications: "",
    });
    session.damage_bundle(&damaged, "seeddesk-desktop");
    session.select_canonical(&damaged);
    let generation = session.generation_process_id();
    session.press_reload();
    session.settle_input();
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_eq!(
        mouse.settings(),
        applied,
        "a refused reload changed the mouse"
    );
    assert_eq!(
        remembered(&session),
        kept,
        "a refused reload changed what is kept"
    );
    let listed = app.query(&mut session);
    assert_eq!(listed.named("Headless USB Mouse").configured, chosen);
}

/// Re-plugging a touchpad creates a fresh connection configured from defaults onto which its
/// choices (including touchpad-only settings) are reapplied; reset restores pre-choice state and
/// clears stored choices.
#[test]
fn a_touchpad_keeps_its_own_choices_through_being_unplugged_and_reset_forgets_them() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mouse = mouse();
    let touchpad = touchpad();
    session.plug(MOUSE, &mouse);
    session.plug(TOUCHPAD, &touchpad);
    let app = MousePage::open(&mut session);
    let baseline = remembered(&session);

    let for_the_mouse = PointerSettings {
        left_handed: Some(true),
        ..PointerSettings::default()
    };
    app.choose(&mut session, "Headless USB Mouse", &for_the_mouse);
    let for_the_touchpad = PointerSettings {
        enabled: Some(false),
        acceleration: Some(PointerAccelerationProfile::Adaptive),
        tap: Some(true),
        disable_while_typing: Some(false),
        ..PointerSettings::default()
    };
    app.choose(&mut session, "Headless Touchpad", &for_the_touchpad);
    let touched = PointerSettings {
        enabled: Some(false),
        acceleration: Some(PointerAccelerationProfile::Adaptive),
        ..inherited(Some(true), Some(false))
    };
    assert_eq!(touchpad.settings(), touched);
    assert_eq!(
        mouse.settings(),
        PointerSettings {
            left_handed: Some(true),
            ..inherited(None, None)
        },
        "the touchpad's choices reached the mouse"
    );

    let before = app.query(&mut session);
    session.unplug(TOUCHPAD);
    let without = app.query(&mut session);
    assert_eq!(without.names(), ["Headless USB Mouse"]);
    assert_ne!(
        without.serial, before.serial,
        "a list that lost a device kept its serial, so a change decided against the old one would be taken"
    );
    let refused = app.set(
        &mut session,
        before.serial,
        before.named("Headless USB Mouse").device,
        &PointerSettings::default(),
    );
    assert_eq!(
        refused["result"], "unavailable",
        "a change decided against the old list was taken: {refused}"
    );

    session.plug(TOUCHPAD, &touchpad);
    assert_eq!(
        touchpad.settings(),
        touched,
        "the touchpad came back without its choices"
    );
    let back = app.query(&mut session);
    assert_ne!(
        back.named("Headless Touchpad").device,
        before.named("Headless Touchpad").device,
        "a device plugged back in is a new connection"
    );
    assert_eq!(back.named("Headless Touchpad").configured, for_the_touchpad);

    let reset = MousePage::listing(&app.reset(
        &mut session,
        back.serial,
        back.named("Headless Touchpad").device,
    ));
    assert_eq!(
        reset.named("Headless Touchpad").configured,
        PointerSettings::default()
    );
    assert_eq!(touchpad.settings(), inherited(Some(false), Some(true)));
    let listing = app.query(&mut session);
    app.reset(
        &mut session,
        listing.serial,
        listing.named("Headless USB Mouse").device,
    );
    assert_eq!(mouse.settings(), inherited(None, None));
    assert_eq!(
        remembered(&session),
        baseline,
        "Reset did not forget the choices"
    );
}

/// A device that says it took a setting and did not keep it is caught by the
/// broker reading every setting back: the change is refused with what went
/// wrong, the device is put back as it was, and nothing is remembered.
#[test]
fn a_setting_a_device_did_not_keep_is_refused_and_the_device_put_back() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mouse = mouse().not_keeping(VirtualSetting::NaturalScroll);
    session.plug(MOUSE, &mouse);
    let app = MousePage::open(&mut session);
    let baseline = remembered(&session);
    let before = app.query(&mut session);
    let answer = app.set(
        &mut session,
        before.serial,
        before.named("Headless USB Mouse").device,
        &PointerSettings {
            speed: Some(0.3),
            natural_scroll: Some(true),
            ..PointerSettings::default()
        },
    );
    assert_eq!(answer["result"], "unavailable", "{answer}");
    let reason = answer["reason"].as_str().expect("a reason");
    assert!(
        reason.contains("did not confirm") && reason.contains("Previous settings were restored"),
        "the refusal does not say what happened: {reason}"
    );
    assert_eq!(
        mouse.settings(),
        inherited(None, None),
        "the part of the change the device did keep was left on it"
    );
    assert_eq!(remembered(&session), baseline);
    let listed = app.query(&mut session);
    assert_eq!(
        listed.named("Headless USB Mouse").configured,
        PointerSettings::default()
    );
}

/// Verifies udev device classification (absolute pointers unconfigurable, touchpads typed) and
/// identity fallback order: serial, then uniq, then connection path, or none if unusable.
#[test]
fn every_pointer_is_classified_and_identified_as_udev_describes_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.plug(
        "event-serial",
        &VirtualDevice::mouse("Serial Mouse").property("ID_SERIAL_SHORT", "SER-1"),
    );
    session.plug(
        "event-uniq",
        &VirtualDevice::mouse("Bluetooth Mouse").attribute("uniq", "aa:bb:cc:dd:ee:ff"),
    );
    session.plug(
        "event-port",
        &VirtualDevice::mouse("Port Mouse")
            .property("ID_SERIAL_SHORT", &"x".repeat(129))
            .property("ID_PATH", "pci-0000:00:14.0-usb-0:2:1.0"),
    );
    session.plug(
        "event-nameless",
        &VirtualDevice::mouse("Nameless Mouse").attribute("phys", "bad\u{7}phys"),
    );
    session.plug(
        "event-tablet",
        &VirtualDevice::absolute_pointer("Emulated Tablet").property("ID_PATH", "tablet-port"),
    );
    session.plug("event-touchpad", &touchpad());
    let app = MousePage::open(&mut session);
    let listing = app.query(&mut session);
    assert_eq!(
        listing.named("Serial Mouse").association,
        "Device serial: SER-1. Preferences follow this device."
    );
    assert_eq!(
        listing.named("Bluetooth Mouse").association,
        "Device serial: aa:bb:cc:dd:ee:ff. Preferences follow this device."
    );
    assert_eq!(
        listing.named("Port Mouse").association,
        "Preferences use this connection: pci-0000:00:14.0-usb-0:2:1.0",
        "a serial too long to be a name was taken for one"
    );
    let nameless = listing.named("Nameless Mouse");
    assert!(
        nameless
            .problem
            .as_deref()
            .is_some_and(|problem| problem.contains("no stable serial or connection identity")),
        "a device with no usable name was identified: {nameless:?}"
    );
    let tablet = listing.named("Emulated Tablet");
    assert_eq!(tablet.kind, "mouse");
    assert_eq!(
        tablet.current,
        PointerSettings {
            wheel_scroll_factor: Some(1.0),
            ..PointerSettings::default()
        },
        "an absolute pointer offers no native settings; compositor wheel policy is independent"
    );
    assert_eq!(listing.named("Headless Touchpad").kind, "touchpad");
    assert_eq!(listing.named("Serial Mouse").kind, "mouse");
}

/// Security invariant: exercises the real relay and process-based caller resolution (bypassing the
/// headless harness shortcut) so non-Settings programs cannot query pointer devices.
#[test]
fn the_devices_are_not_told_to_a_program_that_is_not_mouse_control() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.plug(MOUSE, &mouse());
    let path = session.desktop_service_socket().to_path_buf();
    let question = serde_json::to_vec(
        &json!({"operation": "query", "service": "pointer_devices", "version": 3}),
    )
    .expect("a request");
    let call = std::thread::spawn(move || {
        crate::desktop_service::call(&path, &question, None, None, Duration::from_secs(30))
    });
    session.wait_for("the desktop to answer the program", |_| call.is_finished());
    let answer = call
        .join()
        .expect("the program's thread")
        .expect("the desktop answers the program");
    let answer = serde_json::from_slice::<Value>(&answer).unwrap_or(Value::Null);
    assert_ne!(
        answer["result"], "devices",
        "a program that is not Settings was told the devices: {answer}"
    );
    assert!(
        answer.get("devices").is_none(),
        "a program that is not Settings was told the devices: {answer}"
    );
}
