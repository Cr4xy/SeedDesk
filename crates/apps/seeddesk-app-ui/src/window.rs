//! Values shared by a native shell and its controls.
use smithay_client_toolkit::seat::pointer::PointerEventKind;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(u32);
impl WindowId {
    pub const fn from_serial(serial: u32) -> Self {
        Self(serial)
    }

    /// The process-local serial used by native inventory and service adapters.
    pub const fn serial(self) -> u32 {
        self.0
    }
}

/// The pointer moved while the window holds it still: how far, as the
/// compositor accelerated it and as the device measured it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub dx: f64,
    pub dy: f64,
    pub dx_unaccelerated: f64,
    pub dy_unaccelerated: f64,
}

/// Pointer position in logical pixels and event kind; intentionally omits the surface because the
/// shell passes WindowId separately, allowing TestWindow creation without a compositor.
#[derive(Clone, Debug)]
pub struct PointerEvent {
    pub position: (f64, f64),
    pub kind: PointerEventKind,
}

impl PointerEvent {
    pub fn from_seat(event: &smithay_client_toolkit::seat::pointer::PointerEvent) -> Self {
        Self {
            position: event.position,
            kind: event.kind.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pinch {
    /// The fingers came down with the pointer at `at`, in the window's
    /// logical pixels.
    Began { at: (f64, f64) },
    /// `scale` is total finger separation relative to Began (2.0 = twice as far); `moved` is the
    /// midpoint delta since the previous step, in logical pixels.
    Moved { scale: f64, moved: (f64, f64) },
    /// The fingers were lifted, or `cancelled`: SeedDesk took the pinch back,
    /// and what it did is to be undone.
    Ended { cancelled: bool },
}
