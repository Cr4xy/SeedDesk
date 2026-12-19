//! Preview preparation, activation, confirmation, and probes.

use crate::chat_preview_scope_of;
use crate::command_stdout;
use crate::command_stdout_with_own_proc;
use crate::command_stdout_with_timeout;
use crate::diagnostic_line;
use crate::events::mpsc::Sender;
use crate::gate::artifacts::protected::{
    app_preview_catalog_name, app_preview_payload_name, ProtectedArtifactDirectory,
};
use crate::gate::artifacts::receipts::{
    expected_candidate_id, generation_release_outputs, validate_protected_artifacts,
};
use crate::gate::candidate::{
    proposal_repositories, validate_attested_build, CandidateRequest, FrozenCandidate,
};
use crate::gate::protocol::{
    MutatorGenerationControlResponse, GENERATION_CONTROL_IO_TIMEOUT, GENERATION_CONTROL_PATH,
    GENERATION_CONTROL_VERSION, MAX_GENERATION_CONTROL_MESSAGE_BYTES,
};
use crate::gate::scope::ensure_accepted_preview;
use crate::mutator_panic_detail;
use crate::AuxiliaryDescriptors;
use crate::ChatBuildBroker;
use crate::ChatWorkspace;
use crate::HotReloadEligibility;
use crate::WorkspaceAssessment;
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::generation_bundle::{
    generation_bundle_contract_version, GENERATION_BUNDLE_VERSION_ARGUMENT,
};
use seeddesk_core::repository_apps::PreviewScope;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::{self},
    io::{self, Read, Write},
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

pub const PREVIEW_PUBLISH_TIMEOUT: Duration = Duration::from_secs(30);
/// Asking the installed controller what it is only reads a constant out of an
/// already installed executable, so this bound catches a controller that
/// cannot run at all rather than one that is thinking.
pub const CONTROLLER_CONTRACT_TIMEOUT: Duration = Duration::from_secs(10);
/// User-facing error when the installed SeedDesk names a generation differently from the accepted
/// gate build. Must mention Restart SeedDesk because only a launch replaces the installed
/// controller.
pub const INSTALLED_SEEDDESK_IS_ANOTHER_BUILD: &str =
    "this version cannot be shown by the SeedDesk installed here, which prepares a version \
     differently from the build this chat accepted. Use Restart SeedDesk in the title bar to \
     install the accepted build, then press Try this version again";
pub const APPLICATION_PREVIEW_ID_DOMAIN: &[u8] = b"seeddesk-application-preview-v1\0";

/// Step of a Try-this-version press. Each writes a content-free timing line on completion to the
/// safe diagnostics feed alongside broker events to form the press timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewStep {
    /// From the window admitting the press until its one host-operation
    /// worker handed it to the chat host; time spent behind other chats'
    /// host requests.
    Queued,
    /// The chat host inspecting the workspace — the press's one inspection —
    /// and confirming it still offers Try.
    Checked,
    /// Preparation checking that inspection against the accepted build, the
    /// preview it handed over and its retained artifacts.
    Validated,
    /// Hashing the accepted build to predict the name of its generation.
    Named,
    /// The installed controller confirming how it names a generation and
    /// publishing the bundle.
    Published,
    /// Confirming the worktree still stands at the inspected commit with
    /// nothing uncommitted, and asking the broker to activate the preview,
    /// which includes the broker's snapshot and swap.
    Activated,
    /// Everything the chat host did for the press.
    Finished,
    /// From the window admitting the press until the host's answer arrived:
    /// the wait the person sees.
    Answered,
}

impl PreviewStep {
    pub const fn event(self) -> &'static str {
        match self {
            Self::Queued => "mutator_preview_queued",
            Self::Checked => "mutator_preview_checked",
            Self::Validated => "mutator_preview_validated",
            Self::Named => "mutator_preview_named",
            Self::Published => "mutator_preview_published",
            Self::Activated => "mutator_preview_activated",
            Self::Finished => "mutator_preview_finished",
            Self::Answered => "mutator_preview_answered",
        }
    }

    /// Whether the step's line says how it ended. The others only end when
    /// they succeed; a failure among them shows as the press finishing
    /// `failed` without them.
    pub const fn records_outcome(self) -> bool {
        matches!(
            self,
            Self::Published | Self::Activated | Self::Finished | Self::Answered
        )
    }
}

/// The journal line one preview step writes. The safe feed keeps only its
/// event name, `elapsed_ms` and `outcome`; the chat identity is there for a
/// person reading the raw journal of two chats pressing Try at once.
pub fn preview_step_line(
    chat: &str,
    step: PreviewStep,
    elapsed: Duration,
    succeeded: bool,
) -> String {
    let outcome = if !step.records_outcome() {
        ""
    } else if succeeded {
        " outcome=succeeded"
    } else {
        " outcome=failed"
    };
    format!(
        "{} chat={chat} elapsed_ms={}{outcome}\n",
        step.event(),
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    )
}

pub fn report_preview_step(chat: &str, step: PreviewStep, started: Instant, succeeded: bool) {
    // Preview step durations are only logged: measurement time.
    let _ = crate::diagnostic_timing(preview_step_line(
        chat,
        step,
        seeddesk_core::clock::measured_since(started),
        succeeded,
    ));
}

