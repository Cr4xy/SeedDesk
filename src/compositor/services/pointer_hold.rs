//! Pointer buttons the desktop keeps, the pointer held still for programs,
//! scrolls the desktop makes, clicks it hands back, and the pointer it
//! borrows from a program holding it.
//!
//! A generation declares which mouse buttons are its own and whether the
//! pointer is held for a window, asks for scrolls, and gives back a click it
//! kept; the broker carries all four out here. Every decision about when and
//! why is the generation's. What is the broker's is the part only the owner
//! of the seat can do: keep a press from the client under the pointer, keep
//! that client's idea of where the pointer stands from moving, hand a client a
//! scroll nobody's hand made, and hand it later a click a hand did make.
//!
//! Scrolling by dragging away from where a button went down is the gesture
//! these exist for: a claimed middle button starts it, the hold keeps every
//! scroll on what was under that place however far the pointer travels, the
//! scrolls are the gesture itself, and a press that never travelled was a
//! click, which goes back to the program it was over. Nothing here knows that.
use super::*;
use crate::desktop_protocol::{valid_scroll_step, PointerHold};
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;

/// Use Continuous axis source so toolkits apply pixel deltas without wheel steps or stop momentum.
fn scroll_frame(horizontal: f64, vertical: f64, time: u32) -> AxisFrame {
    AxisFrame::new(time)
        .source(AxisSource::Continuous)
        .value(Axis::Horizontal, horizontal)
        .value(Axis::Vertical, vertical)
}

fn seat_time() -> u32 {
    SmithayTime::<Monotonic>::from(crate::clock::behaviour_monotonic()).as_millis()
}

/// The last press a claimed button made over a program's window, which the
/// seat kept from that program and the desktop may yet hand back to it as a
/// click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeptPointerClick {
    pub(super) button: u32,
    pub(super) window: u64,
    /// Whether the release that ended the press has been kept as well, which
    /// is what makes the two a click.
    pub(super) released: bool,
}

impl WaylandState {
    /// Adopts desktop button claims and hold state; ending a hold immediately routes pointer
    /// catch-up as motion so clients update without waiting for another move, and no program holds
    /// the ending click.
    pub(super) fn declare_pointer_claims(
        &mut self,
        claimed_buttons: &[u32],
        hold: Option<PointerHold>,
    ) {
        claimed_buttons.clone_into(&mut self.claimed_pointer_buttons);
        let released = self.pointer_hold.is_some() && self.pointer_hold != hold;
        self.pointer_hold = hold;
        if released {
            self.synchronize_pointer_focus(seat_time(), PointerRouteChange::PointerMoved);
        }
    }

    /// Lets go of a held pointer without the generation asking, for a
    /// session the curtain is about to cover: nothing a held gesture does may
    /// carry on behind it.
    pub(super) fn release_pointer_hold(&mut self) {
        let claimed = std::mem::take(&mut self.claimed_pointer_buttons);
        self.declare_pointer_claims(&claimed, None);
        self.kept_pointer_click = None;
        // A pointer borrowed from a program goes back to it as well: the
        // curtain takes it from that program in its own way, and nothing the
        // desktop was pointing at with it is still standing.
        self.pointer_borrowed = false;
    }

    /// Whether the desktop is borrowing the pointer from whatever program
    /// holds it: declared by the generation, and only while the generation
    /// stands, because a failed one could never give it back.
    pub(super) fn pointer_borrowed(&self) -> bool {
        self.pointer_borrowed && self.pointer_claims_answered()
    }

    /// Whether a program's hold on the pointer is lent to the desktop right
    /// now: the hand moves the pointer, and the program holding it must be
    /// told nothing of anything the hand does until it is given back.
    pub(super) fn pointer_lent(&self) -> bool {
        self.granted_pointer_constraint
            .as_ref()
            .is_some_and(|granted| granted.lent_from.is_some())
    }

    /// Whether pointer input at `point` belongs to the desktop rather than to
    /// any program: the shell's modal scene claims it there, or the pointer
    /// is lent, which claims it wherever it stands.
    pub(super) fn desktop_claims_pointer_at(&self, point: crate::model::Point) -> bool {
        if self.local_input_popup_at(point).is_some() {
            return false;
        }
        self.pointer_lent()
            || modal_pointer_claim_at(
                self.desktop_appearance.scene_plane,
                &self.desktop_scene,
                &self.desktop_scene_rasters,
                point,
            )
    }

    /// Claims hold only while no desktop error occurred; honoring claims of a failed generation
    /// would swallow buttons or holds until desktop restart.
    pub(super) fn pointer_claims_answered(&self) -> bool {
        self.desktop_error.is_none()
    }

    /// True when programs must not see pointer motion: either a lent hold or an active hold whose
    /// named window currently holds the pointer.
    pub(super) fn pointer_route_held(&self) -> bool {
        self.pointer_lent()
            || (self.pointer_claims_answered()
                && self
                    .pointer_hold
                    .is_some_and(|hold| self.pointer_focused_window() == Some(hold.window)))
    }

    /// Whether a press of `button` is the desktop's rather than any program's:
    /// a button the desktop claimed, or any button at all while it holds the
    /// pointer, so that the click ending a held gesture reaches no program.
    pub(super) fn desktop_claims_pointer_button(&self, button: u32) -> bool {
        self.pointer_claims_answered()
            && (self.pointer_hold.is_some() || self.claimed_pointer_buttons.contains(&button))
    }

