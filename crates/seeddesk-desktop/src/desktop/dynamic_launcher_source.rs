//! Current-generation launcher selections and worker preparation, owning only eligibility and
//! catalog correlation. No path, cached selection, constructor, or serialized fact authenticates a
//! caller; the service must retain its live broker owner watch.

use super::*;
use crate::dynamic_launcher::admission::{self, CurrentSource};
use seeddesk_core::{
    desktop_protocol::{ExecutableLeaseRef, ExecutableRequestId, PreparedExecutable},
    launch_image::{
        application_recipe_revision, AuthenticatedImage, ExpectedImage, LaunchImageDeclaration,
    },
    service_principal::DesktopServicePrincipal,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestFacts {
    pub source: DesktopServiceRequestSource,
    pub application: String,
    pub instance: DesktopApplicationInstance,
    pub origin: DesktopServiceOrigin,
    pub principal: Option<DesktopServicePrincipal>,
    pub relay: bool,
    pub image: Option<AuthenticatedImage>,
}

impl RequestFacts {
    pub(super) fn eligible(&self) -> bool {
        self.relay
            && self.application.len() <= 64
            && self
                .principal
                .as_ref()
                .is_none_or(|principal| principal.validate().is_ok())
            && self.source == DesktopServiceRequestSource::Application
            && self.origin.is_bounded()
            && self.origin.peer.start_ticks != 0
            && matches!(self.instance, DesktopApplicationInstance::Launch { serial } if serial != 0)
            && !matches!(
                self.principal,
                Some(DesktopServicePrincipal::Flatpak { .. })
            )
            && self.image.as_ref().is_some_and(|image| {
                image.validate().is_ok()
                    && image.launch_recipe.is_some()
                    && self.origin.delegated.as_ref().is_some_and(|subject| {
                        subject.pid == image.subject.pid
                            && subject.start_ticks == image.subject.start_ticks
                    })
            })
    }

    pub(super) fn admit(
        &self,
        prepared: &PreparedSource,
        request: u64,
        epoch: &str,
        sender: &str,
    ) -> Option<admission::Admitted> {
        prepared
            .current
            .admit(admission::Admission {
                request,
                source: self.source,
                application_id: &self.application,
                instance: self.instance,
                origin: &self.origin,
                principal: self.principal.as_ref(),
                authenticated_relay: self.relay,
                authenticated_image: self.image.as_ref(),
                has_descriptor: false,
                bus_epoch: epoch,
                sender,
            })
            .ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SourceSnapshot {
    Registered {
        spec: Box<ApplicationSpec>,
        repository: Option<String>,
        label: String,
    },
    Installed {
        selected: Box<program::installed_source::SelectedApplication>,
        launcher: Box<ApplicationSpec>,
    },
}

fn installed_launcher() -> Option<ApplicationSpec> {
    // Pass empty controller string to avoid IO; DESKTOP_ENTRY_APPLICATION_ID ignores it.
    super::manifest::generation_manifest_with_controller(desktop_policy(), String::new())
        .applications
        .into_iter()
        .find(|spec| spec.id == DESKTOP_ENTRY_APPLICATION_ID)
}

impl SourceSnapshot {
    /// Addressing metadata selects a current catalog candidate only. The
    /// caller still prepares its native image and compares the full resulting
    /// OwnerKey/SourceBinding with committed metadata before an ordinary launch.
    pub(super) fn for_owner(owner: &crate::dynamic_launcher::authority::OwnerKey) -> Option<Self> {
        use crate::dynamic_launcher::authority::OwnerKey;
        OwnerKey::new(owner.principal_key.clone(), owner.namespace.clone()).ok()?;
        if owner.principal_key.starts_with("registered.") {
            let applications = catalog_applications();
            let app = applications.iter().find(|app| app.id == owner.namespace)?;
            let spec = repository_program_spec(app);
            let slot =
                admission::registered_installation_key(&spec, app.repository.as_deref()).ok()?;
            if owner.principal_key != format!("registered.{slot}") {
                return None;
            }
            Some(Self::Registered {
                spec: Box::new(spec),
                repository: app.repository.clone(),
                label: app.title.clone(),
            })
        } else if owner.principal_key.starts_with("installed.") {
            let selected = program::cached_entry_source(&owner.namespace)?;
            if selected.source().desktop_id() != owner.namespace
                || owner.principal_key
                    != format!("installed.{}", selected.source().installation_key())
                || !admission::direct_native_recipe_supported(selected.application())
                || selected.declaration_for_launch().is_none()
            {
                return None;
            }
            Some(Self::Installed {
                selected: Box::new(selected),
                launcher: Box::new(installed_launcher()?),
            })
        } else {
            None
        }
    }

    pub(super) fn current_owner(
        &self,
        owner: &crate::dynamic_launcher::authority::OwnerKey,
    ) -> bool {
        Self::for_owner(owner).as_ref() == Some(self)
    }

    /// Fail before opening images for unrelated, stale or unbound requests.
    /// Image facts here come exclusively from the admitting broker event.
    pub(super) fn select(facts: &RequestFacts) -> Option<Self> {
        if !facts.eligible() {
            return None;
        }
        let image = facts.image.as_ref()?;
        let selected = if facts.application == DESKTOP_ENTRY_APPLICATION_ID {
            let id = facts.origin.service_context.get("desktop_application")?;
            let selected = program::cached_entry_source(id)?;
            if selected.source().desktop_id() != id
                || !admission::direct_native_recipe_supported(selected.application())
            {
                return None;
            }
            let declaration = selected.declaration_for_launch()?;
            if declaration.source_key != image.source_key {
                return None;
            }
            Self::Installed {
                selected: Box::new(selected),
                launcher: Box::new(installed_launcher()?),
            }
        } else {
            if !matches!(&facts.principal, Some(DesktopServicePrincipal::Registered { application_id }) if application_id == &facts.application)
            {
                return None;
            }
            let applications = catalog_applications();
            let app = applications
                .iter()
                .find(|app| app.id == facts.application)?;
            let spec = repository_program_spec(app);
            let slot =
                admission::registered_installation_key(&spec, app.repository.as_deref()).ok()?;
            if facts.origin.service_context.get(admission::SOURCE_CONTEXT) != Some(&slot)
                || image.source_key != format!("catalog:{}", spec.id)
            {
                return None;
            }
            Self::Registered {
                spec: Box::new(spec),
                repository: app.repository.clone(),
                label: app.title.clone(),
            }
        };
        let spec = selected.spec();
        if image.launch_recipe.as_ref() != Some(&application_recipe_revision(spec).ok()?) {
            return None;
        }
        Some(selected)
    }

    pub(super) fn current(&self, facts: &RequestFacts) -> bool {
        Self::select(facts).as_ref() == Some(self)
    }
    pub(super) fn spec(&self) -> &ApplicationSpec {
        match self {
            Self::Registered { spec, .. } => spec,
            Self::Installed { launcher, .. } => launcher,
        }
    }
    pub(super) fn label(&self) -> &str {
        match self {
            Self::Registered { label, .. } => label,
            Self::Installed { selected, .. } => &selected.application().name,
        }
    }
    pub(super) fn registered(&self) -> bool {
        matches!(self, Self::Registered { .. })
    }

    /// Existing IO worker only. Expected identities are the parent's original
    /// allocation and authoritative receipt association, not a receipt's claims.
    pub(super) fn prepare(
        self,
        receipt: Option<ExpectedReceipt>,
        now_micros: u64,
    ) -> Result<PreparedSource> {
        let (current, held) = match &self {
            Self::Registered {
                spec, repository, ..
            } => {
                let expected = receipt.context("missing registered launcher image receipt")?;
                let native = super::native_source::prepare_registered_image(
                    spec,
                    &expected.receipt,
                    expected.request,
                    &expected.reference,
                    now_micros,
                )?;
                let current = CurrentSource::registered(
                    spec,
                    repository.as_deref(),
                    &native.image().revision,
                )?;
                (
                    current,
                    HeldSource::Registered {
                        native: Box::new(native),
                        receipt: Box::new(expected.receipt),
                    },
                )
            }
            Self::Installed { selected, launcher } => {
                anyhow::ensure!(
                    receipt.is_none(),
                    "installed launcher has no bundled receipt"
                );
                let native = selected.as_ref().clone().prepare_native()?;
                let current = CurrentSource::installed(&native, launcher)?;
                (current, HeldSource::Installed(Box::new(native)))
            }
        };
        Ok(PreparedSource {
            snapshot: self,
            current,
            held,
        })
    }
}

pub(super) struct ExpectedReceipt {
    pub receipt: PreparedExecutable,
    pub request: ExecutableRequestId,
    pub reference: ExecutableLeaseRef,
}

enum HeldSource {
    Registered {
        native: Box<super::native_source::PreparedRegisteredImage>,
        receipt: Box<PreparedExecutable>,
    },
    Installed(Box<program::installed_source::PreparedNativeApplication>),
}

pub(super) struct PreparedSource {
    snapshot: SourceSnapshot,
    current: CurrentSource,
    held: HeldSource,
}
impl PreparedSource {
    /// Matcher metadata for the ordinary broker launch, never an exported
    /// executable path or a replacement for required_executable custody.
    pub(super) fn declaration(&self) -> LaunchImageDeclaration {
        match &self.held {
            HeldSource::Registered { native, .. } => LaunchImageDeclaration {
                source_key: format!("catalog:{}", self.snapshot.spec().id),
                expected: ExpectedImage::Registered {
                    application_id: self.snapshot.spec().id.clone(),
                    revision: Some(native.image().revision.clone()),
                },
            },
            HeldSource::Installed(native) => native.declaration().clone(),
        }
    }
    pub(super) fn snapshot(&self) -> &SourceSnapshot {
        &self.snapshot
    }
    pub(super) fn current_source(&self) -> &CurrentSource {
        &self.current
    }
    pub(super) fn receipt(&self) -> Option<&PreparedExecutable> {
        match &self.held {
            HeldSource::Registered { receipt, .. } => Some(receipt),
            HeldSource::Installed(_) => None,
        }
    }
    pub(super) fn native(&self) -> Option<&program::installed_source::PreparedNativeApplication> {
        match &self.held {
            HeldSource::Installed(native) => Some(native),
            _ => None,
        }
    }
    /// Parent calls before adoption and every use, alongside original live
    /// watch/incarnation checks. No receipt is retained as durable authority.
    pub(super) fn usable(
        &self,
        facts: &RequestFacts,
        receipts: &[PreparedExecutable],
        expected: Option<ExecutableRequestId>,
        now_micros: u64,
    ) -> bool {
        if !self.snapshot.current(facts) {
            return false;
        }
        self.receipt_current(receipts, expected, now_micros)
    }
    pub(super) fn usable_for_owner(
        &self,
        owner: &crate::dynamic_launcher::authority::OwnerKey,
        receipts: &[PreparedExecutable],
        expected: Option<ExecutableRequestId>,
        now_micros: u64,
    ) -> bool {
        self.snapshot.current_owner(owner) && self.receipt_current(receipts, expected, now_micros)
    }
    fn receipt_current(
        &self,
        receipts: &[PreparedExecutable],
        expected: Option<ExecutableRequestId>,
        now_micros: u64,
    ) -> bool {
        match self.receipt() {
            Some(receipt) => {
                expected == Some(receipt.request)
                    && receipt.expires_monotonic_micros > now_micros
                    && receipts.iter().any(|current| current == receipt)
            }
            None => expected.is_none(),
        }
    }
}

#[cfg(test)]
#[path = "dynamic_launcher_source_tests.rs"]
mod tests;
