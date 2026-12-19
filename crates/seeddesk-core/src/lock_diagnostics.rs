//! Typed cross-process locking and bounded, advisory acquisition records.
//!
//! The kernel lock is always the exclusion authority. A record written here
//! describes one successful acquisition so a contender can explain what it
//! met; it never proves that the recorded process still holds the lock. In
//! particular, an inherited open-file description can outlive the process
//! which acquired it, and a record can remain after an ordinary unlock.

use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::{
        fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt},
        io::{AsRawFd, RawFd},
    },
    path::Path,
    time::UNIX_EPOCH,
};

#[cfg(any(test, feature = "lock-contention"))]
pub mod contention;

pub const LOCK_ACQUISITION_RECORD_SCHEMA: u32 = 1;
pub const MAX_LOCK_ACQUISITION_RECORD_BYTES: u64 = 16 * 1024;
pub const MAX_LOCK_PROVENANCE_RECORDS: usize = 256;
/// A provenance set holding this many records is close to its limit, which
/// refuses the next new lineage. Callers report it while there is still room.
pub const LOCK_PROVENANCE_WARNING_RECORDS: usize = MAX_LOCK_PROVENANCE_RECORDS * 3 / 4;
const _: () = assert!(LOCK_PROVENANCE_WARNING_RECORDS < MAX_LOCK_PROVENANCE_RECORDS);
const MAX_LOCK_PROVENANCE_DIRECTORY_ENTRIES: usize = 1024;

/// Why a cross-process lock is acquired; kept as a closed enum (never free-form labels) so
/// diagnostics stay recognizable and every purpose declares
/// [`CrossProcessLockPurpose::contention`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossProcessLockPurpose {
    AcceptanceBuildLane,
    AcceptanceBuildLaneCleanup,
    AcceptanceGateSlot,
    AcceptanceCpuWork,
    AcceptanceCpuQueue,
    /// Preparing the account socket directory and its boot/inode receipt.
    AccountSocketPreparation,
    /// Restoring safe appearance after the previous desktop worker has exited.
    AppearancePreferencesRecovery,
    AppearancePreferencesWrite,
    /// One background import's scratch folder, held for as long as the import
    /// uses it, so the next import removes only folders nothing holds.
    AppearanceImportScratch,
    /// Changing the Asset Repositories configuration (`seeddesk_asset_repositories`).
    #[serde(rename = "app_repository_configuration_write")]
    AssetRepositoryConfigurationWrite,
    #[serde(rename = "app_repository_status_write")]
    AssetRepositoryStatusWrite,
    #[serde(rename = "app_repository_clone_maintenance")]
    AssetRepositoryCloneMaintenance,
    #[serde(rename = "app_repository_holds_change")]
    AssetRepositoryHoldsChange,
    /// Installing, replacing or removing asset repositories' apps in the user
    /// application layer, and the record of what is installed.
    #[serde(rename = "app_repository_installation")]
    AssetRepositoryInstallation,
    /// Being the one guardian that builds one SeedDesk repository's asset
    /// repositories, for as long as it runs.
    #[serde(rename = "app_repository_builder")]
    AssetRepositoryBuilder,
    AttachmentBundleCreation,
    AttachmentBundleJanitor,
    AttachmentBundlePublicationCleanup,
    AttachmentBundleStageCleanup,
    AttachmentBundleWriter,
    AttachmentFileCreation,
    AttachmentFileRecovery,
    AttachmentFileWriter,
    CanonicalAdoptionRecovery,
    CanonicalBranchAdoption,
    CanonicalBuild,
    CanonicalBuildBaselineMutation,
    CanonicalBuildBaselineRead,
    CanonicalBundleInspect,
    CanonicalBundlePromote,
    CanonicalLanding,
    CanonicalLaunch,
    CanonicalPublication,
    CanonicalRejectionRecovery,
    CanonicalRepairRejection,
    CanonicalRestart,
    /// Advancing, or retiring old commits of, the read-only copy of
    /// canonical's committed state that Mutator agents read.
    CanonicalSourceCopy,
    CanonicalValidationRepairCheck,
    ChatHostCapacity,
    /// One reading of a Claude account's usage through the Claude Code CLI,
    /// so no two of them, from any window, run at once.
    ClaudeUsageRead,
    /// One reading of a Gemini account's usage through the Antigravity CLI,
    /// so no two of them, from any window, run at once.
    GeminiUsageRead,
    /// Serializes Gemini keyring sign-in; works around a gnome-keyring-daemon 46.1 Secret Service
    /// session race that crashes and locks keyrings.
    GeminiKeyringAccess,
    ChatOwnershipCleanup,
    ChatOwnershipHost,
    ChatProcessExclusion,
    ChatProcessPresence,
    ChatProcessPresenceDowngrade,
    DependencyCompilation,
    /// Serializing appends to the person's dependency approval CSV lists.
    DependencyApprovalsWrite,
    DependencyPublicRecord,
    DependencyPublicNetwork,
    DependencyPublicPublication,
    DiagnosticCleanupPass,
    DynamicLauncherStore,
    DiagnosticReferencePublication,
    DiagnosticTraceRead,
    DiagnosticTracePin,
    DiagnosticTraceComplete,
    DiagnosticTraceRetire,
    DiagnosticEvidenceWriter,
    /// The writer of the retired scheduler history; no code takes it.
    SchedulerHistoryWriter,
    /// Publish source-indexed, replaceable scheduler forecasting profiles.
    SchedulerProfileWriter,
    /// Append one worker run's immutable local delivery/recovery transitions.
    SchedulerWorkerOutbox,
    /// Serialize one admitted run's supervisor start/cancel/terminal fences.
    SchedulerRunSupervisor,
    /// The executor supervisor's deliberately inherited OFD custody lease.
    SchedulerRunLease,
    /// A result bundle's stage: its writer holds it until the stage is published or
    /// removed, and only a gone writer lets the next use of that store collect it.
    SchedulerResultStage,
    FrontendDraftCheckpoint,
    FrontendDraftRecovery,
    /// A guardian owns one recovery identity until its window has closed.
    FrontendRecoveryOwnership,
    RecordingRecovery,
    FrontendDraftRetirement,
    FlakeGateRecord,
    FlakeHuntClaims,
    FlakeHuntCoordinator,
    GateCheckpoint,
    GateDurationRecord,
    /// A retained gate log: its writer holds it through the footer; pruning
    /// probes without waiting and leaves a held log for a later gate start.
    GateOutputRetention,
    /// Copying a generation source or handing publication to activation/promotion.
    GenerationBundleRead,
    GenerationBundleCleanup,
    GitWorktreeAdministration,
    HostBacklightAccess,
    HostDdcAccess,
    PackageUpdateCache,
    LauncherCleanup,
    LauncherLaunch,
    LauncherSessionStart,
    LauncherStop,
    LauncherUninstall,
    MergeManagerSingleton,
    MergeManagerSingletonProbe,
    /// Every Mutator window that answers launches holds this shared for as
    /// long as it runs, so a terminal launch can tell whether any window is there to
    /// continue the chats it is about to interrupt.
    MutatorWindowPresence,
    /// A terminal launch asking, without waiting, whether any Mutator window
    /// holds [`CrossProcessLockPurpose::MutatorWindowPresence`].
    MutatorWindowPresenceProbe,
    /// Publish or inspect the singleton's identity without reading a partial
    /// rewrite of the inode that carries its lifetime lock.
    MergeManagerOwnerRecord,
    MutatorOwnerCleanup,
    MutatorSettingsInitialize,
    MutatorSettingsRead,
    MutatorSettingsWrite,
    MutatorWorkspaceCleanup,
    PreviewGenerationPublish,
    MutatorAttentionPublisher,
    TranscriptStageCreation,
    TranscriptStageJanitor,
    TranscriptStageProbe,
    TranscriptStageWriter,
    UsagePolling,
    VmAcceptanceAvailabilityProbe,
    VmAcceptanceGuest,
    VmArtifactCleanup,
    VmArtifactRun,
    VmCacheProvision,
    VmCacheRead,
    VmInteractiveSession,
    VmOverlayPlacement,
    VmOverlayCapacity,
    VmRuntimePin,
    VmRuntimeRetire,
    WorkspaceArchiveChange,
    WorkspaceChatName,
    WorkspaceChatSpend,
    WorkspaceChatStarts,
    /// Changing which models a chat may start chats on as a coordinator.
    WorkspaceCoordinatorSetting,
    WorkspaceEmptyChatDeletion,
    WorkspaceFrontendDraft,
    WorkspaceMergeMarker,
    WorkspacePreparedMessages,
    WorkspaceQueuedMessages,
    WorkspaceRemoval,
    WorkspaceStorageMigration,
    WorkspaceStorageMeasurement,
    WorkspaceWorktreeRecord,
    RuntimePoolMutation,
    /// A reuse reading one entry of the runtime component store
    /// (`scripts/component_store.py`), held against its collection.
    RuntimeComponentStoreRead,
    RuntimeComponentStorePublish,
    RuntimeComponentStoreCollect,
    /// A job run's output directory, held through publication and verdict collection.
    TestJobRunLease,
    TestJobRunPrune,
    SavedBuildsStore,
    /// Non-blocking LRU eviction probe on a candidate saved build's `.load.lock`.
    SavedBuildEviction,
}

