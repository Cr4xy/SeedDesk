mod client;
mod codex_configuration;
pub mod codex_fork;
#[cfg(test)]
pub mod codex_fork_tests;
#[cfg(all(not(test), feature = "test-support"))]
pub mod codex_fork_tests {
    pub use super::codex_fork::test_fixtures::*;
}
pub mod gemini_fork;
mod paths;
pub use paths::*;
pub mod setup;
pub use setup::*;
mod delivery;
mod diagnostics;
mod events;
mod identity;
mod instructions;
mod launch;
mod model;
mod process;
mod provider_state;
pub use provider_state::{
    stage_claude_terminal_fork, ProviderState, MAX_CLAUDE_CONVERSATION_BYTES,
};
mod providers;
mod transport;
mod usage;

pub use client::*;
pub use delivery::*;
pub use diagnostics::*;
pub use events::*;
pub use identity::*;
pub use instructions::*;
pub use launch::*;
pub use model::*;
pub use process::*;
pub use providers::*;
pub use transport::*;
pub use usage::*;

#[cfg(test)]
mod tests;
