//! Private worktree lifecycle facade: keeps submodules private by ownership boundary while
//! preserving flat crate-visible re-exports for existing consumers.

mod allowlist;
mod app_worktrees;
mod assembly;
mod assessment;
mod beneath;
mod browser;
mod chat_branch;
mod cleanup;
mod command;
mod copy;
mod directory;
mod environment;
mod gate_checkout;
mod git;
mod landed_elsewhere;
mod lifecycle;
mod merge;
mod model;
mod operation_state;
mod paths;
mod private_terms;
mod references;
mod sandbox;
mod storage;
mod vm_lab_sandbox;

/// Exercise the real launch-time evidence view from cross-domain regressions.
#[cfg(any(test, feature = "test-support"))]
pub fn test_sync_agent_chat_view(
    shared: &std::path::Path,
    paths: &[std::path::PathBuf],
) -> anyhow::Result<std::path::PathBuf> {
    storage::sync_agent_chat_view(shared, paths)
}

/// Inspect the agent-visible chat log paths from cross-domain regressions.
#[cfg(any(test, feature = "test-support"))]
pub fn test_agent_chat_log_paths(
    shared: &std::path::Path,
) -> anyhow::Result<(std::path::PathBuf, Vec<std::path::PathBuf>)> {
    storage::agent_chat_log_paths(shared)
}

#[cfg(any(test, feature = "test-support"))]
pub use allowlist::rust_inputs;
pub use allowlist::rust_inputs_following_checkout;