impl CrossProcessLockPurpose {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AcceptanceBuildLane => "acceptance_build_lane",
            Self::AcceptanceBuildLaneCleanup => "acceptance_build_lane_cleanup",
            Self::AcceptanceGateSlot => "acceptance_gate_slot",
            Self::AcceptanceCpuWork => "acceptance_cpu_work",
            Self::AcceptanceCpuQueue => "acceptance_cpu_queue",
            Self::AppearancePreferencesRecovery => "appearance_preferences_recovery",
            Self::AppearancePreferencesWrite => "appearance_preferences_write",
            Self::AppearanceImportScratch => "appearance_import_scratch",
            Self::AssetRepositoryConfigurationWrite => "app_repository_configuration_write",
            Self::AssetRepositoryStatusWrite => "app_repository_status_write",
            Self::AssetRepositoryCloneMaintenance => "app_repository_clone_maintenance",
            Self::AssetRepositoryHoldsChange => "app_repository_holds_change",
            Self::AssetRepositoryInstallation => "app_repository_installation",
            Self::AssetRepositoryBuilder => "app_repository_builder",
            Self::AttachmentBundleCreation => "attachment_bundle_creation",
            Self::AttachmentBundleJanitor => "attachment_bundle_janitor",
            Self::AttachmentBundlePublicationCleanup => "attachment_bundle_publication_cleanup",
            Self::AttachmentBundleStageCleanup => "attachment_bundle_stage_cleanup",
            Self::AttachmentBundleWriter => "attachment_bundle_writer",
            Self::AttachmentFileCreation => "attachment_file_creation",
            Self::AttachmentFileRecovery => "attachment_file_recovery",
            Self::AttachmentFileWriter => "attachment_file_writer",
            Self::CanonicalAdoptionRecovery => "canonical_adoption_recovery",
            Self::CanonicalBranchAdoption => "canonical_branch_adoption",
            Self::CanonicalBuild => "canonical_build",
            Self::CanonicalBuildBaselineMutation => "canonical_build_baseline_mutation",
            Self::CanonicalBuildBaselineRead => "canonical_build_baseline_read",
            Self::CanonicalBundleInspect => "canonical_bundle_inspect",
            Self::CanonicalBundlePromote => "canonical_bundle_promote",
            Self::CanonicalLanding => "canonical_landing",
            Self::CanonicalLaunch => "canonical_launch",
            Self::CanonicalPublication => "canonical_publication",
            Self::CanonicalRejectionRecovery => "canonical_rejection_recovery",
            Self::CanonicalRepairRejection => "canonical_repair_rejection",
            Self::CanonicalRestart => "canonical_restart",
            Self::CanonicalSourceCopy => "canonical_source_copy",
            Self::CanonicalValidationRepairCheck => "canonical_validation_repair_check",
            Self::ChatHostCapacity => "chat_host_capacity",
            Self::ClaudeUsageRead => "claude_usage_read",
            Self::GeminiUsageRead => "gemini_usage_read",
            Self::GeminiKeyringAccess => "gemini_keyring_access",
            Self::ChatOwnershipCleanup => "chat_ownership_cleanup",
            Self::ChatOwnershipHost => "chat_ownership_host",
            Self::ChatProcessExclusion => "chat_process_exclusion",
            Self::ChatProcessPresence => "chat_process_presence",
            Self::ChatProcessPresenceDowngrade => "chat_process_presence_downgrade",
            Self::DependencyCompilation => "dependency_compilation",
            Self::DependencyApprovalsWrite => "dependency_approvals_write",
            Self::DependencyPublicRecord => "dependency_public_record",
            Self::DependencyPublicNetwork => "dependency_public_network",
            Self::DependencyPublicPublication => "dependency_public_publication",
            Self::DiagnosticCleanupPass => "diagnostic_cleanup_pass",
            Self::DynamicLauncherStore => "dynamic_launcher_store",
            Self::DiagnosticReferencePublication => "diagnostic_reference_publication",
            Self::DiagnosticTraceRead => "diagnostic_trace_read",
            Self::DiagnosticTracePin => "diagnostic_trace_pin",
            Self::DiagnosticTraceComplete => "diagnostic_trace_complete",
            Self::DiagnosticTraceRetire => "diagnostic_trace_retire",
            Self::DiagnosticEvidenceWriter => "diagnostic_evidence_writer",
            Self::SchedulerHistoryWriter => "scheduler_history_writer",
            Self::SchedulerProfileWriter => "scheduler_profile_writer",
            Self::SchedulerWorkerOutbox => "scheduler_worker_outbox",
            Self::SchedulerRunSupervisor => "scheduler_run_supervisor",
            Self::SchedulerRunLease => "scheduler_run_lease",
            Self::SchedulerResultStage => "scheduler_result_stage",
            Self::FrontendDraftCheckpoint => "frontend_draft_checkpoint",
            Self::FrontendDraftRecovery => "frontend_draft_recovery",
            Self::FrontendRecoveryOwnership => "frontend_recovery_ownership",
            Self::RecordingRecovery => "recording_recovery",
            Self::FrontendDraftRetirement => "frontend_draft_retirement",
            Self::FlakeGateRecord => "flake_gate_record",
            Self::FlakeHuntClaims => "flake_hunt_claims",
            Self::FlakeHuntCoordinator => "flake_hunt_coordinator",
            Self::GateCheckpoint => "gate_checkpoint",
            Self::GateDurationRecord => "gate_duration_record",
            Self::GateOutputRetention => "gate_output_retention",
            Self::GenerationBundleRead => "generation_bundle_read",
            Self::GenerationBundleCleanup => "generation_bundle_cleanup",
            Self::GitWorktreeAdministration => "git_worktree_administration",
            Self::LauncherCleanup => "launcher_cleanup",
            Self::LauncherUninstall => "launcher_uninstall",
            Self::HostBacklightAccess => "host_backlight_access",
            Self::HostDdcAccess => "host_ddc_access",
            Self::PackageUpdateCache => "package_update_cache",
            Self::AccountSocketPreparation => "account_socket_preparation",
            Self::LauncherLaunch => "launcher_launch",
            Self::LauncherSessionStart => "launcher_session_start",
            Self::LauncherStop => "launcher_stop",
            Self::MergeManagerSingleton => "merge_manager_singleton",
            Self::MergeManagerSingletonProbe => "merge_manager_singleton_probe",
            Self::MutatorWindowPresence => "mutator_window_presence",
            Self::MutatorWindowPresenceProbe => "mutator_window_presence_probe",
            Self::MergeManagerOwnerRecord => "merge_manager_owner_record",
            Self::MutatorOwnerCleanup => "mutator_owner_cleanup",
            Self::MutatorSettingsInitialize => "mutator_settings_initialize",
            Self::MutatorSettingsRead => "mutator_settings_read",
            Self::MutatorSettingsWrite => "mutator_settings_write",
            Self::MutatorWorkspaceCleanup => "mutator_workspace_cleanup",
            Self::PreviewGenerationPublish => "preview_generation_publish",
            Self::MutatorAttentionPublisher => "mutator_attention_publisher",
            Self::TranscriptStageCreation => "transcript_stage_creation",
            Self::TranscriptStageJanitor => "transcript_stage_janitor",
            Self::TranscriptStageProbe => "transcript_stage_probe",
            Self::TranscriptStageWriter => "transcript_stage_writer",
            Self::UsagePolling => "usage_polling",
            Self::VmAcceptanceAvailabilityProbe => "vm_acceptance_availability_probe",
            Self::VmAcceptanceGuest => "vm_acceptance_guest",
            Self::VmArtifactCleanup => "vm_artifact_cleanup",
            Self::VmArtifactRun => "vm_artifact_run",
            Self::VmCacheProvision => "vm_cache_provision",
            Self::VmCacheRead => "vm_cache_read",
            Self::VmInteractiveSession => "vm_interactive_session",
            Self::VmOverlayPlacement => "vm_overlay_placement",
            Self::VmOverlayCapacity => "vm_overlay_capacity",
            Self::VmRuntimePin => "vm_runtime_pin",
            Self::VmRuntimeRetire => "vm_runtime_retire",
            Self::WorkspaceArchiveChange => "workspace_archive_change",
            Self::WorkspaceChatName => "workspace_chat_name",
            Self::WorkspaceChatSpend => "workspace_chat_spend",
            Self::WorkspaceChatStarts => "workspace_chat_starts",
            Self::WorkspaceCoordinatorSetting => "workspace_coordinator_setting",
            Self::WorkspaceEmptyChatDeletion => "workspace_empty_chat_deletion",
            Self::WorkspaceFrontendDraft => "workspace_frontend_draft",
            Self::WorkspaceMergeMarker => "workspace_merge_marker",
            Self::WorkspacePreparedMessages => "workspace_prepared_messages",
            Self::WorkspaceQueuedMessages => "workspace_queued_messages",
            Self::WorkspaceRemoval => "workspace_removal",
            Self::WorkspaceStorageMigration => "workspace_storage_migration",
            Self::WorkspaceStorageMeasurement => "workspace_storage_measurement",
            Self::WorkspaceWorktreeRecord => "workspace_worktree_record",
            Self::RuntimePoolMutation => "runtime_pool_mutation",
            Self::RuntimeComponentStoreRead => "runtime_component_store_read",
            Self::RuntimeComponentStorePublish => "runtime_component_store_publish",
            Self::RuntimeComponentStoreCollect => "runtime_component_store_collect",
            Self::TestJobRunLease => "test_job_run_lease",
            Self::TestJobRunPrune => "test_job_run_prune",
            Self::SavedBuildsStore => "saved_builds_store",
            Self::SavedBuildEviction => "saved_build_eviction",
        }
    }

    /// How callers handle [`LockAttempt::Contended`] for this purpose, deciding whether test builds
    /// inject contention (`contention`); every purpose must explicitly choose.
    #[must_use]
    pub const fn contention(self) -> ContentionHandling {
        use ContentionHandling::{Defect, Elsewhere, Reports, WaitsOut};
        const APPEARANCE_SAVE_REFUSES: &str =
            "a save that meets another refuses with \"Another appearance change is \
            being saved\", which the person reads";
        const ATTACHMENT_RECOVERY_FAILS: &str =
            "recovery takes a held attachment-file stage for a live writer and \
            fails the draft's restore";
        const ADOPTION_REFUSED: &str =
            "the merge manager refuses the person's adoption while another \
            canonical operation runs";
        const STAGE_REFUSES: &str =
            "`seeddeskctl stage` refuses while any holder but a published canonical-bundle \
            inspection holds the launch-operation lock, failing the canonical gate";
        const LAUNCHER_REFUSES: &str =
            "`seeddeskctl` refuses while the launch-operation lock is held";
        const REJECTION_REFUSED: &str =
            "the merge manager refuses the person's rejection while another \
            canonical operation runs";
        const CAPACITY_REFUSES: &str =
            "a host start is refused once every capacity slot is held, each slot \
            standing for a live host";
        const QUIESCENCE_REFUSES: &str =
            "Duplicate and Stop refuse while another host or its processes still \
            touch the chat";
        const OWNER_REFUSES: &str = "a host start fails while another host owns the chat";
        const EXCLUSION_REFUSES: &str =
            "a host start fails while the previous host's process tree is still \
            exiting";
        const PRESENCE_REFUSES: &str =
            "an agent start, a VM lab and a brokered build refuse while a \
            replacement host fences the chat";
        const CLAIMS_REPORTED: &str = "a busy claims record is reported in the notice band";
        const SINGLETON_REFUSES: &str =
            "a second merge manager refuses to start while one owns the repository";
        const SINGLETON_PROBE_ANSWERS: &str =
            "a held lock is the answer that a merge manager runs, and recovery \
            signals the recorded owner";
        const TRY_REFUSES: &str =
            "Try refuses while any holder but a published canonical-bundle inspection \
            holds the launch-operation lock";
        const STAGE_WRITER_FAILS: &str =
            "a new stage nobody else can know yet is locked once, and contention \
            there fails the transcript's creation";
        const ATTACHMENT_JANITOR_COUNTS_PASSES: &str =
            "its background driver (`continue_attachment_janitor_with`) spends its \
            256 passes without waiting while another pass holds the janitor, which \
            the retry-loop audit repairs";
        const MERGE_MANAGER_TESTS_ASSERT_ONE_PASS: &str =
            "its callers retry at the next reconcile, but the merge manager's tests \
            assert the outcome of one pass, which a holder defers";
        const PUBLICATION_LEFT_TO_HOLDER: &str =
            "`publish_recovered_canonical_generation` leaves the runtime to the \
            holder, which nothing makes publish it, and the merge manager's tests \
            assert the outcome of one pass";
        const TIMING_RECORD_DROPPED: &str =
            "a contended write of the Mutator's gate timing record \
            (`gate/timing.rs`) drops the record, and nothing writes it again";
        const LIFECYCLE_TRUSTS_A_STALE_RECORD: &str =
            "`claim_workspace_lifecycle_within` stops waiting when the lock's \
            published record names a removal, so a holder that has not published, \
            or a record an earlier removal left behind, makes a write refuse a \
            holder it would have waited out";
        match self {
            Self::AccountSocketPreparation
            | Self::AppearancePreferencesRecovery
            | Self::AttachmentBundleCreation
            | Self::AttachmentBundleWriter
            | Self::AttachmentBundleStageCleanup
            | Self::AttachmentBundlePublicationCleanup
            | Self::AttachmentFileCreation
            | Self::AttachmentFileWriter
            | Self::CanonicalBuildBaselineMutation
            | Self::CanonicalBuildBaselineRead
            | Self::CanonicalRestart
            | Self::CanonicalSourceCopy
            | Self::ChatProcessPresenceDowngrade
            | Self::DiagnosticReferencePublication
            | Self::DynamicLauncherStore
            | Self::GateOutputRetention
            | Self::GenerationBundleRead
            | Self::DiagnosticEvidenceWriter
            | Self::SchedulerHistoryWriter
            | Self::SchedulerProfileWriter
            | Self::SchedulerWorkerOutbox
            | Self::SchedulerRunSupervisor
            | Self::FlakeGateRecord
            | Self::FlakeHuntCoordinator
            | Self::GitWorktreeAdministration
            | Self::FrontendDraftCheckpoint
            | Self::FrontendDraftRecovery
            | Self::FrontendDraftRetirement
            | Self::HostBacklightAccess
            | Self::HostDdcAccess
            | Self::MergeManagerOwnerRecord
            | Self::MutatorSettingsInitialize
            | Self::MutatorSettingsRead
            | Self::MutatorSettingsWrite
            | Self::WorkspaceStorageMeasurement
            | Self::RuntimePoolMutation
            | Self::MutatorAttentionPublisher
            | Self::MutatorWindowPresence
            | Self::TranscriptStageCreation
            | Self::TranscriptStageJanitor
            | Self::TranscriptStageProbe
            | Self::ClaudeUsageRead
            | Self::GeminiUsageRead
            | Self::GeminiKeyringAccess
            | Self::UsagePolling
            | Self::TestJobRunLease
            | Self::DependencyApprovalsWrite
            | Self::SavedBuildsStore => WaitsOut,
            Self::TestJobRunPrune => Reports("skip this live run"),
            Self::SavedBuildEviction => {
                Reports("skip a saved build pinned by an active load while evicting the oldest saved builds")
            }
            Self::AppearancePreferencesWrite => Reports(APPEARANCE_SAVE_REFUSES),
            Self::AppearanceImportScratch => {
                Reports("a live import keeps its scratch folder; leftover cleanup leaves it alone")
            }
            Self::PackageUpdateCache => Reports(
                "a busy private refresh falls back to the host's package indexes without waiting",
            ),
            Self::RecordingRecovery => {
                Reports("a live recorder keeps its working files; recovery leaves it alone")
            }
            Self::FrontendRecoveryOwnership => {
                Reports("a live guardian owns its recovery identity; other windows leave it alone")
            }
            Self::AttachmentFileRecovery => Reports(ATTACHMENT_RECOVERY_FAILS),
            Self::CanonicalBranchAdoption => Reports(ADOPTION_REFUSED),
            Self::CanonicalBuild => Reports(STAGE_REFUSES),
            Self::CanonicalBundleInspect => Reports(LAUNCHER_REFUSES),
            Self::CanonicalBundlePromote => Reports(LAUNCHER_REFUSES),
            Self::CanonicalRepairRejection => Reports(REJECTION_REFUSED),
            Self::ChatHostCapacity => Reports(CAPACITY_REFUSES),
            Self::ChatOwnershipCleanup => Reports(QUIESCENCE_REFUSES),
            Self::ChatOwnershipHost => Reports(OWNER_REFUSES),
            Self::ChatProcessExclusion => Reports(EXCLUSION_REFUSES),
            Self::ChatProcessPresence => Reports(PRESENCE_REFUSES),
            Self::FlakeHuntClaims => Reports(CLAIMS_REPORTED),
            Self::LauncherCleanup => Reports(LAUNCHER_REFUSES),
            Self::GenerationBundleCleanup => {
                Reports("keep busy generation bundles for a later maintenance pass")
            }
            Self::LauncherLaunch => Reports(LAUNCHER_REFUSES),
            Self::LauncherSessionStart => Reports(LAUNCHER_REFUSES),
            Self::LauncherStop => Reports(LAUNCHER_REFUSES),
            Self::LauncherUninstall => Reports(LAUNCHER_REFUSES),
            Self::MergeManagerSingleton => Reports(SINGLETON_REFUSES),
            Self::MergeManagerSingletonProbe => Reports(SINGLETON_PROBE_ANSWERS),
            Self::MutatorWindowPresenceProbe => Reports(
                "a held lock is the answer that a Mutator window is open, so a \
                 terminal launch asks it to continue its working chats",
            ),
            Self::PreviewGenerationPublish => Reports(TRY_REFUSES),
            Self::TranscriptStageWriter => Reports(STAGE_WRITER_FAILS),
            Self::AttachmentBundleJanitor => Defect(ATTACHMENT_JANITOR_COUNTS_PASSES),
            Self::CanonicalAdoptionRecovery
            | Self::CanonicalLanding
            | Self::CanonicalRejectionRecovery
            | Self::CanonicalValidationRepairCheck
            | Self::MutatorOwnerCleanup
            | Self::MutatorWorkspaceCleanup => Defect(MERGE_MANAGER_TESTS_ASSERT_ONE_PASS),
            Self::CanonicalPublication => Defect(PUBLICATION_LEFT_TO_HOLDER),
            Self::GateDurationRecord => Defect(TIMING_RECORD_DROPPED),
            Self::WorkspaceArchiveChange
            | Self::WorkspaceChatName
            | Self::WorkspaceChatSpend
            | Self::WorkspaceChatStarts
            | Self::WorkspaceCoordinatorSetting
            | Self::WorkspaceEmptyChatDeletion
            | Self::WorkspaceFrontendDraft
            | Self::WorkspaceMergeMarker
            | Self::WorkspacePreparedMessages
            | Self::WorkspaceQueuedMessages
            | Self::WorkspaceRemoval
            | Self::WorkspaceStorageMigration
            | Self::WorkspaceWorktreeRecord => Defect(LIFECYCLE_TRUSTS_A_STALE_RECORD),
            Self::AcceptanceBuildLane | Self::AcceptanceBuildLaneCleanup => {
                Elsewhere("the gate's build scripts")
            }
            Self::AcceptanceGateSlot
            | Self::AcceptanceCpuWork
            | Self::AcceptanceCpuQueue
            | Self::GateCheckpoint => Elsewhere("no code"),
            Self::AssetRepositoryConfigurationWrite
            | Self::AssetRepositoryStatusWrite
            | Self::AssetRepositoryCloneMaintenance
            | Self::AssetRepositoryHoldsChange
            | Self::AssetRepositoryInstallation
            | Self::AssetRepositoryBuilder => {
                Elsewhere("`seeddesk-asset-repositories`, with its own flock")
            }
            Self::CanonicalLaunch => Elsewhere("`scripts/run.sh`"),
            Self::DependencyCompilation => Elsewhere("the compiler cache scripts"),
            Self::DependencyPublicRecord
            | Self::DependencyPublicNetwork
            | Self::DependencyPublicPublication => {
                Elsewhere("`scripts/dependency_record_cache.py`")
            }
            Self::DiagnosticCleanupPass => Elsewhere("the diagnostic cleanup scripts"),
            Self::DiagnosticTraceRead
            | Self::DiagnosticTracePin
            | Self::DiagnosticTraceComplete => Elsewhere("`scripts/diagnostic_lifetime.py`"),
            Self::DiagnosticTraceRetire => Elsewhere("`scripts/diagnostic_cleanup.py`"),
            Self::RuntimeComponentStoreRead
            | Self::RuntimeComponentStorePublish
            | Self::RuntimeComponentStoreCollect => Elsewhere("`scripts/component_store.py`"),
            Self::SchedulerRunLease => {
                Elsewhere("inherited OFD custody in `sdscheduler/src/host.cpp`")
            }
            Self::VmAcceptanceAvailabilityProbe | Self::VmInteractiveSession => {
                Elsewhere("a byte-range lock")
            }
            Self::VmAcceptanceGuest
            | Self::VmCacheProvision
            | Self::VmCacheRead
            | Self::VmOverlayPlacement
            | Self::VmOverlayCapacity
            | Self::VmRuntimePin
            | Self::VmRuntimeRetire => Elsewhere("the VM harness"),
            Self::SchedulerResultStage => Elsewhere("no code"),
            Self::VmArtifactCleanup | Self::VmArtifactRun => {
                Elsewhere("`tests/vm/vm_acceptance/failure_artifacts.py`")
            }
        }
    }
}

