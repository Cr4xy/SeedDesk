//! Strict native admission and the shared checked storage transaction.
use std::{
    os::fd::OwnedFd,
    os::unix::ffi::OsStrExt,
    sync::{atomic::AtomicBool, Arc},
};

use seeddesk_filesystem::{entry::EntryError, trash};

use super::worker::{self, Outcome};
use crate::{
    portal_documents::trash_resource::{self, TrashResource, TrashResourceError},
    portal_trash::{self, Call, Completion, FailureReason, Notice, NoticeKind, Operation, Reply},
};

pub struct Backend {
    policy: super::super::PolicyEndpoint,
}

impl Backend {
    pub fn new(policy: super::super::PolicyEndpoint) -> Self {
        Self { policy }
    }

    pub fn context(&self, pid: u32) -> Result<trash::Context, FailureReason> {
        let body = portal_trash::encode_call(&Call::new(Operation::Configuration))
            .map_err(|_| FailureReason::UnsafeStorage)?;
        let answer = seeddesk_core::desktop_service::call(
            self.policy.path(),
            &body,
            None,
            Some(pid),
            crate::portal::PORTAL_TRANSPORT_TIMEOUT,
        )
        .map_err(|_| FailureReason::UnsafeStorage)?;
        match portal_trash::decode_reply(&answer) {
            Ok(Reply::Configuration { context }) => {
                context.context().map_err(|_| FailureReason::UnsafeStorage)
            }
            _ => Err(FailureReason::UnsafeStorage),
        }
    }
}

impl worker::Backend for Backend {
    fn prepare(
        &self,
        pid: u32,
        descriptor: OwnedFd,
    ) -> Result<Box<dyn worker::Prepared>, FailureReason> {
        // No environment or local-clock fallback: the generation owns storage
        // configuration and receives the same authenticated delegated caller.
        let context = self.context(pid)?;
        let resource = trash_resource::resolve(pid, descriptor).map_err(resource_failure)?;
        resource.revalidate().map_err(resource_failure)?;
        Ok(Box::new(Prepared { resource, context }))
    }
}

struct Prepared {
    resource: TrashResource,
    context: trash::Context,
}

impl worker::Prepared for Prepared {
    fn revalidate(&self) -> Result<(), FailureReason> {
        self.resource.revalidate().map_err(resource_failure)
    }
    fn put(self: Box<Self>) -> Outcome {
        // Control's committing CAS already won. Caller loss cannot interrupt
        // storage settlement or authorize another attempt at the source.
        recorded(trash::put_checked(
            self.resource.entry(),
            &self.context,
            &AtomicBool::new(false),
        ))
    }
}

fn resource_failure(error: TrashResourceError) -> FailureReason {
    match error {
        TrashResourceError::CallerIdentity | TrashResourceError::CallerGone => {
            FailureReason::Caller
        }
        TrashResourceError::UnsupportedMapping => FailureReason::Unsupported,
        TrashResourceError::Entry(EntryError::Io(_)) | TrashResourceError::Io(_) => {
            FailureReason::Io
        }
        TrashResourceError::Entry(_) => FailureReason::Unsupported,
    }
}

fn storage_failure(error: &trash::Error) -> FailureReason {
    match error {
        trash::Error::Io { .. } | trash::Error::Entry(EntryError::Io(_)) => FailureReason::Io,
        trash::Error::Entry(_) | trash::Error::CrossMount | trash::Error::Mount(_) => {
            FailureReason::Unsupported
        }
        _ => FailureReason::UnsafeStorage,
    }
}

/// Keep raw observations, including detached names and actual observation
/// errors, beside the held source/payload/metadata and requested/observed inode
/// evidence. Logical labels are never substituted for failed observations.
#[derive(Debug)]
pub struct Observations {
    pub source: Result<trash::LocationObservation, trash::Error>,
    pub payload: Result<trash::LocationObservation, trash::Error>,
    pub metadata: Result<trash::LocationObservation, trash::Error>,
}

impl Observations {
    pub fn has_unknown_location(&self) -> bool {
        [&self.source, &self.payload, &self.metadata]
            .into_iter()
            .any(|observation| named(observation).is_none())
    }
}

fn named(observation: &Result<trash::LocationObservation, trash::Error>) -> Option<Vec<u8>> {
    match observation {
        Ok(trash::LocationObservation::Named(path)) => {
            let bytes = path.as_os_str().as_bytes();
            (bytes.len() <= 4096).then(|| bytes.to_vec())
        }
        _ => None,
    }
}

pub fn recorded(outcome: trash::Outcome) -> Outcome {
    let (completion, receipt, kind) = match outcome {
        trash::Outcome::NotMoved { error } => {
            return Outcome::NotMoved(Some(Notice {
                original: Vec::new(),
                trash: None,
                kind: NoticeKind::Failure(storage_failure(&error)),
            }))
        }
        trash::Outcome::Moved { receipt, warnings } => (
            Completion::Moved,
            receipt,
            (!warnings.is_empty()).then_some(NoticeKind::Durability),
        ),
        trash::Outcome::Restored { receipt, .. } => {
            (Completion::Restored, receipt, Some(NoticeKind::Recovery))
        }
        trash::Outcome::RecoveryRequired { receipt, .. } => (
            Completion::RecoveryRequired,
            receipt,
            Some(NoticeKind::Recovery),
        ),
    };
    let observations = Observations {
        source: receipt.source.observe(),
        payload: receipt.payload.observe(),
        metadata: receipt.metadata.observe(),
    };
    let kind = kind.or_else(|| {
        (completion == Completion::Moved && observations.has_unknown_location())
            .then_some(NoticeKind::Durability)
    });
    let notice = kind.map(|kind| Notice {
        original: named(&observations.source).unwrap_or_default(),
        trash: named(&observations.payload),
        kind,
    });
    Outcome::Recorded {
        completion,
        notice,
        receipt: Arc::new(receipt),
        observations: Arc::new(observations),
    }
}
