//! Build preparation, make execution, and result recording.

use crate::chat_preview_scope;
use crate::chat_preview_scope_of;
use crate::diagnostic_line;
use crate::gate::artifacts::canonical::{
    carry_baseline_over_documentation, compose_app_only_vm_proof, compose_vm_lab_over_baseline,
    lab_repository_apps, lay_repository_apps_over_vm_lab, vm_lab_composition, LabRepositoryApps,
    VM_BUILD_REPOSITORY_APPS_ENV,
};
use crate::gate::artifacts::protected::{
    app_only_size_advisories, serve_build_artifact_handoff, BuildArtifactHandoff, HandoffHead,
    ProtectedArtifactDirectory,
};
use crate::gate::artifacts::receipts::{
    clear_preview_build_staging, clear_protected_build, clear_vm_lab_bundle, install_preview_build,
    persist_protected_build, persist_vm_lab_bundle, preview_build_staging_path,
    validate_vm_lab_artifacts,
};
use crate::gate::artifacts::types::{BuildReceipt, VmLabReceipt};
use crate::gate::broker::canonical_watch::{
    CanonicalWatch, RefreshAnswer, CANONICAL_COLLISION_ENV, CANONICAL_REFRESH_ENV,
};
use crate::gate::broker::repository_watch::{AssetRepositoryWatch, REPOSITORY_COLLISION_ENV};
use crate::gate::broker::state::{
    ActiveBrokerBuild, BrokerBuildState, BuildBrokerExecution, CanonicalMerge, GATE_PHASE_CLEANING,
    GATE_PHASE_FINALIZING, GATE_PHASE_RUNNING, GATE_PHASE_VALIDATING,
};
use crate::gate::output_log::{
    gate_log_ended_by_client_exit, GateLogHeader, GateLogStream, GateOutputLog,
    GATE_LOG_ENDED_BY_CANCELLATION, GATE_LOG_ENDED_BY_HOST_STOP,
};
use crate::gate::protocol::{
    write_build_frame, BuildRequestKind, TestAllProfileMode, VmTestCase, VmTestSelection,
    BUILD_BROKER_FRAME_MAX_BYTES, BUILD_BROKER_HEARTBEAT_INTERVAL,
    BUILD_BROKER_QUEUE_OBSERVATION_INTERVAL, BUILD_BROKER_STREAM_TIMEOUT, BUILD_FRAME_HEARTBEAT,
    BUILD_FRAME_STATUS, BUILD_FRAME_STDERR, BUILD_FRAME_STDOUT,
};
use crate::gate::protocol::{DiagnosticOperation, FocusedCommand, FreshInstallArguments};
use crate::gate::timing::{Stage, TIMING_ENV};
use crate::gate::{
    child_exit_observed_without_reaping, kill_process_group, spawn_build_output_pump,
    terminate_process_tree, wait_observed_child, BuildOutputRelay, RetainedBuildOutput,
};
use crate::shared_seeddesk_state_directory;
use crate::vm_controller;
use crate::BuildSandboxResources;
use crate::ChatWorkspace;
use crate::HotReloadEligibility;
use crate::WorkspaceAssessment;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::application_performance_protocol::ApplicationProcessRole;
use seeddesk_core::gate_history;
use seeddesk_core::repository_apps::{GateScope, PreviewScope};
use seeddesk_workflow::live_gate;
use std::{
    collections::BTreeSet,
    os::{
        fd::{AsFd, AsRawFd},
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
};

/// The wait status a refused or rejected acceptance answers its client with:
/// what a process that exited 1 leaves behind, so `make check` fails exactly
/// as it does for a gate that ran and did not pass.
const REFUSED_RAW_STATUS: i32 = 1 << 8;

/// Cancel any active or waiting `SDScheduler` requests belonging to this exact
/// broker attempt after `SIGKILL` stops the sandboxed client process group.
fn cancel_broker_sdscheduler_requests(workspace: &ChatWorkspace, attempt_id: &str) {
    let Ok(shared) = shared_seeddesk_state_directory(&workspace.common_git_directory) else {
        return;
    };
    let socket = seeddesk_workflow::sdscheduler_ipc::repo_socket_path(&shared);
    let _ = seeddesk_workflow::sdscheduler_ipc::cancel_matching_requests(
        &socket,
        &workspace.path,
        Some(attempt_id),
        std::time::Duration::from_secs(2),
    );
}

pub enum CompletedBrokerOutput {
    Accepted(BuildReceipt, Arc<ProtectedArtifactDirectory>),
    VmLab(VmLabReceipt, Arc<ProtectedArtifactDirectory>),
}

#[derive(Clone, Copy)]
pub struct BrokeredOperation<'a> {
    pub kind: BuildRequestKind,
    pub vm_case: Option<&'a VmTestCase>,
    pub vm_selection: Option<&'a VmTestSelection>,
    pub profile: bool,
    pub keep_going: bool,
    pub vm_keep_going: bool,
    pub focused_command: Option<&'a FocusedCommand>,
    pub fresh_install: Option<&'a FreshInstallArguments>,
}

impl BrokeredOperation<'static> {
    pub const fn plain(kind: BuildRequestKind) -> Self {
        Self {
            kind,
            vm_case: None,
            vm_selection: None,
            profile: false,
            keep_going: false,
            vm_keep_going: false,
            focused_command: None,
            fresh_install: None,
        }
    }
}

impl<'a> BrokeredOperation<'a> {
    pub fn of(requested: &'a crate::gate::protocol::AuthenticatedBuildRequest) -> Self {
        Self {
            kind: requested.kind,
            vm_case: requested.vm_case.as_ref(),
            vm_selection: requested.vm_selection.as_ref(),
            profile: requested.profile,
            keep_going: requested.keep_going,
            vm_keep_going: requested.vm_keep_going,
            focused_command: requested.focused_command.as_ref(),
            fresh_install: requested.fresh_install.as_ref(),
        }
    }
}

pub fn run_brokered_build(
    stream: UnixStream,
    execution: &BuildBrokerExecution,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    stop: &Arc<seeddesk_wait::Flag>,
    active_build: &ActiveBrokerBuild,
    profile: bool,
    keep_going: bool,
) -> Result<()> {
    run_brokered_operation(
        stream,
        execution,
        build_state,
        stop,
        active_build,
        BrokeredOperation {
            profile,
            keep_going,
            ..BrokeredOperation::plain(BuildRequestKind::Acceptance)
        },
    )
}

/// Value (`runtime`, `apps ID ...`, or `none` from `PreviewScope::hand_over`) read by
/// `scripts/vm-build.sh` to select what `make vm-build` builds; older scripts ignore it and build
/// the complete runtime, which the broker still accepts.
pub const VM_BUILD_HAND_OVER_ENV: &str = "SEEDDESK_VM_BUILD_HAND_OVER";

pub fn run_brokered_vm_lab_build(
    stream: UnixStream,
    execution: &BuildBrokerExecution,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    stop: &Arc<seeddesk_wait::Flag>,
    active_build: &ActiveBrokerBuild,
    fault_twins: bool,
) -> Result<()> {
    run_brokered_operation(
        stream,
        execution,
        build_state,
        stop,
        active_build,
        BrokeredOperation::plain(BuildRequestKind::VmLab { fault_twins }),
    )
}

pub(in crate::gate) fn broker_make_arguments(
    kind: BuildRequestKind,
    vm_case: Option<&VmTestCase>,
    vm_selection: Option<&VmTestSelection>,
    profile: bool,
    keep_going: bool,
    vm_keep_going: bool,
) -> (&'static str, Vec<String>) {
    let (target, mut arguments) = match kind {
        // The validated option travels as the same `make check` variable a
        // person types; the sandboxed script maps it to its one observer level.
        BuildRequestKind::Acceptance if profile => (
            "check",
            vec!["check".to_owned(), "GATE_PROFILE=1".to_owned()],
        ),
        BuildRequestKind::Acceptance => ("check", vec!["check".to_owned()]),
        BuildRequestKind::FlakeGate => ("flake-gate", vec!["flake-gate".to_owned()]),
        BuildRequestKind::VmLab { .. } => ("vm-build", vec!["vm-build".to_owned()]),
        BuildRequestKind::FocusedVm(mode) => (
            "test-vm",
            vec!["test-vm".to_owned(), format!("VM_MODE={}", mode.as_str())],
        ),
        BuildRequestKind::TestAllProfile(TestAllProfileMode::Light) => {
            ("test-all-profile", vec!["test-all-profile".to_owned()])
        }
        BuildRequestKind::TestAllProfile(TestAllProfileMode::Heavy) => (
            "test-all-profile",
            vec![
                "test-all-profile".to_owned(),
                "PROFILE_MODE=heavy".to_owned(),
            ],
        ),
        // `make focused` only hands the broker its command line, which the
        // sandbox runs itself (`broker_sandbox_command`): no target of the
        // worktree's Makefile stands between the request and the command.
        BuildRequestKind::FocusedCommand => ("focused", Vec::new()),
        BuildRequestKind::FreshInstall => ("fresh-install-test", Vec::new()),
        BuildRequestKind::PreviewBuild => ("preview-build", vec!["preview-build".to_owned()]),
    };
    if kind.takes_keep_going() && keep_going {
        arguments.push("KEEP_GOING=1".to_owned());
        if vm_keep_going {
            debug_assert!(matches!(kind, BuildRequestKind::TestAllProfile(_)));
            arguments.push("VM_KEEP_GOING=1".to_owned());
        }
    }
    if let Some(vm_case) = vm_case {
        debug_assert!(matches!(kind, BuildRequestKind::FocusedVm(_)));
        arguments.push(format!("VM_CASE={}", vm_case.as_str()));
    }
    // The variables a person types; the script judges them as it judges
    // those it reads from the file it stages in a SeedDesk worktree.
    if let Some(vm_selection) = vm_selection {
        debug_assert!(matches!(kind, BuildRequestKind::FocusedVm(_)));
        arguments.extend(vm_selection.variables());
    }
    (target, arguments)
}

/// Where a chat's acceptance names the asset repositories' apps the gate
/// stages beside the complete generation it hands over, which Try lays over
/// it; `scripts/test_job_gate.py` reads it, and an older gate ignores it.
pub const GATE_HAND_OVER_REPOSITORY_APPS_ENV: &str =
    seeddesk_core::gate_history::GATE_HAND_OVER_REPOSITORY_APPS_ENV;

/// Tells `scripts/test-all.sh` to hand over runtime only where a VM job already built it, deferring
/// the rest to Build preview; older scripts ignore it and hand over the full runtime.
pub const GATE_DEFER_RUNTIME_ENV: &str = "SEEDDESK_GATE_DEFER_RUNTIME";

fn is_checkout_specific_vm_revision(revision: &str) -> bool {
    if revision.starts_with("@{")
        || [
            "refs/bisect/",
            "refs/worktree/",
            "refs/rewritten/",
            "worktrees/",
            "main-worktree/",
        ]
        .iter()
        .any(|prefix| revision.starts_with(prefix))
    {
        return true;
    }
    let first = revision
        .split(['^', '~', '@', ':'])
        .next()
        .unwrap_or(revision);
    matches!(
        first,
        "ORIG_HEAD"
            | "FETCH_HEAD"
            | "CHERRY_PICK_HEAD"
            | "REVERT_HEAD"
            | "BISECT_HEAD"
            | "REBASE_HEAD"
            | "AUTO_MERGE"
    )
}

fn normalize_vm_revision_head(revision: &str) -> String {
    if revision == "@" {
        "HEAD".to_owned()
    } else if let Some(rest) = revision
        .strip_prefix('@')
        .filter(|rest| rest.starts_with('^') || rest.starts_with('~'))
    {
        format!("HEAD{rest}")
    } else {
        revision.to_owned()
    }
}