/// How a lock purpose's callers treat another holder, and so whether a test
/// build injects one (`contention`). Every answer but [`Self::WaitsOut`]
/// says why it is not injected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentionHandling {
    /// Every caller blocks, retries until a deadline, or defers work so transient contention only
    /// changes timing; test builds inject a holder on some nonblocking acquisitions.
    WaitsOut,
    /// A caller acts on or surfaces contention (e.g., another instance running or a refusal), so
    /// injecting a holder would cause false failures; the string names the caller.
    Reports(&'static str),
    /// Its callers mean to wait a holder out, but one is known not to yet, or
    /// tests assert what only an absent holder gives. Injection stays off
    /// until that is repaired; the text names the defect.
    Defect(&'static str),
    /// Nothing acquires it through [`acquire_flock`], where injection is:
    /// the text names what takes it instead.
    Elsewhere(&'static str),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
    Shared,
    Exclusive,
}

impl LockMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Exclusive => "exclusive",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LockAttempt {
    Acquired,
    Contended,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockProvenance {
    /// One exclusive acquisition; still advisory because the record can be
    /// stale after unlock or briefly lag a newer acquisition.
    ExclusiveAcquisition,
    HolderSetMember,
    /// The process which acquired an open-file description that may now be
    /// held only by forked descendants.
    ForkInheritedProcessTreeOrigin,
}

impl LockProvenance {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExclusiveAcquisition => "exclusive_acquisition",
            Self::HolderSetMember => "holder_set_member",
            Self::ForkInheritedProcessTreeOrigin => "fork_inherited_process_tree_origin",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LockAcquisitionContext {
    pub schema: u32,
    pub purpose: CrossProcessLockPurpose,
    pub mode: LockMode,
    pub provenance: LockProvenance,
    pub acquired_unix_ms: u64,
    pub nonce: String,
    pub uid: u32,
    pub pid: u32,
    pub tid: u32,
    pub start_ticks: u64,
    pub executable_device: u64,
    pub executable_inode: u64,
}

impl LockAcquisitionContext {
    pub fn capture(
        purpose: CrossProcessLockPurpose,
        mode: LockMode,
        provenance: LockProvenance,
    ) -> io::Result<Self> {
        let pid = std::process::id();
        let stat = fs::read_to_string("/proc/self/stat")?;
        let start_ticks = parse_process_start_ticks(&stat)?;
        let executable = fs::metadata("/proc/self/exe")?;
        // When the lock was taken, as a person reading a live lock reads it.
        let acquired_unix_ms = crate::clock::wall()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| {
                io::Error::other(format!("system clock precedes Unix epoch: {error}"))
            })?
            .as_millis()
            .try_into()
            .map_err(|_| io::Error::other("lock acquisition timestamp exceeds u64"))?;
        let tid = unsafe { libc::syscall(libc::SYS_gettid) };
        if tid <= 0 || tid > i64::from(u32::MAX) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "kernel returned an invalid thread id",
            ));
        }
        Ok(Self {
            schema: LOCK_ACQUISITION_RECORD_SCHEMA,
            purpose,
            mode,
            provenance,
            acquired_unix_ms,
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            uid: unsafe { libc::geteuid() },
            pid,
            tid: u32::try_from(tid).map_err(|_| io::Error::other("thread id exceeds u32"))?,
            start_ticks,
            executable_device: executable.dev(),
            executable_inode: executable.ino(),
        })
    }

    pub fn validate(&self) -> io::Result<()> {
        if self.schema != LOCK_ACQUISITION_RECORD_SCHEMA
            || self.acquired_unix_ms == 0
            || self.pid == 0
            || self.tid == 0
            || self.start_ticks == 0
            || self.nonce.len() != 32
            || !self
                .nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "lock acquisition context is invalid",
            ));
        }
        Ok(())
    }

    /// Whether `other` was published by the same origin process tree, in the
    /// same mode and for the same purpose: everything a provenance record
    /// says except when, by which thread, and its own nonce.
    #[must_use]
    pub fn same_lineage(&self, other: &Self) -> bool {
        self.schema == other.schema
            && self.purpose == other.purpose
            && self.mode == other.mode
            && self.provenance == other.provenance
            && self.uid == other.uid
            && self.pid == other.pid
            && self.start_ticks == other.start_ticks
            && self.executable_device == other.executable_device
            && self.executable_inode == other.executable_inode
    }

    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "purpose={} mode={} provenance={} uid={} pid={} tid={} start_ticks={} executable_device={} executable_inode={} acquired_unix_ms={} nonce={}",
            self.purpose.as_str(),
            self.mode.as_str(),
            self.provenance.as_str(),
            self.uid,
            self.pid,
            self.tid,
            self.start_ticks,
            self.executable_device,
            self.executable_inode,
            self.acquired_unix_ms,
            self.nonce,
        )
    }
}

