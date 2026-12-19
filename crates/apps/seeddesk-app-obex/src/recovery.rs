//! Durable receive custody. A scope lease excludes another recovery reader;
//! it never proves that an external process or pathname writer has exited.
//! All storage work belongs on retained finite workers, never the Agent loop.

use super::owned_provider::{
    run_work_job, ClosedStage, ClosureEvidence, FileIdentity, NativeWorkJob, NativeWorkStatus,
    ReceiveStage,
};
#[cfg(test)]
use rustix::fs::{mkdirat, renameat_with, RenameFlags};
use rustix::fs::{openat, statat, unlinkat, AtFlags, Dir, FileType, Mode, OFlags};
use seeddesk_app_services::obex_protocol::{
    recovered, valid_file_name, Completeness, Destination, IncomingOffer, ReceivedData, RecoveryId,
    RequestId, RetainedDataReceipt, StageId, TransferId,
};
use seeddesk_app_storage::{
    lock::{HeldLock, LockPurpose},
    saved::{self, Format, Saved},
};
use seeddesk_atomic_file::{NewFile, PublishDirectory, Published, Replacing};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, Metadata, Permissions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileExt, MetadataExt, PermissionsExt},
            process::ExitStatusExt,
        },
    },
    path::PathBuf,
    sync::{Arc, Mutex},
};

