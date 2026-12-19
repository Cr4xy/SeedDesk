//! Admission for one-shot file work. The public Trash method has no Request
//! object: this retained relay lease is private accounting, not a public API.
//! A closed connection never proves that an already dispatched worker drained.

use seeddesk_core::desktop_protocol::{DesktopApplicationInstance, DesktopServiceOrigin};
use serde::{Deserialize, Serialize};

#[path = "portal_trash/reaper.rs"]
pub mod reaper;

pub const SERVICE: &str = "trash";
pub const VERSION: u32 = 1;
pub const MAX_OPERATIONS: usize = 8;
const MAX_PATH_BYTES: usize = 4_096;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub service: String,
    pub version: u32,
    pub operation: Operation,
}

impl Call {
    pub fn new(operation: Operation) -> Self {
        Self {
            service: SERVICE.into(),
            version: VERSION,
            operation,
        }
    }

    pub fn decode(body: &[u8]) -> anyhow::Result<Self> {
        let call: Self = serde_json::from_slice(body)?;
        // Serde's internally tagged unit variants ignore remaining fields,
        // even with deny_unknown_fields. Check the empty variant explicitly.
        if matches!(call.operation, Operation::Configuration) {
            let value: serde_json::Value = serde_json::from_slice(body)?;
            anyhow::ensure!(
                value["operation"].as_object().is_some_and(|o| o.len() == 1),
                "Trash configuration request has unexpected fields"
            );
        }
        Ok(call)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Configuration,
    Begin {
        operation: u64,
    },
    Commit {
        lease: u64,
    },
    Finish {
        lease: u64,
        completion: Completion,
        notice: Option<Notice>,
    },
    FinishUnbegun {
        operation: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completion {
    NotMoved,
    Moved,
    Restored,
    RecoveryRequired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    Durability,
    Recovery,
    Failure(FailureReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    Unsupported,
    Caller,
    UnsafeStorage,
    Io,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    /// Empty means the current raw source location could not be observed.
    /// Never replace an unknown observation with a logical/requested path.
    pub original: Vec<u8>,
    /// None means unknown, rather than evidence that the payload is absent.
    pub trash: Option<Vec<u8>>,
    pub kind: NoticeKind,
}

fn valid_path(path: &[u8]) -> bool {
    path.first() == Some(&b'/')
        && path.len() <= MAX_PATH_BYTES
        && !path.contains(&0)
        && path
            .split(|byte| *byte == b'/')
            .all(|part| part != b"." && part != b"..")
}

impl Notice {
    fn valid(&self, completion: Completion) -> bool {
        (valid_path(&self.original) || self.original.is_empty())
            && self.trash.as_deref().is_none_or(valid_path)
            && match self.kind {
                NoticeKind::Durability => completion == Completion::Moved,
                NoticeKind::Recovery => matches!(
                    completion,
                    Completion::RecoveryRequired | Completion::Restored
                ),
                NoticeKind::Failure(_) => {
                    completion == Completion::NotMoved && self.trash.is_none()
                }
            }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    InvalidArgument,
    InvalidState,
    Locked,
    Limit,
    CallerGone,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Configuration { context: StorageConfiguration },
    Begun { lease: u64 },
    Accepted,
    Finished,
    Revoked,
    Refused { reason: Refusal },
}

/// Storage settings come from the authenticated generation, never the
/// environment of the application-activated helper.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfiguration {
    pub data_home: Vec<u8>,
    pub uid: u32,
    pub deletion_date: String,
}

impl StorageConfiguration {
    pub fn context(&self) -> Result<seeddesk_filesystem::trash::Context, Refusal> {
        use std::os::unix::ffi::OsStringExt;
        if !valid_path(&self.data_home) || self.data_home == b"/" {
            return Err(Refusal::InvalidArgument);
        }
        seeddesk_filesystem::trash::Context::new(
            std::path::PathBuf::from(std::ffi::OsString::from_vec(self.data_home.clone())),
            self.uid,
            self.deletion_date.clone(),
        )
        .map_err(|_| Refusal::InvalidArgument)
    }
}

pub fn encode_call(call: &Call) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec(call)?)
}

pub fn decode_reply(body: &[u8]) -> anyhow::Result<Reply> {
    let reply: Reply = serde_json::from_slice(body)?;
    if matches!(reply, Reply::Accepted | Reply::Finished | Reply::Revoked) {
        let value: serde_json::Value = serde_json::from_slice(body)?;
        anyhow::ensure!(
            value.as_object().is_some_and(|o| o.len() == 1),
            "Trash reply has unexpected fields"
        );
    }
    Ok(reply)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actor {
    application: String,
    instance: DesktopApplicationInstance,
    peer_pid: u32,
    peer_start: u64,
    caller: Option<(u32, u64)>,
}

impl Actor {
    pub fn from_origin(
        application: String,
        instance: DesktopApplicationInstance,
        origin: &DesktopServiceOrigin,
    ) -> Option<Self> {
        let caller = origin
            .delegated
            .as_ref()
            .map(|process| (process.pid, process.start_ticks));
        let actor = Self {
            application,
            instance,
            peer_pid: origin.peer.pid,
            peer_start: origin.peer.start_ticks,
            caller,
        };
        actor.valid().then_some(actor)
    }

    fn valid(&self) -> bool {
        !self.application.is_empty()
            && self.application.len() <= 256
            && !self.application.chars().any(char::is_control)
            && match self.instance {
                DesktopApplicationInstance::Launch { serial } => serial != 0,
                DesktopApplicationInstance::Process { pid, start_ticks } => {
                    pid != 0 && start_ticks != 0
                }
            }
            && self.peer_pid != 0
            && self.peer_start != 0
            && self
                .caller
                .is_none_or(|(pid, start)| pid != 0 && start != 0)
    }

    fn same_helper(&self, other: &Self) -> bool {
        self.peer_pid == other.peer_pid && self.peer_start == other.peer_start
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Preparing,
    Committing,
    Revoked,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Lease {
    token: u64,
    operation: u64,
    watch: u64,
    actor: Actor,
    phase: Phase,
    closed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    next: u64,
    leases: Vec<Lease>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            next: 1,
            leases: Vec::new(),
        }
    }
}

pub struct Finished {
    pub watch: Option<u64>,
    pub notice: Option<Notice>,
}

pub struct Retired {
    pub watches: Vec<u64>,
    pub uncertain: bool,
}

impl State {
    #[cfg(any(test, feature = "test-support"))]
    pub fn active(&self) -> bool {
        !self.leases.is_empty()
    }

    pub fn closed_helpers(&self) -> Vec<(u32, u64)> {
        self.leases
            .iter()
            .filter(|lease| lease.closed)
            .map(|lease| (lease.actor.peer_pid, lease.actor.peer_start))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Only a matching kernel-ended helper proof may call this. Socket EOF,
    /// process-observation failure and elapsed time supply no such proof.
    /// Retiring accounting never confirms or repeats a filesystem action.
    pub fn helper_ended(&mut self, pid: u32, start_ticks: u64) -> Retired {
        let mut result = Retired {
            watches: Vec::new(),
            uncertain: false,
        };
        self.leases.retain(|lease| {
            if lease.actor.peer_pid != pid || lease.actor.peer_start != start_ticks {
                return true;
            }
            result.uncertain |= lease.phase == Phase::Committing;
            if !lease.closed {
                result.watches.push(lease.watch);
            }
            false
        });
        result
    }

    pub fn valid(&self) -> bool {
        let mut tokens = std::collections::BTreeSet::new();
        let mut watches = std::collections::BTreeSet::new();
        let mut operations = std::collections::BTreeSet::new();
        self.next != 0
            && self.leases.len() <= MAX_OPERATIONS
            && self.leases.iter().all(|lease| {
                lease.token != 0
                    && lease.token < self.next
                    && lease.operation != 0
                    && lease.watch != 0
                    && lease.actor.valid()
                    && lease.actor.caller.is_some()
                    && tokens.insert(lease.token)
                    && watches.insert(lease.watch)
                    && operations.insert((
                        lease.actor.peer_pid,
                        lease.actor.peer_start,
                        lease.operation,
                    ))
            })
    }

    pub fn begin(
        &mut self,
        actor: Actor,
        operation: u64,
        watch: u64,
        available: bool,
    ) -> Result<u64, Refusal> {
        if !available {
            return Err(Refusal::Locked);
        }
        if !actor.valid() || actor.caller.is_none() || operation == 0 || watch == 0 {
            return Err(Refusal::InvalidArgument);
        }
        if self.leases.len() >= MAX_OPERATIONS || self.next == u64::MAX {
            return Err(Refusal::Limit);
        }
        if self.leases.iter().any(|lease| {
            lease.watch == watch
                || (lease.actor.same_helper(&actor) && lease.operation == operation)
        }) {
            return Err(Refusal::InvalidState);
        }
        let token = self.next;
        self.next += 1;
        self.leases.push(Lease {
            token,
            operation,
            watch,
            actor,
            phase: Phase::Preparing,
            closed: false,
        });
        Ok(token)
    }

    pub fn commit(&mut self, actor: &Actor, token: u64, available: bool) -> Result<(), Refusal> {
        let lease = self
            .leases
            .iter_mut()
            .find(|lease| lease.token == token)
            .ok_or(Refusal::InvalidState)?;
        if lease.actor != *actor {
            return Err(Refusal::CallerGone);
        }
        if lease.closed || lease.phase != Phase::Preparing {
            return Err(Refusal::InvalidState);
        }
        if !available {
            lease.phase = Phase::Revoked;
            return Err(Refusal::Locked);
        }
        lease.phase = Phase::Committing;
        Ok(())
    }

    pub fn finish(
        &mut self,
        actor: &Actor,
        token: u64,
        completion: Completion,
        notice: Option<Notice>,
    ) -> Result<Finished, Refusal> {
        let index = self
            .leases
            .iter()
            .position(|lease| lease.token == token)
            .ok_or(Refusal::InvalidState)?;
        let lease = &self.leases[index];
        // Caller loss must not prevent the same authenticated helper from
        // acknowledging its settled worker. This grants no new file action.
        if !lease.actor.same_helper(actor) {
            return Err(Refusal::CallerGone);
        }
        if (lease.phase != Phase::Committing && completion != Completion::NotMoved)
            || notice
                .as_ref()
                .is_some_and(|notice| !notice.valid(completion))
            || (completion == Completion::RecoveryRequired && notice.is_none())
        {
            return Err(Refusal::InvalidArgument);
        }
        let lease = self.leases.remove(index);
        Ok(Finished {
            watch: (!lease.closed).then_some(lease.watch),
            notice,
        })
    }

    pub fn revoke(&mut self, application: Option<(&str, DesktopApplicationInstance)>) -> Vec<u64> {
        let mut watches = Vec::new();
        for lease in &mut self.leases {
            if application.is_none_or(|(id, instance)| {
                lease.actor.application == id && lease.actor.instance == instance
            }) && lease.phase == Phase::Preparing
            {
                lease.phase = Phase::Revoked;
                if !lease.closed {
                    watches.push(lease.watch);
                }
            }
        }
        watches
    }

    pub fn finish_unbegun(&mut self, actor: &Actor, operation: u64) -> Result<Finished, Refusal> {
        if operation == 0 {
            return Err(Refusal::InvalidArgument);
        }
        let Some(index) = self
            .leases
            .iter()
            .position(|lease| lease.operation == operation && lease.actor.same_helper(actor))
        else {
            // Independent relay readers can deliver Begin after this drain, leaving no ordering
            // proof without the retained lease.
            // The worker keeps its bounded local record charged until helper exit so a delayed
            // Begin stays charged until exact retirement.
            return Err(Refusal::InvalidState);
        };
        if self.leases[index].phase == Phase::Committing {
            return Err(Refusal::InvalidState);
        }
        let lease = self.leases.remove(index);
        Ok(Finished {
            watch: (!lease.closed).then_some(lease.watch),
            notice: None,
        })
    }

    pub fn closed(&mut self, watch: u64) {
        if let Some(lease) = self.leases.iter_mut().find(|lease| lease.watch == watch) {
            lease.closed = true;
            if lease.phase == Phase::Preparing {
                lease.phase = Phase::Revoked;
            }
        }
        // Retain the slot until Finish proves worker settlement. A lost watch
        // is not evidence that an uninterruptible filesystem call ended.
    }
}

#[cfg(test)]
#[path = "portal_trash/tests.rs"]
mod tests;
