//! Generation-owned checkpoint commitment with no I/O or file ownership; rejected answers restore
//! authority.
//! Ingress must build Source from broker facts and recheck live source/parent/catalog/recipe
//! evidence before adopting a draft or launching.
use super::handler::{Envelope, Target};
use crate::{
    file_view::Manifest,
    portal_dbus::email_compose::{
        custody::{Binding, Receipt},
        Fields, MAX_ATTACHMENTS,
    },
};
use anyhow::{ensure, Result};
use seeddesk_core::{
    desktop_protocol::{DesktopApplicationInstance, DesktopServiceOrigin},
    digest,
    launch_image::{AuthenticatedImage, ExpectedImage},
    process_facts::ProcessReference,
    service_principal::DelegatedProcessIdentity,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt, io};

// Independent generation admission, including cancelled but unfinished helper
// work. Neither the public helper's 8/16 bounds nor broker call admission imply
// this value. Retained bytes are physical disk reservations, not this count.
const MAX_OPERATIONS: usize = 32;
const MAX_CONTEXT_BYTES: usize = 64 * 1024;
pub(super) type Id = [u8; 16];

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    pub(super) application: String,
    pub(super) principal: Option<seeddesk_core::service_principal::DesktopServicePrincipal>,
    pub(super) instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) bus: DelegatedProcessIdentity,
    pub(super) sender: String,
    pub(super) handle: String,
}
impl Source {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            valid_instance(self.instance)
                && self.origin.is_bounded()
                && self.origin.peer.start_ticks != 0
                && self
                    .origin
                    .delegated
                    .as_ref()
                    .is_some_and(|p| p.pid != 0 && p.start_ticks != 0)
                && seeddesk_core::resource_choice::valid_id(&self.application),
            "invalid composition source scope"
        );
        self.bus.validate()?;
        if let Some(principal) = &self.principal {
            principal.validate()?;
        }
        ensure!(
            self.sender.starts_with(':')
                && self.sender.len() <= 128
                && self.sender[1..].split('.').count() >= 2
                && self.sender[1..].split('.').all(|part| !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
                && super::super::valid_portal_handle(&self.handle, "request"),
            "invalid composition request scope"
        );
        let escaped = self.sender.trim_start_matches(':').replace(['.', '-'], "_");
        ensure!(
            self.handle.starts_with(&format!(
                "/org/freedesktop/portal/desktop/request/{escaped}/"
            )),
            "composition handle belongs to another sender"
        );
        Ok(())
    }

    pub(super) fn helper(&self) -> ProcessReference {
        ProcessReference {
            pid: self.origin.peer.pid,
            start_ticks: self.origin.peer.start_ticks,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub(super) fields: Fields,
    pub(super) attachments: usize,
    pub(super) parent_name: String,
    pub(super) parent_window: Option<u64>,
    pub(super) activation_token: Option<String>,
}
impl Request {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.attachments <= MAX_ATTACHMENTS
                && self.parent_name.len()
                    <= seeddesk_core::desktop_protocol::MAX_WINDOW_PARENT_HANDLE_BYTES
                && (self.parent_name.is_empty()
                    || (self.parent_name.starts_with("wayland:")
                        || self.parent_name.starts_with("x11:"))
                        && !self.parent_name.chars().any(char::is_control))
                && self
                    .parent_window
                    .is_none_or(|id| id != 0 && !self.parent_name.is_empty())
                && super::super::resource_open::valid_activation(self.activation_token.as_deref()),
            "invalid composition request metadata"
        );
        self.fields
            .mailto_for_transport(&[], crate::dbus_activation_payload::MAX_PAYLOAD_BYTES)
            .map_err(|_| anyhow::anyhow!("composition exceeds its transport"))?;
        Ok(())
    }
}

