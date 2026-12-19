use crate::generation::bundle::{require_regular_file_nofollow, valid_application_artifact_name};
use crate::generation::canonical::validate_candidate_id;
use crate::generation::protocol::{
    send_generation_control, validate_opaque_request_id, ExpectedActiveGeneration,
    ExpectedUserApplication, GenerationControlCommand, GenerationControlRequest,
    GenerationControlResponse, GENERATION_CONTROL_VERSION,
};
use crate::trust::verify_release_artifact;
use anyhow::{bail, Context, Result};
use seeddesk::desktop_observation::{
    DESKTOP_OBSERVATION_SCHEMA, MAX_OBSERVED_LAUNCHES, MAX_OBSERVED_WINDOWS,
};
use seeddesk::desktop_protocol::{
    validate_build_identity, MAX_APPLICATIONS, MAX_REPOSITORY_APPLICATIONS,
};
use seeddesk::repository_apps::valid_repository_app_id;
use seeddesk::widget_inspection::validate_ui_inventory;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use uuid::Uuid;
pub(crate) fn activate_apps(
    preview_id: &str,
    expected_build_id: &str,
    catalog: &Path,
    application_arguments: &[String],
    removed_arguments: &[String],
) -> Result<()> {
    validate_candidate_id(preview_id)?;
    validate_build_identity(expected_build_id)?;
    if !catalog.is_absolute() {
        bail!("direct app catalog path must be absolute");
    }
    require_regular_file_nofollow(catalog).context("inspect direct app catalog data")?;
    let (applications, removed) =
        direct_activation_applications(application_arguments, removed_arguments)?;
    send_direct_activation(
        preview_id,
        expected_build_id,
        GenerationControlCommand::ActivateApplications {
            preview_id: preview_id.to_owned(),
            build_id: expected_build_id.to_owned(),
            catalog: catalog.to_path_buf(),
            applications,
            removed,
        },
    )
}

/// `seeddeskctl activate-app-builds`: [`activate_apps`] for a preview whose
/// changed applications come from several builds, each described by a
/// catalog of its own.
pub(crate) fn activate_app_builds(
    preview_id: &str,
    expected_build_id: &str,
    catalog_arguments: &[String],
    application_arguments: &[String],
    removed_arguments: &[String],
) -> Result<()> {
    validate_candidate_id(preview_id)?;
    validate_build_identity(expected_build_id)?;
    let catalogs = direct_activation_catalogs(catalog_arguments)?;
    let (applications, removed) =
        direct_activation_applications(application_arguments, removed_arguments)?;
    send_direct_activation(
        preview_id,
        expected_build_id,
        GenerationControlCommand::ActivateApplicationBuilds {
            preview_id: preview_id.to_owned(),
            build_id: expected_build_id.to_owned(),
            catalogs,
            applications,
            removed,
        },
    )
}