pub(crate) use allowlist::CERTIFICATE_VARIABLES;
#[cfg(any(test, feature = "test-support"))]
pub use app_worktrees::read_asset_repositories_under_for_test;
pub use app_worktrees::{
    app_heads_by_repository, app_worktree_starts, archived_app_worktrees_may_remain,
    asset_repository_locations, committed_app_work, configured_app_worktree_requests,
    configured_asset_repositories, gated_app_work_clause, is_unborn_start,
    repair_app_worktree_starts, resolve_asset_repository, AppWorktree, AppWorktreeWork,
    AssetRepository,
};
pub use assembly::{chat_sandbox_assembly_main, CHAT_SANDBOX_ASSEMBLY_ARGUMENT};
pub use assessment::CheckoutGit;
pub use assessment::{
    base_after_a_lost_recorded_base, chat_preview_scope, chat_preview_scope_of,
    checkouts_hold_uncommitted_work, count_base_advance, desktop_protocol_compatibility_at,
    preview_since, repository_apps_beside_generation, repository_preview_ids,
    without_preview_of_new_admissions, BaseAdvance, HotReloadEligibility, SeedDeskRange,
    WorkspaceAssessment, WorkspacePosition,
};
pub use beneath::{checkout_text, in_the_way, Create, EntryKind, HeldDirectory};
pub use chat_branch::{
    chat_checkout_departures, require_chat_checkouts_on_branch, return_chat_checkouts,
    CheckoutDeparture,
};
#[cfg(any(test, feature = "test-support"))]
pub use cleanup::{
    delete_empty_archived_chat, remove_archived_chat_workspace, ArchivedWorkspaceRemoval,
};
pub use cleanup::{
    reclaim_archived_chat, remove_chat_agent_cache, ArchivedChatReclaim, WorkspaceCleanupOutcome,
    WorkspaceCleanupResult, EMPTY_CHAT_STOPPED_MESSAGE,
};
pub(crate) use command::auxiliary_lease_descriptors;
pub use command::{
    bounded_command_output, bounded_command_output_with_own_proc, capture_command_with_input,
    capture_command_with_input_and_own_proc, command_bytes_with_input, command_failure,
    command_stdout_until, command_stdout_with_input, command_stdout_with_own_proc,
    command_stdout_with_timeout, command_stdout_with_timeout_and_descriptors,
    isolated_auxiliary_command, require_trusted_sandbox_executable, run_quiet_command_with_timeout,
    set_nonblocking, spawn_bounded_command_reader, stdin_line_batches, streaming_command_bytes,
    streaming_command_bytes_with_input, streaming_command_stdout,
    streaming_command_stdout_with_input, AuxiliaryDescriptors, BoundedCommandReader,
    CapturedCommandOutput, CommandCaptureFailure, CommandCapturePolicy,
    MAX_AUXILIARY_COMMAND_INPUT_BYTES, MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
};
pub use copy::{
    open_pinned_workspace_directory, read_pinned_workspace_directory, workspace_entry_name,
    WorkspaceEntrySnapshot,
};
#[cfg(test)]
pub(crate) use environment::AGENT_HOME_INPUTS;
pub use environment::{
    agent_home_directory, crate_standing_table_directory, dependency_record_cache_directory,
    merge_manager_executable, readable_agent_home_paths, required_directory, required_file,
    shared_build_cache_directory, trusted_controller, BUILD_BROKER_CREDENTIAL_ENV,
    BUILD_BROKER_SOCKET_ENV, DIAGNOSTIC_PORTAL_CREDENTIAL_ENV, DIAGNOSTIC_PORTAL_SOCKET_ENV,
    PICTURE_PORTAL_CREDENTIAL_ENV, PICTURE_PORTAL_SOCKET_ENV, PREPARE_CHAT_AGENT_ENV,
    PREPARE_CHAT_CREDENTIAL_ENV, PREPARE_CHAT_SOCKET_ENV,
};
pub use git::{
    base_branch_merge_base, base_branch_merge_base_in, branch_creation_output, checkout_git_status,
    checkout_git_stdout, checkout_git_streaming_stdout, checkout_git_streaming_stdout_with_input,
    command_stdout, confined_git_helper_main, ensure_branch_keep_lock, existing_commit,
    existing_commit_in, held_branch_folders, maintenance_output, maintenance_output_with_leases,
    nul_paths, read_git_topology_file, reference_merge_base_in, repository_output,
    repository_stdout, repository_succeeds, ChatGit, ChatGitPlaces, ConfinedGit, PlaceAccess,
    TreeWrites, BRANCH_KEEP_LOCK, CONFINED_GIT_ARGUMENT,
};
#[cfg(any(test, feature = "test-support"))]
pub use git::{chat_git_for_test, landlock_not_offered_for_test, unconfined_git_lines_for_test};
pub(crate) use git::{working_directory_common_git_directory, working_directory_revision_commit};
pub use merge::{
    automatic_merge_instruction, automatic_merge_notice, automatically_merge_worktree,
    forecast_incoming_merge, merge_conflict_refusal, merge_conflict_refusal_at,
    merge_conflict_status_clause, merge_instruction, merge_into_worktree,
    merge_into_worktree_on_branch, merge_notice, merge_proposal_conflict_into_worktree,
    merge_repair_instruction_text, path_count_label, proposal_conflict_clean_merge_instruction,
    proposal_conflict_renewal_instruction, refresh_incoming_merge_forecast,
    resolve_chat_merge_source, resolve_merge_source, roll_back_stopped_merge, IncomingMerge,
    IncomingMergeForecast, MergeRefusalMoment, MergeSource, MergeWorktreeState,
    PROPOSAL_CONFLICT_RETURN,
};
pub use model::{
    accounted_canonical_reference, class_canonical_reference, parent_chat_of, ChatWorkspace,
    WorkspaceLayout, NO_WORKTREE_SENTENCE, NO_WORKTREE_TO_MERGE_INTO, SEEDDESK_REPOSITORY_NAME,
};
pub use operation_state::settle_concluded_sequencer_markers;
pub use paths::{
    create_or_verify_private_subdirectory, create_or_verify_real_directory_observed,
    create_or_verify_real_subdirectory, hard_link_open_file, hard_link_open_file_at,
    open_owned_real_directory, require_owned_real_directory, require_real_directory,
    require_real_subdirectory, restrict_directory_durably, restrict_directory_mode,
};
pub use references::{ReferenceFiles, ACCOUNTED_REFERENCES, MERGE_MANAGER_REFERENCES};
pub(crate) use sandbox::require_background_work_for_heavy_job;
pub(crate) use sandbox::ProviderFile;
#[cfg(test)]
pub(crate) use sandbox::TEST_BACKGROUND_WORK_STATUS_PATH;
pub use sandbox::{
    delegated_test_worker_group, BrokerMount, BuildSandboxBindings, BuildSandboxResources,
};
pub use seeddesk_agent_git::own_repository_git;
#[cfg(any(test, feature = "test-support"))]
pub use storage::{
    apply_worktree_growth_reservations, stored_worktree_growth_projections,
    withdraw_gate_log_from_agent_view, worktree_storage_locations_unreserved,
    AGENT_CACHE_STORE_DIRECTORY_NAME, AGENT_CHAT_VIEW_DIRECTORY_NAME,
    SOAK_STATE_STORE_DIRECTORY_NAME, VM_BASELINE_DIRECTORY_NAME, VM_LAB_DIRECTORY_NAME,
};
pub use storage::{
    best_worktree_storage_location, chat_worktree_leaf_identity, ensure_component_store,
    ensure_private_provider_state_directory, ensure_proof_store, ensure_tree_check_cache,
    ensure_vm_acceptance_lock, prepare_worktree_storage_base, publish_chat_archive_to_agent_view,
    publish_chat_to_agent_view, publish_gate_log_to_agent_view, resolve_canonical_repository,
    select_worktree_storage_directory, shared_seeddesk_state_directory, worktree_storage_directory,
    worktree_storage_locations_with_store, worktree_storage_names, worktree_storage_path_at_base,
    WorkspaceSpaceWarning, WorktreeStorageLocation, MERGE_MANAGER_DIRECTORY_NAME,
};
#[cfg(test)]
pub(crate) use vm_lab_sandbox::test_fixture as vm_lab_sandbox_fixture;
pub(crate) use vm_lab_sandbox::{vm_lab_sandbox, VmLabImages, VmLabPlaces};

