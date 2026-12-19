//! Explicit disposition of native-held recovery data, within the OBEX model.
//! Old offers and destinations are history, never live transport or file grants.

use super::{
    domain::{CleanupId, PublicationResult, Refusal},
    *,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Id {
    pub scan: RequestId,
    pub serial: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Data {
    /// Neither a scope lock nor an old PID proves that its writer closed.
    ClosureUnproven {
        observed_bytes: u64,
    },
    Closed(ReceivedData),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: Id,
    pub record: RecoveryId,
    pub origin: IncomingOffer,
    pub historical_destination: Destination,
    pub data: Data,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub entries: Vec<Entry>,
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryPhase {
    Available,
    Quarantined,
    Working { operation: RequestId },
    Disposed { operation: RequestId },
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub entry: Entry,
    pub phase: EntryPhase,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScanPhase {
    Scanning,
    Ready,
    Releasing { attempt: u64, error: Option<String> },
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scan {
    pub id: RequestId,
    pub closing: bool,
    pub phase: ScanPhase,
    pub items: Vec<Item>,
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Saved {
        bytes: u64,
        destination: Destination,
        completeness: Completeness,
    },
    Discarded {
        bytes: u64,
        completeness: Completeness,
    },
    Retained {
        reason: RetainedReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Publishing,
    Cleaning {
        attempt: u64,
        retain: bool,
        outcome: Outcome,
        error: Option<String>,
    },
    Finished(Outcome),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub id: RequestId,
    pub entry: Id,
    pub destination: Option<Destination>,
    pub stop_requested: bool,
    pub phase: Phase,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub scans: Vec<Scan>,
    pub operations: Vec<Operation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Scan {
        id: RequestId,
    },
    Save {
        id: RequestId,
        entry: Id,
        destination: Destination,
    },
    Discard {
        id: RequestId,
        entry: Id,
    },
    Stop {
        operation: RequestId,
    },
    RetryCleanup {
        operation: RequestId,
    },
    Release {
        scan: RequestId,
    },
    RetryRelease {
        scan: RequestId,
    },
    Acknowledge {
        scan: RequestId,
    },
}

/// Native proof that all scan jobs and descriptor leases ended, after ensuring
/// that every undisposed record remains in custody. Not provider finalization,
/// writer-close evidence, or authority reconstructed by decoding this record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Released {
    pub scan: RequestId,
    pub retained: Vec<Id>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Scan {
        scan: RequestId,
    },
    Publish {
        operation: RequestId,
        entry: Box<Entry>,
        destination: Destination,
    },
    CancelPublication {
        operation: RequestId,
        entry: Id,
    },
    /// Retain removes redundant destination copies only; false completes an
    /// actual publication/discard. The native owner still verifies all leases.
    Cleanup {
        ticket: CleanupId,
        entry: Box<Entry>,
        retain: bool,
    },
    Release {
        ticket: CleanupId,
        scan: RequestId,
    },
}

#[derive(Default)]
pub(super) struct State {
    scans: BTreeMap<RequestId, Scan>,
    operations: BTreeMap<RequestId, Operation>,
}

impl State {
    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot {
            scans: self.scans.values().cloned().collect(),
            operations: self.operations.values().cloned().collect(),
        }
    }

    pub(super) fn has_native_work(&self) -> bool {
        self.scans
            .values()
            .any(|scan| scan.phase != ScanPhase::Released)
    }

    pub(super) fn request(
        &mut self,
        request: Request,
        mut admit: impl FnMut(RequestId) -> Result<(), Refusal>,
    ) -> Result<Vec<Effect>, Refusal> {
        match request {
            Request::Scan { id } => {
                if self.has_native_work() {
                    return Err(Refusal::WrongPhase);
                }
                admit(id)?;
                self.scans.insert(
                    id,
                    Scan {
                        id,
                        closing: false,
                        phase: ScanPhase::Scanning,
                        items: vec![],
                        notices: vec![],
                    },
                );
                Ok(vec![Effect::Scan { scan: id }])
            }
            Request::Save {
                id,
                entry,
                destination,
            } => {
                if !valid_received_name(&destination.name) {
                    return Err(Refusal::InvalidName);
                }
                if destination.directory.lease == 0 || destination.directory.inode == 0 {
                    return Err(Refusal::InvalidIdentity);
                }
                let item = self.available(entry)?.clone();
                admit(id)?;
                self.item_mut(entry)?.phase = EntryPhase::Working { operation: id };
                self.operations.insert(
                    id,
                    Operation {
                        id,
                        entry,
                        destination: Some(destination.clone()),
                        stop_requested: false,
                        phase: Phase::Publishing,
                    },
                );
                Ok(vec![Effect::Publish {
                    operation: id,
                    entry: Box::new(item.entry),
                    destination,
                }])
            }
            Request::Discard { id, entry } => {
                let item = self.available(entry)?.clone();
                let Data::Closed(data) = &item.entry.data else {
                    return Err(Refusal::WrongPhase);
                };
                let outcome = Outcome::Discarded {
                    bytes: data.stage.bytes,
                    completeness: data.completeness.clone(),
                };
                admit(id)?;
                self.item_mut(entry)?.phase = EntryPhase::Working { operation: id };
                self.operations.insert(
                    id,
                    Operation {
                        id,
                        entry,
                        destination: None,
                        stop_requested: false,
                        phase: Phase::Cleaning {
                            attempt: 1,
                            retain: false,
                            outcome,
                            error: None,
                        },
                    },
                );
                Ok(vec![Effect::Cleanup {
                    ticket: CleanupId {
                        request: id,
                        attempt: 1,
                    },
                    entry: Box::new(item.entry),
                    retain: false,
                }])
            }
            Request::Stop { operation } => {
                let op = self.operations.get_mut(&operation).ok_or(Refusal::Stale)?;
                if op.phase != Phase::Publishing {
                    return Err(Refusal::WrongPhase);
                }
                if op.stop_requested {
                    return Ok(vec![]);
                }
                op.stop_requested = true;
                Ok(vec![Effect::CancelPublication {
                    operation,
                    entry: op.entry,
                }])
            }
            Request::RetryCleanup { operation } => {
                let op = self.operations.get_mut(&operation).ok_or(Refusal::Stale)?;
                let Phase::Cleaning {
                    attempt,
                    retain,
                    error: Some(_),
                    ..
                } = &mut op.phase
                else {
                    return Err(Refusal::WrongPhase);
                };
                *attempt = attempt.checked_add(1).ok_or(Refusal::InvalidIdentity)?;
                let (entry, attempt, retain) = (op.entry, *attempt, *retain);
                if let Phase::Cleaning { error, .. } = &mut op.phase {
                    *error = None;
                }
                Ok(vec![Effect::Cleanup {
                    ticket: CleanupId {
                        request: operation,
                        attempt,
                    },
                    entry: Box::new(self.item(entry)?.entry.clone()),
                    retain,
                }])
            }
            Request::Release { scan } => {
                let current = self.scans.get_mut(&scan).ok_or(Refusal::Stale)?;
                if matches!(
                    current.phase,
                    ScanPhase::Releasing { .. } | ScanPhase::Released
                ) {
                    return Err(Refusal::WrongPhase);
                }
                current.closing = true;
                let mut effects = vec![];
                for op in self
                    .operations
                    .values_mut()
                    .filter(|op| op.entry.scan == scan)
                {
                    if op.phase == Phase::Publishing && !op.stop_requested {
                        op.stop_requested = true;
                        effects.push(Effect::CancelPublication {
                            operation: op.id,
                            entry: op.entry,
                        });
                    }
                }
                self.maybe_release(scan, &mut effects);
                Ok(effects)
            }
            Request::RetryRelease { scan } => {
                let current = self.scans.get_mut(&scan).ok_or(Refusal::Stale)?;
                let ScanPhase::Releasing {
                    attempt,
                    error: Some(_),
                } = &current.phase
                else {
                    return Err(Refusal::WrongPhase);
                };
                let attempt = attempt.checked_add(1).ok_or(Refusal::InvalidIdentity)?;
                current.phase = ScanPhase::Releasing {
                    attempt,
                    error: None,
                };
                Ok(vec![Effect::Release {
                    ticket: CleanupId {
                        request: scan,
                        attempt,
                    },
                    scan,
                }])
            }
            Request::Acknowledge { scan } => {
                if self.scans.get(&scan).ok_or(Refusal::Stale)?.phase != ScanPhase::Released {
                    return Err(Refusal::WrongPhase);
                }
                self.scans.remove(&scan);
                self.operations.retain(|_, op| op.entry.scan != scan);
                Ok(vec![])
            }
        }
    }

    /// Only the retained launcher may use this when construction proved that
    /// no helper child or scanner ever existed. A reaped child, missing reply
    /// or empty inventory is not that proof; those paths need native release.
    pub(super) fn not_started(&mut self, scan: RequestId, reason: String) -> Result<(), Refusal> {
        let current = self.scans.get_mut(&scan).ok_or(Refusal::Stale)?;
        if current.phase != ScanPhase::Scanning || !current.items.is_empty() {
            return Err(Refusal::WrongPhase);
        }
        current.closing = true;
        current.notices.push(reason);
        current.phase = ScanPhase::Released;
        Ok(())
    }

    /// The authenticated native scanner retains actual scope leases/files
    /// before emitting this inventory. A serialized snapshot cannot call this.
    pub(super) fn scanned(
        &mut self,
        scan: RequestId,
        result: Result<Inventory, String>,
    ) -> Result<Vec<Effect>, Refusal> {
        let current = self.scans.get_mut(&scan).ok_or(Refusal::Stale)?;
        if current.phase != ScanPhase::Scanning {
            return Err(Refusal::WrongPhase);
        }
        match result {
            Err(reason) => {
                current.notices.push(reason);
                current.closing = true;
            }
            Ok(inventory) => {
                let mut ids = BTreeSet::new();
                let mut records = BTreeSet::new();
                for entry in &inventory.entries {
                    if !entry.valid(scan)
                        || !ids.insert(entry.id)
                        || !records.insert((
                            entry.record.launch,
                            entry.record.scope_device,
                            entry.record.scope_inode,
                            entry.record.record.clone(),
                        ))
                    {
                        return Err(Refusal::InvalidIdentity);
                    }
                }
                current.items = inventory
                    .entries
                    .into_iter()
                    .map(|entry| {
                        let phase = match entry.data {
                            Data::Closed(_) => EntryPhase::Available,
                            Data::ClosureUnproven { .. } => EntryPhase::Quarantined,
                        };
                        Item { entry, phase }
                    })
                    .collect();
                current.notices = inventory.notices;
            }
        }
        current.phase = ScanPhase::Ready;
        let mut effects = vec![];
        self.maybe_release(scan, &mut effects);
        Ok(effects)
    }

    pub(super) fn publication_result(
        &mut self,
        operation: RequestId,
        result: PublicationResult,
    ) -> Result<Vec<Effect>, Refusal> {
        let op = self.operations.get(&operation).ok_or(Refusal::Stale)?;
        if op.phase != Phase::Publishing {
            return Err(Refusal::WrongPhase);
        }
        let item = self.item(op.entry)?.entry.clone();
        let Data::Closed(data) = &item.data else {
            return Err(Refusal::WrongPhase);
        };
        let destination = op.destination.clone().ok_or(Refusal::WrongPhase)?;
        let (outcome, retain) = match result {
            PublicationResult::Published { bytes } if bytes == data.stage.bytes => (
                Outcome::Saved {
                    bytes,
                    destination,
                    completeness: data.completeness.clone(),
                },
                false,
            ),
            PublicationResult::Published { bytes } => (
                Outcome::Retained {
                    reason: RetainedReason::PublicationFailed(Failure::PublishedUnexpectedSize {
                        destination,
                        expected: data.stage.bytes,
                        actual: bytes,
                    }),
                },
                true,
            ),
            PublicationResult::Cancelled => (
                Outcome::Retained {
                    reason: RetainedReason::Stopped,
                },
                true,
            ),
            PublicationResult::Exists => (
                Outcome::Retained {
                    reason: RetainedReason::PublicationFailed(Failure::DestinationExists),
                },
                true,
            ),
            PublicationResult::Failed(reason) => (
                Outcome::Retained {
                    reason: RetainedReason::PublicationFailed(Failure::Publication(reason)),
                },
                true,
            ),
        };
        self.operations
            .get_mut(&operation)
            .expect("operation retained")
            .phase = Phase::Cleaning {
            attempt: 1,
            retain,
            outcome,
            error: None,
        };
        Ok(vec![Effect::Cleanup {
            ticket: CleanupId {
                request: operation,
                attempt: 1,
            },
            entry: Box::new(item),
            retain,
        }])
    }

    pub(super) fn cleaned(
        &mut self,
        ticket: CleanupId,
        result: Result<(), String>,
    ) -> Result<Vec<Effect>, Refusal> {
        let op = self
            .operations
            .get_mut(&ticket.request)
            .ok_or(Refusal::Stale)?;
        let Phase::Cleaning {
            attempt,
            retain,
            outcome,
            error,
        } = &mut op.phase
        else {
            return Err(Refusal::WrongPhase);
        };
        if *attempt != ticket.attempt {
            return Err(Refusal::Stale);
        }
        if let Err(reason) = result {
            *error = Some(reason);
            return Ok(vec![]);
        }
        let (entry, retain, outcome) = (op.entry, *retain, outcome.clone());
        op.phase = Phase::Finished(outcome);
        self.item_mut(entry)?.phase = if retain {
            EntryPhase::Available
        } else {
            EntryPhase::Disposed {
                operation: ticket.request,
            }
        };
        let mut effects = vec![];
        self.maybe_release(entry.scan, &mut effects);
        Ok(effects)
    }

    pub(super) fn released(
        &mut self,
        ticket: CleanupId,
        result: Result<Released, String>,
    ) -> Result<Vec<Effect>, Refusal> {
        let scan = self.scans.get_mut(&ticket.request).ok_or(Refusal::Stale)?;
        let ScanPhase::Releasing { attempt, error } = &mut scan.phase else {
            return Err(Refusal::WrongPhase);
        };
        if *attempt != ticket.attempt {
            return Err(Refusal::Stale);
        }
        match result {
            Err(reason) => *error = Some(reason),
            Ok(receipt) => {
                let expected: BTreeSet<_> = scan
                    .items
                    .iter()
                    .filter(|item| !matches!(item.phase, EntryPhase::Disposed { .. }))
                    .map(|item| item.entry.id)
                    .collect();
                if receipt.scan != scan.id
                    || receipt.retained.len() != expected.len()
                    || receipt.retained.iter().copied().collect::<BTreeSet<_>>() != expected
                {
                    return Err(Refusal::Stale);
                }
                scan.phase = ScanPhase::Released;
                for item in &mut scan.items {
                    item.phase = EntryPhase::Released;
                }
            }
        }
        Ok(vec![])
    }

    fn item(&self, id: Id) -> Result<&Item, Refusal> {
        self.scans
            .get(&id.scan)
            .and_then(|scan| scan.items.iter().find(|item| item.entry.id == id))
            .ok_or(Refusal::Stale)
    }
    fn item_mut(&mut self, id: Id) -> Result<&mut Item, Refusal> {
        self.scans
            .get_mut(&id.scan)
            .and_then(|scan| scan.items.iter_mut().find(|item| item.entry.id == id))
            .ok_or(Refusal::Stale)
    }
    fn available(&self, id: Id) -> Result<&Item, Refusal> {
        let scan = self.scans.get(&id.scan).ok_or(Refusal::Stale)?;
        let item = self.item(id)?;
        if scan.phase != ScanPhase::Ready
            || scan.closing
            || item.phase != EntryPhase::Available
            || !matches!(item.entry.data, Data::Closed(_))
        {
            return Err(Refusal::WrongPhase);
        }
        Ok(item)
    }
    fn maybe_release(&mut self, scan: RequestId, effects: &mut Vec<Effect>) {
        let current = self.scans.get_mut(&scan).expect("owned recovery scan");
        if current.closing
            && current.phase == ScanPhase::Ready
            && self
                .operations
                .values()
                .filter(|op| op.entry.scan == scan)
                .all(|op| matches!(op.phase, Phase::Finished(_)))
        {
            current.phase = ScanPhase::Releasing {
                attempt: 1,
                error: None,
            };
            effects.push(Effect::Release {
                ticket: CleanupId {
                    request: scan,
                    attempt: 1,
                },
                scan,
            });
        }
    }
}

impl Entry {
    fn valid(&self, scan: RequestId) -> bool {
        self.id.scan == scan
            && self.id.serial != 0
            && scan.valid()
            && self.record.launch.valid()
            && self.record.scope_inode != 0
            && self.record.payload_inode != 0
            && valid_file_name(&self.record.record)
            && self.origin.transfer.valid()
            && self.origin.authorization_serial != 0
            && self.origin.consent.valid()
            && valid_file_name(&self.origin.remote_name)
            && self.historical_destination.directory.lease != 0
            && self.historical_destination.directory.inode != 0
            && valid_file_name(&self.historical_destination.name)
            && match &self.data {
                Data::ClosureUnproven { .. } => true,
                Data::Closed(data) => {
                    data.stage.lease != 0
                        && data.stage.device == self.record.payload_device
                        && data.stage.inode == self.record.payload_inode
                        && data.stage.bytes == self.record.bytes
                        && matches!(&data.completeness, Completeness::Unconfirmed { reason } if !reason.is_empty())
                }
            }
    }
}

#[cfg(test)]
#[path = "recovered_tests.rs"]
mod tests;