fn direct_activation_catalogs(catalog_arguments: &[String]) -> Result<BTreeMap<String, PathBuf>> {
    if catalog_arguments.is_empty() || catalog_arguments.len() > MAX_REPOSITORY_APPLICATIONS {
        bail!("direct activation names no build or too many builds");
    }
    let mut catalogs = BTreeMap::new();
    for argument in catalog_arguments {
        let (build, path) = argument.split_once('=').with_context(|| {
            format!("build catalog {argument:?} must use the exact BUILD=PATH syntax")
        })?;
        validate_build_identity(build)?;
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            bail!("the catalog of build {build:?} must be named by an absolute path");
        }
        require_regular_file_nofollow(&path)
            .with_context(|| format!("inspect the catalog of build {build:?}"))?;
        if catalogs.insert(build.to_owned(), path).is_some() {
            bail!("build {build:?} was given more than one catalog");
        }
    }
    Ok(catalogs)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn activate_scoped_apps(
    preview_id: &str,
    expected_build_id: &str,
    catalog_arguments: &[String],
    application_arguments: &[String],
    removed_arguments: &[String],
    expected_arguments: &[String],
    expected_candidate: Option<&str>,
    expected_build: Option<&str>,
    expected_token: Option<&str>,
) -> Result<()> {
    validate_candidate_id(preview_id)?;
    validate_build_identity(expected_build_id)?;
    let catalogs = direct_activation_catalogs(catalog_arguments)?;
    let (applications, removed) =
        direct_activation_applications(application_arguments, removed_arguments)?;
    let expected_user_applications =
        parse_scoped_identities(expected_arguments, &applications, &removed)?;
    let expected_active_generation = match (expected_candidate, expected_build, expected_token) {
        (None, None, None) => None,
        (Some(candidate), Some(build), Some(token)) => {
            validate_candidate_id(candidate)?;
            validate_build_identity(build)?;
            validate_activation_token(token)?;
            Some(ExpectedActiveGeneration {
                candidate_id: candidate.to_owned(),
                build_id: build.to_owned(),
                activation_token: token.to_owned(),
            })
        }
        _ => bail!("an expected active generation requires candidate, build and token together"),
    };
    send_direct_activation(
        preview_id,
        expected_build_id,
        GenerationControlCommand::ActivateScopedApplications {
            preview_id: preview_id.to_owned(),
            build_id: expected_build_id.to_owned(),
            catalogs,
            applications,
            removed,
            expected_user_applications,
            expected_active_generation,
        },
    )
}

pub(crate) fn parse_scoped_identities(
    arguments: &[String],
    applications: &BTreeMap<String, PathBuf>,
    removed: &BTreeSet<String>,
) -> Result<BTreeMap<String, ExpectedUserApplication>> {
    if arguments.is_empty() || arguments.len() > MAX_REPOSITORY_APPLICATIONS {
        bail!("scoped preview supplies no identities or too many identities");
    }
    let mut identities = BTreeMap::new();
    for argument in arguments {
        let (id, encoded) = argument
            .split_once('=')
            .context("expected identity must use ID=JSON")?;
        if !valid_repository_app_id(id) || !(applications.contains_key(id) || removed.contains(id))
        {
            bail!("scoped identity {id:?} is outside the changed or removed apps");
        }
        let identity: ExpectedUserApplication =
            serde_json::from_str(encoded).context("decode expected persistent identity")?;
        if let ExpectedUserApplication::Installed {
            build_id,
            build_inputs,
        } = &identity
        {
            validate_build_identity(build_id)?;
            if let Some(inputs) = build_inputs {
                if inputs.len() != 64
                    || !inputs
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                {
                    bail!("invalid expected persistent build-input identity");
                }
            }
        }
        if identities.insert(id.to_owned(), identity).is_some() {
            bail!("duplicate scoped identity {id:?}");
        }
    }
    Ok(identities)
}

/// The changed and removed applications a direct activation names, each
/// changed one's executable verified as a release artifact.
fn direct_activation_applications(
    application_arguments: &[String],
    removed_arguments: &[String],
) -> Result<(BTreeMap<String, PathBuf>, BTreeSet<String>)> {
    let applications = parse_application_artifacts(application_arguments)?;
    if applications.len() > MAX_REPOSITORY_APPLICATIONS
        || applications
            .keys()
            .any(|identifier| !valid_repository_app_id(identifier))
    {
        bail!("direct activation supplies invalid or too many changed repository apps");
    }
    let removed = parse_removed_repository_apps(removed_arguments, &applications)?;
    for (identifier, path) in &applications {
        if !path.is_absolute() {
            bail!("changed application {identifier:?} path must be absolute");
        }
        verify_release_artifact(path, &format!("changed application {identifier:?}"))?;
    }
    Ok((applications, removed))
}