/// Acquire or offer a BSD `flock`. Requiring the closed purpose enum here
/// makes unlabelled production acquisitions impossible through this API.
///
/// In a test build handed a seed, an offer may first meet a holder injected
/// on the seed's schedule (`contention`): real, short-lived contention of
/// the kind a descheduled peer makes, for purposes whose callers wait it out.
// This is the one raw `flock` acquisition; everything else holds the result
// through `HeldFlock`, which the root `clippy.toml` requires.
#[allow(clippy::disallowed_methods)]
pub fn acquire_flock(
    file: &File,
    mode: LockMode,
    nonblocking: bool,
    purpose: CrossProcessLockPurpose,
) -> io::Result<LockAttempt> {
    #[cfg(any(test, feature = "lock-contention"))]
    let _offer_guard = if nonblocking {
        contention::before_offer(file, purpose)
    } else {
        None
    };
    #[cfg(not(any(test, feature = "lock-contention")))]
    let _ = purpose;
    let mut operation = match mode {
        LockMode::Shared => libc::LOCK_SH,
        LockMode::Exclusive => libc::LOCK_EX,
    };
    if nonblocking {
        operation |= libc::LOCK_NB;
    }
    if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
        return Ok(LockAttempt::Acquired);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::Interrupted {
        return Ok(LockAttempt::Interrupted);
    }
    if nonblocking
        && matches!(
            error.raw_os_error(),
            Some(code) if code == libc::EACCES || code == libc::EAGAIN || code == libc::EWOULDBLOCK
        )
    {
        return Ok(LockAttempt::Contended);
    }
    Err(error)
}

