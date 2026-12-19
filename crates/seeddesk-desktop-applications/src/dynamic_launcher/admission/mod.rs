//! Generation policy joining a current prepared source to broker caller facts.
//!
//! Construction describes expected metadata only. Callers must obtain the spec,
//! catalog selection and receipt from the current accepted generation, retain
//! their files/leases, and fence refresh/incarnation changes before calling
//! `admit` on every operation. This leaf does no IO or process discovery and
//! cannot authenticate a fabricated broker fact. A stable registered declaration
//! slot is not an OS installation or a Flatpak sandbox attestation.

use super::authority::{AuthenticatedCaller, OwnerKey, ProcessBirth, RuntimeOwner, SourceBinding};
use crate::program::installed_source::PreparedNativeApplication;
use seeddesk_core::{
    desktop_protocol::{
        ApplicationSource, ApplicationSpec, DesktopApplicationInstance, DesktopServiceOrigin,
        DesktopServiceRequestSource,
    },
    digest::{hex, sha256},
    launch_image::{
        application_recipe_revision, ApplicationRecipeRevision, AuthenticatedImage, ExpectedImage,
        ImageRevision, LaunchImageDeclaration,
    },
    service_principal::DesktopServicePrincipal,
};
use std::fmt;

/// Immutable generation-declared original catalog slot, never caller input.
pub const SOURCE_CONTEXT: &str = "catalog_source";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    InvalidSource,
    Unsupported,
    UnauthenticatedRelay,
    InvalidRuntime,
    WrongSource,
    WrongRecipe,
    WrongImage,
    WrongSubject,
}
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Failure {}

#[derive(Clone)]
pub struct CurrentSource {
    owner: OwnerKey,
    source: SourceBinding,
    declaration: LaunchImageDeclaration,
    application_id: String,
    launch_recipe: ApplicationRecipeRevision,
    registered: bool,
}

/// All fields except the original helper's envelope identity come directly
/// from one broker-authenticated request, not from a body or process lookup.
pub struct Admission<'a> {
    pub request: u64,
    pub source: DesktopServiceRequestSource,
    pub application_id: &'a str,
    pub instance: DesktopApplicationInstance,
    pub origin: &'a DesktopServiceOrigin,
    pub principal: Option<&'a DesktopServicePrincipal>,
    pub authenticated_relay: bool,
    pub authenticated_image: Option<&'a AuthenticatedImage>,
    pub has_descriptor: bool,
    pub bus_epoch: &'a str,
    pub sender: &'a str,
}

pub struct Admitted {
    pub caller: AuthenticatedCaller,
    pub helper: ProcessBirth,
}

impl CurrentSource {
    /// `repository` is the catalog's logical slot (`None` = built-in), never an installation
    /// attestation.
    /// Same-slot updates keep ownership; changing source, recipe, or image independently
    /// invalidates old consent.
    pub fn registered(
        spec: &ApplicationSpec,
        repository: Option<&str>,
        revision: &ImageRevision,
    ) -> Result<Self, Failure> {
        let launch_recipe =
            application_recipe_revision(spec).map_err(|_| Failure::InvalidSource)?;
        let installation_key = registered_installation_key(spec, repository)?;
        let owner = OwnerKey::new(format!("registered.{installation_key}"), spec.id.clone())
            .map_err(|_| Failure::InvalidSource)?;
        let declaration = LaunchImageDeclaration {
            source_key: format!("catalog:{}", spec.id),
            expected: ExpectedImage::Registered {
                application_id: spec.id.clone(),
                revision: Some(revision.clone()),
            },
        };
        declaration.validate().map_err(|_| Failure::InvalidSource)?;
        let source = SourceBinding::new(
            installation_key,
            revision.as_str().to_owned(),
            launch_recipe.as_str().to_owned(),
        )
        .map_err(|_| Failure::InvalidSource)?;
        Ok(Self {
            owner,
            source,
            declaration,
            application_id: spec.id.clone(),
            launch_recipe,
            registered: true,
        })
    }

    /// Only direct native Exec recipes are eligible; terminal, D-Bus activation, and sandbox
    /// metadata need separate contracts and never degrade to direct launch.
    /// Parent supplies the launcher's exact accepted generic registry spec.
    pub fn installed(
        native: &PreparedNativeApplication,
        launcher: &ApplicationSpec,
    ) -> Result<Self, Failure> {
        let selected = native.selected();
        let app = selected.application();
        if !direct_native_recipe_supported(app) {
            return Err(Failure::Unsupported);
        }
        let launch_recipe =
            application_recipe_revision(launcher).map_err(|_| Failure::InvalidSource)?;
        let declaration = native.declaration().clone();
        declaration.validate().map_err(|_| Failure::InvalidSource)?;
        let ExpectedImage::System {
            revision: Some(revision),
            ..
        } = &declaration.expected
        else {
            return Err(Failure::InvalidSource);
        };
        let installation_key = selected.source().installation_key().to_owned();
        let owner = OwnerKey::new(
            format!("installed.{installation_key}"),
            selected.source().desktop_id().to_owned(),
        )
        .map_err(|_| Failure::InvalidSource)?;
        let source_revision = hash(
            b"SeedDesk installed launcher revision v1\0",
            &[
                selected.source().content_revision().as_bytes(),
                declaration.source_key.as_bytes(),
                revision.as_str().as_bytes(),
            ],
        )?;
        // `recipe_digest` binds `source_key`, wrapper, env, cwd, display domain, and declared
        // parameters, not runtime parameter values.
        // Publication must bind final Exec to this recipe; launching the same native image never
        // authorizes arbitrary argv.
        let recipe_digest = hash(
            b"SeedDesk installed launcher recipe v1\0",
            &[
                declaration.source_key.as_bytes(),
                launch_recipe.as_str().as_bytes(),
            ],
        )?;
        let source = SourceBinding::new(installation_key, source_revision, recipe_digest)
            .map_err(|_| Failure::InvalidSource)?;
        Ok(Self {
            owner,
            source,
            declaration,
            application_id: launcher.id.clone(),
            launch_recipe,
            registered: false,
        })
    }

