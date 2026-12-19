//! Opt-in admission facts for deterministic input tests. Never retain typed text,
//! key symbols, client content or diagnostics from an editable/protected field.
use crate::desktop_protocol::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InputAdmission {
    DeviceRemoved {
        device: u64,
    },
    PhysicalKey {
        code: u32,
        state: ShortcutKeyState,
        modifiers: ShortcutModifiers,
    },
    VirtualKey {
        source: u64,
        origin: VirtualKeyOrigin,
        target: KeyInputLease,
        code: u32,
        state: ShortcutKeyState,
        modifiers: ShortcutModifiers,
    },
    VirtualSourceEnded {
        source: u64,
        origin: VirtualKeyOrigin,
        target: KeyInputLease,
    },
    ClientContact {
        window: u64,
        client_connection: u64,
        source: DirectInputSource,
        time: InputTime,
    },
    TabletDevices {
        request: Option<u64>,
        serial: u64,
        outcome: Option<TabletConfigurationOutcome>,
        valid: bool,
        error_present: bool,
    },
}

impl InputAdmission {
    pub(crate) fn physical(key: KeyPress) -> Self {
        Self::PhysicalKey {
            code: key.evdev_code,
            state: key.state,
            modifiers: key.modifiers,
        }
    }

    pub(crate) fn observe(event: &DesktopEvent) -> Option<Self> {
        Some(match event {
            DesktopEvent::InputRouting { input } => match input {
                InputRoutingEvent::DeviceRemoved { device } => {
                    Self::DeviceRemoved { device: *device }
                }
                InputRoutingEvent::VirtualKey {
                    source,
                    origin,
                    target,
                    key,
                } => Self::VirtualKey {
                    source: *source,
                    origin: *origin,
                    target: *target,
                    code: key.evdev_code,
                    state: key.state,
                    modifiers: key.modifiers,
                },
                InputRoutingEvent::VirtualSourceEnded {
                    source,
                    origin,
                    target,
                } => Self::VirtualSourceEnded {
                    source: *source,
                    origin: *origin,
                    target: *target,
                },
                InputRoutingEvent::ClientContact {
                    window,
                    client_connection,
                    source,
                    time,
                } => Self::ClientContact {
                    window: *window,
                    client_connection: *client_connection,
                    source: *source,
                    time: *time,
                },
                _ => return None,
            },
            DesktopEvent::TabletDevices { event } => Self::TabletDevices {
                request: event.request,
                serial: event.inventory.serial,
                outcome: event.outcome,
                valid: event.validate().is_ok(),
                error_present: event.error.is_some(),
            },
            _ => return None,
        })
    }
}

#[test]
fn admission_observation_retains_no_translated_character_or_symbol() {
    let event = |keysym, text| DesktopEvent::InputRouting {
        input: InputRoutingEvent::VirtualKey {
            source: 1,
            origin: VirtualKeyOrigin::Local,
            target: KeyInputLease {
                target: KeyInputTarget::Generation,
                epoch: 1,
                keyboard_epoch: 1,
            },
            key: KeyPress {
                press_serial: 0,
                physical_modifiers: None,
                remote: false,
                evdev_code: 30,
                other_modifiers: false,
                state: ShortcutKeyState::Pressed,
                modifiers: ShortcutModifiers::default(),
                broker_owned: false,
                keysym,
                text,
            },
        },
    };
    assert_eq!(
        InputAdmission::observe(&event(0x61, Some('a'))),
        InputAdmission::observe(&event(0x5a, Some('Z')))
    );
    let physical = |symbol, text| {
        let DesktopEvent::InputRouting {
            input: InputRoutingEvent::VirtualKey { key, .. },
        } = event(symbol, text)
        else {
            unreachable!()
        };
        InputAdmission::physical(key)
    };
    assert_eq!(physical(0x61, Some('a')), physical(0x5a, Some('Z')));
}
