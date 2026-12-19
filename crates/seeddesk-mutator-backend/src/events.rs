//! In-process invalidations backed by `seeddesk-mutator-paint::events` so all
//! Mutator crates share one process-global `Signal`.
pub mod children;
pub mod store;

pub use seeddesk_mutator_paint::events::{mpsc, notify, subscribe};

#[cfg(test)]
mod tests;
