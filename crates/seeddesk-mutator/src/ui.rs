//! Pure layout and drawing: no I/O, no IPC, and no imports from host,
//! store or gate.

pub(crate) mod paint;
#[cfg(test)]
mod paint_integration_tests;
pub(crate) mod review;
pub(crate) mod skins;
pub(crate) mod theme;
pub(crate) mod transcript;
pub(crate) mod view;