const PURPOSE: LockPurpose = LockPurpose::named("obex_receive_recovery_scope");
const RECORDS: &str = "custody";
const LEASE: &str = "custody.lock";
#[cfg(test)]
const CLAIMING: &str = "custody.claiming";
const PAYLOAD: &str = "payload";
const COPY_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Location {
    pub name: String,
    pub directory: FileIdentity,
    pub payload: FileIdentity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum CloseWitness {
    Reaped {
        status: i32,
    },
    Terminal {
        authorization_serial: u32,
        failed: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Closed {
    bytes: u64,
    reason: String,
    witness: CloseWitness,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retention {
    location: Location,
    complete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Disposition {
    Retained,
    Discarding,
    Discarded,
    Published {
        directory: FileIdentity,
        name: Vec<u8>,
        file: FileIdentity,
        bytes: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    launch: RequestId,
    offer: IncomingOffer,
    destination: Destination,
    scope: FileIdentity,
    root: FileIdentity,
    staging: FileIdentity,
    original: Location,
    closed: Option<Closed>,
    retention: Option<Retention>,
    disposition: Disposition,
    stage: Option<StageId>,
}

impl Record {
    fn active_location(&self) -> &Location {
        self.retention
            .as_ref()
            .map_or(&self.original, |copy| &copy.location)
    }

    fn same_binding(&self, other: &Self) -> bool {
        self.launch == other.launch
            && self.offer == other.offer
            && self.destination == other.destination
            && self.scope == other.scope
            && self.root == other.root
            && self.staging == other.staging
            && self.original == other.original
            && self.closed == other.closed
            && self.retention == other.retention
            && self.stage == other.stage
    }
}

impl Disposition {
    fn matches_published(&self, published: Option<&Published>) -> bool {
        match (self, published) {
            (Self::Discarded, None) => true,
            (
                Self::Published {
                    directory,
                    name,
                    file,
                    bytes,
                },
                Some(receipt),
            ) => {
                use std::os::unix::ffi::OsStrExt;
                *directory == FileIdentity::from(receipt.directory)
                    && name == receipt.target_name.as_bytes()
                    && *file == FileIdentity::from(receipt.file)
                    && *bytes == receipt.bytes
            }
            _ => false,
        }
    }
}

fn verify_only_entries(dir: &File, allowed: &[&[u8]], err: &str) -> io::Result<()> {
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if !matches!(name, b"." | b"..") && !allowed.contains(&name) {
            return Err(invalid(err));
        }
    }
    Ok(())
}

fn for_each_utf8_entry(
    dir: &File,
    non_utf8_err: &str,
    mut f: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        if matches!(entry.file_name().to_bytes(), b"." | b"..") {
            continue;
        }
        let name = entry
            .file_name()
            .to_str()
            .map_err(|_| invalid(non_utf8_err))?;
        f(name)?;
    }
    Ok(())
}

fn scan_utf8_entries(
    dir: &File,
    notices: &mut Vec<String>,
    non_utf8_notice: &str,
    mut f: impl FnMut(&str, &mut Vec<String>),
) -> io::Result<()> {
    for entry in Dir::read_from(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                notices.push(error.to_string());
                continue;
            }
        };
        if matches!(entry.file_name().to_bytes(), b"." | b"..") {
            continue;
        }
        let Ok(name) = entry.file_name().to_str() else {
            notices.push(non_utf8_notice.into());
            continue;
        };
        f(name, notices);
    }
    Ok(())
}

impl Saved for Record {
    // Metadata only. Neither this compatibility argument nor the scan puts a
    // byte/count cap on received payloads or records.
    const FORMAT: Format = Format::versioned("schema", 1, 0)
        .owner_only()
        .synced()
        .ending_with_newline();

    fn settled(self) -> Result<Self, String> {
        if !self.launch.valid()
            || !self.offer.transfer.valid()
            || !self.offer.consent.valid()
            || self.offer.authorization_serial == 0
            || !valid_destination(&self.destination)
            || !component(&self.original.name)
            || self
                .retention
                .as_ref()
                .is_some_and(|copy| !component(&copy.location.name))
            || self.closed.as_ref().is_some_and(|closed| {
                closed.reason.is_empty()
                    || matches!(closed.witness,
                    CloseWitness::Terminal { authorization_serial, .. }
                    if authorization_serial != self.offer.authorization_serial)
            })
            || (self.retention.is_some() && self.closed.is_none())
            || self.stage.as_ref().is_some_and(|stage| {
                stage.lease == 0
                    || self
                        .closed
                        .as_ref()
                        .is_none_or(|closed| closed.bytes != stage.bytes)
                    || !std::iter::once(&self.original)
                        .chain(self.retention.as_ref().map(|copy| &copy.location))
                        .any(|location| {
                            location.payload.device == stage.device
                                && location.payload.inode == stage.inode
                        })
            })
        {
            return Err("The receive custody record has inconsistent identities.".into());
        }
        Ok(self)
    }
}

/// Kept by the provider, every stage ticket, and every in-flight storage job.
/// Its drop releases the lease and removes no received bytes or metadata.
pub(super) struct RecoveryScope {
    directory: File,
    records: File,
    lease: HeldLock,
    identity: FileIdentity,
    records_identity: FileIdentity,
    lease_identity: FileIdentity,
    launch: RequestId,
    uid: u32,
    cleanup: Mutex<ScopeCleanup>,
    orphan: bool,
}

#[derive(Default)]
struct ScopeCleanup {
    records_removed: bool,
    lease_removed: bool,
    records: Vec<CleanupAnchor>,
}

/// Feature-local ownership retained before deleting any exact recovery entry.
/// A cached positive receipt never authorizes deleting a reused old name.
struct CleanupAnchor {
    name: String,
    identity: FileIdentity,
    kind: FileType,
    file: Option<File>,
    retired: bool,
}

impl CleanupAnchor {
    fn retire(
        &mut self,
        parent: &File,
        unlink: &mut impl FnMut(&File, &str, AtFlags) -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.retired {
            let file = self
                .file
                .as_ref()
                .ok_or_else(|| invalid("The pending cleanup lost its held object."))?;
            retire_entry(parent, &self.name, file, self.identity, self.kind, unlink)?;
            self.retired = true;
            self.file = None;
        }
        Ok(())
    }
}

fn unlink_entry(parent: &File, name: &str, flags: AtFlags) -> io::Result<()> {
    Ok(unlinkat(parent, name, flags)?)
}

fn retire_entry(
    parent: &File,
    name: &str,
    file: &File,
    expected: FileIdentity,
    kind: FileType,
    unlink: &mut impl FnMut(&File, &str, AtFlags) -> io::Result<()>,
) -> io::Result<()> {
    if file.metadata()?.nlink() != 0 {
        named(parent, name, expected, kind)?;
        let flags = if kind == FileType::Directory {
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        match unlink(parent, name, flags) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    expected.retired(file, kind)
}

impl RecoveryScope {
    /// Native launch already holds and validates every fixed scaffold entry.
    /// Adoption is infallible so moving the actual lease cannot lose it on a
    /// later metadata/sync error. The caller stores this scope before syncing.
    pub(super) fn from_prepared(
        directory: File,
        records: File,
        lease: HeldLock,
        launch: RequestId,
        uid: u32,
        identities: [FileIdentity; 3],
    ) -> Arc<Self> {
        let [identity, records_identity, lease_identity] = identities;
        Arc::new(Self {
            directory,
            records,
            lease,
            launch,
            uid,
            identity,
            records_identity,
            lease_identity,
            cleanup: Mutex::new(ScopeCleanup::default()),
            orphan: false,
        })
    }

    pub(super) fn lock_prepared(file: File) -> io::Result<HeldLock> {
        HeldLock::try_exclusive_for(file, PURPOSE)?
            .map_err(|_| invalid("The new recovery scope was already leased."))
    }

    #[cfg(test)]
    pub(super) fn create(
        parent: &File,
        directory: &File,
        launch: RequestId,
    ) -> io::Result<Arc<Self>> {
        let uid = private(directory, 0o700)?.uid();
        let file = regular_new(directory, CLAIMING)?;
        let lease = HeldLock::try_exclusive_for(file, PURPOSE)?
            .map_err(|_| invalid("The new recovery scope was already leased."))?;
        mkdirat(directory, RECORDS, Mode::from_raw_mode(0o700))?;
        let records = directory_at(directory, RECORDS, 0o700, uid)?;
        // A scan only recognizes LEASE. Publication happens while already
        // locked, so it cannot claim a live creator in an unlocked window.
        renameat_with(
            directory,
            CLAIMING,
            directory,
            LEASE,
            RenameFlags::NOREPLACE,
        )?;
        let scope = Arc::new(Self {
            identity: identity(directory)?,
            records_identity: identity(&records)?,
            lease_identity: identity(lease.file())?,
            directory: directory.try_clone()?,
            records,
            lease,
            launch,
            uid,
            cleanup: Mutex::new(ScopeCleanup::default()),
            orphan: false,
        });
        scope.records.sync_all()?;
        scope.directory.sync_all()?;
        parent.sync_all()?;
        Ok(scope)
    }

    pub(super) fn admit(
        self: &Arc<Self>,
        stage: &mut ReceiveStage,
        root: FileIdentity,
        destination: &Destination,
    ) -> io::Result<()> {
        self.verify()?;
        if !valid_destination(destination) {
            return Err(invalid(
                "The approved destination has no exact directory lease or safe leaf.",
            ));
        }
        if stage.launch_id() != self.launch {
            return Err(invalid("Another launch owns this stage."));
        }
        stage.sync_admission()?;
        let record = Record {
            launch: self.launch,
            offer: stage.offer().clone(),
            destination: destination.clone(),
            scope: self.identity,
            root,
            staging: identity(stage.parent_directory())?,
            original: stage.location(),
            closed: None,
            retention: None,
            disposition: Disposition::Retained,
            stage: None,
        };
        let name = format!("{}.json", record.original.name);
        let ticket = Ticket::new(Arc::clone(self), name, record.clone(), None);
        stage.install_ticket(ticket.clone());
        ticket.store(record)
    }

    fn verify(&self) -> io::Result<()> {
        if private(&self.directory, 0o700)?.uid() != self.uid
            || private(&self.records, 0o700)?.uid() != self.uid
        {
            return Err(invalid("The recovery scope changed owner."));
        }
        named(
            &self.directory,
            RECORDS,
            self.records_identity,
            FileType::Directory,
        )?;
        named(
            &self.directory,
            LEASE,
            self.lease_identity,
            FileType::RegularFile,
        )?;
        if identity(self.lease.file())? != self.lease_identity {
            return Err(invalid("The held receive lease changed identity."));
        }
        Ok(())
    }

    fn record_binding(&self, name: &str, record: &Record) -> io::Result<()> {
        if record.scope != self.identity
            || record.launch != self.launch
            || name != format!("{}.json", record.original.name)
        {
            return Err(invalid("The record belongs to another scope or attempt."));
        }
        Ok(())
    }

    /// Retained data prevents empty cleanup. Disposed records may be removed
    /// only by their exact validated identities, never by walking a tree.
    pub(super) fn cleanup_empty(&self) -> io::Result<()> {
        self.cleanup_empty_with(unlink_entry)
    }

    fn cleanup_empty_with(
        &self,
        mut unlink: impl FnMut(&File, &str, AtFlags) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut removed = self.cleanup.lock().map_err(poisoned)?;
        if private(&self.directory, 0o700)?.uid() != self.uid
            || identity(&self.directory)? != self.identity
            || private(&self.records, 0o700)?.uid() != self.uid
            || identity(&self.records)? != self.records_identity
        {
            return Err(invalid(
                "The held recovery cleanup scope changed identity or owner.",
            ));
        }
        if !removed.lease_removed && self.lease.file().metadata()?.nlink() != 0 {
            named(
                &self.directory,
                LEASE,
                self.lease_identity,
                FileType::RegularFile,
            )?;
        }
        if !removed.records_removed {
            let records_linked = self.records.metadata()?.nlink() != 0;
            if records_linked {
                named(
                    &self.directory,
                    RECORDS,
                    self.records_identity,
                    FileType::Directory,
                )?;
            }
            for anchor in &mut removed.records {
                anchor.retire(&self.records, &mut unlink)?;
            }
            if records_linked {
                for_each_utf8_entry(
                    &self.records,
                    "An unknown recovery record is retained.",
                    |name| {
                        if removed.records.iter().any(|anchor| anchor.name == name) {
                            // A directory iterator can still report a removed entry.
                            // A new entry at that old name cannot be re-adopted.
                            match statat(&self.records, name, AtFlags::SYMLINK_NOFOLLOW) {
                                Err(rustix::io::Errno::NOENT) => return Ok(()),
                                Err(error) => return Err(error.into()),
                                Ok(_) => {
                                    return Err(invalid(
                                        "A retired recovery record name was reused.",
                                    ))
                                }
                            }
                        }
                        let (file, record) = read_record(&self.records, name, self.uid)?;
                        self.record_binding(name, &record)?;
                        if !matches!(
                            record.disposition,
                            Disposition::Discarded | Disposition::Published { .. }
                        ) {
                            return Err(invalid("Received data still has a recovery disposition."));
                        }
                        removed.records.push(CleanupAnchor {
                            name: name.into(),
                            identity: identity(&file)?,
                            kind: FileType::RegularFile,
                            file: Some(file),
                            retired: false,
                        });
                        removed
                            .records
                            .last_mut()
                            .expect("anchor installed before unlink")
                            .retire(&self.records, &mut unlink)
                    },
                )?;
            }
            self.records.sync_all()?;
            retire_entry(
                &self.directory,
                RECORDS,
                &self.records,
                self.records_identity,
                FileType::Directory,
                &mut unlink,
            )?;
            removed.records_removed = true;
        }
        if !removed.lease_removed {
            retire_entry(
                &self.directory,
                LEASE,
                self.lease.file(),
                self.lease_identity,
                FileType::RegularFile,
                &mut unlink,
            )?;
            removed.lease_removed = true;
        }
        self.directory.sync_all()
    }

    pub(super) fn handoff(&self) -> io::Result<RecoveryHandoff> {
        self.verify()?;
        verify_only_entries(
            &self.directory,
            &[b"root", b"custody", b"custody.lock"],
            "Unexpected scope storage prevents a custody handoff.",
        )?;
        let root = directory_at(&self.directory, "root", 0o500, self.uid)?;
        verify_only_entries(
            &root,
            &[b"staging"],
            "Unexpected provider-root data prevents a custody handoff.",
        )?;
        let mut records = 0usize;
        let mut stages = Vec::new();
        let mut expected = BTreeMap::new();
        let mut staging = None;
        for_each_utf8_entry(
            &self.records,
            "An unknown record prevents a durable handoff.",
            |name| {
                let (_, record) = read_record(&self.records, name, self.uid)?;
                self.record_binding(name, &record)?;
                if matches!(record.disposition, Disposition::Retained) {
                    let closed = record.closed.as_ref().ok_or_else(|| {
                        invalid("Writer closure is unproven for an admitted stage.")
                    })?;
                    let id = record.stage.as_ref().ok_or_else(|| {
                        invalid("The exact reducer stage lease has not been recorded.")
                    })?;
                    if record.retention.as_ref().is_some_and(|copy| !copy.complete) {
                        return Err(invalid("A recovery copy has not finished."));
                    }
                    let location = record.active_location();
                    let stage = reopen(self, &record, location)?;
                    if staging.is_none() {
                        staging = Some(stage.parent.try_clone()?);
                    }
                    expected.insert(
                        location.name.clone(),
                        (location.directory, Some(location.payload)),
                    );
                    if location != &record.original {
                        expected.insert(
                            record.original.name.clone(),
                            (record.original.directory, None),
                        );
                    }
                    if stage.file.metadata()?.len() != closed.bytes {
                        return Err(invalid("The retained byte count changed."));
                    }
                    stage.sync_all()?;
                    stages.push(DurableStage {
                        launch: record.launch,
                        scope: self.identity,
                        record: name.into(),
                        identity: location.payload,
                        bytes: closed.bytes,
                        stage: Some(id.clone()),
                        transfer: record.offer.transfer.clone(),
                        completeness: Completeness::Unconfirmed {
                            reason: closed.reason.clone(),
                        },
                    });
                } else if matches!(record.disposition, Disposition::Discarding) {
                    return Err(invalid("Discard cleanup is not yet settled."));
                }
                records += 1;
                Ok(())
            },
        )?;
        let staging = staging.ok_or_else(|| {
            invalid("No retained data requires a custody handoff; finish empty cleanup.")
        })?;
        for_each_utf8_entry(
            &staging,
            "An unknown private stage prevents handoff.",
            |name| {
                let (directory_identity, payload) = expected.get(name).ok_or_else(|| {
                    invalid("An unrecorded stage is retained without claiming handoff.")
                })?;
                named(&staging, name, *directory_identity, FileType::Directory)?;
                let directory = directory_at(&staging, name, 0o700, self.uid)?;
                for child in Dir::read_from(&directory)? {
                    let child = child?;
                    if matches!(child.file_name().to_bytes(), b"." | b"..") {
                        continue;
                    }
                    if child.file_name().to_bytes() != b"payload" || payload.is_none() {
                        return Err(invalid(
                            "Unexpected private data is retained without claiming handoff.",
                        ));
                    }
                    named(
                        &directory,
                        PAYLOAD,
                        payload.expect("checked payload"),
                        FileType::RegularFile,
                    )?;
                }
                Ok(())
            },
        )?;
        self.records.sync_all()?;
        self.directory.sync_all()?;
        Ok(RecoveryHandoff {
            launch: self.launch,
            scope: self.identity,
            records,
            stages,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecoveryHandoff {
    pub launch: RequestId,
    pub scope: FileIdentity,
    pub records: usize,
    stages: Vec<DurableStage>,
}
impl RecoveryHandoff {
    pub(super) fn stages(&self) -> &[DurableStage] {
        &self.stages
    }
}

struct TicketState {
    committed: Option<(Record, FileIdentity)>,
    // A sync may fail after rename. Retain both expected possibilities until
    // an exact read+sync reconciles it, rather than overwriting an unknown file.
    pending: Option<Record>,
    cleanup_directories: Vec<CleanupAnchor>,
}
struct TicketInner {
    scope: Arc<RecoveryScope>,
    name: String,
    initial: Record,
    state: Mutex<TicketState>,
}
#[derive(Clone)]
pub(super) struct Ticket(Arc<TicketInner>);

impl Ticket {
    fn new(
        scope: Arc<RecoveryScope>,
        name: String,
        initial: Record,
        committed: Option<(Record, FileIdentity)>,
    ) -> Self {
        Self(Arc::new(TicketInner {
            scope,
            name,
            initial,
            state: Mutex::new(TicketState {
                committed,
                pending: None,
                cleanup_directories: Vec::new(),
            }),
        }))
    }

    pub(super) fn bind_stage(&self, stage: &StageId) -> io::Result<()> {
        let mut record = self.current()?;
        let payload = if self.0.scope.orphan {
            record.active_location().payload
        } else {
            record.original.payload
        };
        if stage.lease == 0
            || stage.device != payload.device
            || stage.inode != payload.inode
            || record
                .closed
                .as_ref()
                .is_none_or(|closed| closed.bytes != stage.bytes)
            || (!self.0.scope.orphan && record.stage.as_ref().is_some_and(|old| old != stage))
        {
            return Err(invalid("Another retained stage owns this recovery lease."));
        }
        record.stage = Some(stage.clone());
        self.store(record)
    }

    pub(super) fn durable_original(&self, stage: &ReceiveStage) -> io::Result<RetentionProgress> {
        let record = self.current()?;
        if record.retention.as_ref().is_some_and(|copy| !copy.complete)
            || *record.active_location() != stage.location()
        {
            return Err(invalid("This receipt requires a completed retained copy."));
        }
        Ok(RetentionProgress::Durable(Box::new(self.receipt()?)))
    }

    pub(super) fn cleanup_other_locations(
        &self,
        parent: &File,
        primary: &Location,
        copy: Option<&RetentionCopy>,
    ) -> io::Result<()> {
        self.cleanup_other_locations_with(parent, primary, copy, unlink_entry)
    }

    fn cleanup_other_locations_with(
        &self,
        parent: &File,
        primary: &Location,
        copy: Option<&RetentionCopy>,
        mut unlink: impl FnMut(&File, &str, AtFlags) -> io::Result<()>,
    ) -> io::Result<()> {
        let record = self.current()?;
        if private(parent, 0o700)?.uid() != self.0.scope.uid || identity(parent)? != record.staging
        {
            return Err(invalid(
                "The held alternate-stage parent changed identity or owner.",
            ));
        }
        let mut state = self.0.state.lock().map_err(poisoned)?;
        for location in std::iter::once(&record.original)
            .chain(record.retention.as_ref().map(|copy| &copy.location))
        {
            if location == primary {
                continue;
            }
            if let Some(copy) = copy {
                if copy.location()? == *location {
                    // NewFile retains this same directory through shared cleanup.
                    // Do not replace that actual proof with pathname absence or
                    // duplicate its held descriptor just to acknowledge retirement.
                    location
                        .directory
                        .retired(copy.reservation.stage_directory(), FileType::Directory)?;
                    continue;
                }
            }
            let index = match state.cleanup_directories.iter().position(|anchor| {
                anchor.name == location.name && anchor.identity == location.directory
            }) {
                Some(index) => index,
                None => {
                    let file = directory_at(parent, &location.name, 0o700, self.0.scope.uid)
                        .map_err(|error| {
                            if error.kind() == io::ErrorKind::NotFound {
                                invalid("An absent alternate stage has no held retirement proof.")
                            } else {
                                error
                            }
                        })?;
                    if identity(&file)? != location.directory {
                        return Err(invalid("The alternate recovery stage changed identity."));
                    }
                    state.cleanup_directories.push(CleanupAnchor {
                        name: location.name.clone(),
                        identity: location.directory,
                        kind: FileType::Directory,
                        file: Some(file),
                        retired: false,
                    });
                    state.cleanup_directories.len() - 1
                }
            };
            state.cleanup_directories[index].retire(parent, &mut unlink)?;
        }
        parent.sync_all()
    }
    pub(super) fn ensure_admitted(&self) -> io::Result<()> {
        self.ensure_admitted_with(Self::reconcile)
    }

    fn ensure_admitted_with(
        &self,
        reconcile: impl FnOnce(&Self, &mut TicketState) -> io::Result<()>,
    ) -> io::Result<()> {
        // Existing or uncertain metadata must never be reset to admission.
        // Only a reconciled, never-committed ticket may initialize that record.
        let mut state = self.0.state.lock().map_err(poisoned)?;
        reconcile(self, &mut state)?;
        if state.committed.is_some() {
            return Ok(());
        }
        self.store_reconciled(&mut state, self.0.initial.clone())
    }
    fn current(&self) -> io::Result<Record> {
        let mut state = self.0.state.lock().map_err(poisoned)?;
        self.reconcile(&mut state)?;
        state
            .committed
            .as_ref()
            .map(|(record, _)| record.clone())
            .ok_or_else(|| invalid("The stage has no durable custody record."))
    }

    fn reconcile(&self, state: &mut TicketState) -> io::Result<()> {
        self.0.scope.verify()?;
        let found = match read_record(&self.0.scope.records, &self.0.name, self.0.scope.uid) {
            Ok(value) => Some(value),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        match found {
            Some((file, record)) if state.pending.as_ref() == Some(&record) => {
                file.sync_all()?;
                self.0.scope.records.sync_all()?;
                state.committed = Some((record, identity(&file)?));
                state.pending = None;
                Ok(())
            }
            Some((file, record))
                if state.committed.as_ref().is_some_and(|(old, id)| {
                    old == &record && identity(&file).ok() == Some(*id)
                }) =>
            {
                state.pending = None;
                Ok(())
            }
            None if state.committed.is_none() => {
                state.pending = None;
                Ok(())
            }
            _ => Err(invalid(
                "The custody metadata changed; it is retained without replacement.",
            )),
        }
    }

    fn store(&self, record: Record) -> io::Result<()> {
        let mut state = self.0.state.lock().map_err(poisoned)?;
        self.reconcile(&mut state)?;
        self.store_reconciled(&mut state, record)
    }

    fn store_reconciled(&self, state: &mut TicketState, record: Record) -> io::Result<()> {
        let bytes = saved::to_bytes(&record).map_err(invalid)?;
        state.pending = Some(record);
        let path = held_path(&self.0.scope.records).join(&self.0.name);
        let mut replacement = Replacing::create(path)?;
        replacement
            .file()
            .set_permissions(Permissions::from_mode(0o600))?;
        replacement.write_all(&bytes)?;
        replacement.commit_synced_with_permissions(Permissions::from_mode(0o600))?;
        self.reconcile(state)
    }

    /// Nonblocking consumption of the successful storage worker's sealed
    /// checkpoint. No record read or sync belongs in the Agent dispatch loop.
    pub(super) fn matches_cached(
        &self,
        stage: &ReceiveStage,
        destination: &Destination,
    ) -> io::Result<()> {
        let state = self
            .0
            .state
            .try_lock()
            .map_err(|_| invalid("Custody checkpoint work is still in flight."))?;
        if state.pending.is_some() {
            return Err(invalid("The custody checkpoint has not settled."));
        }
        let record = &state
            .committed
            .as_ref()
            .ok_or_else(|| invalid("The stage has no durable checkpoint."))?
            .0;
        if &record.destination != destination
            || self.0.scope.orphan
            || record.closed.is_some()
            || record.launch != stage.launch_id()
            || record.offer != *stage.offer()
            || record.original != stage.location()
            || !matches!(record.disposition, Disposition::Retained)
        {
            return Err(invalid(
                "The durable custody belongs to another receive attempt.",
            ));
        }
        Ok(())
    }

    pub(super) fn closed(&self, stage: &ClosedStage) -> io::Result<()> {
        let mut record = self.current()?;
        if record.offer != *stage.offer()
            || (record.original.payload != stage.identity()
                && !record
                    .retention
                    .as_ref()
                    .is_some_and(|copy| copy.location.payload == stage.identity()))
        {
            return Err(invalid("The close receipt belongs to other received data."));
        }
        let witness = match &stage.closure {
            ClosureEvidence::ProviderReaped { status } => CloseWitness::Reaped {
                status: status.into_raw(),
            },
            ClosureEvidence::AuthorizedTerminal {
                authorization_serial,
                failed,
            } => CloseWitness::Terminal {
                authorization_serial: *authorization_serial,
                failed: *failed,
            },
            ClosureEvidence::RecoveredCustody { .. }
                if record.closed.is_some() && self.0.scope.orphan =>
            {
                let old = record.closed.as_mut().expect("closed record checked");
                old.bytes = stage.bytes;
                old.reason = stage.completeness.reason.clone();
                if record.stage.as_ref().is_some_and(|id| {
                    id.device != stage.identity().device
                        || id.inode != stage.identity().inode
                        || id.bytes != stage.bytes
                }) {
                    record.stage = None;
                }
                if let Some(copy) = &mut record.retention {
                    copy.complete = true;
                }
                return self.store(record);
            }
            _ => {
                return Err(invalid(
                    "This reservation has no received-data close witness.",
                ))
            }
        };
        let closed = Closed {
            bytes: stage.bytes,
            reason: stage.completeness.reason.clone(),
            witness,
        };
        if record.closed.as_ref().is_some_and(|old| old != &closed) {
            return Err(invalid("The stage already has a different close receipt."));
        }
        record.closed = Some(closed);
        self.store(record)
    }

    pub(super) fn discarding(&self) -> io::Result<()> {
        let mut record = self.current()?;
        if matches!(
            record.disposition,
            Disposition::Discarded | Disposition::Published { .. }
        ) {
            return Ok(());
        }
        record.disposition = Disposition::Discarding;
        self.store(record)
    }

    pub(super) fn disposed(&self, receipt: Option<&Published>) -> io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let mut record = self.current()?;
        record.disposition = match receipt {
            Some(receipt) => Disposition::Published {
                directory: receipt.directory.into(),
                name: receipt.target_name.as_bytes().to_vec(),
                file: receipt.file.into(),
                bytes: receipt.bytes,
            },
            None => Disposition::Discarded,
        };
        self.store(record)
    }

    fn retention(&self, location: Location, complete: bool) -> io::Result<()> {
        let mut record = self.current()?;
        if record.closed.is_none() {
            return Err(invalid("A live receive cannot become a recovery copy."));
        }
        record.retention = Some(Retention { location, complete });
        self.store(record)
    }

    fn receipt(&self) -> io::Result<DurableStage> {
        let record = self.current()?;
        if record.retention.as_ref().is_some_and(|copy| !copy.complete) || record.stage.is_none() {
            return Err(invalid(
                "Retention lacks a complete copy or exact stage lease.",
            ));
        }
        let identity = record.active_location().payload;
        let closed = record
            .closed
            .ok_or_else(|| invalid("Writer closure is not durable."))?;
        Ok(DurableStage {
            launch: record.launch,
            scope: self.0.scope.identity,
            record: self.0.name.clone(),
            identity,
            bytes: closed.bytes,
            stage: record.stage,
            transfer: record.offer.transfer,
            completeness: Completeness::Unconfirmed {
                reason: closed.reason,
            },
        })
    }
}

/// Opaque evidence of a successful retention step, not filename authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DurableStage {
    launch: RequestId,
    scope: FileIdentity,
    record: String,
    identity: FileIdentity,
    bytes: u64,
    stage: Option<StageId>,
    transfer: TransferId,
    completeness: Completeness,
}
impl DurableStage {
    pub(super) fn receipt(
        &self,
        transfer: &TransferId,
        data: &ReceivedData,
    ) -> io::Result<RetainedDataReceipt> {
        if &self.transfer != transfer
            || self.stage.as_ref() != Some(&data.stage)
            || self.completeness != data.completeness
            || self.bytes != data.stage.bytes
        {
            return Err(invalid(
                "The durable custody receipt belongs to other received data.",
            ));
        }
        Ok(RetainedDataReceipt {
            transfer: transfer.clone(),
            data: data.clone(),
            recovery: RecoveryId {
                launch: self.launch,
                scope_device: self.scope.device,
                scope_inode: self.scope.inode,
                record: self.record.clone(),
                payload_device: self.identity.device,
                payload_inode: self.identity.inode,
                bytes: self.bytes,
            },
        })
    }
    #[cfg(test)]
    pub(super) fn identity(&self) -> FileIdentity {
        self.identity
    }
    #[cfg(test)]
    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }
    #[cfg(test)]
    pub(super) fn stage_id(&self) -> Option<&StageId> {
        self.stage.as_ref()
    }
}
pub(super) enum RetentionProgress {
    Pending {
        #[cfg(test)]
        copied: u64,
    },
    Durable(Box<DurableStage>),
}

pub(super) struct RetentionCopy {
    reservation: NewFile,
    copied: u64,
    checkpointed: bool,
}

impl RetentionCopy {
    pub(super) fn reserve(parent: &File) -> io::Result<Self> {
        Ok(Self {
            reservation: PublishDirectory::from_file(parent.try_clone()?)?.stage()?,
            copied: 0,
            checkpointed: false,
        })
    }
    fn location(&self) -> io::Result<Location> {
        Ok(Location {
            name: self
                .reservation
                .stage_directory_name()
                .to_str()
                .ok_or_else(|| invalid("The retained copy has no representable private name."))?
                .into(),
            directory: self.reservation.stage_identity().into(),
            payload: self.reservation.file_identity().into(),
        })
    }
    fn verify(&self, parent: &File) -> io::Result<()> {
        let location = self.location()?;
        named(
            parent,
            &location.name,
            location.directory,
            FileType::Directory,
        )?;
        let directory = self.reservation.stage_directory();
        let uid = private(directory, 0o700)?.uid();
        let metadata = self.reservation.file().metadata()?;
        if !metadata.is_file()
            || metadata.uid() != uid
            || metadata.mode() & 0o7777 != 0o600
            || metadata.nlink() != 1
            || identity(self.reservation.file())? != location.payload
        {
            return Err(invalid("The retained copy changed identity or ownership."));
        }
        named(directory, PAYLOAD, location.payload, FileType::RegularFile)
    }
    pub(super) fn step(
        &mut self,
        source: &File,
        bytes: u64,
        ticket: &Ticket,
        parent: &File,
    ) -> io::Result<RetentionProgress> {
        self.verify(parent)?;
        if !self.checkpointed {
            self.reservation.stage_directory().sync_all()?;
            parent.sync_all()?;
            ticket.retention(self.location()?, false)?;
            self.checkpointed = true;
        }
        if self.copied > bytes
            || source.metadata()?.len() != bytes
            || self.reservation.file().metadata()?.len() > bytes
        {
            return Err(invalid(
                "The closed source or its copy changed length during retention.",
            ));
        }
        let mut buffer = [0u8; COPY_BYTES];
        let wanted = usize::try_from((bytes - self.copied).min(COPY_BYTES as u64))
            .map_err(io::Error::other)?;
        if wanted != 0 {
            let count = source.read_at(&mut buffer[..wanted], self.copied)?;
            if count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "The received source ended during retention.",
                ));
            }
            self.reservation
                .file()
                .write_all_at(&buffer[..count], self.copied)?;
            self.copied += count as u64;
        }
        if self.copied != bytes {
            return Ok(RetentionProgress::Pending {
                #[cfg(test)]
                copied: self.copied,
            });
        }
        self.reservation.file().sync_all()?;
        self.reservation.stage_directory().sync_all()?;
        parent.sync_all()?;
        self.verify(parent)?;
        if self.reservation.file().metadata()?.len() != bytes {
            return Err(invalid("The retained copy changed length."));
        }
        ticket.retention(self.location()?, true)?;
        Ok(RetentionProgress::Durable(Box::new(ticket.receipt()?)))
    }
    pub(super) fn discard(&mut self) -> io::Result<()> {
        self.reservation.discard()
    }
}

pub(super) struct Scan {
    pub scopes: Vec<RecoveredScope>,
    pub notices: Vec<String>,
    binding: Option<ScanBinding>,
}

struct ScanBinding {
    scan: RequestId,
    inventory: recovered::Inventory,
    rows: Vec<ReleaseBinding>,
}
struct ReleaseBinding {
    entry: recovered::Entry,
    initial: Record,
    location: Location,
}

impl Scan {
    /// Stable descriptive labels assigned by this native scan, not restored
    /// transport/consent/destination authority. No filesystem operation here.
    pub(super) fn inventory(&mut self, scan: RequestId) -> io::Result<recovered::Inventory> {
        if let Some(binding) = &self.binding {
            return if binding
                .inventory
                .entries
                .iter()
                .all(|entry| entry.id.scan == scan)
                && binding.scan == scan
            {
                Ok(binding.inventory.clone())
            } else {
                Err(invalid(
                    "This native inventory already belongs to another scan.",
                ))
            };
        }
        if !scan.valid() {
            return Err(invalid("The recovery scan has no valid identity."));
        }
        let mut inventory = recovered::Inventory {
            entries: Vec::new(),
            notices: self.notices.clone(),
        };
        let mut rows = Vec::new();
        let mut serial = 0u64;
        for scope in &mut self.scopes {
            inventory.notices.extend(scope.notices.iter().cloned());
            for row in &mut scope.entries {
                serial = serial
                    .checked_add(1)
                    .ok_or_else(|| invalid("Recovery row identity space is exhausted."))?;
                let id = recovered::Id { scan, serial };
                let entry = row.descriptor().entry(id)?;
                row.inventory_id = Some(id);
                rows.push(ReleaseBinding {
                    entry: entry.clone(),
                    initial: row.record.clone(),
                    location: row.stage.location.clone(),
                });
                inventory.entries.push(entry);
            }
        }
        self.binding = Some(ScanBinding {
            inventory: inventory.clone(),
            rows,
            scan,
        });
        Ok(inventory)
    }

    /// Retain the scanner and ALL actual row capabilities before any worker
    /// spawn. A failed batch check drops none of them, including unlinked data.
    pub(super) fn prepare_release(
        self,
        rows: Vec<ReleaseRow>,
        retained: Vec<recovered::Id>,
    ) -> ScanRelease {
        ScanRelease(Arc::new(Mutex::new(ReleaseJob {
            resources: Some(ReleaseResources { scan: self, rows }),
            expected: retained,
            receipt: None,
            status: NativeWorkStatus::Pending,
        })))
    }
}
pub(super) struct RecoveredScope {
    scope: Arc<RecoveryScope>,
    pub entries: Vec<Recovered>,
    pub notices: Vec<String>,
}
pub(super) struct Recovered {
    ticket: Ticket,
    stage: Reopened,
    record: Record,
    interrupted_copy: bool,
    bytes: u64,
    inventory_id: Option<recovered::Id>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecoveredState {
    ClosureUnproven,
    ClosedUnconfirmed { bytes: u64, reason: String },
}

/// A read-only observation. Its labels confer no file, old transport, consent
/// or destination authority; disposition still needs the actual held row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecoveredDescriptor {
    pub record: RecoveryId,
    pub origin: IncomingOffer,
    pub historical_destination: Destination,
    pub original_stage: Option<StageId>,
    pub state: RecoveredState,
}
impl RecoveredDescriptor {
    pub(super) fn entry(&self, id: recovered::Id) -> io::Result<recovered::Entry> {
        if !id.scan.valid() || id.serial == 0 {
            return Err(invalid("The recovered row has no fresh scan identity."));
        }
        let data = match &self.state {
            RecoveredState::ClosureUnproven => recovered::Data::ClosureUnproven {
                observed_bytes: self.record.bytes,
            },
            RecoveredState::ClosedUnconfirmed { bytes, reason } => {
                recovered::Data::Closed(ReceivedData {
                    stage: StageId {
                        lease: id.serial,
                        device: self.record.payload_device,
                        inode: self.record.payload_inode,
                        bytes: *bytes,
                    },
                    completeness: Completeness::Unconfirmed {
                        reason: reason.clone(),
                    },
                })
            }
        };
        Ok(recovered::Entry {
            id,
            record: self.record.clone(),
            origin: self.origin.clone(),
            historical_destination: self.historical_destination.clone(),
            data,
        })
    }
}

impl Recovered {
    pub(super) fn inventory_id(&self) -> Option<recovered::Id> {
        self.inventory_id
    }
    pub(super) fn descriptor(&self) -> RecoveredDescriptor {
        RecoveredDescriptor {
            record: RecoveryId {
                launch: self.record.launch,
                scope_device: self.ticket.0.scope.identity.device,
                scope_inode: self.ticket.0.scope.identity.inode,
                record: self.ticket.0.name.clone(),
                payload_device: self.stage.location.payload.device,
                payload_inode: self.stage.location.payload.inode,
                bytes: self.bytes,
            },
            origin: self.record.offer.clone(),
            historical_destination: self.record.destination.clone(),
            original_stage: self.record.stage.clone(),
            state: self.state(),
        }
    }
    #[cfg(test)]
    pub(super) fn historical_offer(&self) -> &IncomingOffer {
        &self.record.offer
    }
    #[cfg(test)]
    pub(super) fn historical_destination(&self) -> &Destination {
        &self.record.destination
    }
    pub(super) fn state(&self) -> RecoveredState {
        match &self.record.closed {
            None => RecoveredState::ClosureUnproven,
            Some(closed) => RecoveredState::ClosedUnconfirmed {
                bytes: self.bytes,
                reason: if self.interrupted_copy {
                    "Only an interrupted private retention copy was recovered; its contents may be a prefix of the received data.".into()
                } else {
                    closed.reason.clone()
                },
            },
        }
    }
    /// No old destination or consent is reconstructed. A fresh held directory
    /// and explicit Save/Discard are required by the controller.
    pub(super) fn into_closed(self) -> Result<ClosedStage, Box<Self>> {
        if self.record.closed.is_none() {
            return Err(Box::new(self));
        }
        Ok(ClosedStage::from_recovery(self))
    }
    pub(super) fn into_parts(
        self,
    ) -> (
        Ticket,
        Reopened,
        IncomingOffer,
        RequestId,
        String,
        u64,
        String,
    ) {
        let RecoveredState::ClosedUnconfirmed { reason, .. } = self.state() else {
            panic!("closed recovery checked");
        };
        (
            self.ticket.clone(),
            self.stage,
            self.record.offer,
            self.record.launch,
            self.ticket.0.name.clone(),
            self.bytes,
            reason,
        )
    }
}

/// Returned only after the controller's storage/result slots have finished.
/// Labels alone cannot substitute for either original held row capability.
pub(super) enum ReleaseRow {
    Quarantined {
        id: recovered::Id,
        source: Recovered,
    },
    Closed {
        id: recovered::Id,
        source: ClosedStage,
    },
}
impl ReleaseRow {
    fn id(&self) -> recovered::Id {
        match self {
            Self::Quarantined { id, .. } | Self::Closed { id, .. } => *id,
        }
    }
    fn ticket(&self) -> io::Result<&Ticket> {
        match self {
            Self::Quarantined { source, .. } => Ok(&source.ticket),
            Self::Closed { source, .. } => source
                .recovery_ticket()
                .ok_or_else(|| invalid("The recovered stage lost its exact custody ticket.")),
        }
    }
    fn payload(&self) -> &File {
        match self {
            Self::Quarantined { source, .. } => &source.stage.file,
            Self::Closed { source, .. } => source.payload(),
        }
    }
}

#[derive(Clone)]
pub(super) struct ScanRelease(Arc<Mutex<ReleaseJob>>);
struct ReleaseJob {
    resources: Option<ReleaseResources>,
    expected: Vec<recovered::Id>,
    receipt: Option<recovered::Released>,
    status: NativeWorkStatus,
}
struct ReleaseResources {
    rows: Vec<ReleaseRow>,
    scan: Scan,
}
impl NativeWorkJob for ReleaseJob {
    fn status(&self) -> &NativeWorkStatus {
        &self.status
    }
    fn status_mut(&mut self) -> &mut NativeWorkStatus {
        &mut self.status
    }
}
impl ScanRelease {
    #[cfg(test)]
    pub(super) fn status(&self) -> NativeWorkStatus {
        super::owned_provider::work_status(
            &self.0,
            "The retained recovery-release worker needs retry.",
        )
    }
    /// Worker only. Keep ALL resources in the retained job until the complete
    /// batch has passed; a local partial-success vector must never lose data.
    pub(super) fn run(&self) -> Result<(), String> {
        run_work_job(&self.0, |job| -> io::Result<()> {
            let receipt = job
                .resources
                .as_ref()
                .ok_or_else(|| invalid("The recovery-release resources are missing."))?
                .verify(&job.expected)?;
            // No fallible operation follows verification. Drop actual row
            // FDs, tickets, scope locks and anchors before publishing Ready.
            drop(job.resources.take());
            job.receipt = Some(receipt);
            Ok(())
        })
    }
    /// Actor-only acceptance; the worker already dropped its native leases.
    pub(super) fn receipt(&self) -> Result<recovered::Released, String> {
        let mut job = self
            .0
            .try_lock()
            .map_err(|_| "Recovery release is still working or needs retry.".to_owned())?;
        if !matches!(
            job.status,
            NativeWorkStatus::Ready | NativeWorkStatus::Taken
        ) || job.resources.is_some()
        {
            return Err("No completed native recovery-release receipt is available.".into());
        }
        let receipt = job
            .receipt
            .clone()
            .ok_or("The release worker has no actual receipt.")?;
        job.status = NativeWorkStatus::Taken;
        Ok(receipt)
    }
}

impl ReleaseResources {
    fn verify(&self, expected: &[recovered::Id]) -> io::Result<recovered::Released> {
        let binding = self
            .scan
            .binding
            .as_ref()
            .ok_or_else(|| invalid("The scan has no native-bound inventory."))?;
        if self
            .scan
            .scopes
            .iter()
            .any(|scope| !scope.entries.is_empty())
        {
            return Err(invalid(
                "Every original recovery row must enter the release job.",
            ));
        }
        let rows: BTreeMap<_, _> = self.rows.iter().map(|row| (row.id(), row)).collect();
        if rows.len() != self.rows.len() || rows.len() != binding.rows.len() {
            return Err(invalid(
                "The release job does not own every exact inventory row.",
            ));
        }
        let mut retained = BTreeSet::new();
        let mut scope_tickets = BTreeMap::<(u64, u64), usize>::new();
        for bound in &binding.rows {
            let row = rows
                .get(&bound.entry.id)
                .ok_or_else(|| invalid("An exact native inventory row is missing."))?;
            let ticket = row.ticket()?;
            let scope = &ticket.0.scope;
            if Arc::strong_count(&ticket.0) != 1 {
                return Err(invalid(
                    "A storage job or result slot still holds this row ticket.",
                ));
            }
            let anchor = self
                .scan
                .scopes
                .iter()
                .find(|anchor| Arc::ptr_eq(&anchor.scope, scope))
                .ok_or_else(|| invalid("Another native scan owns this row scope."))?;
            if anchor.scope.launch != bound.initial.launch
                || scope.identity != bound.initial.scope
                || ticket.0.name != bound.entry.record.record
            {
                return Err(invalid(
                    "The recovered row belongs to another exact custody record.",
                ));
            }
            *scope_tickets
                .entry((scope.identity.device, scope.identity.inode))
                .or_default() += 1;
            let current = ticket.current()?;
            if !current.same_binding(&bound.initial) {
                return Err(invalid(
                    "Historical recovery binding changed during disposition.",
                ));
            }
            let payload = FileIdentity {
                device: bound.entry.record.payload_device,
                inode: bound.entry.record.payload_inode,
            };
            if identity(row.payload())? != payload {
                return Err(invalid(
                    "The release row does not hold its original payload inode.",
                ));
            }
            match row {
                ReleaseRow::Quarantined { source, .. } => {
                    if source.inventory_id != Some(bound.entry.id)
                        || source.record != bound.initial
                        || !matches!(bound.entry.data, recovered::Data::ClosureUnproven { .. })
                        || current.closed.is_some()
                    {
                        return Err(invalid(
                            "A quarantined row cannot acquire fabricated closure.",
                        ));
                    }
                }
                ReleaseRow::Closed { source, .. } => {
                    if source.offer() != &bound.entry.origin
                        || source.bytes != bound.entry.record.bytes
                        || !matches!(&source.closure, ClosureEvidence::RecoveredCustody { record }
                            if record == &bound.entry.record.record)
                        || !matches!(&bound.entry.data, recovered::Data::Closed(data)
                        if data.completeness.eq(&Completeness::Unconfirmed {
                            reason: source.completeness.reason.clone()
                        }))
                    {
                        return Err(invalid(
                            "The closed recovery row has another exact receipt.",
                        ));
                    }
                }
            }
            match &current.disposition {
                Disposition::Retained | Disposition::Discarding
                    if current.disposition == bound.initial.disposition =>
                {
                    if matches!(row, ReleaseRow::Closed { source, .. }
                        if source.recovery_release_state().0 || source.recovery_release_state().1.is_some())
                    {
                        return Err(invalid(
                            "A committed disposition still needs exact metadata cleanup.",
                        ));
                    }
                    let location = current.active_location();
                    if location != &bound.location {
                        return Err(invalid("The selected recovery payload changed location."));
                    }
                    let named = reopen(scope, &current, location)?;
                    if matches!(bound.entry.data, recovered::Data::Closed(_))
                        && (named.file.metadata()?.len() != bound.entry.record.bytes
                            || row.payload().metadata()?.len() != bound.entry.record.bytes)
                    {
                        return Err(invalid("The closed retained payload changed byte count."));
                    }
                    named.sync_all()?;
                    retained.insert(bound.entry.id);
                }
                Disposition::Retained | Disposition::Discarding => {
                    return Err(invalid("Recovered discard cleanup remains unfinished."))
                }
                Disposition::Discarded | Disposition::Published { .. } => {
                    let ReleaseRow::Closed { source, .. } = row else {
                        return Err(invalid("Quarantined data cannot be disposed by a label."));
                    };
                    let (durable, published) = source.recovery_release_state();
                    if !durable || !current.disposition.matches_published(published) {
                        return Err(invalid(
                            "The disposition lacks its exact completed native receipt.",
                        ));
                    }
                }
            }
        }
        for anchor in &self.scan.scopes {
            let scope = &anchor.scope;
            scope.verify()?;
            let expected_count = 1 + scope_tickets
                .get(&(scope.identity.device, scope.identity.inode))
                .copied()
                .unwrap_or(0);
            if Arc::strong_count(scope) != expected_count {
                return Err(invalid(
                    "An unexpected native scope lease or worker still remains.",
                ));
            }
            scope.records.sync_all()?;
            scope.directory.sync_all()?;
        }
        let expected_set: BTreeSet<_> = expected.iter().copied().collect();
        if expected_set.len() != expected.len() || expected_set != retained {
            return Err(invalid(
                "The retained release set does not match actual native dispositions.",
            ));
        }
        Ok(recovered::Released {
            scan: binding.scan,
            retained: retained.into_iter().collect(),
        })
    }
}

pub(super) struct Reopened {
    pub parent: File,
    pub directory: File,
    pub file: File,
    pub location: Location,
}
impl Reopened {
    fn sync_all(&self) -> io::Result<()> {
        self.file.sync_all()?;
        self.directory.sync_all()?;
        self.parent.sync_all()
    }
}

/// Worker-only scan of the fixed Settings state directory, without activating
/// a provider. The returned scopes retain their actual exclusive leases.
pub(super) fn scan_fixed() -> io::Result<Scan> {
    let (_, base) = super::owned_provider::recovery_base()?;
    scan_orphans(&base)
}

/// The caller supplies the already verified fixed Settings OBEX base FD.
/// Unknown entries and unreadable metadata are retained, never rewritten.
pub(super) fn scan_orphans(base: &File) -> io::Result<Scan> {
    let uid = private(base, 0o700)?.uid();
    let mut scan = Scan {
        scopes: Vec::new(),
        notices: Vec::new(),
        binding: None,
    };
    scan_utf8_entries(
        base,
        &mut scan.notices,
        "An unknown OBEX scope entry is retained.",
        |name, notices| match recover_scope(base, name, uid) {
            Ok(Some(scope)) => scan.scopes.push(scope),
            Ok(None) => {}
            Err(error) => notices.push(format!("The OBEX scope {name} is retained: {error}")),
        },
    )?;
    Ok(scan)
}

fn recover_scope(base: &File, name: &str, uid: u32) -> io::Result<Option<RecoveredScope>> {
    let launch = scope_launch(name).ok_or_else(|| invalid("The scope name is unknown."))?;
    let directory = directory_at(base, name, 0o700, uid)?;
    let file = regular_at(&directory, LEASE, uid)?;
    let lease = match HeldLock::try_exclusive_for(file, PURPOSE)? {
        Ok(lease) => lease,
        Err(_) => return Ok(None),
    };
    // No record or payload is read until exclusion has actually been acquired.
    let records = directory_at(&directory, RECORDS, 0o700, uid)?;
    let scope = Arc::new(RecoveryScope {
        identity: identity(&directory)?,
        records_identity: identity(&records)?,
        lease_identity: identity(lease.file())?,
        directory,
        records,
        lease,
        launch,
        uid,
        cleanup: Mutex::new(ScopeCleanup::default()),
        orphan: true,
    });
    let mut recovered = RecoveredScope {
        scope: Arc::clone(&scope),
        entries: Vec::new(),
        notices: Vec::new(),
    };
    let mut known_stages = BTreeMap::new();
    scan_utf8_entries(
        &scope.records,
        &mut recovered.notices,
        "An unknown custody record is retained.",
        |name, notices| {
            let result = (|| {
                let (file, record) = read_record(&scope.records, name, uid)?;
                scope.record_binding(name, &record)?;
                known_stages.insert(record.original.name.clone(), record.original.directory);
                if let Some(copy) = &record.retention {
                    known_stages.insert(copy.location.name.clone(), copy.location.directory);
                }
                if !matches!(
                    record.disposition,
                    Disposition::Retained | Disposition::Discarding
                ) {
                    return Err(invalid(
                        "A prior disposition needs explicit reconciliation; no data was removed.",
                    ));
                }
                let stage = reopen(&scope, &record, record.active_location())?;
                let bytes = stage.file.metadata()?.len();
                let interrupted_copy = record.retention.as_ref().is_some_and(|copy| !copy.complete);
                if let Some(closed) = &record.closed {
                    if (interrupted_copy && bytes > closed.bytes)
                        || (!interrupted_copy && bytes != closed.bytes)
                    {
                        return Err(invalid("The closed recovery stage changed length."));
                    }
                }
                let committed = Some((record.clone(), identity(&file)?));
                let ticket =
                    Ticket::new(Arc::clone(&scope), name.into(), record.clone(), committed);
                Ok(Recovered {
                    ticket,
                    stage,
                    interrupted_copy,
                    record,
                    bytes,
                    inventory_id: None,
                })
            })();
            match result {
                Ok(entry) => recovered.entries.push(entry),
                Err(error) => notices.push(format!("Custody record {name} is retained: {error}")),
            }
        },
    )?;
    // Inventory unknown reservations only after acquiring the lease. A
    // malformed/missing record cannot justify deleting or adopting its bytes.
    let inspect = (|| -> io::Result<()> {
        let root = directory_at(&scope.directory, "root", 0o500, uid)?;
        let staging = directory_at(&root, "staging", 0o700, uid)?;
        for entry in Dir::read_from(&staging)? {
            let entry = entry?;
            if matches!(entry.file_name().to_bytes(), b"." | b"..") {
                continue;
            }
            let Ok(name) = entry.file_name().to_str() else {
                recovered
                    .notices
                    .push("An unknown private stage name is retained.".into());
                continue;
            };
            match known_stages.get(name) {
                Some(expected) => {
                    if let Err(error) = named(&staging, name, *expected, FileType::Directory) {
                        recovered
                            .notices
                            .push(format!("Private stage {name} is retained: {error}"));
                    }
                }
                None => recovered.notices.push(format!(
                    "Unrecorded private stage {name} is retained without adoption."
                )),
            }
        }
        Ok(())
    })();
    if let Err(error) = inspect {
        recovered.notices.push(format!(
            "The private stage inventory is incomplete: {error}"
        ));
    }
    Ok(Some(recovered))
}

fn reopen(scope: &RecoveryScope, record: &Record, location: &Location) -> io::Result<Reopened> {
    let root = directory_at(&scope.directory, "root", 0o500, scope.uid)?;
    if identity(&root)? != record.root {
        return Err(invalid("The recovery root changed identity."));
    }
    let parent = directory_at(&root, "staging", 0o700, scope.uid)?;
    if identity(&parent)? != record.staging {
        return Err(invalid("The staging directory changed identity."));
    }
    let directory = directory_at(&parent, &location.name, 0o700, scope.uid)?;
    if identity(&directory)? != location.directory {
        return Err(invalid("The private recovery stage changed identity."));
    }
    let file = regular_at(&directory, PAYLOAD, scope.uid)?;
    if identity(&file)? != location.payload {
        return Err(invalid("The recovery payload changed identity."));
    }
    Ok(Reopened {
        parent,
        directory,
        file,
        location: location.clone(),
    })
}

fn read_record(parent: &File, name: &str, uid: u32) -> io::Result<(File, Record)> {
    if !component(name) || !name.ends_with(".json") {
        return Err(invalid("The record name is unknown."));
    }
    let mut file = regular_at(parent, name, uid)?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; COPY_BYTES];
    loop {
        let count = file.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        bytes.try_reserve(count).map_err(io::Error::other)?;
        bytes.extend_from_slice(&chunk[..count]);
    }
    let record = saved::from_bytes(&bytes).map_err(|error| invalid(error.to_string()))?;
    Ok((file, record))
}

#[cfg(test)]
fn regular_new(parent: &File, name: &str) -> io::Result<File> {
    Ok(openat(
        parent,
        name,
        OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?
    .into())
}
fn regular_at(parent: &File, name: &str, uid: u32) -> io::Result<File> {
    let file: File = openat(
        parent,
        name,
        OFlags::RDWR | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into();
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.mode() & 0o7777 != 0o600
        || metadata.nlink() != 1
    {
        return Err(invalid(
            "A recovery entry is not an owned private regular file.",
        ));
    }
    Ok(file)
}
fn directory_at(parent: &File, name: &str, mode: u32, uid: u32) -> io::Result<File> {
    if !component(name) {
        return Err(invalid("A recovery directory name is not one component."));
    }
    let file: File = openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into();
    if private(&file, mode)?.uid() != uid {
        return Err(invalid("The recovery directory changed owner."));
    }
    Ok(file)
}
fn private(file: &File, mode: u32) -> io::Result<Metadata> {
    let metadata = file.metadata()?;
    if !metadata.is_dir() || metadata.mode() & 0o7777 != mode {
        return Err(invalid("The recovery directory is not private."));
    }
    Ok(metadata)
}
fn identity(file: &File) -> io::Result<FileIdentity> {
    let metadata = file.metadata()?;
    Ok(FileIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}
fn named(parent: &File, name: &str, expected: FileIdentity, kind: FileType) -> io::Result<()> {
    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if stat.st_dev != expected.device
        || stat.st_ino != expected.inode
        || FileType::from_raw_mode(stat.st_mode) != kind
    {
        return Err(invalid("A named recovery entry changed identity."));
    }
    Ok(())
}
fn held_path(file: &File) -> PathBuf {
    // descriptor-path: in-process every caller opens or lists this process's own held record
    // directory through it
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}
fn component(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}
pub(super) fn valid_destination(destination: &Destination) -> bool {
    destination.directory.lease != 0
        && destination.directory.inode != 0
        && valid_file_name(&destination.name)
}
fn scope_launch(name: &str) -> Option<RequestId> {
    let (owner, serial) = name.strip_prefix("obex-")?.split_once('-')?;
    let launch = RequestId {
        owner: u64::from_str_radix(owner, 16).ok()?,
        serial: u64::from_str_radix(serial, 16).ok()?,
    };
    launch.valid().then_some(launch)
}
fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}
fn poisoned<T>(_: std::sync::PoisonError<T>) -> io::Error {
    invalid("The retained recovery worker state needs reconciliation.")
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
