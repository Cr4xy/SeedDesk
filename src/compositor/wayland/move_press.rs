//! The rest of one press, after its client handed it to the desktop.
use super::*;
use smithay::input::pointer::{
    AxisFrame, ClickGrab, GestureHoldBeginEvent, GestureHoldEndEvent, GrabStartData, PointerGrab,
    PointerInnerHandle,
};

/// Replaces Smithay's implicit grab during window moves so client coordinates don't drift against
/// the press-time origin.
pub(super) struct MovePressGrab {
    /// The press as Smithay's own implicit grab recorded it, kept unchanged so
    /// that a client asking for the same move again is still answered against
    /// the button and surface its press really began on.
    start_data: GrabStartData<WaylandState>,
}

impl PointerGrab<WaylandState> for MovePressGrab {
    fn motion(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        _focus: Option<(
            input_delivery::PointerFocusTarget,
            SmithayPoint<f64, Logical>,
        )>,
        event: &SeatMotionEvent,
    ) {
        // The desktop is carrying the window this pointer is over; no client
        // is being pointed at, including the one whose window it is.
        handle.motion(data, None, event);
    }

    fn relative_motion(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        _focus: Option<(
            input_delivery::PointerFocusTarget,
            SmithayPoint<f64, Logical>,
        )>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, None, event);
    }

    fn button(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &SeatButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() {
            // Passing restore_focus=true returns pointer focus to whatever is underneath, notifying
            // the window's client that the pointer is inside it again.
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
    ) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &SeatGestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &SeatGestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &SeatGestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &SeatGesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &SeatGesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &SeatGesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut WaylandState,
        handle: &mut PointerInnerHandle<'_, WaylandState>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &GrabStartData<WaylandState> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut WaylandState) {}
}

impl WaylandState {
    /// Takes over only an implicit physical-press grab (never a popup or drag-and-drop grab) while
    /// a button is held.
    /// The press must have started on `window` itself, preventing a client from using a press on
    /// another window to move it.
    pub(super) fn take_over_the_move_press(&mut self, window: u64) {
        let pointer = self.pointer.clone();
        let Some((serial, implicit_press, start_data)) = pointer.with_grab(|serial, grab| {
            (
                serial,
                grab.is::<ClickGrab<Self>>(),
                grab.start_data().clone(),
            )
        }) else {
            return;
        };
        let pressed_window = start_data
            .focus
            .as_ref()
            .and_then(|(focus, _)| self.window_drawing(focus));
        if !a_move_takes_over_its_press(implicit_press, pressed_window, window) {
            return;
        }
        // Clearing the focus here is what tells the client it is no longer
        // being pointed at, in the same breath as the press leaves it, rather
        // than at whatever moment the pointer next happens to move.
        pointer.set_grab(self, MovePressGrab { start_data }, serial, Focus::Clear);
    }
}
