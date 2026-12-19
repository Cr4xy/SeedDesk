//! One axis-aligned box in surface-local pixels, and the arithmetic this
//! window is laid out with.
//!
//! The box itself is `seeddesk-app-drawing`'s, which is also what the shared
//! canvas, the shared text, and the shared inspection vocabulary speak in.
//! This module is the name Network Control knows it by rather than a second
//! definition of it.

pub use seeddesk_app_drawing::geom::Rect;
