#[cfg(test)]
use std::os::unix::net::UnixListener;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use seeddesk_core::repository_apps::{self, GateScope, GateSelection, PreviewScope};
use seeddesk_core::{
    build_identity::build_id,
    canonical_build::{
        prune_canonical_builds, retain_canonical_build, retain_unchanged_canonical_build,
        retain_ungated_canonical_build, CanonicalBuildProof,
    },
    desktop_protocol::CONTROLLER_BUNDLE_REJECTION_EXIT_CODE,
    lock_diagnostics::{
        clear_lock_provenance_at, publish_lock_context, read_lock_context_at,
        read_lock_provenance_at, CrossProcessLockPurpose, HeldFlock, LockAcquisitionContext,
        LockAttempt, LockMode, LockProvenance,
    },
    sandbox::resolver_binding,
    unix_socket::connect_with_timeout as connect_unix_with_timeout,
};
use seeddesk_workflow::gate_slots::{GATE_LANDING_ENV, SHARED_STATE_ENV, TEST_WORKER_CGROUP_ENV};
#[cfg(test)]
use seeddesk_workflow::merge_manager_protocol::{
    MUTATOR_AGENT_CACHE_DIRECTORY, MUTATOR_BUILD_PROOF_DIRECTORY,
};
use seeddesk_workflow::preview_closure::{
    could_be_a_standing_input, root_code_changes_for_range, root_code_stops_automatic_merges,
    standing_closure_changes_between, RootCodeChanges,
};
use seeddesk_workflow::{gate_outputs, live_gate};
use seeddesk_workflow::{
    merge_manager_protocol::{
        forbidden_proposal_input, ActivityLine, ActivitySource, ActivityStream, ApprovedRange,
        CanonicalState, DependencyApprovalKind, DependencyApprovalQuestion,
        DependencyApprovalRelease, GitOperationKind, IntegrationState, ManagerAction, ManagerEvent,
        ManagerEventKind, ManagerPhase, ManagerRequest, ManagerResponse, ManagerSnapshot,
        ProposalRecord, ProposalRepository, ProposalStatus, RecordedRepairBackend, RepairAccount,
        RepairBackend, RepairChatBinding, RepairModel, RepairRecord, RepairRepository,
        RepairStatus, RepositoryCommit, RepositoryIntegration, RepositoryWorktree,
        RetryableOperationKind, ValidationRecord, MAX_ACTIVITY_LINE_CHARS,
        MAX_MERGE_MANAGER_MESSAGE_BYTES, MAX_RETAINED_ACTIVITY_LINES,
        MERGE_MANAGER_CAPACITY_ERROR_MESSAGE, MERGE_MANAGER_PROTOCOL_VERSION,
        MUTATOR_CHAT_ARCHIVED_SUFFIX, MUTATOR_CHAT_LOG_SCHEMA, MUTATOR_CHAT_LOG_SUFFIX,
        MUTATOR_CHAT_OWNER_LOCK_SUFFIX, MUTATOR_CHAT_PROCESS_LOCK_SUFFIX,
        MUTATOR_CHAT_STORE_DIRECTORY, MUTATOR_CHAT_WORKSPACE_LOCK_SUFFIX,
        MUTATOR_EARLIEST_READABLE_CHAT_LOG_SCHEMA,
    },
    mutator_archive::{
        pending_archive_request, settle_archive_requests, ArchiveRequest,
        MUTATOR_CHAT_DELETING_SUFFIX,
    },
    provider_accounts::DEFAULT_ACCOUNT,
    provider_usage::{
        UsageSnapshot, MAX_USAGE_SNAPSHOT_BYTES, USAGE_SNAPSHOT_NAME, USAGE_SNAPSHOT_SCHEMA,
        USAGE_STORE_DIRECTORY_NAME,
    },
    worktree_storage::{
        mutator_worktree_storage_has_repository_shape, validate_mutator_worktree_storage_marker,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use signal_hook::consts::signal::{SIGINT, SIGTERM};
use uuid::Uuid;

mod activity;
mod asset_repositories;
mod candidate;
mod canonical_generation;
mod canonical_push;
mod child;
mod classification;
mod cli;
mod conflicts;
mod dependency_approvals;
mod dependency_judge;
mod diagnostic_cleanup;
mod failure_context;
mod git;
mod history;
mod integration;
mod integration_recovery;
mod landing;
mod model;
mod ownership;
mod private_terms;
mod proposals;
mod publication;
mod qualification;
mod reconcile;
mod repair;
mod repair_accounts;
mod repair_decisions;
mod repair_models;
mod repositories;
mod sandbox;
mod server;
mod state;
mod storage;
mod toolchain;
mod validation;
mod workspace_cleanup;

use activity::*;
use asset_repositories::*;
use candidate::*;
use canonical_generation::*;
use child::*;
use classification::*;
use cli::*;
use conflicts::*;
use dependency_approvals::*;
use dependency_judge::*;
use failure_context::*;
use git::*;
use history::*;
use integration::*;
use integration_recovery::*;
use landing::*;
use model::*;
use ownership::*;
use private_terms::*;
use proposals::*;
use publication::*;
use qualification::*;
use reconcile::*;
use repair::*;
use repair_accounts::*;
use repair_decisions::*;
use repair_models::*;
use repositories::*;
use sandbox::*;
use server::*;
use state::*;
use storage::*;
use toolchain::*;
use validation::*;
use workspace_cleanup::*;

fn main() {
    // Git starts this program again as an Asset Repository's credential
    // helper when it pushes landed work; it answers before the manager starts.
    let arguments: Vec<String> = env::args().skip(1).collect();
    if let Some(status) = seeddesk_asset_repositories::credentials::helper_main(&arguments) {
        std::process::exit(status);
    }
    if env::args().skip(1).eq(["--seeddesk-build-id"]) {
        println!("{}", build_id());
        return;
    }
    if let Err(error) = run() {
        eprintln!("SeedDesk merge manager failed: {error:#}");
        flush_component_logs();
        std::process::exit(1);
    }
    flush_component_logs();
}

fn flush_component_logs() {
    let watchdog = seeddesk_core::clock::Watchdog::named("merge_manager.component_log_drain");
    let _ = seeddesk_workflow::component_logs::flush_stderr(
        watchdog,
        watchdog.deadline(Duration::from_millis(250)),
    );
}

#[cfg(test)]
mod tests;
