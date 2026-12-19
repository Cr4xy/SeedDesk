//! One Down owns one target until Up/cancel. A data-device grab alone resolves
//! its initiating contact's live drop destination during motion.

use super::*;
use crate::desktop_protocol::{
    DirectInputSource, InputCancelReason, InputRoutingEvent, InputTime, ShellInputPolicy,
    ShellInputTarget, ShellTouchChange, ShellTouchEvent,
};

const MAX_TOUCH_CONTACTS: usize = 128;
pub(super) const LEGACY_TOUCH_DEVICE: u64 = u64::MAX;

#[derive(Default)]
pub(super) struct TouchRouting {
    contacts: BTreeMap<(u64, i32), Contact>,
    next: u32,
    native_frames: std::collections::BTreeSet<u64>,
    frames: Vec<(u64, ShellInputTarget, InputTime)>,
}

#[derive(Clone)]
struct Contact {
    slot: u32,
    target: Target,
    time: InputTime,
}

#[derive(Clone)]
enum Target {
    Shell(ShellInputTarget),
    Client(WlSurface, SmithayPoint<f64, Logical>, f64),
    Blocked,
}

impl Runtime {
    pub(super) fn note_client_contact(
        &mut self,
        surface: WlSurface,
        source: DirectInputSource,
        time: InputTime,
    ) {
        let target = self
            .wayland
            .windows
            .iter()
            .find(|window| window.draws(&surface))
            .map(|window| (window.id, window.client_connection));
        if let Some((window, client_connection)) = target {
            self.dispatch_desktop_event(DesktopEvent::InputRouting {
                input: InputRoutingEvent::ClientContact {
                    window,
                    client_connection,
                    source,
                    time,
                },
            });
        }
    }

    fn shell_touch(
        &mut self,
        device: u64,
        target: ShellInputTarget,
        time: InputTime,
        change: ShellTouchChange,
        press_sequence: Option<u64>,
    ) {
        if let Some(frame) = self
            .input_routing
            .touch
            .frames
            .iter_mut()
            .find(|(source, route, _)| *source == device && *route == target)
        {
            frame.2 = time;
        } else {
            self.input_routing.touch.frames.push((device, target, time));
        }
        self.dispatch_desktop_event(DesktopEvent::InputRouting {
            input: InputRoutingEvent::Touch {
                input: ShellTouchEvent {
                    device,
                    target,
                    time,
                    change,
                    press_sequence,
                },
            },
        });
    }

    fn flush_shell_touch(&mut self, device: Option<u64>, _time: InputTime) {
        let frames = std::mem::take(&mut self.input_routing.touch.frames);
        for (source, target, time) in frames {
            if device.is_none_or(|device| source == device) {
                self.dispatch_desktop_event(DesktopEvent::InputRouting {
                    input: InputRoutingEvent::Touch {
                        input: ShellTouchEvent {
                            device: source,
                            target,
                            time,
                            change: ShellTouchChange::Frame,
                            press_sequence: None,
                        },
                    },
                });
            } else {
                self.input_routing.touch.frames.push((source, target, time));
            }
        }
    }

    pub(super) fn cancel_direct_input(&mut self, device: Option<u64>, reason: InputCancelReason) {
        self.cancel_touches(device, reason);
        self.cancel_tablets(device, reason);
    }

    pub(super) fn cancel_touches(&mut self, device: Option<u64>, reason: InputCancelReason) {
        let time = InputTime {
            epoch: self.wayland.desktop_keyboard.epoch,
            micros: 0,
        };
        let native = self
            .input_routing
            .touch
            .native_frames
            .iter()
            .any(|source| device.is_none_or(|device| *source == device))
            || self
                .input_routing
                .touch
                .contacts
                .iter()
                .any(|((source, _), contact)| {
                    device.is_none_or(|device| *source == device)
                        && matches!(contact.target, Target::Client(..))
                });
        // wl_touch cancels a client gesture as a whole. Retire every native
        // capture the seat cancel terminates, so none can resume on later motion.
        if native {
            let touch = self.wayland.touch.clone();
            touch.cancel(&mut self.wayland);
            self.input_routing.touch.native_frames.clear();
        }
        let keys = self
            .input_routing
            .touch
            .contacts
            .iter()
            .filter_map(|(key, contact)| {
                (device.is_none_or(|device| key.0 == device)
                    || (native && matches!(contact.target, Target::Client(..))))
                .then_some(*key)
            })
            .collect::<Vec<_>>();
        for key in keys {
            let contact = self.input_routing.touch.contacts.remove(&key).unwrap();
            if let Target::Shell(target) = contact.target {
                self.shell_touch(
                    key.0,
                    target,
                    contact.time,
                    ShellTouchChange::Cancel {
                        contact: contact.slot as i32,
                        reason,
                    },
                    None,
                );
            }
        }
        self.flush_shell_touch(device, time);
    }