fn send_direct_activation(
    preview_id: &str,
    expected_build_id: &str,
    command: GenerationControlCommand,
) -> Result<()> {
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command,
    })?;
    match &response {
        GenerationControlResponse::Activated {
            version,
            candidate_id,
            build_id,
            activation_token,
        } if *version == GENERATION_CONTROL_VERSION
            && candidate_id == preview_id
            && build_id == expected_build_id =>
        {
            validate_activation_token(activation_token)
                .context("broker returned an invalid activation token")?;
            println!("{}", serde_json::to_string(&response)?);
            Ok(())
        }
        GenerationControlResponse::Rejected { version, reason }
            if *version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected direct application activation: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        _ => bail!("broker returned a mismatched response to direct application activation"),
    }
}

/// Atomically replaces executable bytes for named bundled app IDs if they match `expected_build_id`
/// (all or none).
/// Publishes nothing, activates no desktop generation, and leaves app identities and launch recipes
/// unchanged.
pub(crate) fn replace_bundled_applications(
    request_id: &str,
    expected_build_id: &str,
    application_arguments: &[String],
) -> Result<()> {
    validate_opaque_request_id("replacement request ID", request_id)?;
    validate_build_identity(expected_build_id)?;
    let applications = parse_application_artifacts(application_arguments)?;
    if applications.is_empty() {
        bail!("bundled application replacement names no applications");
    }
    for (identifier, path) in &applications {
        if !path.is_absolute() {
            bail!("replacement executable for application {identifier:?} must be absolute");
        }
        verify_release_artifact(path, &format!("replacement application {identifier:?}"))?;
    }
    let requested = applications.keys().cloned().collect::<Vec<_>>();
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ReplaceBundledApplications {
            request_id: request_id.to_owned(),
            build_id: expected_build_id.to_owned(),
            applications,
        },
    })?;
    match &response {
        GenerationControlResponse::ApplicationsReplaced {
            version,
            request_id: replaced_request_id,
            build_id,
            applications,
            activation_token,
        } if *version == GENERATION_CONTROL_VERSION
            && replaced_request_id == request_id
            && build_id == expected_build_id
            && *applications == requested =>
        {
            validate_activation_token(activation_token)
                .context("broker returned an invalid replacement activation token")?;
            println!("{}", serde_json::to_string(&response)?);
            Ok(())
        }
        GenerationControlResponse::Rejected { version, reason }
            if *version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected the bundled application replacement: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        _ => bail!("broker returned a mismatched response to the bundled application replacement"),
    }
}

/// Counterpart to `confirm-active` when no desktop generation was activated; proves the named build
/// and app set still back the active registry.
/// Any later committed registry change (replacement, repo-app, or generation activation) causes
/// refusal; failed replacements leave the prior state.
pub(crate) fn confirm_bundled_applications(
    request_id: &str,
    expected_build_id: &str,
    application_arguments: &[String],
    activation_token: &str,
) -> Result<()> {
    validate_opaque_request_id("replacement request ID", request_id)?;
    validate_build_identity(expected_build_id)?;
    validate_activation_token(activation_token)?;
    let applications = parse_application_identities(application_arguments)?;
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ConfirmBundledApplications {
            request_id: request_id.to_owned(),
            build_id: expected_build_id.to_owned(),
            applications: applications.clone(),
            activation_token: activation_token.to_owned(),
        },
    })?;
    match &response {
        GenerationControlResponse::BundledApplicationsConfirmed {
            version,
            request_id: confirmed_request_id,
            build_id,
            applications: confirmed_applications,
            activation_token: confirmed_token,
        } if *version == GENERATION_CONTROL_VERSION
            && confirmed_request_id == request_id
            && build_id == expected_build_id
            && *confirmed_applications == applications
            && confirmed_token == activation_token =>
        {
            println!("{}", serde_json::to_string(&response)?);
            Ok(())
        }
        GenerationControlResponse::Rejected { version, reason }
            if *version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected the bundled application confirmation: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        _ => bail!("broker returned a mismatched response to the bundled application confirmation"),
    }
}

