//! One axis-aligned box in surface-local pixels, and the arithmetic this
//! window is laid out with.
//!
//! The box itself is `seeddesk-app-drawing`'s, which is also what the shared
//! canvas, the shared text, and the shared inspection vocabulary speak in.
//! This module is the name Bluetooth Control knows it by rather than a second
//! definition of it.

#[allow(unused_imports)]
use crate::pages::bluetooth::model::{
    DevicePresentation as _, KindPresentation as _, SnapshotPresentation as _,
    StatePresentation as _,
};
pub use seeddesk_app_drawing::geom::{whole_pixel, Rect};
