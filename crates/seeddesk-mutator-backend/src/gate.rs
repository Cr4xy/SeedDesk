//! Mutator gate façade.
//!
//! The implementation lives in cohesive domain modules while this file keeps
//! the crate-wide compatibility surface used by `main.rs` and its siblings.

mod artifacts;
mod broker;
mod candidate;
mod canonical_reload;
mod closure;
pub mod diagnostic_inputs;
mod environment;
mod failure_diagnostics;
mod flake;
mod focused_source;
mod handoff;
mod live;
mod offer;
mod output_log;
mod preview;
mod process;
mod protocol;
mod scope;
mod stamp;
pub mod theme_preview;
mod timing;
mod xserver;

pub use artifacts::*;
pub use broker::*;
pub use candidate::*;
pub use canonical_reload::*;
pub use closure::*;
pub use environment::*;
pub use failure_diagnostics::*;
pub use flake::*;
pub use handoff::*;
pub use live::*;
pub use offer::*;
pub use output_log::*;
pub use preview::*;
pub use process::*;
pub use protocol::*;
pub use scope::*;
pub use stamp::*;
pub use xserver::*;

#[cfg(test)]
mod tests;
