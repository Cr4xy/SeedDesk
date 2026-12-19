//! The trusted owner of one chat's interactive guest.
//!
//! This runs in the chat host: outside both provider sandboxes, on the far
//! side of the credentialed portal an agent's tools reach. Nothing here is
//! reachable from a sandbox, and nothing here starts on its own — the worker
//! below exists only because a person's press in the Mutator window created
//! the lease it is bound to, and it ends when that lease does.
//!
//! What it owns is deliberately small and hard: one QEMU process, one shared
//! VM acceptance slot held from before the guest starts until after the
//! process has exited and been reaped, one durable record so a crash cannot
//! leave that slot paid for and nobody using it, and a bounded set of
//! operations. It owns no policy: which phase the chat is in, and whether a
//! call may happen at all, belong to [`crate::vm_lease`].
//!
//! How a SeedDesk guest is booted is not owned here either. That belongs to
//! the acceptance harness, and `tests/vm/vm_substrate.py` is the pure query
//! that hands it over: the QEMU invocation, the provisioned cache identity,
//! the SSH options, and the guest's own installation all come from the same
//! definitions every VM job runs, so an interactive guest and an acceptance
//! guest can never quietly become different machines.

mod calls;
mod display;
mod failure_report;
mod gateway;
mod guest;
mod input;
mod operations;
mod planning;
mod process;
mod request;
mod run_record;
mod slots;
mod worker;

#[allow(unused_imports)]
pub use gateway::{serve_vm_portal, VmGateway, MAX_VM_PORTAL_CONNECTIONS};
#[allow(unused_imports)]
pub use planning::interactive_vm_preflight;
#[cfg(any(test, feature = "test-support"))]
pub use planning::REQUIRED_FAULT_ARTIFACTS;
pub use planning::{artifact_names, artifacts_support_fault_profile, REQUIRED_BASE_ARTIFACTS};
pub use process::now_unix_ms;
#[allow(unused_imports)]
pub use process::without_host_paths;
#[cfg(any(test, feature = "test-support"))]
pub use run_record::VM_STATE_DIRECTORY_NAME;
#[allow(unused_imports)]
pub use run_record::{
    end_orphan_vm, process_start_ticks, read_vm_run_record, reap_orphan_vm, recorded_vm_runs,
    recordless_vm_directories, vm_run_paths, vm_state_directory, VmRunPaths, VmRunRecord,
    RUN_RECORD_SCHEMA,
};
#[allow(unused_imports)]
pub use worker::{VmLifecycleJob, VmWorkJob, VmWorkerConfig, VmWorkerEvent, VmWorkerHandle};
