//! Forwards touchpad pinches via pointer-gestures to Application::pinch; because the protocol names
//! only the window a pinch began over and not its coordinates, the shell caches each window's last
//! pointer position.

use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::protocol::wl_pointer::WlPointer;
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, Proxy, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1::{self as zwp_pinch, ZwpPointerGesturePinchV1},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
};

use super::{Application, Shell, WindowId};

pub use seeddesk_app_ui::window::Pinch;

#[derive(Debug)]
pub struct GestureData;

#[derive(Debug, Default)]
pub(super) struct Gestures {
    manager: Option<ZwpPointerGesturesV1>,
    pinch: Option<ZwpPointerGesturePinchV1>,
    pointer: Option<(WindowId, (f64, f64))>,
    pinching: Option<WindowId>,
}

impl Gestures {
    /// Bind the gestures global, where the compositor offers one: a window
    /// still opens on one that does not, and nothing in it pinches.
    pub(super) fn bind<A: Application>(
        globals: &GlobalList,
        queue: &QueueHandle<Shell<A>>,
    ) -> Self {
        Self {
            manager: globals
                .bind::<ZwpPointerGesturesV1, _, _>(queue, 1..=1, GestureData)
                .ok(),
            ..Self::default()
        }
    }

    pub(super) fn acquire<A: Application>(
        &mut self,
        pointer: &WlPointer,
        queue: &QueueHandle<Shell<A>>,
    ) {
        self.release();
        if let Some(manager) = &self.manager {
            self.pinch = Some(manager.get_pinch_gesture(pointer, queue, GestureData));
        }
    }

    pub(super) fn release(&mut self) {
        if let Some(pinch) = self.pinch.take() {
            pinch.destroy();
        }
        self.pointer = None;
        self.pinching = None;
    }

    pub(super) fn pointer_at(&mut self, window: WindowId, position: Option<(f64, f64)>) {
        match position {
            Some(position) => self.pointer = Some((window, position)),
            None => {
                if self.pointer.is_some_and(|(over, _)| over == window) {
                    self.pointer = None;
                }
            }
        }
    }

    /// The step of a pinch one protocol event is, and the window it is for:
    /// nothing for a pinch over no window of this process, or over one the
    /// pointer has not been seen over.
    fn step(&mut self, event: Raw) -> Option<(WindowId, Pinch)> {
        match event {
            Raw::Began { window } => {
                let window = window?;
                let (over, at) = self.pointer?;
                if over != window {
                    self.pinching = None;
                    return None;
                }
                self.pinching = Some(window);
                Some((window, Pinch::Began { at }))
            }
            Raw::Moved { scale, moved } => Some((self.pinching?, Pinch::Moved { scale, moved })),
            Raw::Ended { cancelled } => Some((self.pinching.take()?, Pinch::Ended { cancelled })),
        }
    }
}

/// One pinch event as the protocol says it, with the surface it began over
/// already read as one of this process's windows, or none.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Raw {
    Began { window: Option<WindowId> },
    Moved { scale: f64, moved: (f64, f64) },
    Ended { cancelled: bool },
}

impl<A: Application> Dispatch<ZwpPointerGesturesV1, GestureData> for Shell<A> {
    fn event(
        _: &mut Self,
        _: &ZwpPointerGesturesV1,
        _: <ZwpPointerGesturesV1 as Proxy>::Event,
        _: &GestureData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<A: Application> Dispatch<ZwpPointerGesturePinchV1, GestureData> for Shell<A> {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGesturePinchV1,
        event: zwp_pinch::Event,
        _: &GestureData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let raw = match event {
            zwp_pinch::Event::Begin { surface, .. } => Raw::Began {
                window: state.desk.window_of(&surface),
            },
            zwp_pinch::Event::Update { dx, dy, scale, .. } => Raw::Moved {
                scale,
                moved: (dx, dy),
            },
            zwp_pinch::Event::End { cancelled, .. } => Raw::Ended {
                cancelled: cancelled != 0,
            },
            _ => return,
        };
        let step = state.desk.wire().gestures.step(raw);
        let Some((window, pinch)) = step else {
            return;
        };
        if state.app.pinch(&mut state.desk, window, &pinch) {
            state.desk.redraw(window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(index: u32) -> WindowId {
        WindowId::from_serial(index)
    }

    fn moved(scale: f64, moved: (f64, f64)) -> Raw {
        Raw::Moved { scale, moved }
    }

    #[test]
    fn a_pinch_is_told_to_the_window_it_began_over_where_the_pointer_was() {
        let mut gestures = Gestures::default();
        let begin = Raw::Began {
            window: Some(window(3)),
        };
        assert_eq!(gestures.step(begin), None, "no pointer seen yet");
        gestures.pointer_at(window(3), Some((40.0, 25.0)));
        assert_eq!(
            gestures.step(begin),
            Some((window(3), Pinch::Began { at: (40.0, 25.0) }))
        );
        assert_eq!(
            gestures.step(moved(1.5, (2.0, -1.0))),
            Some((
                window(3),
                Pinch::Moved {
                    scale: 1.5,
                    moved: (2.0, -1.0)
                }
            ))
        );
        assert_eq!(
            gestures.step(Raw::Ended { cancelled: true }),
            Some((window(3), Pinch::Ended { cancelled: true }))
        );
        assert_eq!(
            gestures.step(Raw::Ended { cancelled: false }),
            None,
            "a pinch ends once"
        );
    }

    #[test]
    fn a_pinch_over_no_known_point_is_nobodys() {
        let mut gestures = Gestures::default();
        gestures.pointer_at(window(1), Some((5.0, 5.0)));
        assert_eq!(
            gestures.step(Raw::Began {
                window: Some(window(2))
            }),
            None
        );
        assert_eq!(gestures.step(Raw::Began { window: None }), None);
        gestures.pointer_at(window(1), None);
        assert_eq!(
            gestures.step(Raw::Began {
                window: Some(window(1))
            }),
            None
        );
        assert_eq!(
            gestures.step(moved(2.0, (0.0, 0.0))),
            None,
            "an update with no pinch begun"
        );
    }
}