    /// Records a kept press/release for possible hand-back; every new press overwrites prior state
    /// so a delayed hand-back cannot deliver an older click out of order with later input.
    pub(super) fn note_kept_pointer_button(
        &mut self,
        button: u32,
        pressed: bool,
        kept_from: Option<u64>,
        kept: bool,
    ) {
        if pressed {
            self.kept_pointer_click = kept_from.map(|window| KeptPointerClick {
                button,
                window,
                released: false,
            });
            return;
        }
        let Some(click) = self.kept_pointer_click.as_mut() else {
            return;
        };
        if click.button == button && !click.released {
            if kept {
                click.released = true;
            } else {
                self.kept_pointer_click = None;
            }
        }
    }

    pub(super) fn desktop_claims_swipe(&self, fingers: u32) -> bool {
        self.pointer_claims_answered() && self.claimed_swipe_fingers.contains(&fingers)
    }

    /// Whether a press of `button` over a program's window is kept by the
    /// desktop's claim on that button, rather than only by a held pointer:
    /// the one kind of kept press the desktop may hand back.
    pub(super) fn desktop_keeps_pointer_button(&self, button: u32) -> bool {
        self.pointer_claims_answered() && self.claimed_pointer_buttons.contains(&button)
    }

    /// Delivers a single kept press-and-release once to the focused surface as a seat click for
    /// DesktopAction::ReturnPointerClick; mismatches with the last kept user click are dropped.
    pub(super) fn return_pointer_click(&mut self, window: u64, button: u32) {
        let kept = self.kept_pointer_click.take();
        if kept
            != Some(KeptPointerClick {
                button,
                window,
                released: true,
            })
        {
            // A press since — the hand is quicker than the desktop's answer —
            // or a desktop naming a click the seat never kept.
            debug!(
                event = "pointer_click_return_dropped",
                window,
                button,
                reason = "no such kept click"
            );
            return;
        }
        // A click lands where its program last saw the pointer, and a pointer
        // that has since gone elsewhere would click something the press was
        // never made on.
        if self.pointer_focused_window() != Some(window) {
            debug!(
                event = "pointer_click_return_dropped",
                window,
                button,
                reason = "pointer elsewhere"
            );
            return;
        }
        self.flush_pending_pointer_motion(true);
        let pointer = self.pointer.clone();
        let Some(focus) = pointer.current_focus() else {
            return;
        };
        let surface: WlSurface = focus.clone().into();
        let gesture = PhysicalGesture::PointerButton(button);
        let time = seat_time();
        let press = SERIAL_COUNTER.next_serial();
        note_input_delivered(&focus.0, InputKind::Discrete);
        forget_seat_press(&self.seat, PressSource::Pointer);
        pointer.button(
            self,
            &SeatButtonEvent {
                serial: press,
                time,
                button,
                state: ButtonState::Pressed,
            },
        );
        pointer.frame(self);
        // A hand made this click, on this surface, as surely as one the seat
        // delivered as it happened: it is evidence of intent like that one.
        self.remember_physical_user_intent(press, surface.clone(), Some(gesture));
        self.end_physical_user_intent(gesture, Some(press.into()), &surface, true);
        pointer.button(
            self,
            &SeatButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                button,
                state: ButtonState::Released,
            },
        );
        pointer.frame(self);
        // A click can dismiss a popup grab, which leaves the pointer focused
        // on nothing until something re-reads what it stands on.
        if self.pointer.current_focus().is_none() || self.pressed_pointer_buttons.is_empty() {
            self.synchronize_pointer_focus(time, PointerRouteChange::DesktopMoved);
        }
    }

    pub(super) fn scroll_window(&mut self, window: u64, horizontal: f64, vertical: f64) {
        if !valid_scroll_step(horizontal, vertical) {
            warn!(
                event = "desktop_action_rejected",
                action = "scroll_window",
                "the desktop asked for a scroll step that is unbounded or moves nowhere"
            );
            return;
        }
        // Only the window the pointer is on: a scroll is applied where its
        // program last saw the pointer, and a pointer that has since gone
        // elsewhere would scroll something the desktop never named.
        if self.pointer_focused_window() != Some(window) {
            debug!(
                event = "window_scroll_dropped",
                window,
                reason = "pointer elsewhere"
            );
            return;
        }
        // A button has no position of its own and neither has a scroll: its
        // place is the last one the program heard of.
        self.flush_pending_pointer_motion(true);
        let pointer = self.pointer.clone();
        pointer.axis(self, scroll_frame(horizontal, vertical, seat_time()));
        pointer.frame(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A desktop scroll is a continuous one carrying exactly the step asked
    /// for: no wheel steps a client would count twice, and no stop a client
    /// would start momentum from.
    #[test]
    fn a_scroll_step_is_one_continuous_frame_of_exactly_that_step() {
        let frame = scroll_frame(-3.0, 12.5, 7);
        assert_eq!(frame.source, Some(AxisSource::Continuous));
        assert_eq!(frame.axis, (-3.0, 12.5));
        assert_eq!(frame.stop, (false, false));
        assert_eq!(frame.v120, None);
        assert_eq!(frame.time, 7);
    }
}
