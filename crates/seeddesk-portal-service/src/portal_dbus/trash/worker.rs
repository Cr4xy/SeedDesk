//! One admitted operation: prepare, ask to commit, settle once, report Finish.
use std::{
    os::fd::OwnedFd,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc,
    },
};

use crate::portal_trash::{Completion, FailureReason, Notice, NoticeKind};

const PREPARING: u8 = 0;
const CANCELLED: u8 = 1;
const COMMITTING: u8 = 2;
const SETTLED: u8 = 3;

pub struct Control {
    phase: AtomicU8,
}

impl Control {
    pub fn new() -> Self {
        Self {
            phase: AtomicU8::new(PREPARING),
        }
    }
    pub fn cancel(&self) {
        let _ =
            self.phase
                .compare_exchange(PREPARING, CANCELLED, Ordering::AcqRel, Ordering::Acquire);
    }
    pub fn cancelled(&self) -> bool {
        self.phase.load(Ordering::Acquire) == CANCELLED
    }
    pub fn commit(&self) -> bool {
        self.phase
            .compare_exchange(PREPARING, COMMITTING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
    pub fn committing(&self) -> bool {
        self.phase.load(Ordering::Acquire) == COMMITTING
    }
    pub fn settled(&self) {
        self.phase.store(SETTLED, Ordering::Release);
    }
}

pub struct Input {
    pub operation: u64,
    pub caller_pid: u32,
    pub descriptor: OwnedFd,
}

/// Only Moved means the backend verified that the requested inode reached
/// Trash. Notices preserve durability/recovery facts independently of `u`.
#[derive(Clone, Debug)]
pub enum Outcome {
    NotMoved(Option<Notice>),
    #[cfg(test)]
    Moved(Option<Notice>),
    #[cfg(test)]
    Restored(Option<Notice>),
    RecoveryRequired(Option<Notice>),
    Recorded {
        completion: Completion,
        notice: Option<Notice>,
        receipt: Arc<seeddesk_filesystem::trash::Receipt>,
        observations: Arc<super::native::Observations>,
    },
}

impl Outcome {
    pub fn result(&self) -> u32 {
        u32::from(self.completion() == Completion::Moved)
    }
    pub fn completion(&self) -> Completion {
        match self {
            Self::NotMoved(_) => Completion::NotMoved,
            #[cfg(test)]
            Self::Moved(_) => Completion::Moved,
            #[cfg(test)]
            Self::Restored(_) => Completion::Restored,
            Self::RecoveryRequired(_) => Completion::RecoveryRequired,
            Self::Recorded { completion, .. } => *completion,
        }
    }
    pub fn notice(&self) -> Option<Notice> {
        match self {
            Self::NotMoved(notice)
            | Self::RecoveryRequired(notice)
            | Self::Recorded { notice, .. } => notice.clone(),
            #[cfg(test)]
            Self::Moved(notice) | Self::Restored(notice) => notice.clone(),
        }
    }
    pub fn needs_retention(&self) -> bool {
        if self.completion() == Completion::RecoveryRequired {
            return true;
        }
        if let Self::Recorded {
            completion: Completion::Moved,
            notice,
            receipt,
            observations,
        } = self
        {
            // These are later observations, distinct from the pinned evidence
            // captured immediately after rename. Neither proves an atomic move.
            let unknown_location = observations.has_unknown_location();
            let uncertain_payload = match &receipt.payload_evidence {
                seeddesk_filesystem::trash::PayloadEvidence::Unobserved => true,
                seeddesk_filesystem::trash::PayloadEvidence::Observed(payload) => {
                    payload.identity() != receipt.source_identity
                }
            };
            return uncertain_payload
                || (matches!(
                    notice.as_ref().map(|n| n.kind),
                    Some(NoticeKind::Durability)
                ) && unknown_location);
        }
        false
    }
    fn failure(reason: FailureReason) -> Self {
        Self::NotMoved(Some(Notice {
            original: Vec::new(),
            trash: None,
            kind: NoticeKind::Failure(reason),
        }))
    }
}

pub struct Settlement {
    pub outcome: Outcome,
    pub accounted: bool,
}

pub trait Runner: Send + Sync {
    fn run(&self, input: Input, control: &Control) -> Settlement;
}

/// The production adapter owns the checked FD resource and trusted Trash
/// context. Every method runs on the operation worker, never the dispatcher.
pub trait Backend: Send + Sync {
    fn prepare(&self, pid: u32, descriptor: OwnedFd) -> Result<Box<dyn Prepared>, FailureReason>;
}

pub trait Prepared {
    fn revalidate(&self) -> Result<(), FailureReason>;
    /// Consuming the capability makes replay impossible at this layer.
    /// Cancellation after the commit boundary never causes source rollback.
    fn put(self: Box<Self>) -> Outcome;
}

pub trait Lease {
    fn commit(&mut self, caller_pid: u32) -> bool;
    // Even if the application has exited, Finish authenticates the helper
    // rather than attempting to redelegate its dead caller's credentials.
    fn finish(&mut self, outcome: &Outcome) -> bool;
}

/// This pipeline is shared by the retained-watch transport and deterministic
/// fixtures. The transport never automatically repeats a filesystem action.
pub fn run_admitted(
    backend: &dyn Backend,
    input: Input,
    control: &Control,
    lease: &mut dyn Lease,
) -> Settlement {
    let outcome = (|| {
        if control.cancelled() {
            return Outcome::NotMoved(None);
        }
        let prepared = match backend.prepare(input.caller_pid, input.descriptor) {
            Ok(prepared) => prepared,
            Err(reason) => return Outcome::failure(reason),
        };
        if control.cancelled() {
            return Outcome::NotMoved(None);
        }
        if let Err(reason) = prepared.revalidate() {
            return Outcome::failure(reason);
        }
        if !lease.commit(input.caller_pid) || !control.commit() {
            return Outcome::NotMoved(None);
        }
        // Admission can have waited on its own transport. Recheck the held
        // caller/source immediately before handing it to storage.
        if let Err(reason) = prepared.revalidate() {
            return Outcome::failure(reason);
        }
        // A panic after acceptance has an uncertain filesystem outcome. Report
        // recovery rather than an untouched source, without retrying the move.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| prepared.put()))
            .unwrap_or(Outcome::RecoveryRequired(None))
    })();
    let accounted = lease.finish(&outcome);
    Settlement { outcome, accounted }
}

pub struct NativeRunner {
    policy: super::super::PolicyEndpoint,
    backend: Arc<dyn Backend>,
}

impl NativeRunner {
    pub fn new(policy: super::super::PolicyEndpoint, backend: Arc<dyn Backend>) -> Self {
        #[cfg(test)]
        {
            // SAFETY: getuid only reads this test process's uid.
            let live = seeddesk_core::desktop_service::socket_path(unsafe { libc::getuid() });
            assert_ne!(
                policy.path(),
                live.as_path(),
                "a Trash fixture must not address the running desktop's policy service"
            );
        }
        Self { policy, backend }
    }
}

impl Runner for NativeRunner {
    fn run(&self, input: Input, control: &Control) -> Settlement {
        use crate::portal_trash::{self, Call, Operation, Reply};
        use seeddesk_core::desktop_service;

        if control.cancelled() {
            return Settlement {
                outcome: Outcome::NotMoved(None),
                accounted: true,
            };
        }
        let operation = input.operation;
        let Ok(body) = portal_trash::encode_call(&Call::new(Operation::Begin {
            operation: input.operation,
        })) else {
            return Settlement {
                outcome: Outcome::NotMoved(None),
                accounted: true,
            };
        };
        let pid = input.caller_pid;
        let mut input = Some(input);
        let mut outcome = None;
        let _ = desktop_service::watch(
            self.policy.path(),
            &body,
            Some(pid),
            // Cancellation cannot abandon a Begin that might already own a
            // generation slot while its token is still on the way here.
            &AtomicBool::new(false),
            |bytes| {
                match portal_trash::decode_reply(&bytes)? {
                    Reply::Begun { lease } if lease != 0 => {
                        let Some(input) = input.take() else {
                            anyhow::bail!("Trash admission was repeated");
                        };
                        let mut lease = NativeLease {
                            policy: &self.policy,
                            lease,
                        };
                        outcome = Some(run_admitted(
                            self.backend.as_ref(),
                            input,
                            control,
                            &mut lease,
                        ));
                        // Finish was attempted once; its ack, or a retained unknown
                        // ledger entry, belongs to the generation. Closing the old
                        // watch cannot imply rollback of a committed transaction.
                        anyhow::bail!("Trash worker settled");
                    }
                    Reply::Refused { .. } => {
                        // Definitive Begin denial creates no lease and is not transport
                        // uncertainty; draining an absent operation would retain quota even for
                        // ordinary locked/limit refusals.
                        outcome = Some(Settlement {
                            outcome: Outcome::NotMoved(None),
                            accounted: true,
                        });
                        anyhow::bail!("Trash admission refused")
                    }
                    Reply::Revoked => anyhow::bail!("Trash admission revoked"),
                    _ => anyhow::bail!("unexpected Trash admission reply"),
                }
            },
        );
        if let Some(outcome) = outcome {
            outcome
        } else {
            // No token arrived or Commit attempted, and a closed watch proves no Begin ordering
            // against independent relay readers; only a terminal drain ack settles accounting,
            // while refusal or lost reply retains the slot.
            let accounted = matches!(
                NativeLease {
                    policy: &self.policy,
                    lease: 0
                }
                .ask(Operation::FinishUnbegun { operation }, None),
                Ok(Reply::Finished)
            );
            Settlement {
                outcome: Outcome::NotMoved(None),
                accounted,
            }
        }
    }
}

struct NativeLease<'a> {
    policy: &'a super::super::PolicyEndpoint,
    lease: u64,
}

impl NativeLease<'_> {
    fn ask(
        &self,
        operation: crate::portal_trash::Operation,
        pid: Option<u32>,
    ) -> anyhow::Result<crate::portal_trash::Reply> {
        use crate::portal_trash::{self, Call};
        let body = portal_trash::encode_call(&Call::new(operation))?;
        let answer = seeddesk_core::desktop_service::call(
            self.policy.path(),
            &body,
            None,
            pid,
            crate::portal::PORTAL_TRANSPORT_TIMEOUT,
        )?;
        portal_trash::decode_reply(&answer)
    }
}

impl Lease for NativeLease<'_> {
    fn commit(&mut self, caller_pid: u32) -> bool {
        use crate::portal_trash::{Operation, Reply};
        // Lost/uncertain approval never starts a source mutation.
        matches!(
            self.ask(Operation::Commit { lease: self.lease }, Some(caller_pid)),
            Ok(Reply::Accepted)
        )
    }
    fn finish(&mut self, outcome: &Outcome) -> bool {
        use crate::portal_trash::{Operation, Reply};
        // This is bookkeeping only. Neither a refusal nor reply loss reaches
        // `Prepared::put` again or performs filesystem cleanup/rollback.
        matches!(
            self.ask(
                Operation::Finish {
                    lease: self.lease,
                    completion: outcome.completion(),
                    notice: outcome.notice(),
                },
                None,
            ),
            Ok(Reply::Finished)
        )
    }
}
