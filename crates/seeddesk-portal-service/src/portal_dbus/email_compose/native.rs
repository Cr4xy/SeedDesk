//! Native adapter. Policy and the launch remain in the generation. This worker
//! owns received descriptors, provisional copies and the one publication ticket.
use super::{
    custody::SessionTemporary,
    messages::{self, Notice},
    publication::{Fence, Result as Delivery},
    service::{Executor, Owner},
    source_access,
    wire::{self, Call, Id, Operation, Reply, Scope},
    Input,
};
use crate::{
    portal,
    portal_dbus::{open_uri, PolicyEndpoint},
    portal_documents::DocumentEndpoint,
};
use seeddesk_core::{
    desktop_service,
    resource_choice::{self, Handler, PortalCall, PortalReply},
    service_principal::DelegatedProcessIdentity,
};
use std::{sync::atomic::AtomicBool, time::Duration};

const POLICY_WAIT: Duration = Duration::from_secs(30);
const RECEIPT_WAIT: Duration = Duration::from_secs(20);
const RECOVERY_WAIT: Duration = Duration::from_secs(2);
const MAILTO: &str = "x-scheme-handler/mailto";

pub struct Native {
    policy: PolicyEndpoint,
    documents: Option<DocumentEndpoint>,
}
impl Native {
    pub fn new(policy: PolicyEndpoint, documents: Option<DocumentEndpoint>) -> Self {
        Self { policy, documents }
    }
}
impl Executor for Native {
    fn compose(&self, input: Input, owner: &Owner, handle: &str, fence: &Fence) -> Notice {
        let peer = NativePeer {
            policy: &self.policy,
            process: owner.process(),
            scope: Scope {
                bus: owner.bus_process(),
                sender: owner.sender().into(),
                handle: handle.into(),
            },
        };
        run(&peer, self.documents.as_ref(), input, owner, fence)
    }
}

