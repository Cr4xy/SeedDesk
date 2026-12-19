//! An optional declarative layout layer for CPU-drawn app windows.
//!
//! A window built by hand keeps four copies of its shape: a layout module
//! working out rectangles, a painter drawing into them, a hit test asking
//! which one holds the pointer, and a Point at... and inventory provider
//! describing them again. This crate lets an app describe a part of its
//! window once, as a [`Tree`] of containers and shared controls keyed by the
//! app's own identities, and derives all four from it:
//!
//! - **Layout** ([`Tree::place`]): rows, columns, stacks, padding, wrapping
//!   rows, vertical scrolls and split panes share the room out by
//!   [`Length::Fixed`], [`Length::Hug`] and weighted [`Length::Fill`], within
//!   each node's minimum and maximum. The pass is deterministic, linear in the
//!   tree and allocates only per container, so it fits a frame at any refresh
//!   rate.
//! - **Painting** ([`Tree::paint`]): through the shared canvas, text face and
//!   controls, so high contrast, hover tints and
//!   copyable visible text come with it unchanged. Control text is marked as
//!   the control's; field contents stay unrecorded.
//! - **Hit testing and focus** ([`Tree::hit`], [`Tree::next_focus`]): the
//!   same rectangles the painter used, clipped by every scroll they stand in,
//!   answered by the app's identity, never by an index. [`Controls`] adds the
//!   shared press-by-identity grab and moved-control protection for windows
//!   that want them.
//! - **Semantics** ([`Tree::inspect`], [`Tree::probes`],
//!   [`Tree::interaction`], [`Tree::identify`]): Point at... levels and the
//!   bounded inventory, from which the shell builds AT-SPI and app-call
//!   presses, read the same placed tree.
//!
//! Nothing here is required. A [`Tree::custom`] node reserves a place of any
//! size anywhere in the tree; the app receives its placed rectangle through
//! [`Host::paint_custom`] and [`Host::inspect_custom`] (and [`Tree::rect`]) and
//! draws, hit-tests and describes whatever it likes there: a canvas, a video,
//! a grid of its own. Windows that draw everything themselves stay as they are.

mod controls;
mod hit;
mod host;
mod inspect;
mod paint;
mod place;
mod tree;

pub use controls::Controls;
pub use hit::HIT_TEST;
pub use host::Host;
pub use paint::{
    BUTTON_DRAW, CHECK_DRAW, FIELD_DRAW, LABEL_DRAW, PANEL_DRAW, PARAGRAPH_DRAW, SCROLLBAR_DRAW,
    SWITCH_DRAW,
};
pub use tree::{Cross, Handle, Insets, Length, Main, Tree, Words};

#[cfg(test)]
mod tests;
