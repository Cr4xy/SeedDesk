//! Worker-only shape/metadata prep; proves neither registry membership, caller/launch authority,
//! nor unchanged bytes (build_id is not a byte revision; open File stops inode reuse, not writes).
//! Parent must fence snapshot, reload, lease/expiry, and caller proof at adoption and click,
//! release leases on all outcomes, and keep objects/fds in memory only.

use std::io::Write;
#[cfg(test)]
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::MetadataExt,
};

use anyhow::{ensure, Result};
#[cfg(test)]
use seeddesk_core::desktop_protocol::{
    validate_application_spec, ApplicationSource, ExecutableSourceIdentity, PreparedExecutableState,
};
use seeddesk_core::{
    desktop_protocol::{
        ApplicationSpec, ExecutableLeaseRef, ExecutableRequestId, PreparedExecutable,
    },
    digest::{hex, sha256},
    launch_image::{
        application_recipe_revision, ExpectedImage, ImageRevision, LaunchImageDeclaration,
    },
};

use super::native_source::{
    bounded_json, prepare_registered_image, BoundedBytes, PreparedRegisteredImage,
};

use super::notification_policy::{notification_source_kind, NotificationSourceKind};
#[cfg(test)]
use super::{
    autostart::AUTOSTART_APPLICATION_ID,
    constants::{
        DESKTOP_ENTRY_APPLICATION_ID, DESKTOP_ENTRY_DBUS_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID, FILE_OPENER_APPLICATION_ID,
        SEEDTERM_APPLICATION_ID,
    },
};
use crate::notification_portal::{admission::CurrentSource, lifetime::RetainedScope, Action};

const MAX_FINGERPRINT_BYTES: usize = 256 * 1024;
const FINGERPRINT_DOMAIN: &[u8] = b"seeddesk.notification.registered-source.v1\0";

pub(super) struct PreparedRegisteredSource {
    spec: ApplicationSpec,
    receipt: PreparedExecutable,
    // Retain exact inode custody; the broker independently authenticates use.
    _native: PreparedRegisteredImage,
    declaration: LaunchImageDeclaration,
    current: CurrentSource,
}

/// Recipe selection only; ApplicationSpec has no D-Bus service contract so spec.id is never a bus
/// name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RegisteredActivation {
    PlainRegisteredDefault,
    DirectedSignal,
}

impl PreparedRegisteredSource {
    pub(super) fn current_source(&self) -> &CurrentSource {
        &self.current
    }

    pub(super) fn spec(&self) -> &ApplicationSpec {
        &self.spec
    }

    /// Original identity/deadline for the parent's independent freshness checks.
    pub(super) fn receipt(&self) -> &PreparedExecutable {
        &self.receipt
    }

    pub(super) fn declaration(&self) -> &LaunchImageDeclaration {
        &self.declaration
    }

    #[cfg(test)]
    pub(super) fn file(&self) -> &File {
        self._native.file()
    }

    #[cfg(test)]
    pub(super) fn revision(&self) -> &ImageRevision {
        let ExpectedImage::Registered {
            revision: Some(revision),
            ..
        } = &self.declaration.expected
        else {
            unreachable!("registered preparation pins an exact revision")
        };
        revision
    }

    pub(super) fn activation(&self, action: Option<&Action>) -> Result<RegisteredActivation> {
        let Some(action) = action else {
            return Ok(RegisteredActivation::PlainRegisteredDefault);
        };
        action
            .validate()
            .map_err(|_| anyhow::anyhow!("invalid registered notification action"))?;
        ensure!(
            !action.name().starts_with("app."),
            "registered source has no application action contract"
        );
        Ok(RegisteredActivation::DirectedSignal)
    }
}

/// now_monotonic_micros is CLOCK_MONOTONIC; parent rechecks real time at adoption and click for
/// worker delay and supplies expected identities from its pending request, never the receipt.
pub(super) fn prepare_registered_source(
    spec: ApplicationSpec,
    receipt: PreparedExecutable,
    expected_request: ExecutableRequestId,
    expected_lease: &ExecutableLeaseRef,
    now_monotonic_micros: u64,
) -> Result<PreparedRegisteredSource> {
    // Bound-encode full spec before validation so oversized payloads cannot be formatted into
    // errors.
    let recipe = bounded_json(&spec, MAX_FINGERPRINT_BYTES)?;
    ensure!(
        notification_source_kind(&spec.id) == NotificationSourceKind::Registered,
        "generic launcher is not a registered notification source"
    );
    let native = prepare_registered_image(
        &spec,
        &receipt,
        expected_request,
        expected_lease,
        now_monotonic_micros,
    )?;
    let image = native.image();
    let fingerprint = recipe_fingerprint(&recipe, &image.revision)?;
    let declaration = LaunchImageDeclaration {
        source_key: format!("catalog:{}", spec.id),
        expected: ExpectedImage::Registered {
            application_id: spec.id.clone(),
            revision: Some(image.revision.clone()),
        },
    };
    let current = CurrentSource::new(
        RetainedScope::Registered(spec.id.clone()),
        declaration.clone(),
        fingerprint,
        vec![(spec.id.clone(), application_recipe_revision(&spec)?)],
    )?;
    Ok(PreparedRegisteredSource {
        spec,
        receipt,
        _native: native,
        declaration,
        current,
    })
}

fn recipe_fingerprint(recipe: &[u8], revision: &ImageRevision) -> Result<String> {
    let mut framed = BoundedBytes::new(MAX_FINGERPRINT_BYTES);
    framed.write_all(FINGERPRINT_DOMAIN)?;
    // No allocation path, lease UUID/serial/deadline, dev/ino, process identity,
    // source build ID, generation build ID or publication counter enters here.
    for part in [recipe, revision.as_str().as_bytes()] {
        let size = u32::try_from(part.len())
            .map_err(|_| anyhow::anyhow!("registered source recipe is too large"))?;
        framed.write_all(&size.to_be_bytes())?;
        framed.write_all(part)?;
    }
    Ok(hex(sha256(&framed.bytes)))
}

#[cfg(test)]
#[path = "portal_notification_registered_tests.rs"]
mod tests;