/// End a `flock` on its open file description, for every copy of it.
///
/// Prefer [`HeldFlock`], which does this when it is dropped.
// The raw `LOCK_UN` that `HeldFlock` ends every lock with.
#[allow(clippy::disallowed_methods)]
pub fn release_flock(file: &File) -> io::Result<()> {
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// An acquired flock released via LOCK_UN on drop; closing the fd alone leaves it held across
/// concurrent fork()s until exec(). Use InheritedFlock for child-inherited locks.
#[derive(Debug)]
pub struct HeldFlock(seeddesk_wait::FlockOwnership);

impl HeldFlock {
    #[must_use]
    pub fn new(file: File) -> Self {
        Self(seeddesk_wait::FlockOwnership::new(file))
    }
    /// Acquire through the typed diagnostic primitive, retaining explicit
    /// unlock ownership in seeddesk-wait's shared core.
    #[allow(clippy::disallowed_methods)]
    pub fn acquire(
        file: File,
        mode: LockMode,
        nonblocking: bool,
        purpose: CrossProcessLockPurpose,
    ) -> io::Result<Result<Self, (File, LockAttempt)>> {
        Ok(match acquire_flock(&file, mode, nonblocking, purpose)? {
            LockAttempt::Acquired => Ok(Self::new(file)),
            attempt => Err((file, attempt)),
        })
    }
    #[must_use]
    pub fn file(&self) -> &File {
        self.0.file()
    }
    /// Give a child a lease share which its handle ends only after reaping.
    /// While a share lives the core keeps this acquisition inherited; with
    /// no child shares it ends the open-file description with LOCK_UN.
    #[must_use]
    pub fn share_with_child(&self) -> (std::os::unix::io::RawFd, ChildShare) {
        self.0.share_with_child()
    }
    #[must_use]
    pub fn into_inherited(self) -> InheritedFlock {
        InheritedFlock::new(self.0.into_file())
    }
    pub fn release(self) -> io::Result<()> {
        self.0.release()
    }
}
impl AsRawFd for HeldFlock {
    fn as_raw_fd(&self) -> std::os::unix::io::RawFd {
        self.file().as_raw_fd()
    }
}
pub use seeddesk_wait::FlockChildShare as ChildShare;

#[derive(Clone, Copy, Default)]
pub struct AuxiliaryDescriptors<'a> {
    /// Locks leased for the child's exact lifetime (not for the command to read): the child
    /// inherits the OFD so the lease survives parent exit, while a surviving parent unlocks only
    /// after reaping.
    pub leases: &'a [&'a HeldFlock],
    /// Descriptors left open for `/proc/self/fd` access across the command's PID namespace (naming
    /// the same inode wherever resolved); never pass locks here—use `leases`.
    pub opened: &'a [RawFd],
}

impl<'a> AuxiliaryDescriptors<'a> {
    pub fn leases(leases: &'a [&'a HeldFlock]) -> Self {
        Self {
            leases,
            opened: &[],
        }
    }

    pub fn opened(opened: &'a [RawFd]) -> Self {
        Self {
            leases: &[],
            opened,
        }
    }
}

/// A `flock` lease inherited by spawned children that releases only when every process closes its
/// OFD copy; the only lock type allowed to end by closing (use [`HeldFlock`] otherwise).
#[derive(Debug)]
pub struct InheritedFlock {
    file: File,
}

impl InheritedFlock {
    #[must_use]
    pub fn new(file: File) -> Self {
        Self { file }
    }

    /// Convert the lease's lock to `mode`, waiting for it. The conversion
    /// acts on the open file description, so every child already holding a
    /// copy of the lease holds the converted lock from then on.
    pub fn convert(
        &self,
        mode: LockMode,
        purpose: CrossProcessLockPurpose,
    ) -> io::Result<LockAttempt> {
        #[allow(clippy::disallowed_methods)] // the primitive itself
        acquire_flock(&self.file, mode, false, purpose)
    }

    #[must_use]
    pub fn file(&self) -> &File {
        &self.file
    }
}

impl AsRawFd for InheritedFlock {
    fn as_raw_fd(&self) -> std::os::unix::io::RawFd {
        self.file.as_raw_fd()
    }
}

/// Probe one byte in the open-file-description record-lock space and release
/// it immediately when free. The purpose is typed even though this short
/// availability probe does not publish a long-lived acquisition record.
pub fn probe_ofd_write_lock_byte(
    file: &File,
    offset: u64,
    _purpose: CrossProcessLockPurpose,
) -> io::Result<bool> {
    let offset = libc::off_t::try_from(offset)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "lock offset exceeds off_t"))?;
    let mut request = libc::flock {
        l_type: libc::F_WRLCK as libc::c_short,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: offset,
        l_len: 1,
        l_pid: 0,
    };
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &request) } == 0 {
        request.l_type = libc::F_UNLCK as libc::c_short;
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &request) } == 0 {
            return Ok(true);
        }
        return Err(io::Error::last_os_error());
    }
    let error = io::Error::last_os_error();
    if matches!(
        error.raw_os_error(),
        Some(code) if code == libc::EACCES || code == libc::EAGAIN
    ) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Lock bytes occupy 0..SLOT_RECORD_BASE before slot records; must match scripts/lock_context.py.
pub const SLOT_RECORD_BASE: u64 = 4096;
pub const SLOT_RECORD_STRIDE: u64 = MAX_LOCK_ACQUISITION_RECORD_BYTES + 4;

/// Nonblocking OFD byte-range lock avoiding POSIX record locks' close-drops-all-fds bug; one byte
/// per slot multiplexes all slots onto the single inode a sandbox exposes.
pub fn acquire_ofd_write_lock_byte(
    file: &File,
    offset: u64,
    _purpose: CrossProcessLockPurpose,
) -> io::Result<bool> {
    set_ofd_lock_byte(file, offset, libc::F_WRLCK)
}

pub fn release_ofd_write_lock_byte(file: &File, offset: u64) -> io::Result<()> {
    set_ofd_lock_byte(file, offset, libc::F_UNLCK).map(|_| ())
}

fn set_ofd_lock_byte(file: &File, offset: u64, kind: libc::c_int) -> io::Result<bool> {
    let start = libc::off_t::try_from(offset)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "lock offset exceeds off_t"))?;
    let request = libc::flock {
        l_type: kind as libc::c_short,
        l_whence: libc::SEEK_SET as libc::c_short,
        l_start: start,
        l_len: 1,
        l_pid: 0,
    };
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &request) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if kind == libc::F_WRLCK
        && matches!(
            error.raw_os_error(),
            Some(code) if code == libc::EACCES || code == libc::EAGAIN
        )
    {
        return Ok(false);
    }
    Err(error)
}

/// Writes the 4-byte length last after invalidating the region so concurrent readers never observe
/// a torn record.
pub fn publish_slot_context(
    file: &File,
    slot: u64,
    purpose: CrossProcessLockPurpose,
) -> io::Result<LockAcquisitionContext> {
    publish_slot_context_with_provenance(file, slot, purpose, LockProvenance::HolderSetMember)
}