/// `selection` with its revision resolved to the exact commit it names in
/// `checkout`, where the focused VM test runs: make expands a variable's
/// text, so only an exact commit reaches it, as `scripts/test-vm.sh`
/// resolves one before it stages it. The script still checks that the commit
/// is reachable there.
pub(in crate::gate) fn resolve_vm_selection(
    checkout: &ChatWorkspace,
    selection: &VmTestSelection,
) -> Result<VmTestSelection> {
    use seeddesk_workflow::chat_range::GitReads;

    let Some(revision) = &selection.revision else {
        return Ok(selection.clone());
    };
    let refusal = || {
        anyhow::anyhow!(
            "VM_REVISION must name a commit reachable in this repository; {revision} names none in {}",
            checkout.path.display()
        )
    };
    if is_checkout_specific_vm_revision(revision) {
        return Err(refusal());
    }
    let normalized = normalize_vm_revision_head(revision);
    let expression = format!("{normalized}^{{commit}}");
    let answer = checkout
        .chat_git()?
        .read(&["rev-parse", "--verify", "--quiet", &expression])?;
    if answer.code != Some(0) {
        return Err(refusal());
    }
    let commit = String::from_utf8(answer.stdout)
        .context("resolved VM_REVISION is not UTF-8")?
        .trim()
        .to_owned();
    if commit.is_empty() {
        return Err(refusal());
    }
    Ok(selection.with_revision(Some(commit)))
}

/// The maintenance commands [`FOCUSED_COMMAND_ROUTER`] runs in the checkout at
/// once. None compiles or tests the source, so none gets a source receipt.
pub(in crate::gate) const LOCAL_MAINTENANCE_COMMANDS: [&str; 8] = [
    "make fmt",
    "make lockfiles",
    "make lockfiles CHECK=1",
    "make gate-info",
    "make gate-info GATE_INFO_FORMAT=json",
    "make flake-gate-info",
    "make tree-check",
    "make third-party-notices",
];

/// Whether a focused command may reach a Cargo phase, whose source its
/// receipts compare with the request's.
pub(in crate::gate) fn takes_source_receipts(command: &str) -> bool {
    !LOCAL_MAINTENANCE_COMMANDS.contains(&command)
        && !matches!(super::footage_base::requested(command), Ok(Some(_)))
}

/// Sandboxed focused-command router (`$1` = raw command): local maintenance commands run directly
/// (`make footage-base` only reports status since the broker already ran `footage_base::set`);
/// others use `scripts/focused.sh` when `SDSCHEDULER_SOCKET` is set, else `/bin/sh`.
pub(in crate::gate) const FOCUSED_COMMAND_ROUTER: &str = concat!(
    "case \"$1\" in 'make fmt'|'make lockfiles'|'make lockfiles CHECK=1'|",
    "'make gate-info'|'make gate-info GATE_INFO_FORMAT=json'|'make flake-gate-info'|",
    "'make tree-check'|'make third-party-notices') ",
    "exec /bin/sh -c \"$1\" ;; ",
    "'make footage-base'|'make footage-base COMMIT='*) ",
    "exec git log -1 '--format=This chat records from SeedDesk %H (%s).' ;; esac; ",
    "if [ -n \"${SDSCHEDULER_SOCKET:-}\" ] && [ -z \"${SEEDDESK_SDSCHEDULER_PLACED:-}\" ] ",
    "&& [ -f scripts/focused.sh ]; then ",
    "SEEDDESK_FOCUSED_COMMAND=\"$1\" exec /bin/sh scripts/focused.sh \"$1\"; fi; ",
    "exec /bin/sh -c \"$1\""
);

pub(in crate::gate) fn broker_sandbox_command(
    operation: &BrokeredOperation<'_>,
) -> (&'static Path, &'static str, Vec<String>) {
    if let Some(arguments) = operation.fresh_install {
        return (
            Path::new("/usr/bin/python3"),
            "fresh-install-test",
            arguments.argv(),
        );
    }
    match operation.focused_command {
        Some(command) => (
            Path::new("/bin/sh"),
            "focused",
            vec![
                "-c".to_owned(),
                FOCUSED_COMMAND_ROUTER.to_owned(),
                "focused".to_owned(),
                command.as_str().to_owned(),
            ],
        ),
        None => {
            let (target, arguments) = broker_make_arguments(
                operation.kind,
                operation.vm_case,
                operation.vm_selection,
                operation.profile,
                operation.keep_going,
                operation.vm_keep_going,
            );
            (Path::new("/usr/bin/make"), target, arguments)
        }
    }
}