/// Returns application IDs in the broker's canonical sorted order.
/// Unordered or duplicate IDs are rejected because the exact set is part of the confirmed identity.
pub(crate) fn parse_application_identities(
    application_arguments: &[String],
) -> Result<Vec<String>> {
    if application_arguments.is_empty() {
        bail!("bundled application confirmation names no applications");
    }
    if application_arguments.len() > MAX_APPLICATIONS {
        bail!("more than {MAX_APPLICATIONS} bundled application IDs were supplied");
    }
    let mut applications = BTreeSet::new();
    for identifier in application_arguments {
        if !valid_application_artifact_name(identifier) {
            bail!("bundled application identifier {identifier:?} is invalid");
        }
        if !applications.insert(identifier.to_owned()) {
            bail!("bundled application {identifier:?} was supplied more than once");
        }
    }
    Ok(applications.into_iter().collect())
}

/// Broker copies and probes executables before switching the user application registry, then
/// persists it without requiring user presence.
/// If persistence fails after the switch, the change remains active in-session while reporting the
/// durability error.
pub(crate) fn update_user_applications(
    catalog: Option<&Path>,
    application_arguments: &[String],
    removed_arguments: &[String],
) -> Result<()> {
    let applications = parse_application_artifacts(application_arguments)?;
    if applications.is_empty() && removed_arguments.is_empty() {
        bail!("the user application change installs and removes nothing");
    }
    if applications.len() > MAX_REPOSITORY_APPLICATIONS
        || applications
            .keys()
            .any(|identifier| !valid_repository_app_id(identifier))
    {
        bail!("the user application change names invalid or too many applications");
    }
    let removed = parse_removed_repository_apps(removed_arguments, &applications)?;
    match catalog {
        Some(catalog) => {
            if applications.is_empty() {
                bail!("a user application catalog was given, but no application to install");
            }
            if !catalog.is_absolute() {
                bail!("the user application catalog path must be absolute");
            }
            require_regular_file_nofollow(catalog)
                .context("inspect the user application catalog")?;
        }
        None if !applications.is_empty() => {
            bail!("installing user applications needs the catalog that describes them");
        }
        None => {}
    }
    for (identifier, path) in &applications {
        if !path.is_absolute() {
            bail!("user application {identifier:?} path must be absolute");
        }
        verify_release_artifact(path, &format!("user application {identifier:?}"))?;
    }
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::UpdateUserApplications {
            build_inputs: BTreeMap::new(),
            catalog: catalog.map(Path::to_path_buf),
            applications,
            removed,
        },
    })?;
    print_user_applications(&response, "change the user applications")
}

pub(crate) fn user_applications() -> Result<()> {
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::UserApplications {},
    })?;
    print_user_applications(&response, "read the user applications")
}