/// Hashed before writing the custody receipt to avoid a circular digest.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Draft {
    pub(super) target: Target,
    pub(super) staged: Option<Manifest>,
    /// Full literal transport envelope before adding its derived file-view
    /// reference. This binds fixed argv and service names as well as the URI.
    pub(super) envelope_digest: [u8; 32],
}
impl Draft {
    pub(super) fn from_envelope(envelope: &Envelope, staged: Option<Manifest>) -> Result<Self> {
        let mut semantic = envelope.clone();
        semantic
            .bind_view(None)
            .map_err(|_| anyhow::anyhow!("invalid composition transport"))?;
        Ok(Self {
            target: semantic.target.clone(),
            staged,
            envelope_digest: envelope_digest(&semantic)?,
        })
    }

    fn validate(&self, request: &Request) -> Result<()> {
        self.target.declaration.validate()?;
        ensure!(
            self.envelope_digest != [0; 32]
                && self.target.device != 0
                && self.target.inode != 0
                && seeddesk_core::resource_choice::valid_id(&self.target.desktop_id)
                && matches!(
                    self.target.declaration.expected,
                    ExpectedImage::System {
                        revision: Some(_),
                        ..
                    }
                )
                && matches!(
                    self.target.launcher_id.as_str(),
                    super::super::constants::DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID
                        | super::super::constants::DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID
                ),
            "invalid composition target"
        );
        match &self.staged {
            None => ensure!(request.attachments == 0, "composition lost its attachments"),
            Some(manifest) => {
                manifest.encode()?;
                manifest.bytes()?;
                ensure!(
                    request.attachments != 0 && manifest.paths().len() == request.attachments,
                    "composition attachment count changed"
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    Acknowledged,
    RefusedBeforeDispatch,
    Unconfirmed,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipient {
    instance: DesktopApplicationInstance,
    helper: ProcessReference,
    image: AuthenticatedImage,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Preparing,
    Prepared {
        draft: Draft,
        binding: Binding,
        envelope: Envelope,
    },
    Ready {
        draft: Draft,
        binding: Binding,
        envelope: Envelope,
        custody: Option<Receipt>,
    },
    Dispatched {
        draft: Draft,
        binding: Binding,
        envelope: Envelope,
        custody: Option<Receipt>,
        recipient: Option<Box<Recipient>>,
        outcome: Option<Outcome>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    id: Id,
    source: Source,
    request: Request,
    cancelled: bool,
    phase: Phase,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Authority {
    operations: Vec<Operation>,
    // Live operation source digests for Begin deduplication; portal helper admits each request
    // handle once per bus sender so finished requests never return.
    // Every path removing operations must call forget_ended so nothing is retained after
    // completion.
    issued: BTreeSet<[u8; 32]>,
}
impl fmt::Debug for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmailAuthority")
            .field("operations", &self.operations.len())
            .field("issued", &self.issued.len())
            .finish()
    }
}

pub(super) enum Dispatch {
    First(Box<Envelope>),
    Receipt(Option<Outcome>),
    Refused,
}

impl Authority {
    pub(super) fn begin(&mut self, source: Source, request: Request, id: Id) -> Result<Id> {
        source.validate()?;
        request.validate()?;
        if let Some(existing) = self.operations.iter().find(|op| op.source == source) {
            ensure!(existing.request == request, "composition request changed");
            return Ok(existing.id);
        }
        let source_key = digest_of(&source)?;
        ensure!(
            id != [0; 16]
                && !self.operations.iter().any(|op| op.id == id)
                && !self.issued.contains(&source_key)
                && self.operations.len() < MAX_OPERATIONS,
            "composition admission unavailable"
        );
        self.issued.insert(source_key);
        self.operations.push(Operation {
            id,
            source,
            request,
            cancelled: false,
            phase: Phase::Preparing,
        });
        Ok(id)
    }

    fn operation(&self, source: &Source, id: Id) -> Option<&Operation> {
        self.operations
            .iter()
            .find(|op| op.id == id && &op.source == source)
    }
    fn operation_mut(&mut self, source: &Source, id: Id) -> Option<&mut Operation> {
        self.operations
            .iter_mut()
            .find(|op| op.id == id && &op.source == source)
    }

    #[cfg(test)]
    pub(super) fn binding(&self, source: &Source, id: Id, draft: &Draft) -> Result<Binding> {
        let op = self
            .operation(source, id)
            .ok_or_else(|| anyhow::anyhow!("unknown composition"))?;
        ensure!(
            !op.cancelled && matches!(op.phase, Phase::Preparing),
            "composition preparation ended"
        );
        draft.validate(&op.request)?;
        binding(op, draft)
    }

    /// Freeze the independently prepared complete semantic transport before
    /// the helper seals its derived file-view reference. Duplicate recovery
    /// reads this exact binding; a changed draft cannot replace it.
    pub(super) fn prepared(
        &mut self,
        source: &Source,
        id: Id,
        draft: Draft,
        envelope: Envelope,
    ) -> Result<Binding> {
        let op = self
            .operation_mut(source, id)
            .ok_or_else(|| anyhow::anyhow!("unknown composition"))?;
        ensure!(!op.cancelled, "composition preparation ended");
        if let Phase::Prepared {
            draft: old,
            binding,
            envelope: old_envelope,
        } = &op.phase
        {
            ensure!(
                *old == draft && *old_envelope == envelope,
                "composition draft changed"
            );
            return Ok(*binding);
        }
        ensure!(
            matches!(op.phase, Phase::Preparing),
            "composition preparation ended"
        );
        draft.validate(&op.request)?;
        ensure!(
            envelope.target == draft.target && envelope_digest(&envelope)? == draft.envelope_digest,
            "composition target changed"
        );
        validate_envelope(&envelope, &op.request, &draft)?;
        let binding = binding(op, &draft)?;
        op.phase = Phase::Prepared {
            draft,
            binding,
            envelope,
        };
        Ok(binding)
    }

    pub(super) fn prepared_binding(&self, source: &Source, id: Id) -> Option<Binding> {
        match &self.operation(source, id)?.phase {
            Phase::Prepared { binding, .. } => Some(*binding),
            _ => None,
        }
    }

    pub(super) fn ready_envelope(&self, source: &Source, id: Id) -> Option<&Envelope> {
        match &self.operation(source, id)?.phase {
            Phase::Ready { envelope, .. } => Some(envelope),
            _ => None,
        }
    }

    pub(super) fn admit_recipient(
        &mut self,
        id: Id,
        instance: DesktopApplicationInstance,
        helper: ProcessReference,
        image: &AuthenticatedImage,
    ) -> bool {
        let Some(op) = self.operations.iter_mut().find(|op| op.id == id) else {
            return false;
        };
        let Phase::Dispatched {
            draft, recipient, ..
        } = &mut op.phase
        else {
            return false;
        };
        if !recipient_matches(&draft.target, instance, helper, image) {
            return false;
        }
        let incoming = Recipient {
            instance,
            helper,
            image: image.clone(),
        };
        if recipient.as_ref().is_some_and(|old| **old != incoming) {
            return false;
        }
        *recipient = Some(Box::new(incoming));
        true
    }

    pub(super) fn prepared_draft(&self, source: &Source, id: Id) -> Option<(&Draft, &Envelope)> {
        let op = self.operation(source, id)?;
        match &op.phase {
            Phase::Prepared {
                draft, envelope, ..
            } => Some((draft, envelope)),
            _ => None,
        }
    }

    pub(super) fn request(&self, source: &Source, id: Id) -> Option<&Request> {
        Some(&self.operation(source, id)?.request)
    }

    pub(super) fn source(&self, id: Id) -> Option<&Source> {
        self.operations
            .iter()
            .find(|op| op.id == id)
            .map(|op| &op.source)
    }

    pub(super) fn sources(&self) -> Vec<(Id, Source)> {
        self.operations
            .iter()
            .map(|op| (op.id, op.source.clone()))
            .collect()
    }

    pub(super) fn cancelled(&self, source: &Source, id: Id) -> bool {
        self.operation(source, id).is_none_or(|op| op.cancelled)
    }

    pub(super) fn publication_matches(
        &self,
        source: &Source,
        id: Id,
        supplied: Option<&Receipt>,
    ) -> bool {
        match self.operation(source, id).map(|op| &op.phase) {
            Some(Phase::Dispatched { custody, .. }) => custody.as_ref() == supplied,
            _ => false,
        }
    }

    pub(super) fn dispatched_target(&self, id: Id) -> Option<&Target> {
        match &self.operations.iter().find(|op| op.id == id)?.phase {
            Phase::Dispatched { draft, .. } => Some(&draft.target),
            _ => None,
        }
    }

    /// The ingress has independently checked the exact current selected source,
    /// launcher recipe and live parent. Its worker constructed this envelope.
    /// This verifies all retained relationships before the proposal adopts it.
    pub(super) fn ready(
        &mut self,
        source: &Source,
        id: Id,
        draft: Draft,
        mut envelope: Envelope,
        custody: Option<Receipt>,
    ) -> Result<()> {
        let op = self
            .operation_mut(source, id)
            .ok_or_else(|| anyhow::anyhow!("unknown composition"))?;
        ensure!(
            !op.cancelled && matches!(op.phase, Phase::Preparing | Phase::Prepared { .. }),
            "composition preparation ended"
        );
        if let Phase::Prepared {
            draft: old,
            envelope: old_envelope,
            ..
        } = &op.phase
        {
            ensure!(
                *old == draft && *old_envelope == envelope,
                "composition draft changed"
            );
        }
        draft.validate(&op.request)?;
        let binding = binding(op, &draft)?;
        validate_custody(&draft, binding, custody.as_ref())?;
        ensure!(
            envelope.target == draft.target && envelope_digest(&envelope)? == draft.envelope_digest,
            "composition target changed"
        );
        envelope
            .bind_view(custody.as_ref().and_then(Receipt::file_view))
            .map_err(|_| anyhow::anyhow!("composition file view unsupported"))?;
        validate_envelope(&envelope, &op.request, &draft)?;
        op.phase = Phase::Ready {
            draft,
            binding,
            envelope,
            custody,
        };
        Ok(())
    }

    /// Exactly one proposal can return First. A DiscardAnswer restores the
    /// previous checkpoint before the broker has launched anything. Once that
    /// proposal is adopted, a retry only reads the existing receipt.
    pub(super) fn dispatch(&mut self, source: &Source, id: Id) -> Dispatch {
        let Some(op) = self.operation_mut(source, id) else {
            return Dispatch::Refused;
        };
        if let Phase::Dispatched { outcome, .. } = &op.phase {
            return Dispatch::Receipt(*outcome);
        }
        if op.cancelled {
            return Dispatch::Refused;
        }
        let Phase::Ready {
            draft,
            binding,
            envelope,
            custody,
        } = &op.phase
        else {
            return Dispatch::Refused;
        };
        let (draft, binding, envelope, custody) =
            (draft.clone(), *binding, envelope.clone(), custody.clone());
        op.phase = Phase::Dispatched {
            draft,
            binding,
            envelope: envelope.clone(),
            custody,
            recipient: None,
            outcome: None,
        };
        Dispatch::First(Box::new(envelope))
    }

    /// A strict observation is accepted only with independently broker-derived
    /// launch/helper/recipient/image facts and the operation nonce in immutable
    /// launch service_context. The caller verifies that context before here.
    pub(super) fn observe(
        &mut self,
        source: &Source,
        id: Id,
        instance: DesktopApplicationInstance,
        helper: ProcessReference,
        image: &AuthenticatedImage,
        outcome: crate::application_handoff::Outcome,
    ) -> bool {
        let Some(op) = self.operation_mut(source, id) else {
            return false;
        };
        let Phase::Dispatched {
            draft,
            recipient,
            outcome: recorded,
            ..
        } = &mut op.phase
        else {
            return false;
        };
        if !recipient_matches(&draft.target, instance, helper, image)
            || matches!(outcome, crate::application_handoff::Outcome::ExecAccepted)
                && draft.target.launcher_id
                    != super::super::constants::DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID
            || matches!(outcome, crate::application_handoff::Outcome::Acknowledged)
                && draft.target.launcher_id
                    != super::super::constants::DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID
        {
            return false;
        }
        let observed = Recipient {
            instance,
            helper,
            image: image.clone(),
        };
        if recipient
            .as_ref()
            .is_some_and(|expected| expected.as_ref() != &observed)
        {
            return false;
        }
        let incoming = match outcome {
            crate::application_handoff::Outcome::Acknowledged
            | crate::application_handoff::Outcome::ExecAccepted => Outcome::Acknowledged,
            crate::application_handoff::Outcome::Unconfirmed => Outcome::Unconfirmed,
        };
        // Conflicting late observations never replace a terminal result.
        if recorded.is_some_and(|value| value != incoming) {
            return false;
        }
        *recipient = Some(Box::new(observed));
        *recorded = Some(incoming);
        true
    }

    pub(super) fn cancel(&mut self, source: &Source, id: Id) -> bool {
        let Some(op) = self.operation_mut(source, id) else {
            return false;
        };
        op.cancelled = true;
        true
    }

    /// A read-only exact-owner probe cannot consume or renew anything. No
    /// receipt (including unknown) is an instruction to dispatch again.
    pub(super) fn receipt(&self, source: &Source, id: Id) -> Option<Option<Outcome>> {
        let op = self.operation(source, id)?;
        Some(match &op.phase {
            Phase::Dispatched { outcome, .. } => *outcome,
            _ if op.cancelled => Some(Outcome::RefusedBeforeDispatch),
            _ => None,
        })
    }

    /// Only the authenticated exact worker's completion retires its admission.
    /// Public Close, its response socket and a timeout cannot prove this.
    /// Session custody owns all published/uncertain files after this removal.
    pub(super) fn worker_finished(&mut self, source: &Source, id: Id) -> bool {
        let Some(index) = self
            .operations
            .iter()
            .position(|op| op.id == id && &op.source == source)
        else {
            return false;
        };
        self.operations.remove(index);
        self.forget_ended();
        true
    }

    /// The integration calls this only with kernel-proven exact helper death.
    /// There is no elapsed-time inference and a reused PID has another birth.
    pub(super) fn helper_ended(&mut self, helper: ProcessReference) {
        self.operations.retain(|op| op.source.helper() != helper);
        self.forget_ended();
    }

    /// Recompute live source digests instead of removing one to also drop stale digests from older
    /// generations.
    fn forget_ended(&mut self) {
        if let Ok(live) = self
            .operations
            .iter()
            .map(|op| digest_of(&op.source))
            .collect::<Result<BTreeSet<_>>>()
        {
            self.issued = live;
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.operations.len() <= MAX_OPERATIONS,
            "too many composition operations"
        );
        let mut ids = BTreeSet::new();
        let mut sources = BTreeSet::new();
        for op in &self.operations {
            op.source.validate()?;
            op.request.validate()?;
            let key = digest_of(&op.source)?;
            ensure!(
                op.id != [0; 16]
                    && ids.insert(op.id)
                    && sources.insert(key)
                    && self.issued.contains(&key),
                "duplicate composition scope"
            );
            match &op.phase {
                Phase::Preparing => (),
                Phase::Prepared {
                    draft,
                    binding: retained,
                    envelope,
                } => {
                    draft.validate(&op.request)?;
                    ensure!(
                        *retained == binding(op, draft)?
                            && draft.target == envelope.target
                            && envelope_digest(envelope)? == draft.envelope_digest,
                        "composition draft changed"
                    );
                    validate_envelope(envelope, &op.request, draft)?;
                }
                Phase::Ready {
                    draft,
                    binding: retained,
                    envelope,
                    custody,
                }
                | Phase::Dispatched {
                    draft,
                    binding: retained,
                    envelope,
                    custody,
                    ..
                } => {
                    draft.validate(&op.request)?;
                    ensure!(
                        *retained == binding(op, draft)? && envelope.target == draft.target,
                        "composition binding changed"
                    );
                    validate_custody(draft, *retained, custody.as_ref())?;
                    let mut expected = envelope.clone();
                    expected
                        .bind_view(custody.as_ref().and_then(Receipt::file_view))
                        .map_err(|_| anyhow::anyhow!("invalid composition file view"))?;
                    ensure!(expected == *envelope, "composition file view changed");
                    expected
                        .bind_view(None)
                        .map_err(|_| anyhow::anyhow!("invalid composition transport"))?;
                    ensure!(
                        envelope_digest(&expected)? == draft.envelope_digest,
                        "composition envelope changed"
                    );
                    validate_envelope(envelope, &op.request, draft)?;
                }
            }
            if let Phase::Dispatched {
                recipient, outcome, ..
            } = &op.phase
            {
                ensure!(
                    outcome.is_none() || recipient.is_some(),
                    "composition receipt has no recipient"
                );
                if let Some(recipient) = recipient {
                    let Phase::Dispatched { draft, .. } = &op.phase else {
                        unreachable!()
                    };
                    ensure!(
                        *outcome != Some(Outcome::RefusedBeforeDispatch)
                            && recipient_matches(
                                &draft.target,
                                recipient.instance,
                                recipient.helper,
                                &recipient.image
                            ),
                        "invalid composition recipient"
                    );
                }
            }
        }
        Ok(())
    }
}

fn binding(op: &Operation, draft: &Draft) -> Result<Binding> {
    // Hash the manifest once to avoid JSON integer-array byte expansion exhausting the 32 KiB
    // transport.
    let staged = draft
        .staged
        .as_ref()
        .map(|manifest| manifest.encode().map(|bytes| digest::sha256(&bytes)))
        .transpose()?;
    Ok(Binding {
        operation: op.id,
        context: digest_of(&(
            "SeedDesk Email semantic draft v2",
            &op.source,
            &op.request,
            &draft.target,
            staged,
            draft.envelope_digest,
        ))?,
    })
}

fn envelope_digest(envelope: &Envelope) -> Result<[u8; 32]> {
    // The ordered keys and the digest of every exact byte value commit all
    // fixed argv, URI text and separate transport identity. No payload is
    // normalized, omitted or copied into an expanded JSON byte array here.
    let parameters = envelope
        .parameters
        .iter()
        .map(|(key, bytes)| (key, digest::sha256(bytes)))
        .collect::<Vec<_>>();
    digest_of(&(
        "SeedDesk Email transport envelope v2",
        &envelope.target,
        parameters,
    ))
}

fn validate_custody(draft: &Draft, binding: Binding, receipt: Option<&Receipt>) -> Result<()> {
    match (&draft.staged, receipt) {
        (None, None) => Ok(()),
        (Some(manifest), Some(receipt)) => {
            ensure!(
                receipt.binding() == binding
                    && receipt.bytes() == manifest.bytes()?
                    && receipt
                        .file_view()
                        .is_some_and(|view| view.validate().is_ok()
                            && manifest.encode().is_ok_and(
                                |bytes| view.manifest_digest() == digest::sha256(&bytes)
                            )),
                "composition custody changed"
            );
            Ok(())
        }
        _ => anyhow::bail!("composition custody missing or unexpected"),
    }
}

fn validate_envelope(envelope: &Envelope, request: &Request, draft: &Draft) -> Result<()> {
    use super::super::constants::{
        DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID, NATIVE_IDENTITY_PARAMETER,
    };
    use crate::dbus_activation_payload as transport;
    ensure!(
        !envelope.parameters.is_empty()
            && envelope.parameters.len() <= 9
            && envelope
                .parameters
                .iter()
                .all(|(key, value)| !key.is_empty()
                    && key.len() <= 128
                    && value.len() <= seeddesk_core::desktop_protocol::MAX_LAUNCH_PARAMETER_BYTES
                    && !value.contains(&0)),
        "invalid composition launch envelope"
    );
    let native = envelope.target.launcher_id == DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID;
    let identity = if native {
        NATIVE_IDENTITY_PARAMETER
    } else {
        crate::application_open::PARAMETER
    };
    ensure!(
        envelope.parameters.contains_key(identity),
        "composition transport identity missing"
    );
    let mut allowed = BTreeSet::from([identity.to_owned()]);
    let mut chunks = Vec::new();
    for index in 0..transport::MAX_PAYLOAD_ARGUMENTS {
        let key = transport::parameter_name(index);
        allowed.insert(key.clone());
        if let Some(value) = envelope.parameters.get(&key) {
            let mut argument = format!("--activation-payload-{index}=").into_bytes();
            argument.extend_from_slice(value);
            chunks.push(argument);
        }
    }
    ensure!(
        envelope.parameters.keys().all(|key| allowed.contains(key)),
        "unexpected composition launch parameter"
    );
    let bytes = transport::decode_argument_bytes(&chunks)?;
    let attachments = draft
        .staged
        .as_ref()
        .map(|manifest| {
            manifest
                .paths()
                .iter()
                .map(|path| crate::program::file_uri(path.as_os_str().as_encoded_bytes()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let uri = request
        .fields
        .mailto_for_transport(&attachments, transport::MAX_PAYLOAD_BYTES)
        .map_err(|_| anyhow::anyhow!("composition exceeds its transport"))?;
    if native {
        let payload = crate::native_application_payload::Payload::decode(&bytes)?;
        ensure!(
            payload
                .arguments()
                .iter()
                .filter(|argument| argument.as_encoded_bytes() == uri.as_bytes())
                .count()
                == 1,
            "composition URI missing or duplicated"
        );
    } else {
        crate::application_open::Identity::decode(&envelope.parameters[identity])?;
        ensure!(
            transport::decode(&bytes)?.call == transport::ActivationCall::Open { uris: vec![uri] },
            "composition Open changed"
        );
    }
    envelope_digest(envelope)?;
    Ok(())
}

fn recipient_matches(
    target: &Target,
    instance: DesktopApplicationInstance,
    helper: ProcessReference,
    image: &AuthenticatedImage,
) -> bool {
    let ExpectedImage::System {
        revision: Some(revision),
        ..
    } = &target.declaration.expected
    else {
        return false;
    };
    matches!(instance, DesktopApplicationInstance::Launch { serial } if serial != 0)
        && helper.pid != 0
        && helper.start_ticks != 0
        && image.validate().is_ok()
        && image.source_key == target.declaration.source_key
        && &image.revision == revision
        && image.launch_recipe.as_ref() == Some(&target.recipe)
        && image.device == target.device
        && image.inode == target.inode
}

fn valid_instance(instance: DesktopApplicationInstance) -> bool {
    match instance {
        DesktopApplicationInstance::Launch { serial } => serial != 0,
        DesktopApplicationInstance::Process { pid, start_ticks } => pid != 0 && start_ticks != 0,
    }
}

/// Bound hashing during serialization, not after allocating an unbounded JSON
/// string. Errors never format opaque addresses, text, paths or activation data.
fn digest_of(value: &impl Serialize) -> Result<[u8; 32]> {
    struct Bounded(Vec<u8>);
    impl io::Write for Bounded {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            if input.len() > MAX_CONTEXT_BYTES - self.0.len() {
                return Err(io::Error::other(
                    "composition context exceeds its transport",
                ));
            }
            self.0.extend_from_slice(input);
            Ok(input.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut bytes = Bounded(Vec::new());
    serde_json::to_writer(&mut bytes, value)
        .map_err(|_| anyhow::anyhow!("invalid composition context"))?;
    Ok(digest::sha256(&bytes.0))
}

#[cfg(test)]
#[path = "operation_tests.rs"]
mod tests;
