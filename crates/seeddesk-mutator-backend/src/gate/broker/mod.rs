pub(super) mod canonical_watch;
mod footage_base;
pub mod fresh_install;
pub(super) mod inspection;
pub mod parking;
pub use inspection::{GateInspectionRequest, GateInspector};
pub(super) mod operation;
#[cfg(any(test, feature = "test-support"))]
mod preparation_hold;
#[cfg(any(test, feature = "test-support"))]
pub use preparation_hold::HeldGatePreparation;
pub(super) mod repository_watch;
mod scan_slot;
pub(super) mod server;
pub(super) mod shared_vm;
pub(super) mod state;

// Keep every broker operation available through the historical façade even
// when a particular non-test build has no in-crate caller.
#[allow(unused_imports)]
pub use operation::*;
pub use server::*;
pub use state::*;
