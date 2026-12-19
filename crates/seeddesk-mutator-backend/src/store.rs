//! Durable repository-scoped storage for Mutator chats and settings.
//!
//! This facade preserves the crate-visible store API while the implementation
//! is organized by the state and transaction boundary each module owns.

mod catalog;
mod chat_links;
mod children;
mod coordinator;
mod core;
mod done;
mod gate_wait;
mod keep_going;
mod landing_wait;
mod launch_restart;
mod locks;
mod metadata;
mod notices;
mod path_access;
mod placement;
mod plan;
mod prepared;
mod provider;
mod provider_tools;
mod quarantine;
mod question_routing;
mod release_check_wait;
mod restart_notice;
mod restart_wait;
mod sanitize;
mod settings;
mod sidecar;
mod spend;
mod subagent_limits;
mod suspension;
mod transactions;
mod transcript;
mod worktrees;

pub use catalog::*;
pub use children::*;
pub use coordinator::*;
pub use core::*;
pub use keep_going::*;
pub use launch_restart::*;
pub use locks::*;
pub(crate) use locks::{
    acquire_private_flock, try_acquire_private_flock, PrivateFlockGuard, PrivateFlockSpec,
    PrivateLockPurpose,
};
pub use metadata::*;
pub use notices::*;
pub use path_access::*;
pub use placement::CHAT_WORKTREE_USAGE_SUFFIX;
pub use plan::*;
pub use prepared::*;
pub use provider::*;
pub use provider_tools::*;
pub use quarantine::*;
pub use restart_notice::*;
pub use sanitize::*;
pub use settings::*;
pub use sidecar::*;
pub use spend::*;
pub use subagent_limits::*;
#[cfg(test)]
pub use suspension::tests::{gate as test_saved_gate_wait, landing as test_saved_landing_wait};
pub use suspension::*;
pub use transactions::*;
pub use transcript::*;
pub use worktrees::*;
