//! Pure policy for portal-owned login starts. Identity attestation belongs to
//! the service admission boundary; these records are data, never authority.
//!
//! The existing autostart scheduler supplies its catalog reading, duplicate
//! evidence, choices and session attempts. It queues these candidates only in
//! its original bootstrap decision and records their ordinary registered
//! launches in the same ledger. Saving a permission never queues a launch.
use super::autostart::StartupMode;
use crate::{
    autostart_observation::Evidence, autostart_observation::Presence,
    program::autostart::StartupEntry,
};
use seeddesk_core::{
    background_portal::{
        registered_startup_recipe_digest, ManagedStartupEntry, RegisteredPrincipalId,
        RegisteredStartupRecipe,
    },
    desktop_protocol::{
        repository_application_spec, validate_application_spec, validate_launch_parameters,
        ApplicationSource, ApplicationSpec, ApplicationValue, RepositoryApplication,
    },
};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnsupportedStartupRecipe {
    InvalidRecord,
    CustomCommand,
    DbusActivation,
    NotInstalled,
    InternalApplication,
    InvalidCatalog,
    ParametersRequired,
    RecipeChanged,
}

/// A default launch approved against the current trusted catalog/spec. The
/// broker still owns its executable, environment expansion and process lifetime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResolvedDefaultRecipe {
    pub(super) record: ManagedStartupEntry,
    pub(super) spec: ApplicationSpec,
    pub(super) title: String,
}

fn catalog_spec(
    principal: &RegisteredPrincipalId,
    catalog: &[RepositoryApplication],
    environment: &BTreeMap<String, ApplicationValue>,
) -> Result<(ApplicationSpec, String), UnsupportedStartupRecipe> {
    let mut matches = catalog.iter().filter(|app| app.id == principal.as_str());
    let app = matches
        .next()
        .ok_or(UnsupportedStartupRecipe::NotInstalled)?;
    if matches.next().is_some() {
        return Err(UnsupportedStartupRecipe::InvalidCatalog);
    }
    // Helpers hidden from ordinary app selection cannot acquire a generic
    // login launch through the portal, even when their argv happens to be empty.
    if app.noninteractive || app.unlisted {
        return Err(UnsupportedStartupRecipe::InternalApplication);
    }
    let spec = repository_application_spec(
        app,
        environment,
        Some(&super::manifest::repository_application_launcher()),
    );
    validate_application_spec(&spec).map_err(|_| UnsupportedStartupRecipe::InvalidCatalog)?;
    // Optional slots are omitted whole, just as for a Start menu launch.
    // Required slots, including environment slots, must fail closed.
    validate_launch_parameters(&spec, &BTreeMap::new())
        .map_err(|_| UnsupportedStartupRecipe::ParametersRequired)?;
    Ok((spec, app.title.clone()))
}

/// Translate request options into one explicitly supported recipe. A catalog
/// app's optional command parameter is not permission to persist caller argv.
pub(super) fn default_recipe_for_request(
    principal: &RegisteredPrincipalId,
    catalog: &[RepositoryApplication],
    environment: &BTreeMap<String, ApplicationValue>,
    commandline: &[String],
    dbus_activatable: bool,
) -> Result<RegisteredStartupRecipe, UnsupportedStartupRecipe> {
    if !commandline.is_empty() {
        return Err(UnsupportedStartupRecipe::CustomCommand);
    }
    if dbus_activatable {
        return Err(UnsupportedStartupRecipe::DbusActivation);
    }
    let (spec, _) = catalog_spec(principal, catalog, environment)?;
    let recipe_digest = registered_startup_recipe_digest(&spec)
        .map_err(|_| UnsupportedStartupRecipe::InvalidCatalog)?;
    RegisteredStartupRecipe::new(principal.clone(), recipe_digest)
        .map_err(|_| UnsupportedStartupRecipe::InvalidRecord)
}

/// Revalidate persisted approval against the current full launch specification.
/// A removed app or changed recipe needs a new decision rather than inheriting
/// the old record's enabled choice.
pub(super) fn resolve_default_recipe(
    record: &ManagedStartupEntry,
    catalog: &[RepositoryApplication],
    environment: &BTreeMap<String, ApplicationValue>,
) -> Result<ResolvedDefaultRecipe, UnsupportedStartupRecipe> {
    record
        .validate()
        .map_err(|_| UnsupportedStartupRecipe::InvalidRecord)?;
    let (spec, title) = catalog_spec(&record.principal, catalog, environment)?;
    let digest = registered_startup_recipe_digest(&spec)
        .map_err(|_| UnsupportedStartupRecipe::InvalidCatalog)?;
    if record.recipe.recipe_digest != digest {
        return Err(UnsupportedStartupRecipe::RecipeChanged);
    }
    Ok(ResolvedDefaultRecipe {
        record: record.clone(),
        spec,
        title,
    })
}

impl ResolvedDefaultRecipe {
    /// Omit recipe digest so editing a recipe does not grant a second automatic launch in the same
    /// session.
    pub(super) fn ledger_key(&self) -> String {
        format!("registered/{}", self.record.principal.as_str())
    }