// Keep the former flat names available even though current callers infer both
// types from crate-visible constructors rather than spelling them.
#[allow(unused_imports)]
pub use command::BoundedCommandOutput;
#[cfg(any(test, feature = "test-support"))]
pub use command::BOUNDED_COMMAND;
#[allow(unused_imports)]
pub use model::PlannedChatWorkspace;
pub use storage::available_bytes;
#[allow(unused_imports)]
pub use storage::worktree_storage_locations;
pub(crate) use storage::{require_trusted_payload_root, trusted_integration_worktree};

#[cfg(any(test, feature = "test-support"))]
pub use assessment::DesktopProtocolCompatibility;
#[cfg(any(test, feature = "test-support"))]
pub use assessment::{classify_hot_reload, inspections};
#[cfg(any(test, feature = "test-support"))]
pub use command::{
    isolated_auxiliary_launch, spawn_bounded_command, spawn_bounded_command_with_descriptors,
    CONTAINMENT_PROGRAMS,
};
#[cfg(any(test, feature = "test-support"))]
pub use copy::remove_workspace_entry;
#[cfg(any(test, feature = "test-support"))]
pub use environment::{
    AGENT_CHAT_LOGS_ENV, AGENT_WORKTREES_ENV, DIAGNOSTIC_PORTAL_CLIENT_ENV,
    ISOLATED_VALIDATION_ENV, PICTURE_PORTAL_CLIENT_ENV, PREPARE_CHAT_CLIENT_ENV,
};
pub use environment::{BUILD_BROKER_ACTIVE_ENV, BUILD_BROKER_CLIENT_ENV};
#[cfg(any(test, feature = "test-support"))]
pub use merge::MERGE_CONFLICT_PATHS_NAMED;
#[cfg(any(test, feature = "test-support"))]
pub use merge::{incoming_merge_target, INTEGRATION_REFERENCE};
#[cfg(any(test, feature = "test-support"))]
pub use paths::anchor_sandbox_bind_directory;
#[cfg(any(test, feature = "test-support"))]
#[allow(unused_imports)]
pub use storage::available_workspace_bytes;
#[cfg(test)]
#[path = "workspace/tests/app_worktrees.rs"]
pub mod app_worktrees_tests;
#[cfg(all(not(test), feature = "test-support"))]
pub mod app_worktrees_tests {
    pub use super::app_worktrees::test_fixtures::AssetRepositoryFixture;
}
#[cfg(test)]
#[path = "workspace/tests/assessment.rs"]
mod assessment_tests;
#[cfg(test)]
#[path = "workspace/tests/chat_branch.rs"]
mod chat_branch_tests;
#[cfg(test)]
#[path = "workspace/tests/cleanup.rs"]
mod cleanup_tests;
#[cfg(test)]
#[path = "workspace/tests/command.rs"]
mod command_tests;
#[cfg(test)]
#[path = "workspace/tests/copy.rs"]
mod copy_tests;
#[cfg(test)]
#[path = "workspace/tests/directory.rs"]
mod directory_tests;
#[cfg(test)]
#[path = "workspace/tests/focused.rs"]
mod focused_tests;
#[cfg(test)]
#[path = "workspace/tests/landed_elsewhere.rs"]
mod landed_elsewhere_tests;
#[cfg(test)]
#[path = "workspace/tests/lifecycle.rs"]
mod lifecycle_tests;
#[cfg(test)]
#[path = "workspace/tests/merge.rs"]
mod merge_tests;
#[cfg(test)]
#[path = "workspace/tests/operation_state.rs"]
mod operation_state_tests;
#[cfg(test)]
#[path = "workspace/tests/private_git.rs"]
mod private_git_tests;
#[cfg(test)]
#[path = "workspace/tests/private_terms.rs"]
mod private_terms_tests;
#[cfg(test)]
#[path = "workspace/tests/sandbox.rs"]
mod sandbox_tests;
#[cfg(test)]
#[path = "workspace/tests/storage.rs"]
mod storage_tests;
