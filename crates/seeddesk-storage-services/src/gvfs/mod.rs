//! One account service, one writable FUSE bridge, one isolated GIO monitor.
use anyhow::Result;
use seeddesk_core::gvfs_protocol as wire;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
mod changes;
mod daemon_owner;
mod endpoint;
mod events;
mod exit_receipt;
mod imports;
mod lease_registry;
mod lifecycle;
mod local_pull;
mod model;
mod native;
mod native_change;
mod native_info;
mod native_pull;
mod native_stream;
mod projection;
mod requests;
mod runtime;
mod staging;
mod startup;
mod stream_probe;
mod tracker;
mod tracker_protocol;
mod unmount_receipt;
use events::{Command, Event};
use seeddesk_wait as mpsc;
use wire::*;

trait Host: Send + Sync {
    fn send(&self, command: Command) -> Result<(), Failure>;
    fn confirm_root(
        &self,
        advertised: Option<PathBuf>,
        bridge: &Bridge,
    ) -> Result<Option<PathBuf>, Failure>;
    fn prepare_import(
        &self,
        destination: &std::path::Path,
        directory: std::os::fd::OwnedFd,
    ) -> Result<runtime::Sink, Failure>;
    fn finish_import(
        &self,
        import: &Import,
        sink: &runtime::Sink,
        bytes: u64,
        total: Option<u64>,
    ) -> Result<(), Failure>;
    fn send_sink(&self, command: Command, sink: &std::os::fd::OwnedFd) -> Result<(), Failure>;
}
struct MountRecord {
    view: Mount,
    native_exported: bool,
    unmounting: bool,
    revoked: bool,
}
struct LeaseEndpoint(std::os::unix::net::UnixStream);
impl Drop for LeaseEndpoint {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}
#[derive(Clone)]
enum LeaseKey {
    Enumeration(u64),
    Listing(Handle),
    Reservation(Handle),
}
enum ReservedAttempt {
    Reserved(Arc<LeaseEndpoint>),
    Active {
        transport: Transport,
        uri: String,
        title: String,
        interactive: bool,
        mount: Handle,
    },
}
struct DeviceRecord {
    view: Device,
    facts: events::DeviceFacts,
}
enum Pending {
    Unmount {
        handle: Handle,
        reply: Option<mpsc::Sender<Option<Failure>>>,
    },
    Enumeration {
        object: ObjectRef,
        reply: mpsc::Sender<Enumeration>,
        lease: Option<Arc<LeaseEndpoint>>,
        abandoned: bool,
        /// The listing its first part opened, whose pages the caller now asks
        /// for. Gone from `listings` once the caller let go of it.
        listing: Option<Handle>,
    },
}
/// One listing and the caller standing at its end while it is still read.
struct Listing {
    object: ObjectRef,
    entries: Vec<Entry>,
    /// Nothing until the backend ended the listing.
    ended: Option<Completeness>,
    waiting: Option<(ListingCursor, mpsc::Sender<Enumeration>)>,
}
struct Service {
    host: Arc<dyn Host>,
    changed_signal: Arc<seeddesk_wait::Signal>,
    lease_signal: Arc<seeddesk_wait::Signal>,
    service: String,
    revision: u64,
    sequence: u64,
    ticket: u64,
    readiness: Readiness,
    native_receipt: lifecycle::Receipt,
    bridge: Option<Bridge>,
    devices: BTreeMap<String, DeviceRecord>,
    discovery: Completeness,
    mounts: BTreeMap<Handle, MountRecord>,
    imports: BTreeMap<Handle, Import>,
    preparing: BTreeMap<Handle, ObjectRef>,
    pending: BTreeMap<u64, Pending>,
    sinks: BTreeMap<Handle, Arc<runtime::Sink>>,
    listings: BTreeMap<Handle, Listing>,
    listing_leases: BTreeMap<Handle, Arc<LeaseEndpoint>>,
    attempts: BTreeMap<Handle, (Transport, String, String, bool, Handle)>,
    reserved_attempts: BTreeMap<Handle, ReservedAttempt>,
    released_failures: std::collections::BTreeSet<Handle>,
    changes: BTreeMap<u64, (Handle, mpsc::Sender<Option<Failure>>)>,
}
enum Effect {
    Confirm {
        handle: Handle,
        advertised: Option<PathBuf>,
        bridge: Bridge,
    },
    Finish {
        handle: Handle,
        import: Import,
        sink: Arc<runtime::Sink>,
    },
}
type Shared = Arc<Mutex<Service>>;
impl Service {
    fn new(service: String, host: Arc<dyn Host>, bridge: Option<Bridge>) -> Self {
        Self {
            host,
            changed_signal: Arc::new(seeddesk_wait::Signal::new()),
            lease_signal: Arc::new(seeddesk_wait::Signal::new()),
            service,
            revision: 0,
            sequence: 0,
            ticket: 0,
            readiness: Readiness::Starting,
            native_receipt: lifecycle::Receipt::default(),
            bridge,
            devices: BTreeMap::new(),
            discovery: Completeness::Partial { failure: None },
            mounts: BTreeMap::new(),
            imports: BTreeMap::new(),
            preparing: BTreeMap::new(),
            pending: BTreeMap::new(),
            sinks: BTreeMap::new(),
            listings: BTreeMap::new(),
            listing_leases: BTreeMap::new(),
            attempts: BTreeMap::new(),
            reserved_attempts: BTreeMap::new(),
            released_failures: std::collections::BTreeSet::new(),
            changes: BTreeMap::new(),
        }
    }
    fn identity(&mut self) -> Handle {
        self.sequence = self.sequence.checked_add(1).expect("GVfs epoch exhausted");
        Handle {
            service: self.service.clone(),
            id: uuid::Uuid::new_v4().simple().to_string(),
            epoch: self.sequence,
        }
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            service: self.service.clone(),
            revision: self.revision,
            readiness: self.readiness.clone(),
            bridge: self.bridge.clone(),
            devices: self.devices.values().map(|d| d.view.clone()).collect(),
            discovery: self.discovery.clone(),
            mounts: self
                .mounts
                .values()
                .filter(|m| !m.revoked)
                .map(|m| m.view.clone())
                .collect(),
            imports: self.imports.values().cloned().collect(),
        }
    }
    fn changed(&mut self) {
        self.revision = self
            .revision
            .checked_add(1)
            .expect("GVfs revision exhausted");
        self.changed_signal.notify();
    }
    fn reply(&self) -> Reply {
        Reply {
            snapshot: self.snapshot(),
            failure: None,
            mount: None,
            enumeration: None,
            import: None,
        }
    }
    fn metadata_fits(&self, reserve: usize) -> bool {
        serde_json::to_vec(&self.snapshot())
            .is_ok_and(|body| body.len().saturating_add(reserve) <= MAX_PACKET * 3 / 8)
    }
    fn mount(&self, handle: &Handle) -> Result<&MountRecord, Failure> {
        self.mounts
            .get(handle)
            .filter(|m| !m.revoked)
            .ok_or_else(stale)
    }
    fn ticket(&mut self) -> u64 {
        self.ticket = self.ticket.checked_add(1).expect("GVfs ticket exhausted");
        self.ticket
    }
    fn observed_leases(&self) -> Vec<(LeaseKey, Arc<LeaseEndpoint>)> {
        let mut leases = Vec::new();
        for (ticket, pending) in &self.pending {
            if let Pending::Enumeration {
                lease: Some(lease), ..
            } = pending
            {
                leases.push((LeaseKey::Enumeration(*ticket), Arc::clone(lease)));
            }
        }
        leases.extend(
            self.listing_leases
                .iter()
                .map(|(handle, lease)| (LeaseKey::Listing(handle.clone()), Arc::clone(lease))),
        );
        leases.extend(self.reserved_attempts.iter().filter_map(
            |(handle, attempt)| match attempt {
                ReservedAttempt::Reserved(lease) => {
                    Some((LeaseKey::Reservation(handle.clone()), Arc::clone(lease)))
                }
                ReservedAttempt::Active { .. } => None,
            },
        ));
        leases
    }
    fn end_lease(&mut self, key: &LeaseKey) {
        match key {
            LeaseKey::Enumeration(ticket) => {
                if let Some(Pending::Enumeration {
                    lease, abandoned, ..
                }) = self.pending.get_mut(ticket)
                {
                    *abandoned = true;
                    lease.take();
                }
            }
            LeaseKey::Listing(handle) => {
                self.listings.remove(handle);
                self.listing_leases.remove(handle);
            }
            LeaseKey::Reservation(handle) => {
                if matches!(
                    self.reserved_attempts.get(handle),
                    Some(ReservedAttempt::Reserved(_))
                ) {
                    self.reserved_attempts.remove(handle);
                }
            }
        }
        self.lease_signal.notify();
    }
    fn retire_mount_attempts(&mut self, handle: &Handle) {
        self.reserved_attempts.retain(|_, attempt| {
            !matches!(attempt, ReservedAttempt::Active { mount, .. } if mount == handle)
        });
    }
}
fn stale() -> Failure {
    Failure::new(
        FailureKind::Stale,
        "That connection is no longer current. Choose it again.",
    )
}
fn busy() -> Failure {
    Failure::new(
        FailureKind::Busy,
        "That connection has work in progress. Wait for it or cancel the import.",
    )
}
fn io_failure(e: impl std::fmt::Display) -> Failure {
    Failure::new(
        FailureKind::Io,
        format!("The local transfer could not finish: {e}"),
    )
}
pub fn run() -> Result<()> {
    runtime::run()
}
pub fn internal_mode() -> Option<Result<()>> {
    runtime::internal_mode()
}
#[cfg(test)]
mod test_custody;
#[cfg(test)]
#[path = "test_native_binding.rs"]
mod test_native_binding;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub fn isolated_lifecycle_child() -> bool {
    test_native_binding::isolated_child()
        || tests::daemon_owner::isolated_child()
        || tests::lifecycle::isolated_child()
}
