//! Which press a menu may name to take a seat's keyboard and pointer.
//!
//! An explicit popup grab sends every key the person types to the menu's
//! client until the menu closes. A client may therefore only take one in
//! answer to something the person did to it: the menu has to nest inside the
//! grab that client already holds, or name the latest press a device of that
//! seat delivered to one of the client's own surfaces. Any other grab, from a
//! client in the background naming whatever serial it likes, is refused and
//! its menu dismissed, so typing goes on reaching the window it was going to.
//!
//! This is the rule GNOME's compositor applies (`meta_wayland_seat_can_popup`),
//! which every toolkit already lives with. It has no time limit: GTK 3 opens
//! the next menu of a menu bar the pointer drifts onto with the serial of the
//! click that opened the first one, however long ago that was. Each kind of
//! device keeps its own latest press for the same reason, since keys pressed
//! inside the first menu do not change the press the toolkit names. A key's
//! press and release are kept apart too: a menu opened by a key press asks
//! for its grab after the key has usually come back up already.
use super::*;
use std::cell::RefCell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PressSource {
    Pointer,
    KeyDown,
    KeyUp,
    Touch,
    /// A tablet tool's tip touching down, or one of its buttons going down.
    Tablet,
}

/// The latest press each kind of device on one seat made, with the client it
/// was delivered to, or `None` for a press no client received. Kept in the
/// seat's own data, so every seat answers for its own devices.
#[derive(Debug, Default)]
struct SeatPresses([Option<(Serial, Option<ClientId>)>; 5]);

impl SeatPresses {
    fn slot(source: PressSource) -> usize {
        match source {
            PressSource::Pointer => 0,
            PressSource::KeyDown => 1,
            PressSource::KeyUp => 2,
            PressSource::Touch => 3,
            PressSource::Tablet => 4,
        }
    }
}

pub(super) fn key_press_source(state: KeyState) -> PressSource {
    match state {
        KeyState::Pressed => PressSource::KeyDown,
        KeyState::Released => PressSource::KeyUp,
    }
}

/// Records that `seat` delivered the press `serial` from a `source` device to
/// `recipient`, or to no client when `recipient` is `None`. It replaces that
/// device's earlier press: only the latest one can open a menu.
pub(super) fn note_seat_press(
    seat: &Seat<WaylandState>,
    source: PressSource,
    serial: Serial,
    recipient: Option<&WlSurface>,
) {
    let data = seat.user_data();
    data.insert_if_missing(|| RefCell::new(SeatPresses::default()));
    let Some(presses) = data.get::<RefCell<SeatPresses>>() else {
        return;
    };
    presses.borrow_mut().0[SeatPresses::slot(source)] = Some((
        serial,
        recipient
            .and_then(Resource::client)
            .map(|client| client.id()),
    ));
}

/// Records that the latest press of a `source` device on `seat` reached no
/// client, so no earlier press of that device can open a menu any more.
pub(super) fn forget_seat_press(seat: &Seat<WaylandState>, source: PressSource) {
    if let Some(presses) = seat.user_data().get::<RefCell<SeatPresses>>() {
        presses.borrow_mut().0[SeatPresses::slot(source)] = None;
    }
}

pub(super) fn popup_grab_authorized(
    popups: &PopupManager,
    seat: &Seat<WaylandState>,
    popup: &PopupSurface,
    serial: Serial,
) -> bool {
    // A submenu opened from the menu holding the grab nests inside it. Its
    // parent is the client's own object, so the grab is that client's too.
    // A menu the desktop dismissed holds no grab for anything to nest in.
    let parent = popup.get_parent_surface();
    if popups
        .grabbing_popup(seat)
        .is_some_and(|grabbing| Some(grabbing.wl_surface()) == parent.as_ref())
    {
        return true;
    }
    let Some(client) = popup.wl_surface().client().map(|client| client.id()) else {
        return false;
    };
    seat.user_data()
        .get::<RefCell<SeatPresses>>()
        .is_some_and(|presses| {
            presses
                .borrow()
                .0
                .iter()
                .flatten()
                .any(|(pressed, recipient)| {
                    *pressed == serial && recipient.as_ref() == Some(&client)
                })
        })
}

/// The latest explicit popup grab a seat granted, kept in the seat's own data
/// so a grab on any seat can be ended the way it was installed.
struct SeatPopupGrab(RefCell<Option<smithay::desktop::PopupGrab<WaylandState>>>);

pub(super) fn keep_seat_popup_grab(
    seat: &Seat<WaylandState>,
    grab: &smithay::desktop::PopupGrab<WaylandState>,
) {
    let data = seat.user_data();
    data.insert_if_missing(|| SeatPopupGrab(RefCell::new(None)));
    if let Some(kept) = data.get::<SeatPopupGrab>() {
        *kept.0.borrow_mut() = Some(grab.clone());
    }
}

impl WaylandState {
    /// Retires desktop-dismissed popup grabs on `seat`: returns keyboard focus to any remaining
    /// parent menu, or ends both popup keyboard/pointer grabs and restores prior focus when the
    /// whole chain is gone.
    pub(super) fn retire_dismissed_popup_grab(&mut self, seat: &Seat<WaylandState>) {
        if !self.popups.retire_dismissed_grabs(seat) {
            return;
        }
        let Some(grab) = seat
            .user_data()
            .get::<SeatPopupGrab>()
            .and_then(|kept| kept.0.borrow().clone())
        else {
            return;
        };
        let keyboard = seat.get_keyboard();
        let serial = SERIAL_COUNTER.next_serial();
        if self.popups.grabbing_popup(seat).is_some() {
            if let Some(keyboard) = keyboard {
                keyboard.set_focus(self, grab.current_grab(), serial);
            }
            return;
        }
        let installed = grab.serial();
        let nested = grab.previous_serial().unwrap_or(installed);
        // Ending the pointer grab ends the keyboard grab installed with it
        // and hands the keyboard back to the menu's window.
        if let Some(pointer) = seat.get_pointer() {
            if pointer.has_grab(installed) || pointer.has_grab(nested) {
                pointer.unset_grab(self, serial, 0);
            }
        }
        if let Some(keyboard) = keyboard {
            if keyboard.has_grab(installed) || keyboard.has_grab(nested) {
                keyboard.unset_grab(self);
                keyboard.set_focus(self, grab.current_grab(), serial);
            }
        }
        if let Some(kept) = seat.user_data().get::<SeatPopupGrab>() {
            kept.0.borrow_mut().take();
        }
        if seat == &self.seat {
            self.physical_popup_grab = None;
            // As when a menu closes: the focus the generation chose, which
            // the grab held off, and what the pointer now stands on.
            let focused_window = self.focused_window;
            self.synchronize_window_focus(focused_window);
            self.synchronize_pointer_focus(0, PointerRouteChange::DesktopMoved);
        }
    }
}