pub fn run_brokered_operation(
    stream: UnixStream,
    execution: &BuildBrokerExecution,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    stop: &Arc<seeddesk_wait::Flag>,
    active_build: &ActiveBrokerBuild,
    operation: BrokeredOperation<'_>,
) -> Result<()> {
    run_brokered_operation_inner(
        stream,
        execution,
        build_state,
        stop,
        active_build,
        operation,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_brokered_operation_inner(
    mut stream: UnixStream,
    execution: &BuildBrokerExecution,
    build_state: &Arc<Mutex<BrokerBuildState>>,
    stop: &Arc<seeddesk_wait::Flag>,
    active_build: &ActiveBrokerBuild,
    operation: BrokeredOperation<'_>,
) -> Result<()> {
    let BrokeredOperation {
        kind,
        vm_case,
        vm_selection,
        profile,
        keep_going,
        vm_keep_going,
        focused_command,
        fresh_install,
    } = operation;
    ensure!(
        (vm_case.is_none() && vm_selection.is_none())
            || matches!(kind, BuildRequestKind::FocusedVm(_)),
        "only a focused VM diagnostic may select a case, repetitions or a revision"
    );
    ensure!(
        !profile || kind == BuildRequestKind::Acceptance,
        "only an acceptance gate takes the profile option"
    );
    ensure!(
        !keep_going || kind.takes_keep_going(),
        "only an acceptance gate, a Flake Gate or a Full Repository diagnostic takes the keep-going option"
    );
    ensure!(
        !vm_keep_going || (keep_going && matches!(kind, BuildRequestKind::TestAllProfile(_))),
        "only a Full Repository diagnostic that keeps going takes the VM keep-going option"
    );
    ensure!(
        focused_command.is_some() == (kind == BuildRequestKind::FocusedCommand),
        "a focused command, and only a focused command, carries a command line"
    );
    ensure!(
        fresh_install.is_some() == (kind == BuildRequestKind::FreshInstall),
        "only a fresh-install diagnostic carries its arguments"
    );
    if kind == BuildRequestKind::FlakeGate {
        active_build.mark_flake_gate();
    }
    // A diagnostic is named before anything else, so every inspection of
    // the attempt says what it runs and its park, its wake and a restart's
    // rerun all know which request it was. A Full Repository diagnostic's
    // keep-going options are not part of it: only a focused command is rerun.
    let diagnostic = DiagnosticOperation::new(kind, vm_case, vm_selection, focused_command).map(
        |mut diagnostic| {
            diagnostic.fresh_install = fresh_install.cloned();
            diagnostic
        },
    );
    if let Some(diagnostic) = &diagnostic {
        active_build.mark_diagnostic(diagnostic.clone());
    }
    // Chats without a SeedDesk worktree still gate asset-repo work or run diagnostics in their gate
    // checkout at canonical.
    let chat_workspace = execution.workspace();
    // An acceptance or a Flake Gate stands for the commit the chat's branch
    // offers and reports. A worktree standing on another branch or a
    // detached commit would have it accept a commit nothing measures.
    if !kind.is_diagnostic() {
        crate::require_chat_checkouts_on_branch(&chat_workspace)?;
    }
    let footage_base = focused_command
        .map(|command| super::footage_base::requested(command.as_str()))
        .transpose()?
        .flatten();
    let workspace = &match footage_base {
        Some(commit) => super::footage_base::set(&chat_workspace, build_state, commit)?,
        None => gated_workspace(&chat_workspace, kind)?,
    };
    // Publish the source before inspection, classification and merge
    // forecasting. Parking owns this attempt through preparation too; the
    // preview and validated source are still determined below as before.
    let preparing_head = workspace.chat_git()?.head()?;
    active_build.note_phase("preparing", Some(&preparing_head));
    let focused_source = focused_command
        .filter(|command| takes_source_receipts(command.as_str()))
        .map(|_| crate::gate::focused_source::request(workspace));
    #[cfg(any(test, feature = "test-support"))]
    super::preparation_hold::hold(workspace, "preparing", active_build, stop)?;
    let vm_selection = vm_selection
        .map(|selection| resolve_vm_selection(workspace, selection))
        .transpose()?;
    let input_manifest = focused_command.and_then(|command| command.1.as_ref());
    // The manifest names files of the chat's workspace, which lies beside the
    // gate checkout an operation without a SeedDesk worktree runs in.
    let input_snapshot = input_manifest
        .map(|inputs| inputs.snapshot(&chat_workspace.directory))
        .transpose()?;
    if let Some(inputs) = input_manifest {
        // Metadata only: payloads never join the retained repository or log.
        let manifest = serde_json::to_string(inputs)?;
        let line = format!(
            "Diagnostic input manifest SHA256 {}: {manifest}\n",
            inputs.manifest_sha256()?
        );
        active_build.retain_broker_detail(&line);
        write_preparation_frame(
            active_build,
            &mut stream,
            BUILD_FRAME_STDOUT,
            line.as_bytes(),
        )?;
    }
    let chat_id = execution.chat_id;
    let preparation = active_build.timing.stage(Stage::Preparation);
    let mut operation_cleanup_notice = None;
    // An acceptance measures canonical before its gate, while it runs, and
    // once more before it accepts.
    let mut canonical_watch = None;
    // Each asset repository the chat committed in, measured the same way.
    let mut repository_watch = None;
    let mut app_work = Vec::new();
    let mut expected_repositories = Vec::new();
    let mut lab_repositories = Vec::new();
    // What an acceptance's range is offered once it passes: bound to the
    // attempt, written into its retained output's first line and closing it.
    let mut offer = None;
    let (mut expected_head, preview) = match kind {
        BuildRequestKind::Acceptance => {
            update_broker_build_state(build_state, None)?;
            let prepared = prepare_brokered_acceptance(workspace, |notice| {
                let line = format!("{notice}\n");
                active_build.retain_broker_detail(&line);
                write_preparation_frame(
                    active_build,
                    &mut stream,
                    BUILD_FRAME_STDOUT,
                    line.as_bytes(),
                )?;
                operation_cleanup_notice = Some(line);
                Ok(())
            })?;
            let PreparedAcceptance {
                head_oid: expected_head,
                preview,
                offer: prepared_offer,
                repositories,
                app_work: work,
            } = prepared;
            offer = Some(prepared_offer);
            expected_repositories = repositories;
            app_work = work;
            // Before anything expensive: a revision that cannot be merged
            // into the work its approval would meet is not acceptable, so it
            // is refused here rather than gated and then mentioned.
            let mut watch =
                CanonicalWatch::new(workspace, &active_build.attempt_id, &expected_head);
            if let Some(refusal) = watch.refusal_before_gate() {
                active_build.note_phase("refusing a conflicted revision", Some(&expected_head));
                return refuse_conflicted_revision(stream, stop, active_build, &refusal);
            }
            canonical_watch = Some(watch);
            let mut watch = AssetRepositoryWatch::new(
                &workspace.identity,
                &workspace.path,
                &active_build.attempt_id,
                &expected_head,
                &app_work,
            );
            if let Some(refusal) = watch.refusal_before_gate() {
                active_build.note_phase("refusing a conflicted revision", Some(&expected_head));
                return refuse_conflicted_revision(stream, stop, active_build, &refusal);
            }
            repository_watch = Some(watch);
            // Every acceptance runs its gate, a Markdown-only one included: a
            // Markdown file can name Test Jobs like any other file, and a
            // gate with nothing pending accepts at once.
            (expected_head, preview)
        }
        BuildRequestKind::FlakeGate => {
            let assessment = workspace.inspect().context("inspect Flake Gate source")?;
            if let Some(refusal) = uncommitted_refusal(&assessment) {
                bail!("The Flake Gate requires a clean committed snapshot. {refusal}");
            }
            app_work = assessment.app_work;
            (assessment.head_oid, PreviewScope::Bundle)
        }
        BuildRequestKind::PreviewBuild => {
            let prepared = prepare_brokered_preview_build(workspace, build_state)?;
            expected_repositories = prepared.repositories;
            app_work = prepared.app_work;
            (prepared.head_oid, prepared.preview)
        }
        BuildRequestKind::VmLab { fault_twins } => {
            // Withdraw the old in-memory projection before `prepare_brokered_vm_lab_build` replaces
            // the durable directory in place, so `vm_status` cannot advertise a deleted `Arc` if
            // this build later fails.
            update_broker_vm_lab_state(build_state, None)?;
            let (head_oid, composition, repositories) =
                prepare_brokered_vm_lab_build(workspace, fault_twins)?;
            if let Some(notice) = &repositories.notice {
                let line = format!("{notice}\n");
                active_build.retain_broker_detail(&line);
                write_preparation_frame(
                    active_build,
                    &mut stream,
                    BUILD_FRAME_STDOUT,
                    line.as_bytes(),
                )?;
            }
            lab_repositories = repositories.apps;
            (head_oid, composition)
        }
        BuildRequestKind::FocusedVm(_)
        | BuildRequestKind::TestAllProfile(_)
        | BuildRequestKind::FocusedCommand
        | BuildRequestKind::FreshInstall => {
            let (expected_head, preview, committed) = prepare_brokered_diagnostic(workspace)?;
            // A Full Repository run of an exact committed snapshot runs every
            // job of one commit, so the check history keeps it as the run
            // that says what exists at that commit.
            if committed && matches!(kind, BuildRequestKind::TestAllProfile(_)) {
                active_build.note_committed_snapshot();
            }
            (expected_head, preview)
        }
    };
    preparation.succeeded();
    // Gate scope recorded in receipts and handoff: registry preview apps, a complete generation, or
    // (for documentation) nothing beyond the inherited runtime.
    let scope = preview.gate_selection()?.into_gate_scope();
    let timing_identity = active_build.timing.configure(
        &active_build.attempt_id,
        &expected_head,
        kind,
        &workspace.path,
        profile,
    );
    active_build.note_phase("preparing sandbox", Some(&expected_head));
    // The preview is now fixed for this attempt: it makes the attempt an
    // authoritative gate for every frontend watching the chat, and the
    // attempt is validated against this same value when its build ends.
    if kind == BuildRequestKind::Acceptance {
        active_build.bind_preview(preview.clone())?;
        if let Some(offer) = &offer {
            active_build.bind_offer(offer.clone());
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    super::preparation_hold::hold(workspace, "preparing sandbox", active_build, stop)?;
    #[cfg(not(any(test, feature = "test-support")))]
    let check_host_storage = seeddesk_workflow::gate_checkpoint::check_host_storage;
    // Test fixtures stub capacity because Fedora's `/tmp` is a tmpfs of half RAM (under the 4 GiB
    // policy on an 8 GiB machine); `seeddesk-workflow` tests the policy itself.
    #[cfg(any(test, feature = "test-support"))]
    let check_host_storage = |paths: &[&Path]| {
        seeddesk_workflow::gate_checkpoint::check_host_storage_with(paths, |_| {
            Ok(seeddesk_workflow::gate_checkpoint::HOST_BOOKKEEPING_BYTES)
        })
    };
    check_host_storage(&[&workspace.common_git_directory, &workspace.build_proof_path])?;
    // Acceptance and Flake Gate hold the configured asset-repo clones they cover while running,
    // reporting covered and omitted repos in gate output and the closing notice.
    let gates = matches!(
        kind,
        BuildRequestKind::Acceptance | BuildRequestKind::FlakeGate
    );
    let clone_hold = gates
        .then(|| workspace.hold_asset_repository_clones())
        .flatten();
    let app_work_notice = if gates {
        if kind == BuildRequestKind::Acceptance {
            active_build.note_app_work(app_work.clone());
        }
        let notes = clone_hold
            .as_ref()
            .map(|hold| hold.notes(&workspace.app_worktrees))
            .unwrap_or_default();
        gated_app_work_notice(&execution.workspace(), workspace, &app_work)
            .into_iter()
            .chain(notes)
            .reduce(|notice, note| format!("{notice}\n{note}"))
    } else {
        None
    };
    let app_only = matches!(
        kind,
        BuildRequestKind::Acceptance | BuildRequestKind::PreviewBuild
    ) && preview.is_registry();
    let documentation = kind == BuildRequestKind::Acceptance && preview.is_documentation();
    stream
        .set_write_timeout(Some(BUILD_BROKER_STREAM_TIMEOUT))
        .context("bound Mutator build output writes")?;
    if let Some(identity) = &timing_identity {
        if let Ok(payload) = serde_json::to_vec(identity) {
            if let Err(error) = write_preparation_frame(
                active_build,
                &mut stream,
                crate::gate::protocol::BUILD_FRAME_TIMING,
                &payload,
            ) {
                active_build.timing.cancel();
                // A partial frame cannot be followed by ordinary gate output.
                return Err(error);
            }
        }
    }
    let setup = active_build.timing.stage(Stage::SandboxSetup);
    // Authoritative attempts log where every chat can read them; diagnostics log in the calling
    // chat's worktree so the agent can read the full answer after parking reaps the client.
    let output_log = match &diagnostic {
        None => open_gate_output_log(
            workspace,
            active_build,
            &expected_head,
            &expected_repositories,
            (kind == BuildRequestKind::Acceptance).then_some(&preview),
            offer.as_ref(),
            kind == BuildRequestKind::FlakeGate,
        ),
        Some(diagnostic) => {
            open_diagnostic_output_log(workspace, active_build, &expected_head, diagnostic)
        }
    };
    if let Some(source) = &focused_source {
        let line = crate::gate::focused_source::request_line(source);
        active_build.retain_broker_detail(&line);
        write_preparation_frame(
            active_build,
            &mut stream,
            BUILD_FRAME_STDOUT,
            line.as_bytes(),
        )?;
    }
    if let Some(log) = &output_log {
        if let Some(notice) = &operation_cleanup_notice {
            log.append(GateLogStream::Stdout, notice.as_bytes());
        }
        let notice = match &diagnostic {
            None => format!(
                "Attempt {}: the complete output of this gate attempt is retained, read-only for every chat, at {}. It outlives its shell client, parking, the end of this turn and a SeedDesk restart; use cancel_gate to stop it.\n",
                active_build.attempt_id,
                log.agent_path().display()
            ),
            Some(diagnostic) => format!(
                "Attempt {}: the complete output of this {} is retained {} at {}. It is a diagnostic and accepts nothing. It outlives its shell client; use cancel_gate to stop it, or park on it with inspect_gate {{\"park\": true}} once nothing else is left to do while it runs so Mutator owns the wait, however long the Test Worker Pool keeps it queued, and resumes you with its exit status.\n",
                active_build.attempt_id,
                diagnostic.noun(),
                if execution.workspace().has_worktree() {
                    "in this worktree"
                } else {
                    "in this chat's gate checkout"
                },
                log.agent_path().display()
            ),
        };
        if let Err(error) = write_preparation_frame(
            active_build,
            &mut stream,
            BUILD_FRAME_STDOUT,
            notice.as_bytes(),
        ) {
            active_build.timing.cancel();
            return Err(error);
        }
        if let Some(sentence) = app_work_notice.as_deref() {
            let notice = format!("{sentence}\n");
            log.append(GateLogStream::Stdout, notice.as_bytes());
            if let Err(error) = write_preparation_frame(
                active_build,
                &mut stream,
                BUILD_FRAME_STDOUT,
                notice.as_bytes(),
            ) {
                active_build.timing.cancel();
                return Err(error);
            }
        }
        if profile {
            // gate-output: a sentence for the person, naming the folder
            let notice = "GATE_PROFILE=1 changes nothing this authoritative gate runs and grants nothing on its own: every job run keeps its own log, verdict and timings below .artifacts/test-jobs/runs/ anyway.\n";
            log.append(GateLogStream::Stdout, notice.as_bytes());
            if let Err(error) = write_preparation_frame(
                active_build,
                &mut stream,
                BUILD_FRAME_STDOUT,
                notice.as_bytes(),
            ) {
                active_build.timing.cancel();
                return Err(error);
            }
        }
    } else {
        let notice = format!(
            "Attempt {}: this {} runs under this chat's build broker and outlives its shell client; use cancel_gate to stop it.\n",
            active_build.attempt_id,
            diagnostic
                .as_ref()
                .map_or("gate attempt", DiagnosticOperation::noun)
        );
        let _ = write_preparation_frame(
            active_build,
            &mut stream,
            BUILD_FRAME_STDOUT,
            notice.as_bytes(),
        );
    }
    // Every preview retains its exact payloads outside the incremental build
    // tree. Documentation inherits the runtime it already had.
    let artifact_handoff = match kind {
        BuildRequestKind::Acceptance if preview.is_documentation() => None,
        // The repository's preference is read for this acceptance, never
        // carried from the host's startup or changed under a running gate.
        BuildRequestKind::Acceptance => {
            let handoff = BuildArtifactHandoff::durable(&workspace.build_proof_path)?;
            let on_demand = crate::MutatorSettingsStore::open(&workspace.canonical_root)?
                .load()?
                .build_previews_on_demand;
            Some(if on_demand {
                handoff.accepting_deferral()
            } else {
                handoff
            })
        }
        // The runtime the acceptance deferred, frozen beside the proof it
        // completes and exchanged into its place once it is persisted.
        BuildRequestKind::PreviewBuild => Some(BuildArtifactHandoff::durable(
            &preview_build_staging_path(workspace)?,
        )?),
        // Offered whatever the bundle is composed from: a worktree whose
        // script predates the composition over the copied runtime builds and
        // freezes the complete runtime, and that is still a bundle.
        BuildRequestKind::VmLab { .. } => Some(BuildArtifactHandoff::durable_vm_lab(
            &workspace.vm_lab_path,
        )?),
        BuildRequestKind::FlakeGate
        | BuildRequestKind::FocusedVm(_)
        | BuildRequestKind::TestAllProfile(_)
        | BuildRequestKind::FocusedCommand
        | BuildRequestKind::FreshInstall => None,
    };
    // A bundle composed over the copied canonical runtime is written into the
    // very directory the handoff would have frozen into, once the sandbox
    // built what it was asked for and froze nothing.
    let vm_lab_publication = artifact_handoff
        .as_ref()
        .filter(|_| matches!(kind, BuildRequestKind::VmLab { .. }))
        .map(|handoff| Arc::clone(&handoff.publication));
    let app_only_proof = if app_only {
        artifact_handoff
            .as_ref()
            .map(|handoff| Arc::clone(&handoff.publication))
    } else {
        None
    };
    let process_lease = execution
        .process_store
        .as_ref()
        .map(|store| {
            store
                .claim_chat_process_presence(&workspace.identity)?
                .context("a replacement host is fencing this chat's brokered build")
        })
        .transpose()?;
    let (executable, target, arguments) = broker_sandbox_command(&BrokeredOperation {
        vm_selection: vm_selection.as_ref(),
        ..operation
    });
    let resources = match kind {
        BuildRequestKind::Acceptance => BuildSandboxResources::AUTHORITATIVE_GATE,
        // A preview build is the same set of release builds a VM lab bundle
        // starts from, without its fault twins.
        BuildRequestKind::VmLab { .. } | BuildRequestKind::PreviewBuild => {
            BuildSandboxResources::VM_LAB_BUILD
        }
        // The Full Repository diagnostic runs every job once, ignoring proofs
        // and writing none.
        BuildRequestKind::TestAllProfile(_) => BuildSandboxResources::FULL_REPOSITORY_DIAGNOSTIC,
        // The Flake Gate records each passing run in the shared proof store,
        // where the chat's make check and every other gate read it.
        BuildRequestKind::FlakeGate => BuildSandboxResources::FLAKE_GATE,
        BuildRequestKind::FocusedVm(_) => BuildSandboxResources::VM_DIAGNOSTIC,
        BuildRequestKind::FocusedCommand => BuildSandboxResources::FOCUSED_COMMAND,
        BuildRequestKind::FreshInstall => BuildSandboxResources::FRESH_INSTALL_DIAGNOSTIC,
    };
    let input_scratch = input_snapshot
        .as_ref()
        .map(|_| {
            crate::gate::diagnostic_inputs::scratch(
                &workspace.private_state_directory,
                &workspace.identity,
            )
        })
        .transpose()?;
    let mut command = workspace.sandboxed_build_helper_with_inputs(
        executable,
        &arguments,
        chat_id,
        resources,
        crate::BuildSandboxBindings {
            read_only_source: false,
            artifact_handoff: artifact_handoff.as_ref(),
            process_lease_fd: process_lease.as_ref().map(|lease| lease.file.as_raw_fd()),
            diagnostic_inputs: input_snapshot
                .as_ref()
                .zip(input_scratch.as_ref().map(|scratch| scratch.path())),
            broker_mounts: None,
        },
    )?;
    command.env(
        seeddesk_workflow::sdscheduler_ipc::ATTEMPT_ID_ENV,
        &active_build.attempt_id,
    );
    let request_kind = match kind {
        BuildRequestKind::Acceptance => "authoritative_gate",
        BuildRequestKind::FlakeGate => "flake_gate",
        _ if kind.is_diagnostic() => "diagnostic",
        _ => "authoritative_gate",
    };
    command.env(
        seeddesk_workflow::sdscheduler_ipc::REQUEST_KIND_ENV,
        request_kind,
    );
    if kind.is_diagnostic() {
        command.env("SEEDDESK_DIAGNOSTIC_ID", &active_build.attempt_id);
    }
    if focused_source.is_some() {
        command.env(crate::gate::focused_source::REQUEST_ENV, "1");
    }
    if let Some(identity) = &timing_identity {
        command.env(TIMING_ENV, &identity.attempt);
    }
    if kind == BuildRequestKind::FlakeGate {
        command.env("SEEDDESK_FLAKE_ATTEMPT", &active_build.attempt_id);
    }
    if matches!(
        kind,
        BuildRequestKind::Acceptance | BuildRequestKind::FlakeGate
    ) {
        // The attempt the gate opens in SDScheduler begins where this one
        // began, so every display measures the whole attempt.
        command.env(
            live_gate::ATTEMPT_STARTED_ENV,
            active_build.started_unix_ms.to_string(),
        );
    }
    if kind == BuildRequestKind::Acceptance {
        command.env(live_gate::ATTEMPT_ENV, &active_build.attempt_id);
        // This chat is one authoritative gate environment: the jobs its
        // previous gate failed run first. Like every gate, it starts nothing
        // further at its first failure and lets the running jobs finish.
        if let Some(environment) = gate_history::chat_environment(&workspace.identity) {
            command.env(gate_history::GATE_ENVIRONMENT_ENV, environment);
        }
        command.env(gate_history::GATE_HAND_OVER_ENV, preview.hand_over());
        // A complete generation's runtime only where a VM job built it: the
        // handoff takes the gate's word that it deferred the rest.
        if artifact_handoff
            .as_ref()
            .is_some_and(BuildArtifactHandoff::accepts_deferral)
        {
            command.env(GATE_DEFER_RUNTIME_ENV, "1");
        }
        if preview.builds_a_generation() {
            let beside = crate::repository_apps_beside_generation(&workspace.path, &app_work)?;
            if !beside.is_empty() {
                command.env(GATE_HAND_OVER_REPOSITORY_APPS_ENV, beside.join(" "));
            }
        }
        if let Some(watch) = &canonical_watch {
            command.env(CANONICAL_COLLISION_ENV, watch.request_path());
            // And where it is offered a canonical that still merges cleanly.
            command.env(CANONICAL_REFRESH_ENV, watch.refresh_path());
        }
        if let Some(path) = repository_watch
            .as_ref()
            .and_then(AssetRepositoryWatch::request_path)
        {
            command.env(REPOSITORY_COLLISION_ENV, path);
        }
    }
    if matches!(kind, BuildRequestKind::VmLab { .. }) {
        command.env(VM_BUILD_HAND_OVER_ENV, preview.hand_over());
        let applications = lab_repositories
            .iter()
            .flat_map(|repository: &LabRepositoryApps| repository.application_ids.iter())
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if !applications.is_empty() {
            command.env(
                VM_BUILD_REPOSITORY_APPS_ENV,
                applications.into_iter().collect::<Vec<_>>().join(" "),
            );
        }
    }
    if kind == BuildRequestKind::PreviewBuild {
        command.env(gate_history::GATE_HAND_OVER_ENV, preview.hand_over());
        // The asset repositories' apps the preview lays over the generation,
        // built and staged beside it as the deferring gate would have.
        let beside = crate::repository_apps_beside_generation(&workspace.path, &app_work)?;
        if !beside.is_empty() {
            command.env(GATE_HAND_OVER_REPOSITORY_APPS_ENV, beside.join(" "));
        }
    }
    if app_only && kind == BuildRequestKind::Acceptance {
        // Preserve legacy env for older registry recipes; current recipes opt into receipt-only
        // handoff via these app-preview env names, while older ones fall back to eager app builds.
        for (old, new) in [
            (
                "SEEDDESK_ARTIFACT_HANDOFF_SOCKET",
                "SEEDDESK_APP_PREVIEW_HANDOFF_SOCKET",
            ),
            (
                "SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL",
                "SEEDDESK_APP_PREVIEW_HANDOFF_CREDENTIAL",
            ),
            (
                "SEEDDESK_ARTIFACT_QUARANTINE",
                "SEEDDESK_APP_PREVIEW_QUARANTINE",
            ),
            (GATE_DEFER_RUNTIME_ENV, "SEEDDESK_GATE_DEFER_APP_PREVIEW"),
        ] {
            let value = command
                .get_envs()
                .find(|(name, _)| *name == std::ffi::OsStr::new(old))
                .and_then(|(_, value)| value.map(std::ffi::OsStr::to_os_string));
            command.env_remove(old);
            if let Some(value) = value {
                command.env(new, value);
            }
        }
    }
    if matches!(kind, BuildRequestKind::TestAllProfile(_)) {
        // Its summary lands where the broker reads it for the check history.
        command.env(live_gate::ATTEMPT_ENV, &active_build.attempt_id);
    }
    // Make the bwrap monitor a process-group leader (`--sync-fd` carries the lease); killing its
    // group hits setup helpers while bwrap's die-with-parent kills namespace init and the kernel
    // reaps all descendants (including session-escaping VMs).
    command.process_group(0);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if active_build.cancelled() {
        active_build.timing.cancel();
        bail!("the gate was cancelled before its sandbox started");
    }
    let sandbox = active_build.timing.stage(Stage::SandboxExecution);
    let mut child = command
        .spawn_supervised()
        .with_context(|| format!("start exact isolated `make {target}`"))?;
    setup.succeeded();
    active_build.note_phase(GATE_PHASE_RUNNING, None);
    active_build.note_process(
        child.id(),
        if kind == BuildRequestKind::Acceptance {
            ApplicationProcessRole::AuthoritativeGate
        } else {
            ApplicationProcessRole::DiagnosticGate
        },
    );
    // The Bubblewrap monitor now retains the same OFD until the complete
    // build sandbox is gone, including after an abrupt chat-host death.
    drop(process_lease);
    let Some(stdout) = child.stdout.take() else {
        terminate_process_tree(&mut child);
        bail!("capture isolated build stdout");
    };
    let Some(stderr) = child.stderr.take() else {
        terminate_process_tree(&mut child);
        bail!("capture isolated build stderr");
    };

    let writer = Arc::new(Mutex::new(stream));
    let connected = Arc::new(AtomicBool::new(true));
    let output_cancelled = match seeddesk_wait::Flag::new() {
        Ok(flag) => Arc::new(flag),
        Err(error) => {
            terminate_process_tree(&mut child);
            return Err(error).context("prepare the end of isolated build output");
        }
    };
    // Subscribed before the first look at the cancellation, so a request
    // made between a look and the wait still ends that wait.
    let attention = match active_build.attention.subscribe() {
        Ok(attention) => attention,
        Err(error) => {
            terminate_process_tree(&mut child);
            return Err(error).context("prepare to hear a gate cancellation");
        }
    };
    let process = match seeddesk_wait::Process::of_child(&child) {
        Ok(process) => process,
        Err(error) => {
            terminate_process_tree(&mut child);
            return Err(error).context("pin the isolated Mutator build");
        }
    };
    let retained = RetainedBuildOutput {
        tail: Arc::clone(&active_build.output),
        log: output_log.clone(),
        host_unusable: Arc::clone(&active_build.host_unusable),
    };
    let relay = BuildOutputRelay {
        writer: Arc::clone(&writer),
        connected: Arc::clone(&connected),
        detached: Arc::clone(&active_build.detached),
        client_disconnected: Arc::clone(&active_build.client_disconnected),
    };
    let stdout_thread = match spawn_build_output_pump(
        stdout,
        BUILD_FRAME_STDOUT,
        relay.clone(),
        Arc::clone(&output_cancelled),
        retained.clone(),
    ) {
        Ok(thread) => thread,
        Err(error) => {
            terminate_process_tree(&mut child);
            return Err(error);
        }
    };
    let stderr_thread = match spawn_build_output_pump(
        stderr,
        BUILD_FRAME_STDERR,
        relay,
        Arc::clone(&output_cancelled),
        retained,
    ) {
        Ok(thread) => thread,
        Err(error) => {
            output_cancelled.raise();
            terminate_process_tree(&mut child);
            let _ = stdout_thread.join();
            return Err(error);
        }
    };
    let handoff_cancelled = match seeddesk_wait::Flag::new() {
        Ok(flag) => Arc::new(flag),
        Err(error) => {
            output_cancelled.raise();
            terminate_process_tree(&mut child);
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err(error).context("prepare the end of the artifact handoff");
        }
    };
    // The commit the handoff freezes for, which follows the gate onto a
    // merge of canonical it takes while it runs.
    let handoff_head = HandoffHead::new(&expected_head);
    let handoff_thread = if let Some(artifact_handoff) = artifact_handoff {
        let handoff_thread_cancelled = Arc::clone(&handoff_cancelled);
        let handoff_workspace = workspace.clone();
        let handoff_expected_head = handoff_head.clone();
        let handoff_expected_scope = scope.clone().unwrap_or(GateScope::Full);
        let handoff_timing = active_build.timing.clone();
        match thread::Builder::new()
            .name("mutator-artifact-handoff".to_owned())
            .spawn(move || {
                serve_build_artifact_handoff(
                    artifact_handoff,
                    handoff_workspace,
                    handoff_expected_head,
                    handoff_expected_scope,
                    handoff_thread_cancelled,
                    Some(handoff_timing),
                )
            }) {
            Ok(thread) => Some(thread),
            Err(error) => {
                output_cancelled.raise();
                terminate_process_tree(&mut child);
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(error).context("start protected artifact handoff");
            }
        }
    } else {
        None
    };

    let mut termination_sent = false;
    let mut next_heartbeat = seeddesk_core::clock::behaviour() + BUILD_BROKER_HEARTBEAT_INTERVAL;
    let shared_state = shared_seeddesk_state_directory(&workspace.common_git_directory).ok();
    let mut queued = false;
    let mut next_queue_observation = seeddesk_core::clock::behaviour();
    let status = loop {
        // A gate can be alive and deliberately idle while waiting for
        // SDScheduler capacity before its first job starts.
        if seeddesk_core::clock::behaviour() >= next_queue_observation {
            let observed = live_gate::observe(shared_state.as_deref(), &active_build.attempt_id)
                .is_some_and(|obs| obs.queued);
            if observed != queued {
                queued = observed;
                active_build.note_queued(queued);
            }
            next_queue_observation =
                seeddesk_core::clock::behaviour() + BUILD_BROKER_QUEUE_OBSERVATION_INTERVAL;
        }
        if (stop.is_raised() || active_build.cancelled()) && !termination_sent {
            if let Some(log) = &output_log {
                log.note_termination(early_end_reason(active_build, stop, kind, focused_command));
            }
            active_build.timing.cancel();
            kill_process_group(&child);
            cancel_broker_sdscheduler_requests(workspace, &active_build.attempt_id);
            termination_sent = true;
        }
        let canonical_line = canonical_watch
            .as_mut()
            .filter(|_| !termination_sent)
            .and_then(CanonicalWatch::watch);
        let repository_line = repository_watch
            .as_mut()
            .filter(|_| !termination_sent)
            .and_then(AssetRepositoryWatch::watch);
        for line in canonical_line.into_iter().chain(repository_line) {
            if let Some((sentence, source_label)) = canonical_watch
                .as_ref()
                .and_then(|watch| {
                    watch
                        .wake_sentence()
                        .map(|sentence| (sentence, watch.source_label()))
                })
                .or_else(|| {
                    repository_watch
                        .as_ref()
                        .and_then(AssetRepositoryWatch::wake_sentence)
                        .map(|sentence| (sentence, None))
                })
            {
                active_build.note_canonical_collision(sentence, source_label);
            }
            active_build.retain_broker_detail(&line);
            if connected.load(Ordering::Acquire) && !active_build.broker_owns_wait() {
                let written = writer.lock().map_err(|_| ()).and_then(|mut writer| {
                    write_build_frame(&mut *writer, BUILD_FRAME_STDOUT, line.as_bytes())
                        .map_err(|_| ())
                });
                if written.is_err() {
                    connected.store(false, Ordering::Release);
                    active_build.note_client_disconnected();
                }
            }
        }
        // Gate evaluated an offered canonical merge: no-op if no jobs change, otherwise the gate
        // pauses its jobs for this chat to merge and resumes on the resulting commit.
        if let Some(answer) = canonical_watch
            .as_mut()
            .filter(|_| !termination_sent)
            .and_then(CanonicalWatch::take_answer)
            .filter(|answer| answer.merge)
        {
            let watch = canonical_watch
                .as_mut()
                .expect("an answer comes from the canonical watch");
            let gated = watch.head().to_owned();
            match merge_canonical_for_gate(
                workspace,
                &gated,
                &answer,
                &preview,
                &expected_repositories,
                &active_build.attempt_id,
                child.id(),
            ) {
                Ok((merged, merged_offer)) => {
                    watch.conclude(
                        &answer,
                        Ok((merged.as_str(), active_build.attempt_id.as_str())),
                    );
                    handoff_head.set(&merged);
                    if let Some(repositories) = repository_watch.as_mut() {
                        repositories.rehead(&merged);
                    }
                    active_build.bind_offer(merged_offer.clone());
                    offer = Some(merged_offer);
                    active_build.note_canonical_merge(CanonicalMerge {
                        source: crate::MergeSource::Canonical.describe(&workspace.base_branch),
                        incoming: answer.incoming.clone(),
                        from: gated,
                        merged: merged.clone(),
                    });
                    expected_head = merged;
                }
                Err(reason) => watch.conclude(&answer, Err(&reason)),
            }
        }
        if seeddesk_core::clock::behaviour() >= next_heartbeat
            && connected.load(Ordering::Acquire)
            && !active_build.broker_owns_wait()
        {
            let heartbeat_result = writer.lock().map_err(|_| ()).and_then(|mut writer| {
                write_build_frame(&mut *writer, BUILD_FRAME_HEARTBEAT, &[]).map_err(|_| ())
            });
            if heartbeat_result.is_err() {
                connected.store(false, Ordering::Release);
                active_build.note_client_disconnected();
            }
            next_heartbeat = seeddesk_core::clock::behaviour() + BUILD_BROKER_HEARTBEAT_INTERVAL;
        }
        match child_exit_observed_without_reaping(&child) {
            Ok(true) => {
                // Keep the zombie's PID pinned until its entire process group
                // is signalled; only then stop pumps (including ones fed by an
                // escaped session) and reap the exact leader.
                kill_process_group(&child);
                output_cancelled.raise();
                break wait_observed_child(&mut child)
                    .context("reap completed isolated Mutator build")?;
            }
            Ok(false) => {}
            Err(error) => {
                output_cancelled.raise();
                terminate_process_tree(&mut child);
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                handoff_cancelled.raise();
                if let Some(handoff_thread) = handoff_thread {
                    let _ = handoff_thread.join();
                }
                return Err(error).context("poll isolated Mutator build");
            }
        }
        let connected_now = connected.load(Ordering::Acquire);
        let owns_client = connected_now && !active_build.broker_owns_wait();
        if !termination_sent && (stop.is_raised() || active_build.cancelled()) {
            // Stop or exact-attempt cancellation arrived above: send the
            // termination now rather than after the next wait.
            continue;
        }
        let mut next = next_queue_observation;
        if owns_client {
            next = next.min(next_heartbeat);
        }
        if !termination_sent {
            if let Some(at) = canonical_watch
                .as_ref()
                .and_then(CanonicalWatch::next_observation)
            {
                next = next.min(at);
            }
            if let Some(at) = repository_watch
                .as_ref()
                .and_then(AssetRepositoryWatch::next_observation)
            {
                next = next.min(at);
            }
        }
        let mut events = vec![(process.as_fd(), seeddesk_wait::Interest::Readable)];
        if !termination_sent {
            events.push((stop.as_fd(), seeddesk_wait::Interest::Readable));
            events.push((attention.as_fd(), seeddesk_wait::Interest::Readable));
        }
        for relay in [&stdout_thread, &stderr_thread] {
            if !relay.is_finished() {
                events.push((relay.as_fd(), seeddesk_wait::Interest::Readable));
            }
        }
        let waited =
            seeddesk_wait::first_ready(&events, &seeddesk_core::clock::behaviour_until(next));
        drop(events);
        let _ = attention.clear();
        if let Err(error) = waited {
            output_cancelled.raise();
            terminate_process_tree(&mut child);
            cancel_broker_sdscheduler_requests(workspace, &active_build.attempt_id);
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            handoff_cancelled.raise();
            if let Some(handoff_thread) = handoff_thread {
                let _ = handoff_thread.join();
            }
            return Err(error).context("wait for isolated Mutator build");
        }
    };
    if termination_sent || active_build.cancelled() {
        active_build.timing.cancel();
        // Close the race where the sandboxed child submitted a new SDScheduler
        // request right before SIGKILL took down its process group.
        cancel_broker_sdscheduler_requests(workspace, &active_build.attempt_id);
    }
    // Nothing reads the clones once the sandbox is gone.
    drop(clone_hold);
    if let Some(scratch) = &input_scratch {
        scratch
            .clear()
            .context("clean diagnostic scratch after its namespace ended")?;
    }
    active_build.note_exit_status(status);
    if let Some(log) = &output_log {
        log.note_exit(status.into_raw());
    }
    if status.success() {
        sandbox.succeeded();
    } else {
        drop(sandbox);
    }
    let drain = active_build.timing.stage(Stage::OutputDrain);
    let stdout_result = stdout_thread
        .join()
        .map_err(|_| anyhow::anyhow!("Mutator build stdout relay panicked"));
    let stderr_result = stderr_thread
        .join()
        .map_err(|_| anyhow::anyhow!("Mutator build stderr relay panicked"));
    handoff_cancelled.raise();
    let protected_build = match handoff_thread {
        Some(handoff_thread) => handoff_thread
            .join()
            .map_err(|_| anyhow::anyhow!("Mutator artifact handoff panicked"))
            .and_then(|result| result),
        None => Ok(None),
    };
    drain.succeeded();
    if kind == BuildRequestKind::Acceptance {
        active_build.note_jobs(live_gate::last_jobs(
            shared_state.as_deref(),
            &active_build.attempt_id,
        ));
    }

    // After namespace teardown, SIGKILL skips `finally` blocks, so reclaim only runs whose kernel
    // lease is free via an unprivileged helper; any gate may boot a guest, whereas focused-command
    // sandboxes lack VM hardware.
    if kind == BuildRequestKind::FreshInstall {
        // The namespace's death kills every guest. Its exact run leases are
        // now free, so remove only stopped overlays and finish any report
        // whose Python finally block could not run. Keep logs and frames.
        let mut cleanup = workspace.sandboxed_build_helper_command_inner(
            Path::new("/usr/bin/python3"),
            &["-B".into(), "tools/fresh-install/cleanup.py".into()],
            chat_id,
            BuildSandboxResources::DIAGNOSTIC_CLEANUP,
            None,
            None,
        )?;
        let output = cleanup
            .supervised_cleanup_output(stop, &attention, || active_build.cancelled())
            .context("clean stopped fresh-install guests")?;
        for bytes in [&output.stdout, &output.stderr] {
            active_build.retain_broker_detail(&String::from_utf8_lossy(bytes));
        }
        ensure!(
            output.status.success(),
            "stopped fresh-install cleanup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    if !matches!(
        kind,
        BuildRequestKind::FocusedCommand
            | BuildRequestKind::FreshInstall
            | BuildRequestKind::PreviewBuild
    ) {
        let helper = workspace.path.join("scripts/host_storage.py");
        if helper.is_file() && !helper.is_symlink() {
            active_build.note_phase(GATE_PHASE_CLEANING, None);
            let mut cleanup = workspace.sandboxed_build_helper_command_inner(
                Path::new("/usr/bin/python3"),
                &[
                    "-I".into(),
                    "-B".into(),
                    helper.to_string_lossy().into_owned(),
                    "clean-vm".into(),
                ],
                chat_id,
                BuildSandboxResources::VM_LAB_BUILD,
                None,
                None,
            )?;
            let output = cleanup
                .supervised_cleanup_output(stop, &attention, || active_build.cancelled())
                .context("clean stopped VM inputs")?;
            for bytes in [&output.stdout, &output.stderr] {
                active_build.retain_broker_detail(&String::from_utf8_lossy(bytes));
            }
            ensure!(
                output.status.success(),
                "cleanup of stopped VM inputs could not finish"
            );
        }
    }

    let protected_build = protected_build?;
    stdout_result?;
    stderr_result?;

    if focused_source.is_some() {
        let report = active_build
            .output
            .lock()
            .ok()
            .map(|output| output.source_receipts.report());
        if let (Some(log), Some(report)) = (&output_log, report) {
            log.record_detail(&format!("SEEDDESK_FOCUSED_SOURCE_SUMMARY {report}\n"));
        }
    }

    active_build.note_phase(GATE_PHASE_VALIDATING, None);
    let client_is_waiting =
        (connected.load(Ordering::Acquire) || active_build.broker_owns_wait()) && !stop.is_raised();
    if !client_is_waiting {
        active_build.timing.cancel();
        if let Some(log) = &output_log {
            log.note_termination(early_end_reason(active_build, stop, kind, focused_command));
        }
    }
    if status.success() {
        active_build.host_unusable.store(false, Ordering::Release);
    }
    if output_log
        .as_ref()
        .is_some_and(|log| log.storage_exhausted())
    {
        active_build.host_unusable.store(true, Ordering::Release);
        return Err(std::io::Error::new(std::io::ErrorKind::StorageFull,
            "SeedDesk host unusable: the disk filled while retaining gate output; free disk space and retry make check on the same commit").into());
    }
    let mut raw_status = status.into_raw();
    let mut rejection = None;
    let mut accepted_attestation = None;
    let mut completed_lab = None;
    // Canonical may have moved while the gate ran, or since the watch last
    // looked: a commit that no longer merges into it is not accepted,
    // whatever the gate's own verdict.
    if let Some(watch) = canonical_watch
        .as_mut()
        .filter(|_| client_is_waiting && !active_build.cancelled())
    {
        if let Some(refusal) = watch.refusal_after_gate() {
            if let Some(sentence) = watch.wake_sentence() {
                active_build.note_canonical_collision(sentence, watch.source_label());
            }
            rejection = Some(format!("\n{refusal}"));
            raw_status = REFUSED_RAW_STATUS;
        }
    }
    // So may the branch of any asset repository the chat committed in.
    if let Some(watch) = repository_watch
        .as_mut()
        .filter(|_| client_is_waiting && !active_build.cancelled())
    {
        if let Some(refusal) = watch.refusal_after_gate() {
            if let Some(sentence) = watch.wake_sentence() {
                active_build.note_canonical_collision(sentence, None);
            }
            rejection = Some(format!(
                "{}\n{refusal}",
                rejection.take().unwrap_or_default()
            ));
            raw_status = REFUSED_RAW_STATUS;
        }
    }
    if std::process::ExitStatus::from_raw(raw_status).success() && client_is_waiting {
        let validation = (!matches!(
            kind,
            BuildRequestKind::FlakeGate
                | BuildRequestKind::FocusedVm(_)
                | BuildRequestKind::TestAllProfile(_)
                | BuildRequestKind::FocusedCommand
                | BuildRequestKind::FreshInstall
        ))
        .then(|| active_build.timing.stage(Stage::Validation));
        let validated = if matches!(
            kind,
            BuildRequestKind::FlakeGate
                | BuildRequestKind::FocusedVm(_)
                | BuildRequestKind::TestAllProfile(_)
                | BuildRequestKind::FocusedCommand
                | BuildRequestKind::FreshInstall
        ) {
            Ok(None)
        } else if matches!(kind, BuildRequestKind::VmLab { .. }) {
            complete_vm_lab_bundle(
                workspace,
                &expected_head,
                &preview,
                &lab_repositories,
                protected_build.as_ref(),
                vm_lab_publication.as_ref(),
                active_build,
            )
            .map(Some)
        } else if documentation {
            protected_build
                .is_none()
                .then_some(())
                .context("a documentation gate unexpectedly handed off a release bundle")
                .and_then(|()| accept_documentation(workspace, &expected_head))
                .and_then(|(receipt, proof)| {
                    validate_brokered_acceptance(
                        workspace,
                        &expected_head,
                        &preview,
                        &receipt,
                        &expected_repositories,
                    )
                    .map(|receipt| Some(CompletedBrokerOutput::Accepted(receipt, proof)))
                })
        } else if app_only {
            (|| {
                let scope = scope
                    .clone()
                    .context("a registry preview names its applications")?;
                let (receipt, proof) = if let Some((receipt, proof)) = &protected_build {
                    (receipt.clone(), Arc::clone(proof))
                } else {
                    // Compatibility with a recipe that predates app-preview
                    // handoff: it built and staged its registry outputs.
                    let proof = app_only_proof
                        .as_ref()
                        .context("the application preview omitted its build proof")?;
                    crate::gate::artifacts::protected::retain_app_preview(
                        &workspace.path.join("target"),
                        proof,
                        scope.application_ids(),
                    )?;
                    (
                        BuildReceipt::gated(expected_head.clone(), scope.clone())
                            .with_app_size_advisories(app_only_size_advisories(workspace, &scope)?),
                        Arc::clone(proof),
                    )
                };
                let receipt = validate_brokered_acceptance(
                    workspace,
                    &expected_head,
                    &preview,
                    &receipt,
                    &expected_repositories,
                )?;
                // Theme data is accepted independently of any deferred app payloads.
                if kind == BuildRequestKind::PreviewBuild {
                    crate::gate::theme_preview::copy_accepted(
                        workspace,
                        &proof,
                        preview.theme_references(),
                    )?;
                } else {
                    crate::gate::theme_preview::retain(
                        workspace,
                        &proof,
                        preview.theme_references(),
                        &app_work,
                    )?;
                }
                if !receipt.awaits_runtime() {
                    let composition = active_build.timing.stage(Stage::AppComposition);
                    // An asset repository's apps are a user layer. Only built-in
                    // app outputs can be composed over the copied VM baseline.
                    let repository_apps = app_work.iter().any(|work| work.commits > 0);
                    if repository_apps
                        || !compose_app_only_vm_proof(workspace, &proof, &expected_head, &preview)?
                    {
                        let _ = diagnostic_line(format!(
                            "mutator_app_vm_composition_unavailable chat={} revision={} reason={}\n",
                            workspace.identity, expected_head,
                            if repository_apps { "asset-repository-apps" }
                            else { "no-compatible-canonical-baseline" }));
                    }
                    composition.succeeded();
                }
                Ok(Some(CompletedBrokerOutput::Accepted(receipt, proof)))
            })()
        } else {
            protected_build
                .as_ref()
                .context("build completed without freezing its release artifacts")
                .and_then(|(receipt, protected_artifacts)| {
                    let references = crate::gate::theme_preview::references(workspace, &app_work)?;
                    if kind == BuildRequestKind::PreviewBuild {
                        crate::gate::theme_preview::copy_accepted(
                            workspace,
                            protected_artifacts,
                            &references,
                        )?;
                    } else {
                        crate::gate::theme_preview::retain(
                            workspace,
                            protected_artifacts,
                            &references,
                            &app_work,
                        )?;
                    }
                    validate_brokered_acceptance(
                        workspace,
                        &expected_head,
                        &preview,
                        receipt,
                        &expected_repositories,
                    )
                    .map(|receipt| {
                        Some(CompletedBrokerOutput::Accepted(
                            receipt,
                            Arc::clone(protected_artifacts),
                        ))
                    })
                })
        };
        if let Some(validation) = validation {
            if validated.is_ok() {
                validation.succeeded();
            }
        }
        match validated {
            Ok(Some(CompletedBrokerOutput::VmLab(receipt, artifacts))) => {
                completed_lab = Some((receipt, artifacts));
            }
            Ok(Some(CompletedBrokerOutput::Accepted(receipt, artifacts))) => {
                accepted_attestation = Some((receipt, artifacts));
            }
            Ok(None) => {}
            Err(error) => {
                if seeddesk_workflow::gate_checkpoint::is_storage_error(&error) {
                    active_build.host_unusable.store(true, Ordering::Release);
                }
                rejection = Some(format!(
                    "\nMutator rejected a nominally successful {}: {error:#}\n",
                    kind.operation_label()
                ));
                raw_status = REFUSED_RAW_STATUS;
            }
        }
    }
    if !active_build.begin_finalization() {
        active_build.timing.cancel();
        raw_status = REFUSED_RAW_STATUS;
        rejection = Some("The gate was cancelled. Its output has not been accepted.\n".to_owned());
    }
    active_build.note_phase(GATE_PHASE_FINALIZING, None);
    let accepted = std::process::ExitStatus::from_raw(raw_status).success() && client_is_waiting;
    // Only a failure that answered a waiting client counts against the turn.
    if client_is_waiting
        && kind == BuildRequestKind::Acceptance
        && !accepted
        && !active_build.host_unusable.load(Ordering::Acquire)
    {
        active_build.note_failed();
    }
    let mut runtime_deferred = false;
    if accepted && kind == BuildRequestKind::Acceptance {
        let persistence = active_build.timing.stage(Stage::ProofPersistence);
        let attestation = accepted_attestation
            .take()
            .context("successful brokered build omitted its validated receipt")?;
        runtime_deferred = attestation.0.awaits_runtime();
        if let Err(error) = persist_protected_build(&attestation.1, &attestation.0) {
            clear_protected_build(workspace)?;
            return Err(error).context("persist the trusted Mutator build proof across restarts");
        }
        if let Err(error) = update_broker_build_state(build_state, Some(attestation)) {
            clear_protected_build(workspace)?;
            return Err(error);
        }
        if !expected_repositories.is_empty() {
            if let Ok(shared) = shared_seeddesk_state_directory(&workspace.common_git_directory) {
                if let Some(admin_socket) =
                    seeddesk_workflow::sdscheduler_ipc::existing_admin_socket(&shared)
                {
                    for (repo_name, repo_commit) in &expected_repositories {
                        let apps = app_work
                            .iter()
                            .find(|work| work.repository == *repo_name)
                            .map(|work| discover_clean_repo_apps(&work.path))
                            .unwrap_or_default();
                        if let Err(error) = seeddesk_workflow::sdscheduler_ipc::accept_repository(
                            &admin_socket,
                            &expected_head,
                            repo_name,
                            repo_commit,
                            &apps,
                            seeddesk_workflow::sdscheduler_ipc::DEFAULT_TIMEOUT,
                        ) {
                            let _ = diagnostic_line(format!(
                                "mutator_accept_repository_unrecorded chat={} repository={} error={:?}\n",
                                workspace.identity,
                                repo_name,
                                format!("{error:#}")
                            ));
                        }
                    }
                }
            }
        }
        persistence.succeeded();
    }
    if accepted && kind == BuildRequestKind::PreviewBuild {
        let persistence = active_build.timing.stage(Stage::ProofPersistence);
        let (receipt, staged) = accepted_attestation
            .take()
            .context("successful preview build omitted its validated runtime")?;
        let installed = persist_protected_build(&staged, &receipt)
            .and_then(|()| install_preview_build(workspace, &staged));
        let installed = match installed {
            Ok(installed) => installed,
            Err(error) => {
                let _ = clear_preview_build_staging(workspace);
                return Err(error).context("keep the preview's runtime beside its acceptance");
            }
        };
        update_broker_build_state(build_state, Some((receipt, installed)))?;
        persistence.succeeded();
    }
    if !accepted && kind == BuildRequestKind::PreviewBuild {
        let _ = clear_preview_build_staging(workspace);
    }
    if accepted && matches!(kind, BuildRequestKind::VmLab { .. }) {
        let lab = completed_lab
            .take()
            .context("successful VM lab build omitted its validated bundle")?;
        if let Err(error) = persist_vm_lab_bundle(&lab.1, &lab.0) {
            clear_vm_lab_bundle(workspace)?;
            return Err(error).context("persist the diagnostic VM lab bundle");
        }
        update_broker_vm_lab_state(build_state, Some(lab))?;
    }
    if let Some(detail) = rejection.as_ref() {
        active_build.retain_broker_detail(detail);
    }
    // An accepted gate closes with what the person is now offered, from the
    // classification this attempt was bound to, so the chat reports the
    // offer it will actually see rather than one it guessed.
    let closing = offer
        .as_ref()
        .filter(|_| accepted && kind == BuildRequestKind::Acceptance)
        .map(|offer| {
            let deferred = if runtime_deferred {
                "  No VM job needed this version's runtime, so this gate built none: the person's press on Build preview builds it, with no test, before Try this version previews it. Merge untested needs no runtime.\n"
            } else {
                ""
            };
            format!("\n{}{deferred}", offer.closing())
        });
    if let Some(closing) = &closing {
        active_build.retain_broker_detail(closing);
    }
    if client_is_waiting && active_build.broker_owns_wait() {
        if accepted {
            active_build.note_succeeded();
        }
    } else if client_is_waiting {
        let completion = active_build.timing.stage(Stage::Completion);
        let mut writer = match writer.lock() {
            Ok(writer) => writer,
            Err(_) => {
                if accepted && kind == BuildRequestKind::Acceptance {
                    let _ = update_broker_build_state(build_state, None);
                    clear_protected_build(workspace)?;
                }
                bail!("Mutator build output lock was poisoned");
            }
        };
        let mut answered = Ok(());
        if let Some(detail) = rejection {
            let detail = detail.as_bytes();
            answered = write_build_frame(
                &mut *writer,
                BUILD_FRAME_STDERR,
                &detail[..detail.len().min(BUILD_BROKER_FRAME_MAX_BYTES)],
            );
        }
        if answered.is_ok() && active_build.timing.is_cancelled() {
            if let Some(identity) = &timing_identity {
                if let Ok(payload) = serde_json::to_vec(&crate::gate::timing::TimingCancellation {
                    cancelled_attempt: identity.attempt.clone(),
                }) {
                    answered = write_build_frame(
                        &mut *writer,
                        crate::gate::protocol::BUILD_FRAME_TIMING,
                        &payload,
                    );
                }
            }
        }
        // The closing lines go with the status: a client that misses either
        // has not been told the gate passed.
        let answered = answered
            .and_then(|()| match &closing {
                Some(closing) => {
                    write_build_frame(&mut *writer, BUILD_FRAME_STDOUT, closing.as_bytes())
                }
                None => Ok(()),
            })
            .and_then(|()| {
                write_build_frame(&mut *writer, BUILD_FRAME_STATUS, &raw_status.to_be_bytes())
            });
        if answered.is_err() {
            // The shell client disappeared while receiving the final status
            // frame. Keep the validated proof/result and mark the attempt owed
            // to the chat host instead of discarding finished work.
            active_build.note_client_disconnected();
        }
        completion.succeeded();
        if accepted {
            active_build.note_succeeded();
        }
    }
    Ok(())
}

fn discover_clean_repo_apps(checkout: &Path) -> Vec<String> {
    let mut apps = Vec::new();
    let Ok(entries) = std::fs::read_dir(checkout) else {
        return apps;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if entry
            .path()
            .join(seeddesk_asset_repositories::assets::APP_MANIFEST)
            .is_file()
        {
            apps.push(name.to_owned());
        }
    }
    apps.sort();
    apps
}

/// Opens and attaches this authoritative attempt's retained output log; creation failure is
/// reported to the diagnostic stream and never blocks the gate.
fn open_gate_output_log(
    workspace: &ChatWorkspace,
    active_build: &ActiveBrokerBuild,
    head_oid: &str,
    expected_repositories: &[(String, String)],
    preview: Option<&PreviewScope>,
    offer: Option<&crate::gate::OfferReport>,
    flake_gate: bool,
) -> Option<Arc<GateOutputLog>> {
    let created =
        shared_seeddesk_state_directory(&workspace.common_git_directory).and_then(|shared| {
            GateOutputLog::create(
                &shared,
                &GateLogHeader {
                    flake_gate,
                    chat: &workspace.identity,
                    attempt: &active_build.attempt_id,
                    commit: head_oid,
                    expected_repositories,
                    preview,
                    worktree: &workspace.path,
                    started_unix_ms: active_build.started_unix_ms,
                },
                offer,
            )
        });
    match created {
        Ok(log) => {
            active_build.attach_output_log(Arc::clone(&log));
            Some(log)
        }
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_gate_log_unavailable chat={} attempt={} reason={}\n",
                workspace.identity,
                active_build.attempt_id,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            None
        }
    }
}

/// Opens and attaches this diagnostic attempt's retained output log in the chat's worktree;
/// creation failure is reported and never blocks the diagnostic.
fn open_diagnostic_output_log(
    workspace: &ChatWorkspace,
    active_build: &ActiveBrokerBuild,
    head_oid: &str,
    diagnostic: &DiagnosticOperation,
) -> Option<Arc<GateOutputLog>> {
    match GateOutputLog::create_diagnostic(
        &workspace.path,
        &GateLogHeader {
            flake_gate: false,
            chat: &workspace.identity,
            attempt: &active_build.attempt_id,
            commit: head_oid,
            expected_repositories: &[],
            preview: None,
            worktree: &workspace.path,
            started_unix_ms: active_build.started_unix_ms,
        },
        diagnostic,
    ) {
        Ok(log) => {
            active_build.attach_output_log(Arc::clone(&log));
            Some(log)
        }
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_diagnostic_log_unavailable chat={} attempt={} reason={}\n",
                workspace.identity,
                active_build.attempt_id,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            None
        }
    }
}

fn early_end_reason(
    active_build: &ActiveBrokerBuild,
    stop: &seeddesk_wait::Flag,
    kind: BuildRequestKind,
    focused_command: Option<&FocusedCommand>,
) -> String {
    if active_build.cancelled() {
        GATE_LOG_ENDED_BY_CANCELLATION.to_owned()
    } else if stop.is_raised() {
        GATE_LOG_ENDED_BY_HOST_STOP.to_owned()
    } else {
        gate_log_ended_by_client_exit(kind, focused_command)
    }
}

/// Retains documentation acceptance: carries forward a compatible copied canonical runtime baseline
/// for VM use if present, but succeeds without one.
fn accept_documentation(
    workspace: &ChatWorkspace,
    expected_head: &str,
) -> Result<(BuildReceipt, Arc<ProtectedArtifactDirectory>)> {
    let proof = Arc::new(ProtectedArtifactDirectory::create(
        workspace.build_proof_path.clone(),
    )?);
    let runtime_head_oid = carry_baseline_over_documentation(workspace, &proof)?
        .unwrap_or_else(|| expected_head.to_owned());
    let assessment = workspace
        .inspect()
        .context("reinspect Markdown-only workspace before accepting it")?;
    ensure!(
        matches!(
            assessment.eligibility,
            HotReloadEligibility::DocumentationOnly
        ),
        "the workspace is not eligible for Markdown-only acceptance"
    );
    Ok((
        BuildReceipt::documentation(expected_head, runtime_head_oid),
        proof,
    ))
}

/// A cancelled queued caller can stop waiting while this worker still owns
/// retained cancellation cleanup. Other disconnects keep their normal errors.
pub(in crate::gate) fn write_preparation_frame(
    active: &ActiveBrokerBuild,
    stream: &mut UnixStream,
    kind: u8,
    payload: &[u8],
) -> Result<()> {
    if active.broker_owns_wait() || active.client_cancellation_answered() {
        return Ok(());
    }
    if active.cancelled() && active.is_queued() {
        // Cancellation prevents any later adoption. An adoption which won
        // before that latch owns the answer, so observe it again here.
        if active.broker_owns_wait() {
            return Ok(());
        }
        if active.mark_client_cancellation_answered() {
            active.timing.cancel();
            if let Ok(cancellation) = serde_json::to_vec(&crate::gate::timing::TimingCancellation {
                cancelled_attempt: active.attempt_id.clone(),
            }) {
                let _ = write_build_frame(
                    &mut *stream,
                    crate::gate::protocol::BUILD_FRAME_TIMING,
                    &cancellation,
                )
                .and_then(|()| {
                    super::server::send_build_broker_error(
                        stream,
                        super::inspection::CANCELLATION_PENDING_NOTICE,
                    )
                });
            }
            // A failed local answer cannot retire unresolved remote custody.
            seeddesk_core::socket_end::end_socket(stream);
        }
        return Ok(());
    }
    if write_build_frame(&mut *stream, kind, payload).is_err() {
        // A shell client that disappears during preparation transfers the
        // attempt to the broker instead of aborting it.
        active.note_client_disconnected();
        seeddesk_core::socket_end::end_socket(stream);
    }
    Ok(())
}

/// Fails the acceptance like a failed gate (nonzero exit, reason on stdout) without starting a
/// sandbox, binding a preview, retaining a proof, or recording gate history; the prior proof was
/// already withdrawn at auth so the conflicted revision stays unoffered.
fn refuse_conflicted_revision(
    mut stream: UnixStream,
    stop: &Arc<seeddesk_wait::Flag>,
    active_build: &ActiveBrokerBuild,
    refusal: &str,
) -> Result<()> {
    stream
        .set_write_timeout(Some(BUILD_BROKER_STREAM_TIMEOUT))
        .context("bound the conflicted revision's refusal")?;
    ensure!(
        !stop.is_raised(),
        "build broker stopped before the conflicted revision was refused"
    );
    ensure!(
        active_build.begin_finalization(),
        "the conflicted revision's refusal was cancelled"
    );
    active_build.note_preparation_refusal(refusal);
    let refusal = refusal.as_bytes();
    write_preparation_frame(
        active_build,
        &mut stream,
        BUILD_FRAME_STDERR,
        &refusal[..refusal.len().min(BUILD_BROKER_FRAME_MAX_BYTES)],
    )?;
    write_preparation_frame(
        active_build,
        &mut stream,
        BUILD_FRAME_STATUS,
        &REFUSED_RAW_STATUS.to_be_bytes(),
    )?;
    active_build.note_failed();
    Ok(())
}

pub fn update_broker_build_state(
    build_state: &Arc<Mutex<BrokerBuildState>>,
    attestation: Option<(BuildReceipt, Arc<ProtectedArtifactDirectory>)>,
) -> Result<()> {
    let mut build_state = build_state
        .lock()
        .map_err(|_| anyhow::anyhow!("Mutator build attestation lock was poisoned"))?;
    build_state.revision = build_state.revision.wrapping_add(1);
    let (receipt, protected_artifacts) = match attestation {
        Some((receipt, protected_artifacts)) => (Some(receipt), Some(protected_artifacts)),
        None => (None, None),
    };
    build_state.attestation = receipt;
    build_state.protected_artifacts = protected_artifacts;
    Ok(())
}

/// Updates only the diagnostic VM lab projection (separate from acceptance state), advancing its
/// revision so running chats immediately republish `vm_status` on withdrawal or completion.
pub fn update_broker_vm_lab_state(
    build_state: &Arc<Mutex<BrokerBuildState>>,
    lab_bundle: Option<(VmLabReceipt, Arc<ProtectedArtifactDirectory>)>,
) -> Result<()> {
    let mut build_state = build_state
        .lock()
        .map_err(|_| anyhow::anyhow!("Mutator VM lab state lock was poisoned"))?;
    build_state.revision = build_state.revision.wrapping_add(1);
    build_state.lab_bundle = lab_bundle;
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub fn prepare_brokered_build(
    workspace: &ChatWorkspace,
    report: impl FnMut(String) -> Result<()>,
) -> Result<(String, PreviewScope)> {
    let prepared = prepare_brokered_acceptance(workspace, report)?;
    Ok((prepared.head_oid, prepared.preview))
}

pub struct PreparedAcceptance {
    pub head_oid: String,
    pub preview: PreviewScope,
    pub offer: crate::gate::OfferReport,
    pub repositories: Vec<(String, String)>,
    pub app_work: Vec<crate::AppWorktreeWork>,
}

pub fn prepare_brokered_acceptance(
    workspace: &ChatWorkspace,
    mut report: impl FnMut(String) -> Result<()>,
) -> Result<PreparedAcceptance> {
    // Authentication is the revocation point. Even a request whose worktree
    // inspection then fails must not let an older proof reappear after a
    // restart as though the newer build attempt never happened.
    clear_protected_build(workspace)?;
    let cleanup = workspace
        .chat_git()
        .and_then(|git| crate::settle_concluded_sequencer_markers(&git));
    if let Some(notice) = cleanup? {
        report(notice)?;
    }
    let assessment = workspace
        .inspect()
        .context("inspect Mutator workspace before its brokered build")?;
    if let Some(refusal) = uncommitted_refusal(&assessment) {
        bail!("{refusal}");
    }
    let preview = chat_preview_scope_of(workspace, &assessment)?;
    let offer = crate::gate::OfferReport::of(workspace, &assessment, Some(&preview), None);
    Ok(PreparedAcceptance {
        repositories: assessment.app_heads(),
        head_oid: assessment.head_oid,
        preview,
        offer,
        app_work: assessment.app_work,
    })
}

/// Merges canonical (or parent branch) into the clean `gated` worktree for `canonical_watch`; if
/// the merge fails or would alter the chat's range, preview, or app-repo commits, all changes are
/// undone and `Err` lets the gate continue on `gated`.
fn merge_canonical_for_gate(
    workspace: &ChatWorkspace,
    gated: &str,
    answer: &RefreshAnswer,
    preview: &PreviewScope,
    repositories: &[(String, String)],
    scheduler_attempt: &str,
    launcher_pid: u32,
) -> std::result::Result<(String, crate::gate::OfferReport), String> {
    let assessment = workspace
        .inspect()
        .map_err(|error| format!("this chat's worktree could not be inspected ({error:#})"))?;
    if assessment.head_oid != gated {
        return Err(format!(
            "this chat's branch moved to {} while the gate ran",
            crate::short_oid(&assessment.head_oid)
        ));
    }
    if assessment.uncommitted() {
        return Err("this chat's worktrees hold uncommitted changes".to_owned());
    }
    let described = crate::MergeSource::Canonical.describe(&workspace.base_branch);
    let places = workspace.git_places();
    let before = places
        .open()
        .and_then(|git| crate::MergeWorktreeState::read(&git))
        .map_err(|error| format!("this chat's worktree could not be inspected ({error:#})"))?;
    let merge = crate::merge_into_worktree(&places, &answer.incoming, &described, &mut |_| {})
        .map_err(|error| format!("Git could not merge it ({error:#})"))?;
    match &merge {
        crate::IncomingMerge::Merged { .. } => {}
        crate::IncomingMerge::AlreadyCurrent { .. } => {
            return Err("this chat already contains it".to_owned());
        }
        crate::IncomingMerge::Conflicted { paths, .. } => {
            let undone = crate::roll_back_stopped_merge(&places, &merge, &before).unwrap_or(false);
            return Err(format!(
                "it conflicted in {} after all{}",
                crate::path_count_label(paths.len()),
                if undone {
                    ""
                } else {
                    ", and the stopped merge could not be undone"
                }
            ));
        }
        crate::IncomingMerge::Refused { reason, .. } => {
            return Err(format!("Git refused it: {reason}"));
        }
    }
    let undo = |why: String| {
        let undone = places
            .open()
            .and_then(|git| {
                git.succeeds(
                    git.tree().reset(&["--quiet", "--keep", gated]),
                    "undo the merge the gate could not go on with",
                )
            })
            .unwrap_or(false);
        if undone {
            why
        } else {
            format!("{why}, and the merge could not be undone")
        }
    };
    let merged = match workspace.inspect() {
        Ok(merged) => merged,
        Err(error) => {
            return Err(undo(format!(
                "the merged worktree could not be inspected ({error:#})"
            )))
        }
    };
    if merged.uncommitted() || merged.head_oid == gated {
        return Err(undo("the merge left no clean merge commit".to_owned()));
    }
    if merged.app_heads() != repositories {
        return Err(undo(
            "this chat's asset repository commits changed while the gate ran".to_owned(),
        ));
    }
    match chat_preview_scope_of(workspace, &merged) {
        Ok(merged_preview) if merged_preview == *preview => {}
        Ok(_) => {
            return Err(undo(
                "the merge would change what this chat's work is previewed as".to_owned(),
            ))
        }
        Err(error) => {
            return Err(undo(format!(
                "the merge's preview could not be classified ({error:#})"
            )))
        }
    }
    let _ = (scheduler_attempt, launcher_pid);
    let offer = crate::gate::OfferReport::of(workspace, &merged, Some(preview), None);
    Ok((merged.head_oid, offer))
}

pub fn uncommitted_refusal(assessment: &WorkspaceAssessment) -> Option<String> {
    let mut dirty = Vec::new();
    if assessment.dirty {
        dirty.push(crate::SEEDDESK_REPOSITORY_NAME.to_owned());
    }
    dirty.extend(
        assessment
            .app_work
            .iter()
            .filter(|work| work.uncommitted)
            .map(|work| format!("{} ({})", work.repository, work.path.display())),
    );
    if dirty.is_empty() {
        return None;
    }
    if dirty.len() == 1 && assessment.dirty {
        return Some(
            "Mutator workspace is not a clean committed snapshot; jobs that passed for its commit keep their proofs"
                .to_owned(),
        );
    }
    Some(format!(
        "This chat's worktrees are not a clean committed snapshot: uncommitted changes are in {}. \
         Commit every intended change in each of them, and run make check again; jobs that passed \
         for a commit keep their proofs.",
        dirty.join(", ")
    ))
}

/// Returns the chat's SeedDesk worktree or, if absent, its gate checkout: gates move it to
/// canonical's committed state, whereas diagnostics run where the last gate or `make footage-base`
/// left it (initializing to canonical before the first gate) so diagnostics never invalidate an
/// existing offer.
pub fn gated_workspace(workspace: &ChatWorkspace, kind: BuildRequestKind) -> Result<ChatWorkspace> {
    if workspace.has_worktree() {
        return Ok(workspace.clone());
    }
    ensure!(
        has_gated_checkout(workspace, kind),
        "{}",
        crate::NO_WORKTREE_SENTENCE
    );
    if kind.is_diagnostic() {
        if let Some(gated) = workspace
            .gate_checkout()
            .context("read this chat's gate checkout")?
        {
            return Ok(gated);
        }
    }
    let canonical =
        crate::resolve_merge_source(crate::MergeSource::Canonical, &workspace.canonical_root)?;
    workspace
        .prepare_gate_checkout(&canonical)
        .context("check canonical's committed state out for this chat's gate")
}

/// Checks if an operation has a checkout: gates require a SeedDesk or asset-repo worktree to judge,
/// whereas diagnostics run for any workspace chat with a `gate_checkout_path`.
pub fn has_gated_checkout(workspace: &ChatWorkspace, kind: BuildRequestKind) -> bool {
    workspace.has_worktree()
        || !workspace.app_worktrees.is_empty()
        || (kind.is_diagnostic() && workspace.gate_checkout_path().is_some())
}

fn gated_app_work_notice(
    chat: &ChatWorkspace,
    gated: &ChatWorkspace,
    app_work: &[crate::AppWorktreeWork],
) -> Option<String> {
    let committed = crate::committed_app_work(app_work)?;
    Some(if chat.has_worktree() {
        format!(
            "This gate covers SeedDesk with this chat's commits in {committed}; each app \
             repository is compared with its own base."
        )
    } else {
        format!(
            "This chat has no SeedDesk worktree, so this gate covers its commits in {committed} \
             against canonical's committed state at {}, checked out for it at {}; each app \
             repository is compared with its own base.",
            crate::short_oid(&gated.base_oid),
            gated.path.display()
        )
    })
}

/// Validates acceptance against the exact starting SeedDesk commit and `expected_repositories`
/// asset-repo commits; fails if any worktree moved during the gate.
pub fn validate_brokered_acceptance(
    workspace: &ChatWorkspace,
    expected_head: &str,
    expected_preview: &PreviewScope,
    protected_receipt: &BuildReceipt,
    expected_repositories: &[(String, String)],
) -> Result<BuildReceipt> {
    let receipt = validate_brokered_build_success(
        workspace,
        expected_head,
        expected_preview,
        protected_receipt,
    )?;
    let repositories = crate::app_worktree_heads(workspace)?;
    if repositories != expected_repositories {
        bail!("this chat's asset repository worktrees changed during the build");
    }
    let key = crate::desktop_protocol_compatibility_at(
        &workspace.canonical_root,
        &receipt.runtime_head_oid,
    )?
    .contract_key;
    ensure!(
        key.is_none_or(|expected| receipt
            .contract_key
            .is_none_or(|claimed| claimed == expected)),
        "accepted receipt desktop contract key disagrees with its runtime source"
    );
    Ok(receipt
        .with_repositories(repositories)
        .with_contract_key(key))
}

pub struct PreparedPreviewBuild {
    pub head_oid: String,
    pub preview: PreviewScope,
    pub repositories: Vec<(String, String)>,
    pub app_work: Vec<crate::AppWorktreeWork>,
}

/// The [`PreparedPreviewBuild`] the accepted revision at HEAD awaits.
/// Anything else has nothing for a preview build to complete, and a leftover
/// staging directory of an interrupted one goes.
pub fn prepare_brokered_preview_build(
    workspace: &ChatWorkspace,
    build_state: &Arc<Mutex<BrokerBuildState>>,
) -> Result<PreparedPreviewBuild> {
    let assessment = workspace
        .inspect()
        .context("inspect Mutator workspace before its preview build")?;
    if let Some(refusal) = uncommitted_refusal(&assessment) {
        bail!("A preview describes an exact clean commit. {refusal}");
    }
    let receipt = build_state
        .lock()
        .map_err(|_| anyhow::anyhow!("Mutator build attestation lock was poisoned"))?
        .attestation
        .clone()
        .context("this chat holds no accepted revision whose preview still needs to be built")?;
    let receipt = crate::validate_attested_build(workspace, &assessment.head_oid, &receipt)?;
    ensure!(
        receipt.awaits_runtime(),
        "this revision's preview is already built: Try this version previews it"
    );
    let preview = chat_preview_scope(workspace)?;
    ensure!(
        !preview.is_documentation(),
        "a documentation revision needs no preview build"
    );
    clear_preview_build_staging(workspace)?;
    Ok(PreparedPreviewBuild {
        head_oid: assessment.head_oid,
        preview,
        repositories: receipt.repositories,
        app_work: assessment.app_work,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabRepositories {
    pub apps: Vec<LabRepositoryApps>,
    pub notice: Option<String>,
}

pub const OLDER_LAB_BUILD_NOTICE: &str = "This checkout's build scripts predate carrying the asset repositories' apps into a VM lab, so this bundle holds SeedDesk's own apps only. To have the apps of the repositories this chat opened in its lab, bring canonical in first: merge canonical into this chat's SeedDesk worktree, or, for a chat without one, run make check, which moves its gate checkout to canonical. Then run make vm-build again.";

/// Checks if `scripts/test_job_gate.py` supports `VM_BUILD_REPOSITORY_APPS_ENV`; older scripts
/// ignore it and stage nothing, which would cause the bundle to reject apps it never received.
fn checkout_carries_repository_apps(checkout: &Path) -> bool {
    crate::workspace::checkout_text(checkout, "scripts/test_job_gate.py", 4 * 1024 * 1024)
        .is_some_and(|source| source.contains(VM_BUILD_REPOSITORY_APPS_ENV))
}

/// Prepares a VM lab build (`PreviewScope::Bundle` for full runtime or registry/doc preview over
/// the copied canonical runtime, plus open asset-repo apps); `fault_twins` forces the complete
/// runtime because fault twins only exist there.
pub fn prepare_brokered_vm_lab_build(
    workspace: &ChatWorkspace,
    fault_twins: bool,
) -> Result<(String, PreviewScope, LabRepositories)> {
    // A later lab build supersedes only diagnostic bytes. It never clears or
    // rewrites the accepted proof standing beside them.
    clear_vm_lab_bundle(workspace)?;
    let assessment = workspace
        .inspect()
        .context("inspect Mutator workspace before its VM lab build")?;
    ensure!(
        !assessment.dirty,
        "Mutator VM lab source must be a clean committed snapshot"
    );
    let repositories = if assessment
        .app_work
        .iter()
        .any(|work| work.head_oid.is_some())
        && !checkout_carries_repository_apps(&workspace.path)
    {
        LabRepositories {
            apps: Vec::new(),
            notice: Some(OLDER_LAB_BUILD_NOTICE.to_owned()),
        }
    } else {
        LabRepositories {
            apps: lab_repository_apps(&assessment.app_work)?,
            notice: None,
        }
    };
    let composition = if fault_twins {
        PreviewScope::Bundle
    } else {
        vm_lab_composition(workspace, &assessment)
    };
    Ok((assessment.head_oid, composition, repositories))
}

/// Finalizes the diagnostic `make vm-build` bundle (full runtime with fault twins or changed
/// apps/docs over copied canonical runtime, plus asset-repo apps); its receipt never claims
/// acceptance.
fn complete_vm_lab_bundle(
    workspace: &ChatWorkspace,
    expected_head: &str,
    composition: &PreviewScope,
    lab_repositories: &[LabRepositoryApps],
    frozen: Option<&(BuildReceipt, Arc<ProtectedArtifactDirectory>)>,
    publication: Option<&Arc<ProtectedArtifactDirectory>>,
    active_build: &ActiveBrokerBuild,
) -> Result<CompletedBrokerOutput> {
    let assessment = workspace.inspect()?;
    ensure!(
        !assessment.dirty && assessment.head_oid == expected_head,
        "the workspace changed while its VM lab bundle was built"
    );
    let receipt = VmLabReceipt {
        head_oid: expected_head.to_owned(),
        accepted: false,
    };
    if let Some((frozen_receipt, artifacts)) = frozen {
        ensure!(
            frozen_receipt.head_oid == expected_head,
            "the VM lab handoff named a different revision"
        );
        validate_vm_lab_artifacts(artifacts, false)?;
        ensure!(
            vm_controller::artifacts_support_fault_profile(&artifacts.pinned_path()),
            "the VM lab build froze a runtime without its fault-instrumented twins"
        );
        lay_repository_apps_over_vm_lab(&workspace.path, artifacts, lab_repositories)?;
        validate_vm_lab_artifacts(artifacts, false)?;
        return Ok(CompletedBrokerOutput::VmLab(receipt, Arc::clone(artifacts)));
    }
    ensure!(
        *composition != PreviewScope::Bundle,
        "VM lab build completed without freezing its runtime artifacts"
    );
    let lab = publication.context("the VM lab bundle's directory disappeared")?;
    let stage = active_build.timing.stage(Stage::AppComposition);
    ensure!(
        compose_vm_lab_over_baseline(workspace, lab, expected_head, composition)?,
        "this chat's copied canonical runtime no longer fits this revision, so the bundle cannot be composed over it; run make vm-build FAULT_TWINS=1 to build the complete runtime instead"
    );
    lay_repository_apps_over_vm_lab(&workspace.path, lab, lab_repositories)?;
    stage.succeeded();
    validate_vm_lab_artifacts(lab, false)?;
    Ok(CompletedBrokerOutput::VmLab(receipt, Arc::clone(lab)))
}

pub fn prepare_brokered_diagnostic(
    workspace: &ChatWorkspace,
) -> Result<(String, PreviewScope, bool)> {
    // Diagnostics allow dirty worktrees since they retain no proof, but `inspect()` is still
    // required to verify Git topology before granting bounded VM capability.
    let assessment = workspace
        .inspect()
        .context("inspect Mutator workspace before its brokered diagnostic")?;
    // Supplies `PreviewScope::Bundle` without invoking the changed-path classifier: diagnostics
    // ignore it, and must remain runnable when the classifier itself is broken.
    Ok((assessment.head_oid, PreviewScope::Bundle, !assessment.dirty))
}

pub fn validate_brokered_build_success(
    workspace: &ChatWorkspace,
    expected_head: &str,
    expected_preview: &PreviewScope,
    protected_receipt: &BuildReceipt,
) -> Result<BuildReceipt> {
    let assessment = workspace
        .inspect()
        .context("inspect Mutator workspace after its brokered build")?;
    if assessment.uncommitted() || assessment.head_oid != expected_head {
        bail!(
            "workspace changed during the build (started at {expected_head}, ended at {})",
            assessment.head_oid
        );
    }
    // Checks `same_kind` rather than exact equality: if the base branch fast-forwarded along this
    // chat's history mid-build, the range may list fewer apps while the handed-over outputs remain
    // valid.
    if !chat_preview_scope(workspace)?.same_kind(expected_preview) {
        bail!("the workspace's Git-derived preview changed while the build was running");
    }
    if protected_receipt.head_oid != expected_head {
        bail!("protected artifact handoff was recorded for the wrong HEAD");
    }
    // The receipt is written by this attempt out of this attempt's own
    // preview, so here the whole value has to match.
    if protected_receipt.selection != expected_preview.gate_selection()? {
        bail!("the brokered build receipt recorded the wrong preview");
    }
    Ok(protected_receipt.clone())
}