fn print_user_applications(response: &GenerationControlResponse, operation: &str) -> Result<()> {
    match response {
        GenerationControlResponse::UserApplications { version, .. }
            if *version == GENERATION_CONTROL_VERSION =>
        {
            println!("{}", serde_json::to_string(response)?);
            Ok(())
        }
        GenerationControlResponse::Rejected { version, reason }
            if *version == GENERATION_CONTROL_VERSION =>
        {
            bail!("the broker refused to {operation}: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. }
        | GenerationControlResponse::UserApplications { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        _ => bail!("broker returned a mismatched response when asked to {operation}"),
    }
}

pub(crate) fn activate_bundle(candidate_id: &str) -> Result<()> {
    validate_candidate_id(candidate_id)?;
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ActivateBundle {
            candidate_id: candidate_id.to_owned(),
        },
    })?;
    match &response {
        GenerationControlResponse::Activated {
            version,
            candidate_id: activated_id,
            activation_token,
            ..
        } if *version == GENERATION_CONTROL_VERSION && activated_id == candidate_id => {
            validate_activation_token(activation_token)
                .context("broker returned an invalid activation token")?;
            println!("{}", serde_json::to_string(&response)?);
            Ok(())
        }
        GenerationControlResponse::Activated { version, .. } => {
            bail!("broker returned a mismatched generation control response (version {version})")
        }
        GenerationControlResponse::Confirmed { .. } => {
            bail!("broker returned confirmation to an activation request")
        }
        GenerationControlResponse::UserApplications { .. } => {
            bail!("broker returned the user applications to an activation request")
        }
        GenerationControlResponse::ApplicationsReplaced { .. } => {
            bail!("broker returned an application replacement result to an activation request")
        }
        GenerationControlResponse::BundledApplicationsConfirmed { .. } => {
            bail!("broker returned a replacement confirmation to an activation request")
        }
        GenerationControlResponse::Observed { .. } => {
            bail!("broker returned a desktop observation to an activation request")
        }
        GenerationControlResponse::Inventory { .. } => {
            bail!("broker returned semantic UI inventory to an activation request")
        }
        GenerationControlResponse::PerformanceCapturing { .. } => {
            bail!("broker returned a performance capture window to an activation request")
        }
        GenerationControlResponse::Rejected { version, reason }
            if *version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected preview activation: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
    }
}

pub(crate) fn confirm_active(candidate_id: &str, activation_token: &str) -> Result<()> {
    validate_candidate_id(candidate_id)?;
    validate_activation_token(activation_token)?;
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ConfirmActive {
            candidate_id: candidate_id.to_owned(),
            activation_token: activation_token.to_owned(),
        },
    })?;
    match &response {
        GenerationControlResponse::Confirmed {
            version,
            candidate_id: confirmed_id,
            build_id,
            activation_token: confirmed_token,
        } if *version == GENERATION_CONTROL_VERSION
            && confirmed_id == candidate_id
            && validate_build_identity(build_id).is_ok()
            && confirmed_token == activation_token =>
        {
            println!("{}", serde_json::to_string(&response)?);
            Ok(())
        }
        GenerationControlResponse::Confirmed { version, .. } => {
            bail!("broker returned a mismatched confirmation (version {version})")
        }
        GenerationControlResponse::Activated { .. } => {
            bail!("broker returned activation to a confirmation request")
        }
        GenerationControlResponse::UserApplications { .. } => {
            bail!("broker returned the user applications to a confirmation request")
        }
        GenerationControlResponse::ApplicationsReplaced { .. } => {
            bail!("broker returned an application replacement result to a confirmation request")
        }
        GenerationControlResponse::BundledApplicationsConfirmed { .. } => {
            bail!(
                "broker returned a bundled replacement confirmation to an active-generation confirmation request"
            )
        }
        GenerationControlResponse::Observed { .. } => {
            bail!("broker returned a desktop observation to a confirmation request")
        }
        GenerationControlResponse::PerformanceCapturing { .. } => {
            bail!("broker returned a performance capture window to a confirmation request")
        }
        GenerationControlResponse::Inventory { .. } => {
            bail!("broker returned semantic UI inventory to a confirmation request")
        }
        GenerationControlResponse::Rejected { version, reason }
            if *version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker rejected active-generation confirmation: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
    }
}

pub(crate) fn observe_desktop() -> Result<()> {
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::ObserveDesktop {},
    })?;
    match response {
        GenerationControlResponse::Observed {
            version,
            observation,
        } if version == GENERATION_CONTROL_VERSION => {
            if observation.schema != DESKTOP_OBSERVATION_SCHEMA
                || observation.launches.len() > MAX_OBSERVED_LAUNCHES
                || observation.windows.len() > MAX_OBSERVED_WINDOWS
                || observation.launches_total < observation.launches.len()
                || observation.windows_total < observation.windows.len()
                || observation.launches_complete
                    != (observation.launches_total == observation.launches.len())
                || observation.windows_complete
                    != (observation.windows_total == observation.windows.len())
            {
                bail!("broker returned a malformed bounded desktop observation");
            }
            println!("{}", serde_json::to_string(&observation)?);
            Ok(())
        }
        GenerationControlResponse::Observed { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        GenerationControlResponse::Rejected { version, reason }
            if version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker refused desktop observation: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        _ => bail!("broker returned a mismatched response to desktop observation"),
    }
}