trait Peer {
    fn registered(&self) -> bool;
    fn request(
        &self,
        operation: Operation,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        delegated: bool,
    ) -> Result<Vec<u8>, Notice>;
    fn association(&self) -> Option<String>;
    fn temporary(&self) -> Result<SessionTemporary, Notice>;
    fn save(&self, handler: &Handler) -> bool;
    /// Open one link for this caller exactly as OpenURI would.
    fn open_link(
        &self,
        uri: Vec<u8>,
        activation_token: Option<String>,
        cancel: &AtomicBool,
    ) -> Result<open_uri::Outcome, String>;
}
struct NativePeer<'a> {
    policy: &'a PolicyEndpoint,
    process: DelegatedProcessIdentity,
    scope: Scope,
}
impl Peer for NativePeer<'_> {
    fn registered(&self) -> bool {
        desktop_service::register_principal_relay(self.policy.path(), RECOVERY_WAIT)
            .unwrap_or(false)
    }
    fn request(
        &self,
        operation: Operation,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
        delegated: bool,
    ) -> Result<Vec<u8>, Notice> {
        let bytes = wire::encode(&Call::new(self.scope.clone(), operation))
            .map_err(|_| Notice::TransportLimit)?;
        let process = delegated.then_some(self.process);
        let reply = if let Some(cancel) = cancel {
            desktop_service::call_cancellable_as_process(
                self.policy.path(),
                &bytes,
                None,
                process,
                timeout,
                cancel,
            )
        } else {
            desktop_service::call_as_process(self.policy.path(), &bytes, None, process, timeout)
        };
        reply.map_err(|_| Notice::Unavailable)
    }
    fn association(&self) -> Option<String> {
        seeddesk_desktop_applications::resource_open::association_default(MAILTO)
            .ok()
            .flatten()
    }
    fn temporary(&self) -> Result<SessionTemporary, Notice> {
        SessionTemporary::open().map_err(messages::attachment_failure)
    }
    fn save(&self, handler: &Handler) -> bool {
        seeddesk_desktop_applications::resource_open::save_default(MAILTO, handler).is_ok()
    }
    fn open_link(
        &self,
        uri: Vec<u8>,
        activation_token: Option<String>,
        cancel: &AtomicBool,
    ) -> Result<open_uri::Outcome, String> {
        // The same pinned caller process as every composition call, never a
        // bare PID: the policy sees exactly the application that asked.
        let send = |call: &PortalCall, timeout: Duration, cancel: &AtomicBool| {
            let body = serde_json::to_vec(call).map_err(|error| error.to_string())?;
            let reply = desktop_service::call_cancellable_as_process(
                self.policy.path(),
                &body,
                None,
                Some(self.process),
                timeout,
                cancel,
            )
            .map_err(|error| error.to_string())?;
            serde_json::from_slice(&reply).map_err(|error| error.to_string())
        };
        open_uri::open_link(&send, &self.scope.handle, uri, activation_token, cancel)
    }
}
struct WorkGuard<'a, P: Peer> {
    peer: &'a P,
    id: Option<Id>,
}
impl<P: Peer> Drop for WorkGuard<'_, P> {
    fn drop(&mut self) {
        // Reduction-only original-helper control works even after the original
        // owner PID/name disappeared. Custody has already retired or retained
        // its files before this guard, independently of the public Response.
        let operation = self
            .id
            .map(|id| Operation::Finished { id })
            .unwrap_or(Operation::Abandon);
        let _ = self.peer.request(operation, RECOVERY_WAIT, None, false);
    }
}
fn decode(bytes: &[u8]) -> Result<Reply, Notice> {
    wire::decode(bytes, false).map_err(|_| Notice::HandoffFailed)
}
fn exchange(
    peer: &impl Peer,
    operation: Operation,
    timeout: Duration,
    fence: &Fence,
) -> Result<Reply, Notice> {
    decode(&peer.request(operation, timeout, Some(fence.cancellation()), true)?)
}
fn preparation(reply: Reply) -> Result<super::custody::Binding, Notice> {
    match reply {
        Reply::Prepared { binding } => Ok(binding),
        Reply::Unavailable { notice } => Err(notice),
        _ => Err(Notice::HandoffFailed),
    }
}
/// The one publication of an attachment-free draft. No file is at stake, so
/// only the caller's Response depends on how the handoff ended.
fn open_link(
    peer: &impl Peer,
    uri: String,
    activation_token: Option<String>,
    fence: &Fence,
) -> Notice {
    let Some(ticket) = fence.begin() else {
        return Notice::Cancelled;
    };
    match peer.open_link(uri.into_bytes(), activation_token, fence.cancellation()) {
        Ok(open_uri::Outcome::Opened) => {
            ticket.finish(Delivery::Acknowledged);
            Notice::HandoffRequested
        }
        Ok(open_uri::Outcome::Cancelled) => {
            ticket.cancel_before_delivery();
            Notice::Cancelled
        }
        Ok(open_uri::Outcome::Unconfirmed) => {
            ticket.finish(Delivery::Unconfirmed);
            Notice::HandoffUnconfirmed
        }
        // Every refusal precedes the handoff, apart from a failed final
        // bookkeeping call after a confirmed one, which OpenURI reports alike.
        Ok(open_uri::Outcome::Supported(_)) | Err(_) => {
            ticket.finish(Delivery::RefusedBeforeDelivery);
            Notice::HandoffFailed
        }
    }
}
fn run(
    peer: &impl Peer,
    documents: Option<&DocumentEndpoint>,
    input: Input,
    owner: &Owner,
    fence: &Fence,
) -> Notice {
    if fence.closed() {
        return Notice::Cancelled;
    }
    if owner.revalidate().is_err() || !peer.registered() {
        return Notice::Unavailable;
    }
    // A draft without attachments needs no declared composer: like any other
    // `mailto:` link it goes to the person's default email program, or to the
    // one they choose. Only a draft too long for a link takes the declared path.
    if input.attachments.is_empty() {
        if let Ok(uri) = input
            .fields
            .mailto_for_transport(&[], resource_choice::MAX_URI)
        {
            return open_link(peer, uri, input.activation_token, fence);
        }
    }
    if input
        .fields
        .mailto_for_transport(&[], crate::dbus_activation_payload::MAX_PAYLOAD_BYTES)
        .is_err()
    {
        return Notice::TransportLimit;
    }
    let mut guard = WorkGuard { peer, id: None };
    let begun = exchange(
        peer,
        Operation::Begin {
            fields: input.fields,
            attachments: input.attachments.len(),
            parent: input.parent,
            activation_token: input.activation_token,
            association_hint: peer.association(),
        },
        POLICY_WAIT,
        fence,
    );
    let (id, principal) = match begun {
        Ok(Reply::Begun { id, principal })
            if id != [0; 16]
                && principal
                    .as_ref()
                    .is_none_or(|principal| principal.validate().is_ok()) =>
        {
            (id, principal)
        }
        Ok(Reply::Unavailable { notice }) => return notice,
        _ => return Notice::Unavailable,
    };
    guard.id = Some(id);
    let selected = match peer.request(
        Operation::Choose { id },
        portal::FILE_CHOOSER_POLICY_TIMEOUT,
        Some(fence.cancellation()),
        true,
    ) {
        Ok(bytes) => bytes,
        Err(notice) => {
            return if fence.closed() {
                Notice::Cancelled
            } else {
                notice
            }
        }
    };
    let (handler, persist) = match wire::decode::<PortalReply>(&selected, false) {
        Ok(PortalReply::Selected { handler, persist }) => (handler, persist),
        Ok(PortalReply::Cancelled) => return Notice::Cancelled,
        _ => {
            return match decode(&selected) {
                Ok(Reply::Unavailable { notice }) => notice,
                _ => Notice::Unavailable,
            }
        }
    };
    if fence.closed() || owner.revalidate().is_err() {
        return Notice::Cancelled;
    }
    let (source, descriptors) = match source_access::Admission::new(
        owner,
        documents,
        principal.as_ref(),
        input.attachments,
    ) {
        Ok(value) => value,
        Err(error) => return messages::attachment_failure(error),
    };
    let temporary = if descriptors.is_empty() {
        None
    } else {
        match peer.temporary() {
            Ok(value) => Some(value),
            Err(notice) => return notice,
        }
    };
    let mut progress = 0usize;
    let batch = if let Some(temporary) = &temporary {
        match temporary.stage(descriptors, || {
            if fence.closed() {
                return true;
            }
            progress = progress.wrapping_add(1);
            // Every copy chunk checks Close locally. The same bounded worker
            // probes generation cancellation about every 16 MiB and at start;
            // no watcher thread or unbounded stream is created per request.
            if progress % 256 != 1 {
                return false;
            }
            if source.revalidate(owner).is_err() {
                return true;
            }
            !matches!(
                exchange(peer, Operation::Receipt { id }, RECOVERY_WAIT, fence),
                Ok(Reply::Status {
                    cancelled: false,
                    ..
                })
            )
        }) {
            Ok(batch) => Some(batch),
            Err(error) => return messages::attachment_failure(error),
        }
    } else {
        None
    };
    let staged = match batch.as_ref().map(|batch| batch.manifest()).transpose() {
        Ok(manifest) => manifest.flatten(),
        Err(error) => return messages::attachment_failure(error),
    };
    let binding = match exchange(peer, Operation::Prepare { id, staged }, POLICY_WAIT, fence)
        .and_then(preparation)
    {
        Ok(binding) if binding.operation == id && binding.context != [0; 32] => binding,
        Ok(_) => return Notice::HandoffFailed,
        Err(notice) => return notice,
    };
    let custody = match (temporary.as_ref(), batch) {
        (Some(temporary), Some(batch)) => match temporary.prepare(batch, binding, fence.clone()) {
            Ok(custody) => Some(custody),
            Err(error) => return messages::attachment_failure(error),
        },
        (None, None) => None,
        _ => return Notice::AttachmentsUnavailable,
    };
    if fence.closed() {
        return Notice::Cancelled;
    }
    if source.revalidate(owner).is_err()
        || custody
            .as_ref()
            .is_some_and(|custody| custody.revalidate().is_err())
        || temporary
            .as_ref()
            .zip(custody.as_ref())
            .is_some_and(|(temporary, custody)| temporary.verify(custody.receipt()).is_err())
    {
        return Notice::AttachmentChanged;
    }
    let Some(ticket) = fence.begin() else {
        return Notice::Cancelled;
    };
    // This is the only publication. A lost reply never retries this call.
    let publication = exchange(
        peer,
        Operation::Publish {
            id,
            custody: custody.as_ref().map(|custody| custody.receipt().clone()),
        },
        POLICY_WAIT,
        fence,
    );
    let publication_confirmed =
        matches!(&publication, Ok(Reply::Dispatched | Reply::Status { .. }));
    if let Ok(Reply::Unavailable { notice }) = publication {
        if notice == Notice::Cancelled {
            ticket.cancel_before_delivery();
        } else {
            ticket.finish(Delivery::RefusedBeforeDelivery);
        }
        return notice;
    }
    let receipt = match publication {
        Ok(Reply::Status {
            cancelled,
            outcome: Some(outcome),
        }) => Ok(Reply::Status {
            cancelled,
            outcome: Some(outcome),
        }),
        _ => exchange(peer, Operation::WaitReceipt { id }, RECEIPT_WAIT, fence)
            .or_else(|_| exchange(peer, Operation::Receipt { id }, RECOVERY_WAIT, fence)),
    };
    let (delivery, cancelled) = match receipt {
        Ok(Reply::Status {
            cancelled,
            outcome: Some(wire::Outcome::Acknowledged),
        }) => (Delivery::Acknowledged, cancelled),
        Ok(Reply::Status {
            cancelled,
            outcome: Some(wire::Outcome::RefusedBeforeDispatch),
        }) => (Delivery::RefusedBeforeDelivery, cancelled),
        _ => (Delivery::Unconfirmed, true),
    };
    ticket.finish(delivery);
    if delivery != Delivery::Acknowledged {
        let _ = exchange(
            peer,
            Operation::Complete {
                id,
                saved: false,
                warning: Some(Notice::HandoffUnconfirmed),
            },
            RECOVERY_WAIT,
            fence,
        );
        return Notice::HandoffUnconfirmed;
    }
    // The transport accepted the literal argv or method. It has not promised
    // composer readiness, attachment reads, delivery, or that anything was sent.
    let mut saved = false;
    let mut warning = None;
    if persist
        && publication_confirmed
        && !cancelled
        && !fence.closed()
        && owner.revalidate().is_ok()
        && matches!(
            exchange(peer, Operation::SaveDefault { id }, RECOVERY_WAIT, fence),
            Ok(Reply::SaveAllowed)
        )
        && fence.claim_preference()
    {
        saved = peer.save(&handler);
        if !saved {
            warning = Some(Notice::DefaultNotSaved);
        }
    }
    let _ = exchange(
        peer,
        Operation::Complete { id, saved, warning },
        RECOVERY_WAIT,
        fence,
    );
    Notice::HandoffRequested
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