/// Caller must pass a fresh press-time inspection, never the periodic UI poll assessment.
pub fn prepare_preview_candidate(
    workspace: &ChatWorkspace,
    build_broker: &ChatBuildBroker,
    assessment: &WorkspaceAssessment,
    trusted_controller: &Path,
) -> Result<FrozenCandidate> {
    let chat = workspace.identity.as_str();
    let started = seeddesk_core::clock::measurement();
    let revision_oid = &assessment.head_oid;
    if assessment.uncommitted() {
        bail!("commit the private worktree before preparing an exact candidate");
    }
    if !matches!(&assessment.eligibility, HotReloadEligibility::HotReloadable) {
        bail!("this workspace is not eligible for hot reload");
    }
    let build_state = build_broker.build_state();
    let attestation = build_state.attestation.as_ref().context(
        "this Mutator process has not accepted a trusted brokered build for the current chat",
    )?;
    validate_attested_build(workspace, revision_oid, attestation)?;
    ensure!(
        !attestation.awaits_runtime(),
        "this version's preview has not been built yet: press Build preview first"
    );
    // The retained proof must match the preview kind this revision offers; which apps a registry
    // preview names comes from the gate's handoff, and Try reads those changed outputs from the
    // accepted protected copy.
    let preview = chat_preview_scope_of(workspace, assessment)?;
    ensure!(
        !attestation.selection.is_no_gate(),
        "the accepted result is a documentation revision and cannot be previewed"
    );
    ensure_accepted_preview(
        &preview,
        &PreviewScope::of_gate_selection(&attestation.selection),
    )?;
    let protected_artifacts = build_state.protected_artifacts.as_ref().context(
        "this Mutator process no longer holds the protected artifacts for the successful build",
    )?;
    let gated = workspace
        .gated_checkout()?
        .context("this chat has no checkout its gate built in")?;
    if let PreviewScope::Registry {
        application_ids, ..
    } = &preview
    {
        let themes = super::theme_preview::accepted(
            &gated,
            protected_artifacts,
            preview.theme_references(),
        )?;
        let candidate_id = match &themes {
            Some(themes) => {
                let mut hash = Sha256::new();
                hash.update(b"seeddesk-asset-preview-v1\0");
                hash.update(revision_oid.as_bytes());
                hash.update(serde_json::to_vec(application_ids)?);
                hash.update(themes.to_bytes().map_err(anyhow::Error::msg)?);
                seeddesk_core::digest::hex(hash.finalize())
            }
            None => application_preview_id(revision_oid, application_ids),
        };
        prepare_repository_preview(
            trusted_controller,
            &gated.path,
            application_ids,
            &assessment.app_work,
        )?;
        report_preview_step(chat, PreviewStep::Validated, started, true);
        return Ok(FrozenCandidate {
            candidate_id: Some(candidate_id),
            revision_oid: revision_oid.to_owned(),
            base_oid: assessment.proposal_base_oid.clone(),
            previewed: false,
            activation_token: None,
            activation_build_id: None,
            approved: false,
            proposal_id: None,
            repositories: proposal_repositories(assessment),
        });
    }
    // Other previews publish and activate a complete generation, with changed asset repository apps
    // overlaid once active. Check that the gate staged them and the installed SeedDesk supports
    // them before publishing anything.
    staged_repository_apps_beside_generation(&gated, protected_artifacts, &assessment.app_work)?;
    let ids = crate::repository_preview_ids(&gated.path, &assessment.app_work)?;
    prepare_repository_preview(trusted_controller, &gated.path, &ids, &assessment.app_work)?;
    validate_protected_artifacts(protected_artifacts, true)?;
    report_preview_step(chat, PreviewStep::Validated, started, true);
    let started = seeddesk_core::clock::measurement();
    let expected_candidate = expected_candidate_id(protected_artifacts)?;
    report_preview_step(chat, PreviewStep::Named, started, true);
    let started = seeddesk_core::clock::measurement();
    let published = publish_preview_bundle(
        trusted_controller,
        revision_oid,
        protected_artifacts,
        &expected_candidate,
    );
    report_preview_step(chat, PreviewStep::Published, started, published.is_ok());
    let candidate_id = published?;
    Ok(FrozenCandidate {
        candidate_id: Some(candidate_id),
        revision_oid: revision_oid.to_owned(),
        base_oid: assessment.proposal_base_oid.clone(),
        previewed: false,
        activation_token: None,
        activation_build_id: None,
        approved: false,
        proposal_id: None,
        repositories: proposal_repositories(assessment),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewActivation {
    /// The opaque token that names this activation, which Approve presents.
    pub token: String,
    /// Build identity reported while the preview is live: SeedDesk's commit, except when all
    /// previewed apps come from one asset repository build, which uses that repository's commit.
    pub build_id: String,
}

/// Activate a prepared preview after confirming HEAD and uncommitted state via one git status have
/// not moved since `assessment` (all other inspection data is commit-keyed and invariant while
/// those hold).
pub fn activate_prepared_preview(
    controller: &Path,
    workspace: &ChatWorkspace,
    protected: &ProtectedArtifactDirectory,
    assessment: &WorkspaceAssessment,
    candidate_id: &str,
    revision_oid: &str,
) -> Result<PreviewActivation> {
    // The checkout the gate built in: the chat's SeedDesk worktree, or its
    // gate checkout while it has none.
    let gated = workspace
        .gated_checkout()?
        .context("this chat has no checkout its gate built in")?;
    let position = gated.position()?;
    ensure!(
        assessment.head_oid == revision_oid
            && !assessment.uncommitted()
            && position.head_oid.as_deref() == Some(revision_oid)
            && !position.dirty,
        "the workspace changed before preview activation"
    );
    for work in &assessment.app_work {
        let opened = workspace
            .app_worktree(&work.repository)
            .with_context(|| format!("this chat has no {} worktree", work.repository))?;
        let position = crate::WorkspacePosition::of(&opened.reading_git()?)?;
        ensure!(
            position.head_oid == work.head_oid && !position.dirty,
            "this chat's {} worktree changed before preview activation",
            work.repository
        );
    }
    let preview = chat_preview_scope_of(workspace, assessment)?;
    let references = super::theme_preview::references(&gated, &assessment.app_work)?;
    let delta = super::theme_preview::accepted(&gated, protected, &references)?;
    let overlay = if let Some(delta) = &delta {
        let home = std::env::var_os("HOME").context("theme preview has no home directory")?;
        Some(super::theme_preview::Overlay::begin(
            Path::new(&home),
            delta,
            candidate_id,
        )?)
    } else {
        None
    };
    let result = (|| match preview {
        PreviewScope::Registry {
            application_ids, ..
        } => activate_application_preview(
            controller,
            &gated,
            protected,
            candidate_id,
            revision_oid,
            &application_ids,
            &assessment.app_work,
        ),
        PreviewScope::Bundle => {
            let beside =
                staged_repository_apps_beside_generation(&gated, protected, &assessment.app_work)?;
            let ids = crate::repository_preview_ids(&gated.path, &assessment.app_work)?;
            let scoped =
                prepare_repository_preview(controller, &gated.path, &ids, &assessment.app_work)?;
            let removed = ids
                .into_iter()
                .filter(|id| {
                    application_repository(&gated.path, &assessment.app_work, id).is_some_and(
                        |work| {
                            !work
                                .path
                                .join(id)
                                .join(seeddesk_core::repository_apps::APP_MANIFEST)
                                .exists()
                        },
                    )
                })
                .collect();
            activate_generation_preview(
                controller,
                &gated,
                protected,
                candidate_id,
                revision_oid,
                &beside,
                &scoped,
                &removed,
            )
        }
        PreviewScope::Documentation => {
            bail!("a documentation revision has no preview to activate")
        }
    })();
    match result {
        Ok(activation) => {
            if let Some(overlay) = overlay {
                overlay.commit();
            }
            Ok(activation)
        }
        Err(error) => {
            if let Some(overlay) = overlay {
                overlay.rollback().context(format!(
                    "{error:#}; the theme preview could not be fully restored"
                ))?;
            }
            Err(error)
        }
    }
}

/// Have the installed controller publish the accepted build as a bundle and
/// answer the name the build was predicted to get.
fn publish_preview_bundle(
    trusted_controller: &Path,
    revision_oid: &str,
    protected_artifacts: &ProtectedArtifactDirectory,
    expected_candidate: &str,
) -> Result<String> {
    // Check contract before publishing so vintage mismatch gives a restart prompt, not a hash
    // error.
    ensure_installed_controller_names_this_generation(trusted_controller)?;
    // The controller runs sandboxed, so it is given the same frozen directory
    // under its own name for the inherited descriptor. Validation above read
    // that identical inode through this process's name for it.
    let outputs = generation_release_outputs(protected_artifacts)?;
    let desktop = protected_artifacts.inherited_publication_path(&outputs.desktop);
    let renderer = protected_artifacts.inherited_publication_path(&outputs.renderer);
    let mut command = Command::new(trusted_controller);
    command
        .arg("publish-preview")
        .arg("--expected-build-id")
        .arg(revision_oid)
        .arg("--desktop")
        .arg(&desktop)
        .arg("--renderer")
        .arg(&renderer);
    for (artifact, output_name) in &outputs.applications {
        let path = protected_artifacts.inherited_publication_path(output_name);
        command
            .arg("--application")
            .arg(format!("{artifact}={}", path.display()));
    }
    // Controller spawns Bubblewrap inside, which requires a /proc matching its PID namespace.
    let output = command_stdout_with_own_proc(
        &mut command,
        "publish immutable Mutator preview bundle",
        PREVIEW_PUBLISH_TIMEOUT,
        AuxiliaryDescriptors::opened(&[protected_artifacts.inherited()]),
    )?;
    parse_published_preview_response(&output, expected_candidate)
}

/// Returns whether the installed controller uses this Mutator's generation naming contract. None
/// means the controller predates the contract query, so it disagrees and returns false.
pub fn installed_controller_names_generations_this_way(installed: Option<&str>) -> bool {
    installed.is_some_and(|answer| answer == generation_bundle_contract_version())
}

fn ensure_installed_controller_names_this_generation(trusted_controller: &Path) -> Result<()> {
    let mut command = Command::new(trusted_controller);
    command.arg(GENERATION_BUNDLE_VERSION_ARGUMENT);
    let probe = command_stdout_with_timeout(
        &mut command,
        "ask the installed SeedDesk controller how it names a generation",
        CONTROLLER_CONTRACT_TIMEOUT,
    );
    let installed = probe.as_ref().ok().map(|answer| answer.trim().to_owned());
    if installed_controller_names_generations_this_way(installed.as_deref()) {
        return Ok(());
    }
    // The person is told which control to press; the journal keeps the exact
    // vintages the next investigation needs.
    let _ = diagnostic_line(format!(
        "mutator_installed_controller_generation_contract_mismatch installed={} expected={} detail={}\n",
        serde_json::to_string(&installed).unwrap_or_default(),
        serde_json::to_string(&generation_bundle_contract_version()).unwrap_or_default(),
        serde_json::to_string(&probe.err().map(|error| format!("{error:#}"))).unwrap_or_default(),
    ));
    bail!("{INSTALLED_SEEDDESK_IS_ANOTHER_BUILD}");
}

pub fn application_preview_id(revision_oid: &str, application_ids: &[String]) -> String {
    let mut digest = Sha256::new();
    digest.update(APPLICATION_PREVIEW_ID_DOMAIN);
    digest.update(revision_oid.as_bytes());
    for identifier in application_ids {
        digest.update([0]);
        digest.update(identifier.as_bytes());
    }
    seeddesk_core::digest::hex(digest.finalize())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedPreviewResponse {
    candidate_id: String,
}

/// As much of a generation's name as tells two of them apart on sight. The
/// whole content address is for programs; a person comparing two of them in a
/// sentence needs a handful of digits and nothing more.
pub fn short_generation_name(candidate_id: &str) -> String {
    candidate_id.chars().take(12).collect()
}

pub fn parse_published_preview_response(output: &str, expected_candidate: &str) -> Result<String> {
    let response: PublishedPreviewResponse = serde_json::from_str(output)
        .context("seeddeskctl publish-preview returned invalid JSON")?;
    if response.candidate_id != expected_candidate {
        // The installed controller agreed about how a generation is named
        // before it was asked to publish one, so this is the bytes moving
        // rather than two vocabularies disagreeing.
        bail!(
            "the SeedDesk installed here prepared a different version than this chat's build produced, so nothing was activated: \
             it prepared {} where the tested build is {}. Use Restart SeedDesk in the title bar to install the accepted build, \
             and if the next press reports this again, run make check on this commit and try once more",
            short_generation_name(&response.candidate_id),
            short_generation_name(expected_candidate)
        );
    }
    Ok(response.candidate_id)
}

/// Freeze an attested revision for unpreviewed merge using the press's inspection and brokered gate
/// attestation without publishing a bundle. Reached for stable-boundary ranges (no preview exists)
/// or previewable ranges skipped via held Shift or automatic merge.
pub fn freeze_unreviewed_candidate(
    workspace: &ChatWorkspace,
    build_broker: &ChatBuildBroker,
    assessment: &WorkspaceAssessment,
    request: CandidateRequest,
) -> Result<FrozenCandidate> {
    let revision_oid = &assessment.head_oid;
    if assessment.uncommitted() {
        bail!("commit the private worktree before merging an exact candidate");
    }
    let mergeable = match &assessment.eligibility {
        HotReloadEligibility::MergeWithoutPreview { .. } => true,
        HotReloadEligibility::PreviewIncompatible { .. }
        | HotReloadEligibility::PreviewUnavailable { .. }
        | HotReloadEligibility::HotReloadable => request != CandidateRequest::Ordinary,
        _ => false,
    };
    if !mergeable {
        bail!("this workspace is not a revision that can be merged without a preview");
    }
    let build_state = build_broker.build_state();
    let attestation = build_state.attestation.as_ref().context(
        "this Mutator process has not accepted a trusted brokered build for the current chat",
    )?;
    validate_attested_build(workspace, revision_oid, attestation)?;
    Ok(FrozenCandidate {
        candidate_id: None,
        revision_oid: revision_oid.to_owned(),
        base_oid: assessment.proposal_base_oid.clone(),
        previewed: false,
        activation_token: None,
        activation_build_id: None,
        approved: false,
        proposal_id: None,
        repositories: proposal_repositories(assessment),
    })
}

/// Freeze a Markdown-only revision accepted by the broker without a gate; it has no preview
/// identity because runtime is unchanged. `assessment` must be the press's own inspection, as in
/// freeze_unreviewed_candidate.
pub fn freeze_documentation_candidate(
    workspace: &ChatWorkspace,
    build_broker: &ChatBuildBroker,
    assessment: &WorkspaceAssessment,
) -> Result<FrozenCandidate> {
    let revision_oid = &assessment.head_oid;
    ensure!(
        !assessment.uncommitted(),
        "commit the private worktree before merging an exact candidate"
    );
    ensure!(
        matches!(
            assessment.eligibility,
            HotReloadEligibility::DocumentationOnly
        ),
        "this workspace is not a Markdown-only revision"
    );
    let build_state = build_broker.build_state();
    let attestation = build_state
        .attestation
        .as_ref()
        .context("this Mutator process has not accepted the Markdown-only commit")?;
    validate_attested_build(workspace, revision_oid, attestation)?;
    ensure!(
        attestation.selection.is_no_gate()
            && chat_preview_scope_of(workspace, assessment)?.is_documentation(),
        "the accepted revision is not an exact Markdown-only result"
    );
    Ok(FrozenCandidate {
        candidate_id: None,
        revision_oid: revision_oid.to_owned(),
        base_oid: assessment.proposal_base_oid.clone(),
        previewed: false,
        activation_token: None,
        activation_build_id: None,
        approved: false,
        proposal_id: None,
        repositories: proposal_repositories(assessment),
    })
}

/// Activate app previews from protected payloads/catalogs using `workspace` ownership: asset-repo
/// apps live at repo top (`app_work`) under repo commit and use scoped activation, while SeedDesk
/// apps live under `apps/` under `revision_oid` (SeedDesk-only uses ordinary commands).
pub fn activate_application_preview(
    controller: &Path,
    workspace: &ChatWorkspace,
    protected: &ProtectedArtifactDirectory,
    preview_id: &str,
    revision_oid: &str,
    application_ids: &[String],
    app_work: &[crate::AppWorktreeWork],
) -> Result<PreviewActivation> {
    let scoped =
        prepare_repository_preview(controller, &workspace.path, application_ids, app_work)?;
    activate_application_preview_with_scope(
        controller,
        workspace,
        protected,
        preview_id,
        revision_oid,
        application_ids,
        app_work,
        &scoped,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn activate_application_preview_with_scope(
    controller: &Path,
    workspace: &ChatWorkspace,
    protected: &ProtectedArtifactDirectory,
    preview_id: &str,
    revision_oid: &str,
    application_ids: &[String],
    app_work: &[crate::AppWorktreeWork],
    scoped: &std::collections::BTreeMap<String, ExpectedUserApplication>,
) -> Result<PreviewActivation> {
    let mut changed = Vec::new();
    let mut removed = Vec::new();
    for identifier in application_ids {
        let (manifest, build_id) =
            match application_repository(&workspace.path, app_work, identifier) {
                Some(work) => (
                    work.path
                        .join(identifier)
                        .join(seeddesk_core::repository_apps::APP_MANIFEST),
                    work.head_oid.clone().with_context(|| {
                        format!(
                            "{} has no commit to preview {identifier:?} from",
                            work.repository
                        )
                    })?,
                ),
                None => (
                    seeddesk_core::repository_apps::applications_directory(&workspace.path)
                        .join(identifier)
                        .join(seeddesk_core::repository_apps::APP_MANIFEST),
                    revision_oid.to_owned(),
                ),
            };
        match fs::symlink_metadata(&manifest) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                let name = app_preview_payload_name(identifier);
                let artifact = protected.inherited_publication_path(&name);
                changed.push((identifier, artifact, build_id));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // The catalog's absence of this ID is the removal. No payload
                // exists or needs to be manufactured for it.
                removed.push(identifier);
            }
            Ok(_) => {
                bail!("changed application {identifier:?} has an unsafe seeddesk-app.toml entry")
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect changed application {identifier:?}"))
            }
        }
    }
    let builds = changed
        .iter()
        .map(|(_, _, build_id)| build_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let mut command = Command::new(controller);
    let expected_build_id = if !scoped.is_empty() {
        ensure_installed_controller_scoped_apps(controller)?;
        command
            .arg("activate-scoped-apps")
            .arg("--preview-id")
            .arg(preview_id);
        if builds.len() <= 1 {
            let build = builds.first().map_or(revision_oid, |build| *build);
            command.arg("--catalog").arg(format!(
                "{build}={}",
                protected
                    .inherited_publication_path(&app_preview_catalog_name(None))
                    .display()
            ));
            append_scoped_identities(&mut command, scoped)?;
            build.to_owned()
        } else {
            for build in &builds {
                command.arg("--catalog").arg(format!(
                    "{build}={}",
                    protected
                        .inherited_publication_path(&app_preview_catalog_name(Some(build)))
                        .display()
                ));
            }
            append_scoped_identities(&mut command, scoped)?;
            revision_oid.to_owned()
        }
    } else if builds.len() <= 1 {
        let catalog = protected.inherited_publication_path(&app_preview_catalog_name(None));
        command
            .arg("activate-apps")
            .arg("--preview-id")
            .arg(preview_id)
            .arg("--catalog")
            .arg(&catalog);
        builds.first().map_or_else(
            || revision_oid.to_owned(),
            |build_id| (*build_id).to_owned(),
        )
    } else {
        ensure_installed_controller_activates_app_builds(controller)?;
        command
            .arg("activate-app-builds")
            .arg("--preview-id")
            .arg(preview_id);
        for build_id in &builds {
            command.arg("--catalog").arg(format!(
                "{build_id}={}",
                protected
                    .inherited_publication_path(&app_preview_catalog_name(Some(build_id)))
                    .display()
            ));
        }
        revision_oid.to_owned()
    };
    for (identifier, artifact, _) in &changed {
        command
            .arg("--application")
            .arg(format!("{identifier}={}", artifact.display()));
    }
    for identifier in &removed {
        command.arg("--removed").arg(identifier);
    }
    command.arg("--expected-build-id").arg(&expected_build_id);
    let output = command_stdout_with_own_proc(
        &mut command,
        "activate accepted application preview",
        PREVIEW_PUBLISH_TIMEOUT,
        AuxiliaryDescriptors::opened(&[protected.inherited()]),
    )?;
    parse_activation_response(&output, preview_id, &expected_build_id)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ExpectedUserApplication {
    Absent {},
    Installed {
        build_id: String,
        build_inputs: Option<String>,
    },
}

pub const SCOPED_PREVIEW_RESTART: &str = "This session cannot preview configured repository apps with their installed identities preserved. Use Restart SeedDesk in the title bar, then press Try this version again.";
const SCOPED_PREVIEW_CHECK_FAILED: &str = "This version's apps can't be previewed right now: SeedDesk could not check what the running desktop supports.";

#[derive(Debug)]
struct DefiniteScopedPreviewRefusal(String);
impl std::fmt::Display for DefiniteScopedPreviewRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DefiniteScopedPreviewRefusal {}

fn ensure_installed_controller_scoped_apps(controller: &Path) -> Result<()> {
    let mut command = Command::new(controller);
    command.arg("activate-scoped-apps").arg("--help");
    let output = crate::bounded_command_output(
        &mut command,
        "inspect scoped repository preview capability",
        CONTROLLER_CONTRACT_TIMEOUT,
        1024 * 1024,
    )?;
    if !output.status.success() {
        if output.status.code() == Some(2)
            && String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand")
        {
            return Err(DefiniteScopedPreviewRefusal(SCOPED_PREVIEW_RESTART.to_owned()).into());
        }
        return Err(crate::command_failure(
            "inspect scoped repository preview capability",
            &output,
        ));
    }
    let help = String::from_utf8(output.stdout).context("read scoped preview capability answer")?;
    if ![
        "--expected-user-app",
        "--expected-active-candidate",
        "--expected-active-build",
        "--expected-active-token",
    ]
    .iter()
    .all(|option| help.contains(option))
    {
        return Err(DefiniteScopedPreviewRefusal(SCOPED_PREVIEW_RESTART.to_owned()).into());
    }
    Ok(())
}

pub fn scoped_repository_identities(
    gated: &Path,
    locations: &seeddesk_asset_repositories::Locations,
    ids: &[String],
    work: &[crate::AppWorktreeWork],
    layer: &seeddesk_asset_repositories::user_layer::Layer,
) -> Result<std::collections::BTreeMap<String, ExpectedUserApplication>> {
    use seeddesk_asset_repositories::{installation, RepositoryName};
    let mut identities = std::collections::BTreeMap::new();
    for id in ids {
        let Some(repository) = application_repository(gated, work, id) else {
            continue;
        };
        let name = RepositoryName::parse(&repository.repository)?;
        let installed = installation::read(locations, &name)
            .with_context(|| format!("read ownership of {id:?} from {}", repository.repository))?;
        let identity = match layer.get(id) {
            None => ExpectedUserApplication::Absent {},
            Some(entry) => {
                let owned = installed.as_ref().is_some_and(|record| {
                    record
                        .applications
                        .get(id)
                        .is_some_and(|app| installation::owns(app, entry))
                        || installation::owns_identity(
                            record.removed.get(id).map(String::as_str),
                            record.removed_inputs.get(id).map(String::as_str),
                            entry,
                        )
                });
                if !owned {
                    return Err(DefiniteScopedPreviewRefusal(format!(
                        "An installation of {id} from elsewhere hides this repository preview. Its installed entry will be preserved."
                    )).into());
                }
                ExpectedUserApplication::Installed {
                    build_id: entry.build_id.clone(),
                    build_inputs: entry.build_inputs.clone(),
                }
            }
        };
        identities.insert(id.clone(), identity);
    }
    Ok(identities)
}

fn prepare_repository_preview(
    controller: &Path,
    gated: &Path,
    ids: &[String],
    work: &[crate::AppWorktreeWork],
) -> Result<std::collections::BTreeMap<String, ExpectedUserApplication>> {
    use seeddesk_asset_repositories::user_layer::UserLayer;
    if !ids
        .iter()
        .any(|id| application_repository(gated, work, id).is_some())
    {
        return Ok(std::collections::BTreeMap::new());
    }
    ensure_installed_controller_scoped_apps(controller)?;
    require_scoped_preview_broker(super::probe_broker_identity())?;
    let layer = crate::asset_repositories::user_layer::ControlSocket::of_this_session()
        .read()
        .map_err(|error| {
            anyhow::anyhow!(
                "read persistent app identities before preview: {}",
                error.detail()
            )
        })?;
    scoped_repository_identities(
        gated,
        &seeddesk_asset_repositories::Locations::of_this_user()?,
        ids,
        work,
        &layer,
    )
}

fn require_scoped_preview_broker(answer: Result<String>) -> Result<()> {
    answer.map(|_| ()).map_err(|error| {
        if error
            .downcast_ref::<super::live::BrokerProtocolMismatch>()
            .is_some()
        {
            anyhow::Error::from(DefiniteScopedPreviewRefusal(
                SCOPED_PREVIEW_RESTART.to_owned(),
            ))
        } else {
            error.context("check the running broker before repository preview")
        }
    })
}

#[derive(Default)]
struct RepositoryPreviewOfferCache {
    // A host lives within one broker session. Its one accepted revision and
    // repository heads bound this derived cache; transient failures stay out.
    accepted: Option<RepositoryPreviewOfferAnswer>,
}
struct RepositoryPreviewOfferAnswer {
    head: String,
    repositories: Vec<(String, Option<String>)>,
    refusal: Option<String>,
}
impl RepositoryPreviewOfferCache {
    fn check(
        &mut self,
        head: &str,
        heads: Vec<(String, Option<String>)>,
        probe: impl FnOnce() -> Result<()>,
    ) -> Option<String> {
        if let Some(accepted) = &self.accepted {
            if accepted.head == head && accepted.repositories == heads {
                return accepted.refusal.clone();
            }
        }
        let result = probe();
        let definite = result.as_ref().err().is_none_or(|error| {
            error
                .downcast_ref::<DefiniteScopedPreviewRefusal>()
                .is_some()
        });
        let refusal = result.err().map(|error| {
            if definite {
                format!("{error:#}")
            } else {
                let _ = crate::diagnostic_line(format!(
                    "mutator_repository_preview_check_failed reason={:?}\n",
                    format!("{error:#}")
                ));
                SCOPED_PREVIEW_CHECK_FAILED.to_owned()
            }
        });
        if definite {
            self.accepted = Some(RepositoryPreviewOfferAnswer {
                head: head.to_owned(),
                repositories: heads,
                refusal: refusal.clone(),
            });
        }
        refusal
    }
}

/// Call only from the observation worker after acceptance.
pub fn repository_preview_offer_refusal(
    workspace: &ChatWorkspace,
    assessment: &WorkspaceAssessment,
) -> Option<String> {
    if workspace.parent_chat().is_some()
        || assessment.app_work.is_empty()
        || !matches!(assessment.eligibility, HotReloadEligibility::HotReloadable)
    {
        return None;
    }
    static CACHE: std::sync::Mutex<RepositoryPreviewOfferCache> =
        std::sync::Mutex::new(RepositoryPreviewOfferCache { accepted: None });
    let heads = assessment
        .app_work
        .iter()
        .map(|work| (work.repository.clone(), work.head_oid.clone()))
        .collect();
    CACHE
        .lock()
        .unwrap()
        .check(&assessment.head_oid, heads, || {
            let gated = workspace
                .gated_checkout()?
                .context("this chat has no checkout its gate built in")?;
            let ids = match chat_preview_scope_of(workspace, assessment)? {
                PreviewScope::Registry {
                    application_ids, ..
                } => application_ids,
                PreviewScope::Bundle => {
                    crate::repository_preview_ids(&gated.path, &assessment.app_work)?
                }
                PreviewScope::Documentation => return Ok(()),
            };
            if !ids
                .iter()
                .any(|id| application_repository(&gated.path, &assessment.app_work, id).is_some())
            {
                return Ok(());
            }
            let controller = crate::trusted_controller()?;
            prepare_repository_preview(&controller, &gated.path, &ids, &assessment.app_work)
                .map(|_| ())
        })
}

fn append_scoped_identities(
    command: &mut Command,
    scoped: &std::collections::BTreeMap<String, ExpectedUserApplication>,
) -> Result<()> {
    for (id, identity) in scoped {
        command
            .arg("--expected-user-app")
            .arg(format!("{id}={}", serde_json::to_string(identity)?));
    }
    Ok(())
}

/// Embedded after "preview disabled: " — keep leading lowercase and omit trailing period.
pub const RELEASE_AWAITS_APPROVAL_BEFORE_PREVIEW: &str =
    "this change lets in a third-party release that the Merge Manager will ask you to approve \
     before it lands (a new entry in the list of releases younger than 30 days, a new crate \
     audit, or a changed asset repository setting), and a preview would run that release before \
     you were asked; the Merge Manager asks you when it lands";

/// User error when changed apps span multiple builds but the installed SeedDesk only previews one
/// build at a time. Must direct to Restart SeedDesk because only a launch replaces the controller
/// and broker.
pub const INSTALLED_SEEDDESK_PREVIEWS_ONE_BUILD: &str =
    "this chat changed apps of several builds — SeedDesk's own and its asset repositories' each \
     build their apps under their own commit — and the SeedDesk installed here can replace the \
     apps of only one build per preview. Use Restart SeedDesk in the title bar to install a \
     SeedDesk that previews them together, then press Try this version again";

/// Whether the installed controller has `activate-app-builds`, asked before
/// a preview of several builds rather than read out of a refusal.
fn ensure_installed_controller_activates_app_builds(controller: &Path) -> Result<()> {
    let mut command = Command::new(controller);
    command.arg("activate-app-builds").arg("--help");
    if command_stdout_with_timeout(
        &mut command,
        "ask the installed SeedDesk controller whether it previews apps of several builds",
        CONTROLLER_CONTRACT_TIMEOUT,
    )
    .is_ok()
    {
        return Ok(());
    }
    bail!("{INSTALLED_SEEDDESK_PREVIEWS_ONE_BUILD}");
}

/// Find the chat's asset repository worktree holding (or previously holding) `identifier`. Existing
/// repo copies take precedence over SeedDesk's, while SeedDesk ownership blocks only the
/// removed-path fallback (e.g., apps moved back into SeedDesk).
fn application_repository<'a>(
    gated: &Path,
    app_work: &'a [crate::AppWorktreeWork],
    identifier: &str,
) -> Option<&'a crate::AppWorktreeWork> {
    let prefix = format!("{identifier}/");
    app_work
        .iter()
        .find(|work| {
            work.path
                .join(identifier)
                .join(seeddesk_core::repository_apps::APP_MANIFEST)
                .is_file()
        })
        .or_else(|| {
            if seeddesk_core::repository_apps::applications_directory(gated)
                .join(identifier)
                .join(seeddesk_core::repository_apps::APP_MANIFEST)
                .is_file()
            {
                return None;
            }
            app_work.iter().find(|work| {
                work.changed_paths
                    .iter()
                    .any(|path| path.starts_with(&prefix))
            })
        })
}

/// Checkout-relative dir where gates stage asset-repo apps (`release/`, catalogs under
/// `seeddesk-app-preview-catalog/builds/`) overlaid on full-generation previews; must stay in sync
/// with `REPOSITORY_PREVIEW_TARGET` in `scripts/test_job_gate.py`.
pub const REPOSITORY_APPS_BESIDE_GENERATION: &str = "target/seeddesk-app-preview-repositories";

#[derive(Debug, Eq, PartialEq)]
pub struct RepositoryAppBesideGeneration {
    pub identifier: String,
    pub payload: PathBuf,
    /// The repository commit it was built at, which its catalog names.
    pub build_id: String,
}

/// The retained catalog of the repository build `build_id`, named through
/// the directory descriptor the controller inherits.
fn repository_build_catalog_beside_generation(
    protected: &ProtectedArtifactDirectory,
    build_id: &str,
) -> PathBuf {
    protected.inherited_publication_path(&app_preview_catalog_name(Some(build_id)))
}

/// Collect retained asset-repo apps to overlay a full-generation preview. If an older gate staged
/// none, fail and ask to re-gate rather than showing the generation without them.
pub fn staged_repository_apps_beside_generation(
    gated: &ChatWorkspace,
    protected: &ProtectedArtifactDirectory,
    app_work: &[crate::AppWorktreeWork],
) -> Result<Vec<RepositoryAppBesideGeneration>> {
    let mut staged = Vec::new();
    for identifier in crate::repository_apps_beside_generation(&gated.path, app_work)? {
        if application_repository(&gated.path, app_work, &identifier).is_some_and(|work| {
            !work
                .path
                .join(&identifier)
                .join(seeddesk_core::repository_apps::APP_MANIFEST)
                .exists()
        }) {
            continue;
        }
        let work = app_work
            .iter()
            .find(|work| {
                work.path
                    .join(&identifier)
                    .join(seeddesk_core::repository_apps::APP_MANIFEST)
                    .is_file()
            })
            .with_context(|| format!("no asset repository worktree holds {identifier:?}"))?;
        let build_id = work.head_oid.clone().with_context(|| {
            format!(
                "{} has no commit to preview {identifier:?} from",
                work.repository
            )
        })?;
        let name = app_preview_payload_name(&identifier);
        let payload = protected.inherited_publication_path(&name);
        ensure!(
            protected.publication_path(&name).is_file()
                && protected
                    .publication_path(&app_preview_catalog_name(Some(&build_id)))
                    .is_file(),
            "the gate that accepted this revision did not stage {identifier} from {} beside its \
             complete generation, so Try cannot show it; run make check again, and the gate \
             stages it",
            work.repository
        );
        staged.push(RepositoryAppBesideGeneration {
            identifier,
            payload,
            build_id,
        });
    }
    Ok(staged)
}

/// Activate the complete generation `candidate_id` and lay `beside`, the
/// chat's changed asset repository apps, over it. Answers the activation of
/// the preview as the last step left it, under SeedDesk's commit either way.
#[allow(clippy::too_many_arguments)]
pub fn activate_generation_preview(
    controller: &Path,
    gated: &ChatWorkspace,
    protected: &ProtectedArtifactDirectory,
    candidate_id: &str,
    revision_oid: &str,
    beside: &[RepositoryAppBesideGeneration],
    scoped: &std::collections::BTreeMap<String, ExpectedUserApplication>,
    removed: &std::collections::BTreeSet<String>,
) -> Result<PreviewActivation> {
    if !scoped.is_empty() {
        ensure_installed_controller_scoped_apps(controller)?;
    }
    let activation = activate_preview(controller, candidate_id, revision_oid)?;
    if beside.is_empty() && removed.is_empty() {
        return Ok(activation);
    }
    activate_repository_apps_over_generation(
        controller,
        gated,
        protected,
        candidate_id,
        revision_oid,
        beside,
        scoped,
        removed,
        &activation,
    )
    .map_err(unfinished_repository_preview)
}

pub const STALE_REPOSITORY_OVERLAY: &str = "This version's preview could not finish: another preview or a reload replaced the desktop before this chat's apps were applied. Press Try this version again to show it.";
pub const UNFINISHED_REPOSITORY_PREVIEW: &str = "This version's preview could not finish. The chat's generation is showing without its repository apps.";

fn unfinished_repository_preview(error: anyhow::Error) -> anyhow::Error {
    if format!("{error:#}").contains(STALE_REPOSITORY_OVERLAY) {
        // Replace error chain so stale fence is not presented as a retryable step-2 failure.
        anyhow::Error::msg(STALE_REPOSITORY_OVERLAY)
    } else {
        error.context(UNFINISHED_REPOSITORY_PREVIEW)
    }
}

/// Lay `apps` over the complete generation `candidate_id` that was just
/// activated. Scoped activation holds each app to its repository catalog and
/// persistent ownership identity, and fences the overlay against the exact
/// first activation. Answers only the final overlay's activation token.
#[allow(clippy::too_many_arguments)]
fn activate_repository_apps_over_generation(
    controller: &Path,
    gated: &ChatWorkspace,
    protected: &ProtectedArtifactDirectory,
    candidate_id: &str,
    revision_oid: &str,
    apps: &[RepositoryAppBesideGeneration],
    scoped: &std::collections::BTreeMap<String, ExpectedUserApplication>,
    removed: &std::collections::BTreeSet<String>,
    activation: &PreviewActivation,
) -> Result<PreviewActivation> {
    let mut command = Command::new(controller);
    command
        .arg("activate-scoped-apps")
        .arg("--preview-id")
        .arg(candidate_id);
    let builds = apps
        .iter()
        .map(|app| app.build_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let mut removal_catalog = None;
    if builds.is_empty() {
        // In the chat's host-only private state, which no sandbox writes, so
        // the controller reads by path exactly the file written here.
        let mut temporary = tempfile::NamedTempFile::new_in(&gated.private_state_directory)?;
        // atomic-write: exempt unpublished controller input owned by this temporary file
        temporary.write_all(&serde_json::to_vec(
            &seeddesk_core::desktop_protocol::RepositoryCatalog {
                schema: seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
                build_id: revision_oid.to_owned(),
                applications: Vec::new(),
            },
        )?)?;
        command
            .arg("--catalog")
            .arg(format!("{revision_oid}={}", temporary.path().display()));
        removal_catalog = Some(temporary);
    }
    for build_id in builds {
        command.arg("--catalog").arg(format!(
            "{build_id}={}",
            repository_build_catalog_beside_generation(protected, build_id).display()
        ));
    }
    for app in apps {
        command
            .arg("--application")
            .arg(format!("{}={}", app.identifier, app.payload.display()));
    }
    append_scoped_identities(&mut command, scoped)?;
    for id in removed {
        command.arg("--removed").arg(id);
    }
    command
        .arg("--expected-active-candidate")
        .arg(candidate_id)
        .arg("--expected-active-build")
        .arg(&activation.build_id)
        .arg("--expected-active-token")
        .arg(&activation.token);
    command.arg("--expected-build-id").arg(revision_oid);
    let output = command_stdout_with_own_proc(
        &mut command,
        "lay this chat's asset repository apps over its previewed generation",
        PREVIEW_PUBLISH_TIMEOUT,
        AuxiliaryDescriptors::opened(&[protected.inherited()]),
    )?;
    drop(removal_catalog);
    parse_activation_response(&output, candidate_id, revision_oid)
}

pub fn activate_preview(
    controller: &Path,
    candidate_id: &str,
    expected_build_id: &str,
) -> Result<PreviewActivation> {
    let output = command_stdout(
        Command::new(controller)
            .arg("activate-bundle")
            .arg("--candidate-id")
            .arg(candidate_id),
        "activate immutable Mutator preview bundle",
    )?;
    parse_activation_response(&output, candidate_id, expected_build_id)
}

pub fn parse_activation_response(
    output: &str,
    candidate_id: &str,
    expected_build_id: &str,
) -> Result<PreviewActivation> {
    let response: MutatorGenerationControlResponse =
        serde_json::from_str(output).context("seeddeskctl activation returned invalid JSON")?;
    match response {
        MutatorGenerationControlResponse::Activated {
            version,
            candidate_id: activated_candidate_id,
            build_id,
            activation_token,
        } if version == GENERATION_CONTROL_VERSION
            && activated_candidate_id == candidate_id
            && build_id == expected_build_id =>
        {
            Ok(PreviewActivation {
                token: activation_token,
                build_id,
            })
        }
        MutatorGenerationControlResponse::Rejected { version, reason }
            if version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected preview activation: {reason}")
        }
        _ => bail!(
            "seeddeskctl activation returned a mismatched candidate, build, or protocol version"
        ),
    }
}

pub fn confirm_preview_active(
    controller: &Path,
    candidate_id: &str,
    expected_build_id: &str,
    activation_token: &str,
) -> Result<()> {
    let output = command_stdout(
        Command::new(controller)
            .arg("confirm-active")
            .arg("--candidate-id")
            .arg(candidate_id)
            .arg("--activation-token")
            .arg(activation_token),
        "confirm that the inspected Mutator preview is still active",
    )?;
    validate_active_confirmation(&output, candidate_id, expected_build_id, activation_token)
}

pub fn validate_active_confirmation(
    output: &str,
    expected_candidate_id: &str,
    expected_build_id: &str,
    expected_activation_token: &str,
) -> Result<()> {
    let response: MutatorGenerationControlResponse =
        serde_json::from_str(output).context("seeddeskctl confirm-active returned invalid JSON")?;
    match response {
        MutatorGenerationControlResponse::Confirmed {
            version,
            candidate_id,
            build_id,
            activation_token,
        } if version == GENERATION_CONTROL_VERSION
            && candidate_id == expected_candidate_id
            && build_id == expected_build_id
            && activation_token == expected_activation_token =>
        {
            Ok(())
        }
        MutatorGenerationControlResponse::Rejected { version, reason }
            if version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected active-generation confirmation: {reason}")
        }
        _ => bail!(
            "seeddeskctl confirm-active returned a mismatched candidate, build, activation token, or protocol version"
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewActivationProbe {
    Active,
    /// The broker rejected the confirmation: another preview or `Super+W`
    /// replaced it, or a reload is armed. Approve must not stay drawn.
    Inactive,
}

pub struct PreviewProbeResult {
    pub chat_identity: String,
    pub candidate_id: String,
    pub activation_token: String,
    pub response: Result<PreviewActivationProbe>,
}

pub fn spawn_preview_probe(
    chat_identity: String,
    candidate_id: String,
    activation_token: String,
    sender: Sender<PreviewProbeResult>,
) -> Result<()> {
    thread::Builder::new()
        .name("mutator-preview-probe".to_owned())
        .spawn(move || {
            let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                probe_preview_activation(&candidate_id, &activation_token)
            }))
            .unwrap_or_else(|payload| {
                Err(anyhow::anyhow!(
                    "preview liveness probe panicked: {}",
                    mutator_panic_detail(payload.as_ref())
                ))
            });
            let _ = sender.send(PreviewProbeResult {
                chat_identity,
                candidate_id,
                activation_token,
                response,
            });
        })
        .map(|_| ())
        .context("start preview liveness probe")
}

/// Queries socket directly to avoid spawning the controller on every UI poll; transport errors
/// return Err.
pub fn probe_preview_activation(
    candidate_id: &str,
    activation_token: &str,
) -> Result<PreviewActivationProbe> {
    let layout = seeddesk_core::locations::RuntimeLocations::from_session()?;
    let socket_path = layout.resolve(GENERATION_CONTROL_PATH);
    let socket = socket_path.as_path();
    let metadata = fs::symlink_metadata(socket).with_context(|| {
        format!(
            "SeedDesk generation control socket {} is unavailable",
            socket.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_socket() {
        bail!(
            "SeedDesk generation control endpoint {} is not a real Unix socket",
            socket.display()
        );
    }
    let mut stream = seeddesk_core::unix_socket::connect_broker(
        &layout,
        "generation-control.sock",
        Some(GENERATION_CONTROL_IO_TIMEOUT),
    )
    .with_context(|| {
        format!(
            "connect to SeedDesk generation control socket {}",
            socket.display()
        )
    })?;
    stream.set_read_timeout(Some(crate::host_pressure::dilated(
        GENERATION_CONTROL_IO_TIMEOUT,
    )))?;
    stream.set_write_timeout(Some(crate::host_pressure::dilated(
        GENERATION_CONTROL_IO_TIMEOUT,
    )))?;
    let request = json!({
        "version": GENERATION_CONTROL_VERSION,
        "command": "confirm_active",
        "candidate_id": candidate_id,
        "activation_token": activation_token,
    });
    stream
        .write_all(&serde_json::to_vec(&request).context("encode generation control request")?)
        .context("write generation control request")?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .context("finish generation control request")?;
    let mut response_bytes = Vec::new();
    (&mut stream)
        .take((MAX_GENERATION_CONTROL_MESSAGE_BYTES + 1) as u64)
        .read_to_end(&mut response_bytes)
        .context("read generation control response")?;
    if response_bytes.len() > MAX_GENERATION_CONTROL_MESSAGE_BYTES {
        bail!("generation control response exceeds the protocol limit");
    }
    parse_preview_activation_probe(&response_bytes, candidate_id, activation_token)
}

pub fn parse_preview_activation_probe(
    response: &[u8],
    expected_candidate_id: &str,
    expected_activation_token: &str,
) -> Result<PreviewActivationProbe> {
    let response: MutatorGenerationControlResponse =
        serde_json::from_slice(response).context("decode generation control response")?;
    match response {
        MutatorGenerationControlResponse::Confirmed {
            version,
            candidate_id,
            activation_token,
            ..
        } if version == GENERATION_CONTROL_VERSION
            && candidate_id == expected_candidate_id
            && activation_token == expected_activation_token =>
        {
            Ok(PreviewActivationProbe::Active)
        }
        MutatorGenerationControlResponse::Rejected { version, .. }
            if version == GENERATION_CONTROL_VERSION =>
        {
            Ok(PreviewActivationProbe::Inactive)
        }
        _ => bail!("broker returned an unexpected generation control response"),
    }
}

#[cfg(test)]
mod offer_probe_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn accepted_repository_offers_query_once_and_retry_only_uncertain_answers() {
        let mut cache = RepositoryPreviewOfferCache::default();
        let broker_queries = Cell::new(0);
        let heads = vec![("fixture-apps".to_owned(), Some("a".repeat(40)))];
        for _ in 0..3 {
            assert_eq!(
                cache.check("head-one", heads.clone(), || {
                    broker_queries.set(broker_queries.get() + 1);
                    Ok(())
                }),
                None
            );
        }
        assert_eq!(broker_queries.get(), 1);
        for uncertain in [
            "controller unavailable",
            "broker connection dropped",
            "layer unreadable",
            "installation unreadable",
        ] {
            let refusal = cache
                .check("head-two", heads.clone(), || {
                    broker_queries.set(broker_queries.get() + 1);
                    Err(anyhow::Error::from(std::io::Error::other(uncertain))
                        .context("inspect scoped repository preview capability"))
                })
                .unwrap();
            assert_eq!(refusal, SCOPED_PREVIEW_CHECK_FAILED);
            assert!(!refusal.contains(uncertain));
            assert!(!refusal.contains("inspect scoped repository preview capability"));
            assert!(!refusal.contains("Restart SeedDesk"));
        }
        assert_eq!(broker_queries.get(), 5);
        for _ in 0..3 {
            assert!(cache
                .check("head-two", heads.clone(), || {
                    broker_queries.set(broker_queries.get() + 1);
                    Ok(())
                })
                .is_none());
        }
        assert_eq!(broker_queries.get(), 6);
        let changed = vec![("fixture-apps".to_owned(), Some("b".repeat(40)))];
        for _ in 0..3 {
            let refusal = cache
                .check("head-two", changed.clone(), || {
                    broker_queries.set(broker_queries.get() + 1);
                    Err(DefiniteScopedPreviewRefusal("installed elsewhere".to_owned()).into())
                })
                .unwrap();
            assert_eq!(refusal, "installed elsewhere");
        }
        assert_eq!(broker_queries.get(), 7);
    }

    #[test]
    fn a_failed_controller_probe_is_retryable_and_an_unsupported_controller_is_definite() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let controller = directory.path().join("fixture-controller");
        let failed = ensure_installed_controller_scoped_apps(&controller).unwrap_err();
        assert!(failed
            .downcast_ref::<DefiniteScopedPreviewRefusal>()
            .is_none());
        assert!(!failed.to_string().contains("Restart SeedDesk"));
        seeddesk_test_seal::descriptors::write_executable(
            &controller,
            b"#!/bin/sh\nprintf '%s\\n' old-controller\n",
        )
        .unwrap();
        let unsupported = ensure_installed_controller_scoped_apps(&controller).unwrap_err();
        assert_eq!(unsupported.to_string(), SCOPED_PREVIEW_RESTART);
        assert!(unsupported
            .downcast_ref::<DefiniteScopedPreviewRefusal>()
            .is_some());
    }

    #[test]
    fn an_older_brokers_definite_refusal_is_cached_without_repeating_the_query() {
        let mut cache = RepositoryPreviewOfferCache::default();
        let queries = Cell::new(0);
        for _ in 0..3 {
            assert_eq!(cache.check("accepted-head", Vec::new(), || {
                queries.set(queries.get() + 1);
                require_scoped_preview_broker(super::super::live::parse_broker_identity_response(
                    br#"{"status":"rejected","version":5,"reason":"unsupported version"}"#,
                ))
            }).as_deref(), Some(SCOPED_PREVIEW_RESTART));
        }
        assert_eq!(queries.get(), 1);
    }
}
