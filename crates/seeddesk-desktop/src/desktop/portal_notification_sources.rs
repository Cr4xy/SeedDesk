//! Worker-only expected-image prep for installed sources; confers no caller or launch authority and
//! stays in memory only. Owner must reject pending catalog refreshes, source generic specs from its
//! accepted catalog, and match selected() at adoption and click.

use std::{io, io::Write, path::PathBuf};

use anyhow::{ensure, Context, Result};
use seeddesk_core::{
    desktop_protocol::{validate_application_spec, ApplicationSpec},
    digest::{hex, sha256},
    launch_image::{application_recipe_revision, LaunchImageDeclaration},
};
use serde::Serialize;

use super::constants::{
    DESKTOP_ENTRY_APPLICATION_ID, DESKTOP_ENTRY_DBUS_APPLICATION_ID,
    DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
};
use crate::{
    dbus_activation_payload::{self, ActivationCall, ActivationPayload},
    notification_portal::{admission::CurrentSource, lifetime::RetainedScope, Action},
    program::installed_source::{PreparedNativeApplication, SelectedApplication},
};

const MAX_GENERIC_LAUNCHERS: usize = 3;
const MAX_FINGERPRINT_BYTES: usize = 256 * 1024;
const FINGERPRINT_DOMAIN: &[u8] = b"seeddesk.notification.installed-source.v1\0";

pub(super) struct PreparedInstalledSource {
    native: PreparedNativeApplication,
    current: CurrentSource,
}

/// A decision about the current recipe, without recipient authentication,
/// dispatch, a token or launch parameters. The service identity for `Dbus`
/// remains in the selected recipe; a bus name alone authenticates nobody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum InstalledActivation {
    Exec,
    Dbus(ActivationPayload),
    DirectedSignal,
}

impl PreparedInstalledSource {
    pub(super) fn current_source(&self) -> &CurrentSource {
        &self.current
    }

    pub(super) fn selected(&self) -> &SelectedApplication {
        self.native.selected()
    }

    pub(super) fn declaration(&self) -> &LaunchImageDeclaration {
        self.native.declaration()
    }

    pub(super) fn native(&self) -> &PreparedNativeApplication {
        &self.native
    }

    pub(super) fn activation(&self, action: Option<&Action>) -> Result<InstalledActivation> {
        let dbus = self.selected().application().dbus_name.is_some();
        let Some(action) = action else {
            return if dbus {
                let payload = ActivationPayload {
                    call: ActivationCall::Activate {},
                };
                payload.validate()?;
                Ok(InstalledActivation::Dbus(payload))
            } else {
                Ok(InstalledActivation::Exec)
            };
        };
        let Some(name) = action.name().strip_prefix("app.") else {
            // Desktop-entry Actions and unprefixed names stay DirectedSignal, never translated to
            // GApplication actions.
            return Ok(InstalledActivation::DirectedSignal);
        };
        ensure!(dbus, "the current recipe does not declare D-Bus activation");
        // Bound before cloning; the shared codec owns GAction/target validity.
        ensure!(
            name.len() <= dbus_activation_payload::MAX_ACTION_BYTES,
            "the application action name is too large"
        );
        if let Some(target) = action.target() {
            target.validate()?;
        }
        let payload = ActivationPayload {
            call: ActivationCall::ActivateAction {
                action: name.to_owned(),
                target: action.target().cloned(),
            },
        };
        payload.validate()?;
        Ok(InstalledActivation::Dbus(payload))
    }
}

/// Call on an existing worker with an immutable scanner selection and cloned
/// relevant specs from the current accepted catalog. Creates no worker/cache.
pub(super) fn prepare_installed_source(
    selected: SelectedApplication,
    mut launchers: Vec<ApplicationSpec>,
) -> Result<PreparedInstalledSource> {
    ensure!(
        !launchers.is_empty() && launchers.len() <= MAX_GENERIC_LAUNCHERS,
        "invalid installed source launcher count"
    );
    ensure!(
        launchers.iter().all(|spec| matches!(
            spec.id.as_str(),
            DESKTOP_ENTRY_APPLICATION_ID
                | DESKTOP_ENTRY_DBUS_APPLICATION_ID
                | DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID
        )),
        "foreign installed source launcher"
    );
    launchers.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    ensure!(
        launchers.windows(2).all(|pair| pair[0].id != pair[1].id),
        "duplicate installed source launcher"
    );
    // Bound-encode full specs before validation so oversized values cannot be formatted into
    // errors.
    let catalog = bounded_json(&launchers)?;
    for spec in &launchers {
        validate_application_spec(spec)
            .map_err(|_| anyhow::anyhow!("invalid installed source launcher specification"))?;
    }
    // This is the sole native preparation call: it checks raw source/stamp
    // before and after pinning the protected native image through core.
    let native = selected.prepare_native()?;
    let fingerprint = recipe_fingerprint(native.selected(), native.declaration(), &catalog)?;
    let current = CurrentSource::new(
        RetainedScope::Installed(native.selected().source().desktop_id().to_owned()),
        native.declaration().clone(),
        fingerprint,
        launchers
            .iter()
            .map(|spec| Ok((spec.id.clone(), application_recipe_revision(spec)?)))
            .collect::<Result<Vec<_>>>()?,
    )?;
    Ok(PreparedInstalledSource { native, current })
}

#[derive(Serialize)]
struct SelectedRecipe<'a> {
    installation_key: &'a str,
    content_revision: &'a str,
    desktop_id: &'a str,
    executable_search: &'a [PathBuf],
    command: &'a [String],
    exec: &'a str,
    dbus_name: Option<&'a str>,
    terminal: bool,
    exec_arg: Option<&'a str>,
    flatpak: Option<&'a str>,
    // Exact prepared canonical image and revision, not the initial declaration
    // with an unspecified revision, nor a process/file's incidental identity.
    declaration: &'a LaunchImageDeclaration,
}

fn recipe_fingerprint(
    selected: &SelectedApplication,
    declaration: &LaunchImageDeclaration,
    catalog: &[u8],
) -> Result<String> {
    let application = selected.application();
    let recipe = bounded_json(&SelectedRecipe {
        installation_key: selected.source().installation_key(),
        content_revision: selected.source().content_revision(),
        desktop_id: selected.source().desktop_id(),
        executable_search: selected.executable_search(),
        command: &application.command,
        exec: &application.exec,
        dbus_name: application.dbus_name.as_deref(),
        terminal: application.terminal,
        exec_arg: application.exec_arg.as_deref(),
        flatpak: application.flatpak.as_deref(),
        declaration,
    })?;
    let mut framed = BoundedBytes::default();
    framed.write_all(FINGERPRINT_DOMAIN)?;
    for part in [&recipe[..], catalog] {
        let size = u32::try_from(part.len()).context("source recipe is too large")?;
        framed.write_all(&size.to_be_bytes())?;
        framed.write_all(part)?;
    }
    Ok(hex(sha256(&framed.0)))
}

#[derive(Default)]
struct BoundedBytes(Vec<u8>);

impl Write for BoundedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self
            .0
            .len()
            .checked_add(bytes.len())
            .is_none_or(|size| size > MAX_FINGERPRINT_BYTES)
        {
            return Err(io::Error::other("installed source recipe is too large"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn bounded_json(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = BoundedBytes::default();
    serde_json::to_writer(&mut bytes, value)
        .map_err(|_| anyhow::anyhow!("installed source recipe is invalid or too large"))?;
    Ok(bytes.0)
}

#[cfg(test)]
#[path = "portal_notification_sources_tests.rs"]
mod tests;