pub fn publish_slot_context_with_provenance(
    file: &File,
    slot: u64,
    purpose: CrossProcessLockPurpose,
    provenance: LockProvenance,
) -> io::Result<LockAcquisitionContext> {
    let offset = slot_record_offset(slot)?;
    let context = LockAcquisitionContext::capture(purpose, LockMode::Exclusive, provenance)?;
    let encoded = encoded_context(&context)?;
    let length = u32::try_from(encoded.len())
        .map_err(|_| io::Error::other("slot acquisition context exceeds its record region"))?;
    if u64::from(length) + 4 > SLOT_RECORD_STRIDE {
        return Err(io::Error::other(
            "slot acquisition context exceeds its fixed record region",
        ));
    }
    write_all_at(file, &[0, 0, 0, 0], offset)?;
    let mut payload = encoded;
    payload.resize(
        usize::try_from(SLOT_RECORD_STRIDE - 4).unwrap_or(usize::MAX),
        0,
    );
    write_all_at(file, &payload, offset + 4)?;
    write_all_at(file, &length.to_be_bytes(), offset)?;
    Ok(context)
}

pub fn clear_slot_context(file: &File, slot: u64) -> io::Result<()> {
    write_all_at(file, &[0, 0, 0, 0], slot_record_offset(slot)?)
}

/// Returns a slot's advisory acquisition record, if any; it may lag a just-acquired lock, outlive
/// an unlock, or name an origin process whose forked descendants still hold the OFD.
pub fn read_slot_context(file: &File, slot: u64) -> io::Result<Option<LockAcquisitionContext>> {
    let offset = slot_record_offset(slot)?;
    let mut length_bytes = [0_u8; 4];
    if !read_exact_at(file, &mut length_bytes, offset)? || length_bytes == [0, 0, 0, 0] {
        return Ok(None);
    }
    let length = u64::from(u32::from_be_bytes(length_bytes));
    if length == 0 || length > MAX_LOCK_ACQUISITION_RECORD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "slot acquisition context has an invalid length",
        ));
    }
    let mut contents = vec![0_u8; usize::try_from(length).unwrap_or(usize::MAX)];
    if !read_exact_at(file, &mut contents, offset + 4)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "slot acquisition context is truncated",
        ));
    }
    let context: LockAcquisitionContext = serde_json::from_slice(&contents)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    context.validate()?;
    Ok(Some(context))
}

fn slot_record_offset(slot: u64) -> io::Result<u64> {
    if slot >= SLOT_RECORD_BASE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "lock slot is outside the diagnostic record layout",
        ));
    }
    Ok(SLOT_RECORD_BASE + slot * SLOT_RECORD_STRIDE)
}

fn write_all_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = file.write_at(bytes, offset)?;
        if written == 0 {
            return Err(io::Error::other(
                "slot acquisition context write made no progress",
            ));
        }
        bytes = &bytes[written..];
        offset += written as u64;
    }
    Ok(())
}

fn read_exact_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<bool> {
    while !buffer.is_empty() {
        let read = file.read_at(buffer, offset)?;
        if read == 0 {
            return Ok(false);
        }
        buffer = &mut buffer[read..];
        offset += read as u64;
    }
    Ok(true)
}

/// Intentionally omits fsync: advisory context only, and fsyncing every acquisition would create
/// lock contention.
pub fn publish_lock_context(
    file: &File,
    purpose: CrossProcessLockPurpose,
    mode: LockMode,
    provenance: LockProvenance,
) -> io::Result<LockAcquisitionContext> {
    if provenance == LockProvenance::HolderSetMember {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "concurrent holders require separate holder-set entries",
        ));
    }
    let context = LockAcquisitionContext::capture(purpose, mode, provenance)?;
    let bytes = encoded_context(&context)?;
    let mut writer = file.try_clone()?;
    writer.set_len(0)?;
    writer.seek(SeekFrom::Start(0))?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(context)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LockProvenancePublication {
    /// The record that names this acquisition's lineage: its own, or the one
    /// an earlier acquisition by the same origin process already published.
    pub context: LockAcquisitionContext,
    /// Whether that earlier record already stood for this acquisition.
    pub reused: bool,
    pub records: usize,
}

/// Persists inherited lineage across drops (forked children may still hold the OFD) until cleared
/// by an exclusive acquisition; deduplicates by origin to stay within the record limit.
pub fn publish_lock_provenance_at(
    lock_path: &Path,
    purpose: CrossProcessLockPurpose,
    mode: LockMode,
    provenance: LockProvenance,
) -> io::Result<LockProvenancePublication> {
    if provenance != LockProvenance::ForkInheritedProcessTreeOrigin {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "persistent provenance entries require a fork-inherited origin",
        ));
    }
    let context = LockAcquisitionContext::capture(purpose, mode, provenance)?;
    let directory = ensure_context_directory(lock_path)?;
    let entries = bounded_provenance_entries(&directory)?;
    for entry in &entries {
        let Some(existing) = provenance_record_at(entry)? else {
            continue;
        };
        if existing.same_lineage(&context) {
            return Ok(LockProvenancePublication {
                context: existing,
                reused: true,
                records: entries.len(),
            });
        }
    }
    let records = entries.len().saturating_add(1);
    write_lock_provenance_entry(&directory, &context, entries.len())?;
    Ok(LockProvenancePublication {
        context,
        reused: false,
        records,
    })
}

/// One ordinary concurrent holder-set entry. Dropping it removes only this
/// acquisition's record; the kernel lock itself remains the caller's resource.
#[derive(Debug)]
pub struct LockHolderSetEntry {
    path: Option<std::path::PathBuf>,
}

impl Drop for LockHolderSetEntry {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn publish_lock_holder_at(
    lock_path: &Path,
    purpose: CrossProcessLockPurpose,
    mode: LockMode,
) -> io::Result<LockHolderSetEntry> {
    let (_, path) =
        create_lock_provenance_entry_at(lock_path, purpose, mode, LockProvenance::HolderSetMember)?;
    Ok(LockHolderSetEntry { path: Some(path) })
}

fn create_lock_provenance_entry_at(
    lock_path: &Path,
    purpose: CrossProcessLockPurpose,
    mode: LockMode,
    provenance: LockProvenance,
) -> io::Result<(LockAcquisitionContext, std::path::PathBuf)> {
    let context = LockAcquisitionContext::capture(purpose, mode, provenance)?;
    let directory = ensure_context_directory(lock_path)?;
    let entries = bounded_provenance_entries(&directory)?;
    let path = write_lock_provenance_entry(&directory, &context, entries.len())?;
    Ok((context, path))
}

fn bounded_provenance_entries(directory: &Path) -> io::Result<Vec<fs::DirEntry>> {
    let entries = fs::read_dir(directory)?
        .take(MAX_LOCK_PROVENANCE_DIRECTORY_ENTRIES + 1)
        .collect::<io::Result<Vec<_>>>()?;
    if entries.len() > MAX_LOCK_PROVENANCE_DIRECTORY_ENTRIES {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "lock provenance directory exceeds its cleanup bound",
        ));
    }
    Ok(entries)
}

/// The complete record one directory entry holds, when it is one of ours.
/// Anything else, including a record another writer is still replacing, is
/// no record at all here.
fn provenance_record_at(entry: &fs::DirEntry) -> io::Result<Option<LockAcquisitionContext>> {
    let name = entry.file_name();
    let Some(nonce) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
        return Ok(None);
    };
    if !is_record_nonce(nonce) {
        return Ok(None);
    }
    let metadata = match fs::symlink_metadata(entry.path()) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Ok(None);
    }
    Ok(read_lock_context_at(&entry.path()).ok().flatten())
}

fn is_record_nonce(nonce: &str) -> bool {
    nonce.len() == 32
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn write_lock_provenance_entry(
    directory: &Path,
    context: &LockAcquisitionContext,
    existing: usize,
) -> io::Result<std::path::PathBuf> {
    if existing >= MAX_LOCK_PROVENANCE_RECORDS {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "lock provenance set exceeds its entry limit",
        ));
    }
    let bytes = encoded_context(context)?;

    // A reader sees either no entry or one complete record. No fsync is
    // needed: this remains advisory context, not recovery state.
    let temporary = directory.join(format!("{}.tmp", context.nonce));
    let path = directory.join(format!("{}.json", context.nonce));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&temporary)?;
    if let Err(error) = file.write_all(&bytes) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::hard_link(&temporary, &path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::remove_file(&temporary) {
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

/// Caller must hold the exclusive kernel lock; preserves unknown files.
pub fn clear_lock_provenance_at(lock_path: &Path) -> io::Result<()> {
    let directory = context_directory(lock_path)?;
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => {
            validate_context_directory(&directory)?;
            entries
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let entries = entries
        .take(MAX_LOCK_PROVENANCE_DIRECTORY_ENTRIES + 1)
        .collect::<io::Result<Vec<_>>>()?;
    if entries.len() > MAX_LOCK_PROVENANCE_DIRECTORY_ENTRIES {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "lock provenance directory exceeds its cleanup bound",
        ));
    }
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(nonce) = name
            .strip_suffix(".json")
            .or_else(|| name.strip_suffix(".tmp"))
        else {
            continue;
        };
        if nonce.len() != 32
            || !nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            continue;
        }
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == unsafe { libc::geteuid() }
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Retire the now-empty provenance directory while the corresponding lock is
/// exclusively held and its resource itself is being deleted.
pub fn remove_lock_provenance_at(lock_path: &Path) -> io::Result<()> {
    clear_lock_provenance_at(lock_path)?;
    let directory = context_directory(lock_path)?;
    match fs::remove_dir(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn read_lock_provenance_at(lock_path: &Path) -> io::Result<Vec<LockAcquisitionContext>> {
    let directory = context_directory(lock_path)?;
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => {
            validate_context_directory(&directory)?;
            entries
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut contexts = Vec::new();
    for entry in entries.take(MAX_LOCK_PROVENANCE_RECORDS) {
        let entry = entry?;
        let name = entry.file_name();
        let Some(nonce) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        if nonce.len() != 32
            || !nonce
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            continue;
        }
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            continue;
        }
        if let Ok(Some(context)) = read_lock_context_at(&entry.path()) {
            contexts.push(context);
        }
    }
    Ok(contexts)
}

pub fn read_lock_context(file: &File) -> io::Result<Option<LockAcquisitionContext>> {
    let mut reader = file.try_clone()?;
    reader.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    reader
        .take(MAX_LOCK_ACQUISITION_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_LOCK_ACQUISITION_RECORD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "lock acquisition context exceeds its byte limit",
        ));
    }
    let context: LockAcquisitionContext = serde_json::from_slice(&bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("decode lock acquisition context: {error}"),
        )
    })?;
    context.validate()?;
    Ok(Some(context))
}