/// Prints one bounded provider-backed semantic snapshot for trusted diagnostic tooling.
/// UI labels are content and must never enter content-free operations or logs via this command.
pub(crate) fn ui_inventory() -> Result<()> {
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::UiInventory {},
    })?;
    match response {
        GenerationControlResponse::Inventory { version, inventory }
            if version == GENERATION_CONTROL_VERSION =>
        {
            validate_ui_inventory(&inventory)
                .context("broker returned malformed semantic UI inventory")?;
            println!("{}", serde_json::to_string(&inventory)?);
            Ok(())
        }
        GenerationControlResponse::Inventory { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        GenerationControlResponse::Rejected { version, reason }
            if version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker refused semantic UI inventory: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        _ => bail!("broker returned a mismatched response to semantic UI inventory"),
    }
}

/// Temporarily increases performance snapshot cadence on the running session, then reverts
/// automatically.
/// Avoids restarting with `SEEDDESK_PERFORMANCE_SNAPSHOT_SECONDS`, which is read once and would
/// destroy the stuttering state.
pub(crate) fn capture_performance(interval_seconds: u64, window_seconds: u64) -> Result<()> {
    let response = send_generation_control(&GenerationControlRequest {
        version: GENERATION_CONTROL_VERSION,
        command: GenerationControlCommand::CapturePerformance {
            interval_seconds,
            window_seconds,
        },
    })?;
    match response {
        GenerationControlResponse::PerformanceCapturing {
            version,
            interval_seconds,
            window_seconds,
        } if version == GENERATION_CONTROL_VERSION => {
            println!(
                "Recording a performance snapshot every {interval_seconds} second(s) for the next {window_seconds} second(s)."
            );
            Ok(())
        }
        GenerationControlResponse::PerformanceCapturing { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        GenerationControlResponse::Rejected { version, reason }
            if version == GENERATION_CONTROL_VERSION =>
        {
            bail!("broker refused the performance capture window: {reason}")
        }
        GenerationControlResponse::Rejected { version, .. } => {
            bail!("broker returned unsupported generation control version {version}")
        }
        _ => bail!("broker returned a mismatched response to a performance capture window"),
    }
}

pub(crate) fn validate_activation_token(token: &str) -> Result<()> {
    let parsed = Uuid::parse_str(token).context("activation token is not an opaque UUID")?;
    if parsed.to_string() != token {
        bail!("activation token is not in canonical lowercase UUID form");
    }
    Ok(())
}

pub(crate) fn parse_application_artifacts(
    application_arguments: &[String],
) -> Result<BTreeMap<String, PathBuf>> {
    if application_arguments.len() > MAX_APPLICATIONS {
        bail!("more than {MAX_APPLICATIONS} bundled application artifacts were supplied");
    }
    let mut applications = BTreeMap::new();
    for argument in application_arguments {
        let (artifact, path) = argument.split_once('=').with_context(|| {
            format!("application artifact {argument:?} must use the exact ID=PATH syntax")
        })?;
        if !valid_application_artifact_name(artifact) || path.is_empty() {
            bail!("application artifact argument {argument:?} is invalid");
        }
        if applications
            .insert(artifact.to_owned(), PathBuf::from(path))
            .is_some()
        {
            bail!("application artifact {artifact:?} was supplied more than once");
        }
    }
    Ok(applications)
}

pub(crate) fn parse_removed_repository_apps(
    removed_arguments: &[String],
    applications: &BTreeMap<String, PathBuf>,
) -> Result<BTreeSet<String>> {
    if removed_arguments.len() > MAX_REPOSITORY_APPLICATIONS {
        bail!("direct activation supplies too many removed repository apps");
    }
    let mut removed = BTreeSet::new();
    for identifier in removed_arguments {
        if !valid_repository_app_id(identifier) {
            bail!("removed repository app identifier {identifier:?} is invalid");
        }
        if applications.contains_key(identifier) {
            bail!("repository app {identifier:?} is both replaced and removed");
        }
        if !removed.insert(identifier.to_owned()) {
            bail!("removed repository app {identifier:?} was supplied more than once");
        }
    }
    Ok(removed)
}