    pub(super) fn cancel_dead_input_targets(&mut self) {
        let devices = self
            .input_routing
            .touch
            .contacts
            .iter()
            .filter_map(|((device, _), contact)| {
                matches!(&contact.target,Target::Client(surface,_,_) if !surface.is_alive())
                    .then_some(*device)
            })
            .collect::<std::collections::BTreeSet<_>>();
        for device in devices {
            self.cancel_touches(Some(device), InputCancelReason::TargetChanged);
        }
        self.cancel_dead_tablet_targets();
    }

    pub(super) fn cancel_withdrawn_touches(&mut self, policy: &ShellInputPolicy) {
        let keys = self
            .input_routing
            .touch
            .contacts
            .iter()
            .filter_map(|(key, contact)| match contact.target {
                Target::Shell(target @ ShellInputTarget::Region { .. })
                    if !policy.retains(target) =>
                {
                    Some(*key)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        let time = InputTime {
            epoch: self.wayland.desktop_keyboard.epoch,
            micros: 0,
        };
        for key in keys {
            let contact = self.input_routing.touch.contacts.remove(&key).unwrap();
            if let Target::Shell(target) = contact.target {
                self.shell_touch(
                    key.0,
                    target,
                    contact.time,
                    ShellTouchChange::Cancel {
                        contact: contact.slot as i32,
                        reason: InputCancelReason::TargetChanged,
                    },
                    None,
                );
            }
        }
        self.flush_shell_touch(None, time);
    }

    pub(super) fn route_touch(&mut self, device: u64, source_time: InputTime, input: InputMessage) {
        self.refresh_input_routing();
        let touch = self.wayland.touch.clone();
        match input {
            InputMessage::TouchDown {
                slot,
                position,
                time,
                press_sequence,
            } => {
                let key = (device, i32::from(slot));
                if self.input_routing.touch.contacts.contains_key(&key) {
                    self.cancel_touches(Some(device), InputCancelReason::LostContact);
                }
                if self.input_routing.touch.contacts.len() >= MAX_TOUCH_CONTACTS {
                    return;
                }
                let next = if device == LEGACY_TOUCH_DEVICE {
                    u32::try_from(i32::from(slot)).ok()
                } else {
                    self.input_routing
                        .touch
                        .next
                        .checked_add(1)
                        .filter(|slot| *slot <= i32::MAX as u32)
                };
                let Some(next) = next else {
                    return;
                };
                self.input_routing.touch.next = self.input_routing.touch.next.max(next);
                let shell = self.input_routing.shell.target_at(position).or_else(|| {
                    (self.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
                        || self.wayland.desktop_claims_pointer_at(position))
                    .then_some(ShellInputTarget::Scene {
                        epoch: self.input_routing.epoch,
                    })
                });
                let target = if let Some(shell) = shell {
                    Target::Shell(shell)
                } else {
                    let focus = self.wayland.touch_focus_at(position);
                    let parent = self.wayland.window_overlay_at(position).or_else(|| {
                        focus.as_ref().and_then(|(surface, _)| {
                            self.wayland
                                .windows
                                .iter()
                                .find(|window| window.draws(surface))
                                .map(|window| window.id)
                        })
                    });
                    if parent.is_some_and(|window| self.wayland.pause_window_control_at(window)) {
                        Target::Blocked
                    } else {
                        focus.map_or(
                            Target::Shell(ShellInputTarget::Scene {
                                epoch: self.input_routing.epoch,
                            }),
                            |(surface, origin)| {
                                let focus = self
                                    .wayland
                                    .seat_pointer_focus(position, (surface.clone(), origin));
                                Target::Client(
                                    surface,
                                    SmithayPoint::from(focus.origin),
                                    focus.scale,
                                )
                            },
                        )
                    }
                };
                self.input_routing.touch.contacts.insert(
                    key,
                    Contact {
                        slot: next,
                        target: target.clone(),
                        time: source_time,
                    },
                );
                match target {
                    Target::Shell(target) => {
                        // A touch the desktop's own shell takes reaches no
                        // client, and is the latest touch all the same.
                        forget_seat_press(&self.wayland.seat, PressSource::Touch);
                        self.shell_touch(
                            device,
                            target,
                            source_time,
                            ShellTouchChange::Down {
                                contact: next as i32,
                                position,
                            },
                            Some(press_sequence),
                        )
                    }
                    Target::Client(surface, origin, scale) => {
                        self.input_routing.touch.native_frames.insert(device);
                        let serial = SERIAL_COUNTER.next_serial();
                        // Seat records the touch with its target client (which an already-down
                        // touch may override over the surface underneath); if a grab keeps it, it
                        // remains the latest touch reaching no client.
                        forget_seat_press(&self.wayland.seat, PressSource::Touch);
                        touch.down(
                            &mut self.wayland,
                            Some((surface.clone(), origin)),
                            &SeatTouchDownEvent {
                                slot: Some(next).into(),
                                location: (
                                    origin.x + (position.x - origin.x) / scale,
                                    origin.y + (position.y - origin.y) / scale,
                                )
                                    .into(),
                                serial,
                                time,
                            },
                        );
                        self.wayland
                            .remember_physical_user_intent(serial, surface.clone(), None);
                        self.note_client_contact(
                            surface,
                            DirectInputSource::Touch {
                                device,
                                contact: next as i32,
                            },
                            source_time,
                        );
                    }
                    Target::Blocked => {}
                }
            }
            InputMessage::TouchMotion {
                slot,
                position,
                time,
            } => {
                let Some(contact) = self
                    .input_routing
                    .touch
                    .contacts
                    .get_mut(&(device, i32::from(slot)))
                else {
                    return;
                };
                contact.time = source_time;
                let contact = contact.clone();
                match contact.target {
                    Target::Shell(target) => self.shell_touch(
                        device,
                        target,
                        source_time,
                        ShellTouchChange::Motion {
                            contact: contact.slot as i32,
                            position,
                        },
                        None,
                    ),
                    Target::Client(surface, origin, scale) if surface.is_alive() => {
                        self.input_routing.touch.native_frames.insert(device);
                        let (focus, location) = if self
                            .wayland
                            .touch_drag_owns_contact(Some(contact.slot).into())
                        {
                            // DnD consumes the hit's delivery origin against
                            // global motion, just as a pointer drag does. The
                            // stored contact still belongs to its Down target.
                            (
                                self.wayland.touch_focus_at(position),
                                (position.x, position.y).into(),
                            )
                        } else {
                            (
                                Some((surface, origin)),
                                (
                                    origin.x + (position.x - origin.x) / scale,
                                    origin.y + (position.y - origin.y) / scale,
                                )
                                    .into(),
                            )
                        };
                        touch.motion(
                            &mut self.wayland,
                            focus,
                            &SeatTouchMotionEvent {
                                slot: Some(contact.slot).into(),
                                location,
                                time,
                            },
                        );
                    }
                    Target::Client(..) => {
                        self.cancel_touches(Some(device), InputCancelReason::TargetChanged)
                    }
                    Target::Blocked => {}
                }
            }
            InputMessage::TouchUp { slot, time } => {
                let Some(contact) = self
                    .input_routing
                    .touch
                    .contacts
                    .remove(&(device, i32::from(slot)))
                else {
                    return;
                };
                match contact.target {
                    Target::Shell(target) => self.shell_touch(
                        device,
                        target,
                        source_time,
                        ShellTouchChange::Up {
                            contact: contact.slot as i32,
                        },
                        None,
                    ),
                    Target::Client(..) => {
                        self.input_routing.touch.native_frames.insert(device);
                        touch.up(
                            &mut self.wayland,
                            &SeatTouchUpEvent {
                                slot: Some(contact.slot).into(),
                                serial: SERIAL_COUNTER.next_serial(),
                                time,
                            },
                        );
                        if !self.wayland.pending_client_events.is_empty() {
                            self.forward_client_events();
                        }
                    }
                    Target::Blocked => {}
                }
            }
            InputMessage::TouchCancel => {
                self.cancel_touches(Some(device), InputCancelReason::LostContact);
                if !self.wayland.pending_client_events.is_empty() {
                    self.forward_client_events();
                }
            }
            InputMessage::TouchFrame => {
                touch.frame(&mut self.wayland);
                self.input_routing.touch.native_frames.clear();
                self.flush_shell_touch(Some(device), source_time);
            }
            _ => {} // A source wrapper cannot inject unrelated input.
        }
    }
}