pub fn read_lock_context_at(path: &Path) -> io::Result<Option<LockAcquisitionContext>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "lock acquisition context is not a regular file",
        ));
    }
    read_lock_context(&file)
}

fn encoded_context(context: &LockAcquisitionContext) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(context)
        .map_err(|error| io::Error::other(format!("encode lock acquisition context: {error}")))?;
    bytes.push(b'\n');
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_LOCK_ACQUISITION_RECORD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "lock acquisition context exceeds its byte limit",
        ));
    }
    Ok(bytes)
}

fn context_directory(lock_path: &Path) -> io::Result<std::path::PathBuf> {
    let name = lock_path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "lock path has no filename"))?;
    let mut context_name = std::ffi::OsString::from(".");
    context_name.push(name);
    context_name.push(".holders");
    Ok(lock_path.with_file_name(context_name))
}

fn ensure_context_directory(lock_path: &Path) -> io::Result<std::path::PathBuf> {
    let directory = context_directory(lock_path)?;
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    validate_context_directory(&directory)?;
    Ok(directory)
}

fn validate_context_directory(directory: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "lock provenance directory is not a private owned real directory",
        ));
    }
    Ok(())
}

fn parse_process_start_ticks(stat: &str) -> io::Result<u64> {
    let after_name = stat
        .rfind(") ")
        .map(|index| &stat[index + 2..])
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "process stat is missing its command terminator",
            )
        })?;
    after_name
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "process stat is missing starttime",
            )
        })?
        .parse::<u64>()
        .map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("process starttime is invalid: {error}"),
            )
        })
}

/// Serialize reference-bearing transcript/log publication with diagnostic
/// retirement. The returned lock is the kernel lease; no PID is authority.
pub fn diagnostic_reference_publication(shared: &Path) -> io::Result<HeldFlock> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(shared.join("diagnostic-references.lock"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } || metadata.nlink() != 1
    {
        return Err(io::Error::other("invalid diagnostic reference lock"));
    }
    let purpose = CrossProcessLockPurpose::DiagnosticReferencePublication;
    let file = loop {
        match HeldFlock::acquire(file, LockMode::Exclusive, false, purpose)? {
            Ok(held) => break held,
            Err((again, _interrupted)) => file = again,
        }
    };
    let named = std::fs::symlink_metadata(shared.join("diagnostic-references.lock"))?;
    if named.dev() != metadata.dev() || named.ino() != metadata.ino() {
        return Err(io::Error::other("diagnostic reference lock changed"));
    }
    publish_lock_context(
        file.file(),
        purpose,
        LockMode::Exclusive,
        LockProvenance::ExclusiveAcquisition,
    )?;
    Ok(file)
}

/// The repository addressed by a direct Git worktree metadata mutation.
/// Read-only worktree commands need no administration lease.
pub fn git_worktree_administration_repository(
    command: &std::process::Command,
) -> Option<std::path::PathBuf> {
    if Path::new(command.get_program()).file_name()? != "git" {
        return None;
    }
    let arguments = command.get_args().collect::<Vec<_>>();
    let mut directory = command
        .get_current_dir()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let mut index = 0;
    while index < arguments.len() {
        if arguments[index] == "-C" {
            index += 1;
            directory = directory.join(arguments.get(index)?);
        } else if arguments[index] == "-c" {
            index += 1;
        } else if arguments[index] == "worktree" {
            return arguments
                .get(index + 1)
                .filter(|action| {
                    ["add", "remove", "prune"]
                        .iter()
                        .any(|name| **action == std::ffi::OsStr::new(name))
                })
                .map(|_| directory);
        } else if !arguments[index].as_encoded_bytes().starts_with(b"-") {
            return None;
        }
        index += 1;
    }
    None
}