    /// Must receive the exact broker-selected executable; never derive it from RuntimeLocations.
    pub(super) fn observation_target(&self, executable: Option<&Path>) -> Option<StartupEntry> {
        let executable = executable?;
        if !executable.is_absolute()
            || !executable
                .components()
                .skip(1)
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return None;
        }
        let ApplicationSource::Bundled { artifact } = &self.spec.source else {
            return None;
        };
        // Classifier matches normal launches whose argv0 is the artifact basename, not custody hard
        // links.
        if executable.file_name()?.to_str()? != artifact {
            return None;
        }
        let mut command = vec![executable.to_str()?.to_owned()];
        for argument in &self.spec.arguments {
            match argument {
                ApplicationValue::Literal { text } => command.push(text.clone()),
                ApplicationValue::OptionalLaunchParameter { .. } => {}
                // Catalog recipes currently have no dynamic default argv.
                // Refuse uncertain expansion rather than approximating the
                // broker's path/parameter handling in another implementation.
                _ => return None,
            }
        }
        Some(StartupEntry {
            id: self.ledger_key(),
            name: self.title.clone(),
            path: PathBuf::new(),
            command,
            dbus_name: None,
            terminal: false,
            directory: None,
            reason: None,
            reason_text: None,
        })
    }
}

pub(super) struct XdgStartupChoice<'a> {
    pub(super) entry: &'a StartupEntry,
    pub(super) mode: StartupMode,
}

/// Borrowed facts from StartupSession, not another attempt ledger.
pub(super) struct StartupAttemptEvidence<'a> {
    pub(super) key: &'a str,
    pub(super) command: &'a [String],
    pub(super) dbus_name: Option<&'a str>,
}

pub(super) struct StartupDecisionContext<'a> {
    pub(super) mode: StartupMode,
    pub(super) evidence: &'a Evidence,
    pub(super) xdg_complete: bool,
    pub(super) xdg: &'a [XdgStartupChoice<'a>],
    /// Trusted recipe metadata only; never populate from the requesting app's asserted identity or
    /// argv.
    pub(super) xdg_aliases: &'a [&'a str],
    pub(super) target: Option<&'a StartupEntry>,
    pub(super) attempts: &'a [StartupAttemptEvidence<'a>],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ManagedStartupDecision {
    Ready,
    NextSession,
    Disabled,
    IncompleteCatalog,
    XdgVeto { id: String },
    XdgOwnsLaunch { id: String },
    AlreadyAttempted,
    EquivalentAttempted,
    AlreadyRunning,
    DuplicateUnknown,
}

fn same_observable_recipe(a: &StartupEntry, command: &[String], dbus_name: Option<&str>) -> bool {
    (a.dbus_name.is_some() && a.dbus_name.as_deref() == dbus_name)
        || (!a.command.is_empty() && a.command == command)
}

fn matches_xdg(
    recipe: &ResolvedDefaultRecipe,
    context: &StartupDecisionContext<'_>,
    row: &StartupEntry,
) -> bool {
    // Nominal filename match is only a conservative conflict veto (preserving Hidden overrides that
    // retain no command), never identity attestation. Other entries require a trusted alias or
    // exact observable recipe, never title/icon/Flatpak metadata.
    row.id == format!("{}.desktop", recipe.record.principal.as_str())
        || context.xdg_aliases.contains(&row.id.as_str())
        || context.target.is_some_and(|target| {
            same_observable_recipe(target, &row.command, row.dbus_name.as_deref())
        })
}

/// session_start_record must be the snapshot captured at session start, not current preferences.
pub(super) fn bootstrap_decision(
    recipe: &ResolvedDefaultRecipe,
    startup_scanned: bool,
    session_start_record: Option<&ManagedStartupEntry>,
    context: &StartupDecisionContext<'_>,
) -> ManagedStartupDecision {
    let approved_at_start = session_start_record.is_some_and(|original| {
        original.enabled
            && original.principal == recipe.record.principal
            && original.recipe == recipe.record.recipe
    });
    if startup_scanned || !approved_at_start {
        ManagedStartupDecision::NextSession
    } else {
        attempt_decision(recipe, context)
    }
}

/// Recheck a queued ordinary registry launch immediately before dispatch and
/// record it with StartupSession's existing accounting. Never call a background
/// half, create an XDG file, supervise a process or activate a D-Bus service.
pub(super) fn attempt_decision(
    recipe: &ResolvedDefaultRecipe,
    context: &StartupDecisionContext<'_>,
) -> ManagedStartupDecision {
    if !recipe.record.enabled || context.mode == StartupMode::Disabled {
        return ManagedStartupDecision::Disabled;
    }
    // Separate opts out of duplicate detection, not a Hidden/disabled veto in unread XDG entries.
    if !context.xdg_complete {
        return ManagedStartupDecision::IncompleteCatalog;
    }
    let equivalent = || {
        context
            .xdg
            .iter()
            .filter(|choice| matches_xdg(recipe, context, choice.entry))
    };
    if let Some(choice) = equivalent()
        .find(|choice| choice.mode == StartupMode::Disabled || choice.entry.reason.is_some())
    {
        return ManagedStartupDecision::XdgVeto {
            id: choice.entry.id.clone(),
        };
    }
    if let Some(choice) = equivalent().next() {
        return ManagedStartupDecision::XdgOwnsLaunch {
            id: choice.entry.id.clone(),
        };
    }
    let key = recipe.ledger_key();
    if context.attempts.iter().any(|attempt| attempt.key == key) {
        return ManagedStartupDecision::AlreadyAttempted;
    }
    if context.mode == StartupMode::Separate {
        return ManagedStartupDecision::Ready;
    }
    if context.target.is_some_and(|target| {
        context
            .attempts
            .iter()
            .any(|attempt| same_observable_recipe(target, attempt.command, attempt.dbus_name))
    }) {
        return ManagedStartupDecision::EquivalentAttempted;
    }
    match context.evidence.presence {
        Presence::Running => ManagedStartupDecision::AlreadyRunning,
        Presence::Absent if context.target.is_some() => ManagedStartupDecision::Ready,
        Presence::Absent | Presence::Unknown => ManagedStartupDecision::DuplicateUnknown,
    }
}

#[cfg(test)]
#[path = "background_startup_tests.rs"]
mod tests;