    pub fn owner(&self) -> &OwnerKey {
        &self.owner
    }
    pub fn source(&self) -> &SourceBinding {
        &self.source
    }
    pub fn admit(&self, facts: Admission<'_>) -> Result<Admitted, Failure> {
        if facts.source != DesktopServiceRequestSource::Application
            || !facts.authenticated_relay
            || facts.has_descriptor
        {
            return Err(Failure::UnauthenticatedRelay);
        }
        if facts.request == 0
            || !matches!(facts.instance, DesktopApplicationInstance::Launch { serial } if serial != 0)
            || !facts.origin.is_bounded()
            || facts.origin.peer.start_ticks == 0
        {
            return Err(Failure::InvalidRuntime);
        }
        if facts.application_id != self.application_id {
            return Err(Failure::WrongSource);
        }
        if facts
            .principal
            .is_some_and(|principal| principal.validate().is_err())
        {
            return Err(Failure::WrongSource);
        }
        if matches!(
            facts.principal,
            Some(DesktopServicePrincipal::Flatpak { .. })
        ) {
            return Err(Failure::Unsupported);
        }
        if self.registered
            && facts.origin.service_context.get(SOURCE_CONTEXT)
                != Some(&self.source.installation_key)
        {
            return Err(Failure::WrongSource);
        }
        if self.registered
            && !matches!(facts.principal,
            Some(DesktopServicePrincipal::Registered { application_id }) if application_id == &self.application_id)
        {
            return Err(Failure::WrongSource);
        }
        let image = facts.authenticated_image.ok_or(Failure::WrongImage)?;
        image.validate().map_err(|_| Failure::WrongImage)?;
        if image.source_key != self.declaration.source_key {
            return Err(Failure::WrongSource);
        }
        if image.launch_recipe.as_ref() != Some(&self.launch_recipe) {
            return Err(Failure::WrongRecipe);
        }
        let expected = match &self.declaration.expected {
            ExpectedImage::Registered {
                revision: Some(revision),
                ..
            }
            | ExpectedImage::System {
                revision: Some(revision),
                ..
            } => revision,
            _ => return Err(Failure::InvalidSource),
        };
        if &image.revision != expected {
            return Err(Failure::WrongImage);
        }
        let subject = facts
            .origin
            .delegated
            .as_ref()
            .ok_or(Failure::WrongSubject)?;
        if subject.pid != image.subject.pid || subject.start_ticks != image.subject.start_ticks {
            return Err(Failure::WrongSubject);
        }
        let runtime = RuntimeOwner::new(
            self.owner.clone(),
            facts.bus_epoch.to_owned(),
            facts.sender.to_owned(),
            Some(facts.instance),
            Some(ProcessBirth {
                pid: subject.pid,
                start_ticks: subject.start_ticks,
            }),
        )
        .map_err(|_| Failure::InvalidRuntime)?;
        let caller = AuthenticatedCaller::new(runtime, self.source.clone())
            .map_err(|_| Failure::InvalidSource)?;
        Ok(Admitted {
            caller,
            helper: ProcessBirth {
                pid: facts.origin.peer.pid,
                start_ticks: facts.origin.peer.start_ticks,
            },
        })
    }
}

/// Preserve launch contracts by refusing forms this first direct-Exec slice
/// cannot export. Metadata here is only an eligibility refusal, never proof
/// of the caller's execution domain or of a sandbox.
pub fn direct_native_recipe_supported(app: &crate::program::Application) -> bool {
    !app.terminal && app.dbus_name.is_none() && app.flatpak.is_none() && app.directory.is_none()
}

/// Metadata for the original normal registry launch. This must accompany its
/// image declaration and complete original recipe; it authenticates no image.
pub fn registered_installation_key(
    spec: &ApplicationSpec,
    repository: Option<&str>,
) -> Result<String, Failure> {
    application_recipe_revision(spec).map_err(|_| Failure::InvalidSource)?;
    let ApplicationSource::Bundled { artifact } = &spec.source else {
        return Err(Failure::Unsupported);
    };
    if repository.is_some_and(|r| r.is_empty() || r.len() > 256 || r.chars().any(char::is_control))
    {
        return Err(Failure::InvalidSource);
    }
    let repository_tag = if repository.is_some() {
        b"repository".as_slice()
    } else {
        b"builtin"
    };
    hash(
        b"SeedDesk registered launcher slot v1\0",
        &[
            spec.id.as_bytes(),
            repository_tag,
            repository.unwrap_or("").as_bytes(),
            artifact.as_bytes(),
        ],
    )
}

fn hash(domain: &[u8], parts: &[&[u8]]) -> Result<String, Failure> {
    let size = parts
        .iter()
        .try_fold(domain.len(), |size, part| {
            size.checked_add(4)?.checked_add(part.len())
        })
        .ok_or(Failure::InvalidSource)?;
    if size > 256 * 1024 {
        return Err(Failure::InvalidSource);
    }
    let mut framed = Vec::with_capacity(size);
    framed.extend_from_slice(domain);
    for part in parts {
        let length = u32::try_from(part.len()).map_err(|_| Failure::InvalidSource)?;
        framed.extend_from_slice(&length.to_be_bytes());
        framed.extend_from_slice(part);
    }
    Ok(hex(sha256(&framed)))
}

#[cfg(test)]
mod tests;