/// One persistent, owned inode per resolved common Git directory. Never
/// unlink or replace it: contenders must always meet the holder's inode.
pub fn git_worktree_administration_lock(common: &Path) -> io::Result<HeldFlock> {
    let common = fs::canonicalize(common)?;
    let state = common.join("seeddesk");
    match fs::DirBuilder::new().mode(0o700).create(&state) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(&state)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Git worktree administration state is not an owned real directory",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(state.join("worktree-administration.lock"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } || metadata.nlink() != 1
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Git worktree administration lock is not an owned single-link regular file",
        ));
    }
    HeldFlock::acquire(
        file,
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::GitWorktreeAdministration,
    )?
    .map_err(|(_, attempt)| {
        io::Error::other(format!(
            "Git worktree administration lock was not acquired: {attempt:?}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_test_seal::descriptors::ForkedDescriptorHolder;

    fn lock_file(directory: &Path) -> std::path::PathBuf {
        let path = directory.join("lock");
        seeddesk_atomic_file::write(&path, b"").unwrap();
        path
    }

    // A probe: whatever it acquires ends when its file closes at once.
    #[allow(clippy::disallowed_methods)]
    fn claim_now(path: &Path) -> LockAttempt {
        acquire_flock(
            &File::open(path).unwrap(),
            LockMode::Exclusive,
            true,
            CrossProcessLockPurpose::WorkspaceFrontendDraft,
        )
        .unwrap()
    }

    // Each test says how the lock it returns ends.
    #[allow(clippy::disallowed_methods)]
    fn locked(path: &Path) -> File {
        let file = File::open(path).unwrap();
        assert_eq!(
            acquire_flock(
                &file,
                LockMode::Exclusive,
                true,
                CrossProcessLockPurpose::WorkspaceFrontendDraft,
            )
            .unwrap(),
            LockAttempt::Acquired
        );
        file
    }

    #[test]
    fn a_lock_ended_only_by_close_stays_held_while_a_fork_holds_its_description() {
        let directory = tempfile::tempdir().unwrap();
        let path = lock_file(directory.path());
        let file = locked(&path);
        let _holder = ForkedDescriptorHolder::fork();
        drop(file);
        assert_eq!(
            claim_now(&path),
            LockAttempt::Contended,
            "this is the window HeldFlock exists for"
        );
    }

    #[test]
    fn worktree_administration_is_one_persistent_owned_inode_per_common_directory() {
        let directory = tempfile::tempdir().unwrap();
        let common = directory.path().join("common");
        fs::create_dir(&common).unwrap();
        let alias = directory.path().join("alias");
        std::os::unix::fs::symlink(&common, &alias).unwrap();
        let held = git_worktree_administration_lock(&alias).unwrap();
        let path = common.join("seeddesk/worktree-administration.lock");
        let inode = fs::metadata(&path).unwrap().ino();
        let contender = std::process::Command::new("/usr/bin/flock")
            .args(["--nonblock", "--exclusive"])
            .arg(&path)
            .arg("true")
            .status()
            .unwrap();
        assert_eq!(
            contender.code(),
            Some(1),
            "another process meets the holder"
        );
        drop(held);
        let next = git_worktree_administration_lock(&common).unwrap();
        assert_eq!(next.file().metadata().unwrap().ino(), inode);
        assert_eq!(next.file().metadata().unwrap().nlink(), 1);
        drop(next);
        fs::hard_link(&path, common.join("another-name")).unwrap();
        assert!(git_worktree_administration_lock(&common).is_err());
        fs::remove_file(common.join("another-name")).unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(common.join("elsewhere"), &path).unwrap();
        assert!(git_worktree_administration_lock(&common).is_err());
    }

    #[test]
    fn only_git_worktree_administration_commands_take_the_shared_lease() {
        for action in ["add", "remove", "prune", "list", "lock", "unlock"] {
            let mut command = std::process::Command::new("/usr/bin/git");
            command
                .current_dir("/repository")
                .args(["-C", "nested", "worktree", action]);
            assert_eq!(
                git_worktree_administration_repository(&command),
                ["add", "remove", "prune"]
                    .contains(&action)
                    .then(|| std::path::PathBuf::from("/repository/nested"))
            );
        }
        let mut command = std::process::Command::new("other");
        command.args(["worktree", "remove"]);
        assert!(git_worktree_administration_repository(&command).is_none());
    }

    #[test]
    fn a_held_flock_is_claimable_the_moment_it_drops_while_a_fork_holds_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = lock_file(directory.path());
        let held = HeldFlock::new(locked(&path));
        let _holder = ForkedDescriptorHolder::fork();
        drop(held);
        assert_eq!(claim_now(&path), LockAttempt::Acquired);
    }

    #[test]
    // The share is what this test is about; it stands for the forked child.
    #[allow(clippy::disallowed_methods)]
    fn a_held_flock_shared_with_a_child_stays_held_until_the_child_lets_go() {
        let directory = tempfile::tempdir().unwrap();
        let path = lock_file(directory.path());
        let held = HeldFlock::new(locked(&path));
        let (_descriptor, _share) = held.share_with_child();
        let child = ForkedDescriptorHolder::fork();
        drop(held);
        assert_eq!(claim_now(&path), LockAttempt::Contended);
        drop(child);
        assert_eq!(claim_now(&path), LockAttempt::Acquired);
    }

    #[test]
    // The share is what this test is about; it ends before the fork below.
    #[allow(clippy::disallowed_methods)]
    fn a_held_flock_unlocks_again_once_its_child_share_ends() {
        let directory = tempfile::tempdir().unwrap();
        let path = lock_file(directory.path());
        let held = HeldFlock::new(locked(&path));
        let (_descriptor, share) = held.share_with_child();
        drop(share);
        let _carrier = ForkedDescriptorHolder::fork();
        drop(held);
        assert_eq!(
            claim_now(&path),
            LockAttempt::Acquired,
            "a fork carrying the lock after its child exited must not hold it"
        );
    }

    #[test]
    fn an_inherited_flock_stays_held_until_the_child_keeping_it_lets_go() {
        let directory = tempfile::tempdir().unwrap();
        let path = lock_file(directory.path());
        let lease = HeldFlock::new(locked(&path)).into_inherited();
        let holder = ForkedDescriptorHolder::fork();
        drop(lease);
        assert_eq!(claim_now(&path), LockAttempt::Contended);
        drop(holder);
        assert_eq!(claim_now(&path), LockAttempt::Acquired);
    }

    #[test]
    // The raw primitive whose context this publishes; the file is its own.
    #[allow(clippy::disallowed_methods)]
    fn published_context_round_trips_and_is_advisory() {
        let file = tempfile::tempfile().unwrap();
        assert_eq!(
            acquire_flock(
                &file,
                LockMode::Exclusive,
                true,
                CrossProcessLockPurpose::WorkspaceFrontendDraft,
            )
            .unwrap(),
            LockAttempt::Acquired
        );
        let written = publish_lock_context(
            &file,
            CrossProcessLockPurpose::WorkspaceFrontendDraft,
            LockMode::Exclusive,
            LockProvenance::ExclusiveAcquisition,
        )
        .unwrap();
        let read = read_lock_context(&file).unwrap().unwrap();
        assert_eq!(read, written);
        assert!(read.describe().contains("purpose=workspace_frontend_draft"));
        release_flock(&file).unwrap();
        assert_eq!(
            read_lock_context(&file).unwrap(),
            Some(written),
            "the record deliberately survives unlock and cannot be authority"
        );
    }

    #[test]
    fn malformed_or_oversized_records_are_refused() {
        let mut malformed = tempfile::tempfile().unwrap();
        malformed.write_all(b"not json\n").unwrap();
        assert_eq!(
            read_lock_context(&malformed).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let mut oversized = tempfile::tempfile().unwrap();
        oversized
            .write_all(&vec![b'x'; MAX_LOCK_ACQUISITION_RECORD_BYTES as usize + 1])
            .unwrap();
        assert_eq!(
            read_lock_context(&oversized).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn inherited_acquisitions_are_a_provenance_set_until_exclusion() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("process-fence.lock");
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a lock file whose content nobody reads
        File::create(&path).unwrap();
        publish_lock_provenance_at(
            &path,
            CrossProcessLockPurpose::ChatProcessPresence,
            LockMode::Shared,
            LockProvenance::ForkInheritedProcessTreeOrigin,
        )
        .unwrap();
        publish_lock_provenance_at(
            &path,
            CrossProcessLockPurpose::ChatProcessPresenceDowngrade,
            LockMode::Shared,
            LockProvenance::ForkInheritedProcessTreeOrigin,
        )
        .unwrap();
        let contexts = read_lock_provenance_at(&path).unwrap();
        assert_eq!(contexts.len(), 2);
        assert!(contexts.iter().all(|context| {
            context.provenance == LockProvenance::ForkInheritedProcessTreeOrigin
        }));

        clear_lock_provenance_at(&path).unwrap();
        assert!(read_lock_provenance_at(&path).unwrap().is_empty());
        remove_lock_provenance_at(&path).unwrap();
        assert!(!context_directory(&path).unwrap().exists());
    }

    /// Guards against provenance exhaustion when a chat host re-claims presence for each started
    /// provider: repeated acquisitions from one origin share one lineage record and never hit the
    /// cap.
    #[test]
    fn one_origins_repeated_acquisitions_share_its_provenance_record() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("process-fence.lock");
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a lock file whose content nobody reads
        File::create(&path).unwrap();
        let publish = |purpose| {
            publish_lock_provenance_at(
                &path,
                purpose,
                LockMode::Shared,
                LockProvenance::ForkInheritedProcessTreeOrigin,
            )
            .unwrap()
        };
        let first = publish(CrossProcessLockPurpose::ChatProcessPresenceDowngrade);
        assert!(!first.reused);
        assert_eq!(first.records, 1);
        let presence = publish(CrossProcessLockPurpose::ChatProcessPresence);
        assert!(!presence.reused);
        assert_eq!(presence.records, 2);
        for _ in 0..MAX_LOCK_PROVENANCE_RECORDS + 8 {
            let again = publish(CrossProcessLockPurpose::ChatProcessPresence);
            assert!(again.reused);
            assert_eq!(again.context, presence.context);
            assert_eq!(again.records, 2);
        }
        assert_eq!(read_lock_provenance_at(&path).unwrap().len(), 2);

        let mut other = presence.context.clone();
        other.pid = other.pid.wrapping_add(1).max(1);
        other.nonce = "0".repeat(32);
        let records = context_directory(&path).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a fixture record in a fresh test directory
        std::fs::write(
            records.join(format!("{}.json", other.nonce)),
            encoded_context(&other).unwrap(),
        )
        .unwrap();
        assert!(!presence.context.same_lineage(&other));
        let again = publish(CrossProcessLockPurpose::ChatProcessPresence);
        assert!(again.reused);
        assert_eq!(again.records, 3);

        clear_lock_provenance_at(&path).unwrap();
        assert!(!publish(CrossProcessLockPurpose::ChatProcessPresence).reused);
    }

    #[test]
    fn a_provenance_set_reports_its_size_before_its_limit_refuses() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("process-fence.lock");
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a lock file whose content nobody reads
        File::create(&path).unwrap();
        let records = ensure_context_directory(&path).unwrap();
        let template = LockAcquisitionContext::capture(
            CrossProcessLockPurpose::ChatProcessPresence,
            LockMode::Shared,
            LockProvenance::ForkInheritedProcessTreeOrigin,
        )
        .unwrap();
        for origin in 1..LOCK_PROVENANCE_WARNING_RECORDS {
            let mut other = template.clone();
            other.pid = template.pid.wrapping_add(u32::try_from(origin).unwrap());
            other.nonce = format!("{origin:032x}");
            #[allow(clippy::disallowed_methods)]
            // atomic-write: exempt a fixture record in a fresh test directory
            std::fs::write(
                records.join(format!("{}.json", other.nonce)),
                encoded_context(&other).unwrap(),
            )
            .unwrap();
        }
        let published = publish_lock_provenance_at(
            &path,
            CrossProcessLockPurpose::ChatProcessPresence,
            LockMode::Shared,
            LockProvenance::ForkInheritedProcessTreeOrigin,
        )
        .unwrap();
        assert!(!published.reused);
        assert_eq!(published.records, LOCK_PROVENANCE_WARNING_RECORDS);
    }

    #[test]
    fn ordinary_shared_holder_removes_only_its_member_record() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("shared.lock");
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a lock file whose content nobody reads
        File::create(&path).unwrap();
        let holder = publish_lock_holder_at(
            &path,
            CrossProcessLockPurpose::TranscriptStageCreation,
            LockMode::Shared,
        )
        .unwrap();
        assert_eq!(read_lock_provenance_at(&path).unwrap().len(), 1);
        drop(holder);
        assert!(read_lock_provenance_at(&path).unwrap().is_empty());
    }
}
