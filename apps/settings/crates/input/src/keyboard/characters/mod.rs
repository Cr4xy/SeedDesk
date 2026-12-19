//! Deliberate, local Unicode name lookup; construction loads nothing, the model owns data and Copy,
//! and search pages are in scalar order.

mod adapter;
mod data;
mod model;
mod worker;

pub use data::{AliasKind, Character, Scalar};
pub use model::{CopyFailure, CopyState, Model, State};

#[cfg(test)]
pub use data::UNICODE_VERSION;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod ui_tests;
