//! One account host's registry and transport for authenticated private buses.
//!
//! The host authenticates registrations and assigns lease identities before
//! entering this module and gives each domain its own service-interest lease.
//! Neither authentication nor application policy is inferred
//! from paths, name prefixes or process groups here.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{bail, Context, Result};
use seeddesk_core::dbus::{Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};

use super::{
    discovery::{self, Bus, OwnerEvent, Peer, PeerIdentity, ProcessBirth, Recipient},
    setup::SetupCancel,
};

#[cfg(test)]
#[path = "application_cooperation_registry_tests.rs"]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LeaseId(pub u64);

struct Lease {
    bus: PeerIdentity,
    services: BTreeSet<String>,
}

#[derive(Default)]
pub struct Registry {
    leases: BTreeMap<LeaseId, Lease>,
}

impl Registry {
    /// Only the authenticated host registration boundary calls this. An
    /// existing lease cannot silently change its bus incarnation.
    pub fn register(
        &mut self,
        lease: LeaseId,
        bus: PeerIdentity,
        services: BTreeSet<String>,
    ) -> Result<()> {
        if self
            .leases
            .get(&lease)
            .is_some_and(|current| current.bus != bus)
        {
            bail!("a cooperation lease cannot change its registered bus");
        }
        if self
            .leases
            .values()
            .any(|current| current.bus.socket.path == bus.socket.path && current.bus != bus)
        {
            bail!("a cooperation socket still has a lease for its previous bus");
        }
        self.leases.insert(lease, Lease { bus, services });
        Ok(())
    }

    pub fn set_services(&mut self, lease: LeaseId, services: BTreeSet<String>) -> Result<()> {
        self.leases
            .get_mut(&lease)
            .context("the cooperation service lease ended")?
            .services = services;
        Ok(())
    }

    pub fn release(&mut self, lease: LeaseId) {
        self.leases.remove(&lease);
    }

    /// Host authority loss invalidates every domain interest in that bus.
    pub fn release_bus(&mut self, bus: &PeerIdentity) {
        self.leases.retain(|_, lease| &lease.bus != bus);
    }

    fn desired(&self) -> BTreeMap<PeerIdentity, BTreeSet<String>> {
        let mut buses: BTreeMap<PeerIdentity, BTreeSet<String>> = BTreeMap::new();
        for lease in self.leases.values() {
            buses
                .entry(lease.bus.clone())
                .or_default()
                .extend(lease.services.iter().cloned());
        }
        buses
    }
}

pub enum SourceEvent {
    Added {
        bus: PeerIdentity,
        unique_name: String,
        names: Arc<[String]>,
        recipients: Arc<BTreeMap<String, Recipient>>,
    },
    Batch {
        bus: PeerIdentity,
        messages: Arc<[Message]>,
        owners: Arc<[OwnerEvent]>,
        recipients: Arc<BTreeMap<String, Recipient>>,
    },
    Removed {
        bus: PeerIdentity,
    },
}

/// Invoked serially on the host loop after pump has applied every source's
/// ownership fences. Domains process owners before messages and fail pending
/// work on Removed; they never receive directly from a source connection.
pub trait Domain {
    fn source_event(
        &mut self,
        event: &SourceEvent,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()>;
}

enum Query {
    Owner { service: String, epoch: u64 },
    Process { owner: String, epoch: u64 },
}

struct Source {
    peer: Peer,
    names: BTreeSet<String>,
    services: BTreeSet<String>,
    owners: BTreeMap<String, String>,
    processes: BTreeMap<String, ProcessBirth>,
    epochs: BTreeMap<String, u64>,
    queries: BTreeMap<u32, Query>,
    process_attempts: BTreeMap<String, u64>,
}

impl Source {
    fn from_peer(peer: Peer, names: BTreeSet<String>) -> Self {
        let owners = peer
            .recipients
            .iter()
            .map(|(service, recipient)| (service.clone(), recipient.owner.clone()))
            .collect();
        let processes = peer
            .recipients
            .values()
            .map(|recipient| (recipient.owner.clone(), recipient.process))
            .collect();
        Self {
            services: peer.services.clone(),
            peer,
            names,
            owners,
            processes,
            epochs: BTreeMap::new(),
            queries: BTreeMap::new(),
            process_attempts: BTreeMap::new(),
        }
    }

    fn epoch(&self, name: &str) -> u64 {
        self.epochs.get(name).copied().unwrap_or(0)
    }

    fn advance(&mut self, name: &str) {
        *self.epochs.entry(name.to_owned()).or_default() += 1;
    }

    fn prune_history(&mut self) {
        self.process_attempts
            .retain(|owner, _| self.names.contains(owner));
        // Keep departed names' generations while pending queries can still return pre-loss answers.
        let pending = self
            .queries
            .values()
            .map(|query| match query {
                Query::Owner { service, .. } => service.as_str(),
                Query::Process { owner, .. } => owner.as_str(),
            })
            .collect::<BTreeSet<_>>();
        self.epochs
            .retain(|name, _| self.names.contains(name) || pending.contains(name.as_str()));
    }

    fn query_owner(&mut self, service: &str) -> Result<()> {
        let serial = self.peer.connection.send(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                .with_body(vec![Value::Str(service.to_owned())]),
        )?;
        if serial == 0 {
            bail!("the cooperation source ended during owner discovery");
        }
        self.queries.insert(
            serial,
            Query::Owner {
                service: service.to_owned(),
                epoch: self.epoch(service),
            },
        );
        Ok(())
    }

    fn query_process(&mut self, owner: &str) -> Result<()> {
        if !self.names.contains(owner) || self.processes.contains_key(owner)
            || self.process_attempts.get(owner).copied() == Some(self.epoch(owner))
            || self.queries.values().any(|query| matches!(query, Query::Process { owner: pending, epoch } if pending == owner && *epoch == self.epoch(owner))) {
            return Ok(());
        }
        let serial = self.peer.connection.send(
            Message::call(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "GetConnectionUnixProcessID",
            )
            .with_body(vec![Value::Str(owner.to_owned())]),
        )?;
        if serial == 0 {
            bail!("the cooperation source ended during process discovery");
        }
        self.queries.insert(
            serial,
            Query::Process {
                owner: owner.to_owned(),
                epoch: self.epoch(owner),
            },
        );
        self.process_attempts
            .insert(owner.to_owned(), self.epoch(owner));
        Ok(())
    }

    fn set_services(&mut self, services: BTreeSet<String>) -> Result<()> {
        let previous = std::mem::replace(&mut self.services, services);
        for service in previous
            .difference(&self.services)
            .cloned()
            .collect::<Vec<_>>()
        {
            self.advance(&service);
            self.owners.remove(&service);
        }
        self.queries.retain(|_, query| match query {
            Query::Owner { service, .. } => self.services.contains(service),
            Query::Process { .. } => true,
        });
        for service in self
            .services
            .difference(&previous)
            .cloned()
            .collect::<Vec<_>>()
        {
            self.advance(&service);
            self.query_owner(&service)?;
        }
        self.peer.services = self.services.clone();
        self.rebuild();
        self.prune_history();
        Ok(())
    }

    fn rebuild(&mut self) {
        self.peer.recipients = self
            .owners
            .iter()
            .filter(|(service, _)| self.services.contains(*service))
            .filter_map(|(service, owner)| {
                self.processes
                    .get(owner)
                    .filter(|_| self.names.contains(owner))
                    .map(|process| {
                        (
                            service.clone(),
                            Recipient {
                                bus: self.peer.identity.clone(),
                                service: service.clone(),
                                owner: owner.clone(),
                                process: *process,
                            },
                        )
                    })
            })
            .collect();
    }

    fn observe(&mut self, messages: &[Message]) -> Result<Vec<OwnerEvent>> {
        let owners = messages
            .iter()
            .filter_map(discovery::owner_event)
            .collect::<Vec<_>>();
        let mut needed = BTreeSet::new();
        // Invalidate every captured pin before considering any reply in this
        // batch. Epochs reject delayed answers to queries issued before loss.
        for event in &owners {
            self.advance(&event.name);
            if event.current.is_empty() {
                self.names.remove(&event.name);
                self.processes.remove(&event.name);
                self.process_attempts.remove(&event.name);
                self.owners.retain(|_, owner| owner != &event.name);
            } else {
                self.names.insert(event.name.clone());
                needed.insert(event.current.clone());
            }
            if self.services.contains(&event.name) {
                self.owners.remove(&event.name);
                if !event.current.is_empty() {
                    self.names.insert(event.current.clone());
                    self.owners
                        .insert(event.name.clone(), event.current.clone());
                }
            }
        }
        for message in messages {
            if !matches!(message.kind, MessageKind::MethodReturn | MessageKind::Error)
                || message.sender.as_deref() != Some(BUS_SERVICE)
            {
                continue;
            }
            let Some(query) = message
                .reply_serial
                .and_then(|serial| self.queries.remove(&serial))
            else {
                continue;
            };
            if message.unix_fd_count() != 0 {
                bail!("a cooperation discovery reply carried descriptors");
            }
            match query {
                Query::Owner { service, epoch }
                    if self.epoch(&service) == epoch && self.services.contains(&service) =>
                {
                    self.owners.remove(&service);
                    if message.kind != MessageKind::Error {
                        let [Value::Str(owner)] = message.body.as_slice() else {
                            bail!("invalid cooperation owner reply");
                        };
                        if !owner.starts_with(':') {
                            bail!("invalid cooperation unique owner");
                        }
                        // Delayed owner-query answers never resurrect departed names; ListNames +
                        // NameOwnerChanged own membership.
                        if !self.names.contains(owner) {
                            continue;
                        }
                        needed.insert(owner.clone());
                        self.owners.insert(service, owner.clone());
                    }
                }
                Query::Process { owner, epoch }
                    if self.epoch(&owner) == epoch
                        && self.names.contains(&owner)
                        && message.kind != MessageKind::Error =>
                {
                    let [Value::Uint32(pid)] = message.body.as_slice() else {
                        bail!("invalid cooperation process reply");
                    };
                    if let Ok(process) = ProcessBirth::read(*pid) {
                        self.processes.insert(owner, process);
                    }
                }
                _ => {}
            }
        }
        for owner in needed {
            self.query_process(&owner)?;
        }
        self.rebuild();
        self.prune_history();
        Ok(owners)
    }
}

/// A finite host-pool job. Only open performs blocking authentication and
/// initial daemon queries, never the host's control/Camera event loop.
pub struct SourceSetup {
    bus: PeerIdentity,
    uid: u32,
    services: BTreeSet<String>,
    id: u64,
    cancel: SetupCancel,
}

pub struct SourceSetupResult {
    bus: PeerIdentity,
    id: u64,
    cancel: SetupCancel,
    result: Result<Source>,
}

impl SourceSetupResult {
    pub fn bus(&self) -> &PeerIdentity {
        &self.bus
    }
}

impl SourceSetup {
    #[cfg(test)]
    pub fn bus(&self) -> &PeerIdentity {
        &self.bus
    }
    pub fn cancel_handle(&self) -> SetupCancel {
        self.cancel.clone()
    }

    pub fn open(self) -> SourceSetupResult {
        let result = self.open_source();
        SourceSetupResult {
            bus: self.bus,
            id: self.id,
            cancel: self.cancel,
            result,
        }
    }

    fn open_source(&self) -> Result<Source> {
        if !self.bus.socket.is_current() {
            bail!("the registered cooperation socket ended before attachment");
        }
        let mut connection = self.cancel.open(&self.bus.socket.path, self.uid)?;
        discovery::subscribe(&mut connection)?;
        if discovery::guid(&mut connection)? != self.bus.guid {
            bail!("the cooperation bus changed during attachment");
        }
        let names = discovery::call(&mut connection, "ListNames", vec![])?;
        let names = match names.body.as_slice() {
            [Value::Array { element, items }] if element == "s" => items
                .iter()
                .map(|value| match value {
                    Value::Str(name) => Ok(name.clone()),
                    _ => bail!("invalid cooperation initial name"),
                })
                .collect::<Result<BTreeSet<_>>>()?,
            _ => bail!("invalid cooperation initial names"),
        };
        let own_name = connection.unique_name.clone();
        discovery::process(&mut connection, &own_name)?;
        let mut processes = BTreeMap::new();
        for owner in names.iter().filter(|name| name.starts_with(':')) {
            self.cancel.check()?;
            if let Ok(process) = discovery::process(&mut connection, owner) {
                processes.insert(owner.clone(), process);
            }
        }
        let mut owners = BTreeMap::new();
        for service in &self.services {
            self.cancel.check()?;
            if let Some(owner) = discovery::owner(&mut connection, service)? {
                owners.insert(service.clone(), owner);
            }
        }
        self.cancel.check()?;
        if !self.bus.socket.is_current() {
            bail!("the cooperation socket changed during attachment");
        }
        let peer = Peer {
            identity: self.bus.clone(),
            connection,
            recipients: BTreeMap::new(),
            services: self.services.clone(),
            #[cfg(test)]
            publication: None,
        };
        let mut source = Source::from_peer(peer, names);
        source.owners = owners;
        source.processes = processes;
        source.process_attempts = source
            .names
            .iter()
            .filter(|name| name.starts_with(':'))
            .map(|name| (name.clone(), 0))
            .collect();
        source.rebuild();
        Ok(source)
    }
}

struct PendingSetup {
    id: u64,
    cancel: SetupCancel,
}

pub struct Transport {
    uid: u32,
    sources: BTreeMap<PeerIdentity, Source>,
    setups: BTreeMap<PeerIdentity, PendingSetup>,
    queued: Vec<SourceSetup>,
    next_setup: u64,
    pending: Vec<SourceEvent>,
}

impl Transport {
    pub fn new(uid: u32) -> Self {
        Self {
            uid,
            sources: BTreeMap::new(),
            setups: BTreeMap::new(),
            queued: Vec::new(),
            next_setup: 1,
            pending: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn insert_test_source(
        &mut self,
        bus: PeerIdentity,
        connection: Bus,
        recipients: BTreeMap<String, Recipient>,
    ) {
        let services = recipients.keys().cloned().collect::<BTreeSet<_>>();
        let mut names = services.clone();
        names.extend(recipients.values().map(|recipient| recipient.owner.clone()));
        let peer = Peer {
            identity: bus.clone(),
            connection,
            recipients,
            services,
            publication: None,
        };
        self.sources.insert(bus, Source::from_peer(peer, names));
    }

    #[cfg(test)]
    pub fn insert_test_process(&mut self, bus: &PeerIdentity, owner: &str, birth: ProcessBirth) {
        let source = self
            .sources
            .get_mut(bus)
            .expect("the fixture source exists");
        source.names.insert(owner.to_owned());
        source.processes.insert(owner.to_owned(), birth);
    }

    /// Schedule attachment and update exact interests without waiting for any
    /// daemon. The host drains take_setups into its shared finite worker pool.
    pub fn reconcile(&mut self, registry: &Registry) -> Result<Vec<SourceEvent>> {
        let desired = registry.desired();
        let removed = self
            .sources
            .keys()
            .chain(self.setups.keys())
            .filter(|bus| !desired.contains_key(*bus))
            .cloned()
            .collect::<BTreeSet<_>>();
        for bus in removed {
            self.remove(&bus);
        }
        for (bus, services) in desired {
            if let Some(source) = self.sources.get_mut(&bus) {
                if source.services != services {
                    let result = source.set_services(services);
                    if let Err(error) = result {
                        self.remove(&bus);
                        return Err(error);
                    }
                    self.pending.push(SourceEvent::Batch {
                        bus,
                        messages: Arc::from([]),
                        owners: Arc::from([]),
                        recipients: Arc::new(source.peer.recipients.clone()),
                    });
                }
            } else if !self.setups.contains_key(&bus) {
                if !bus.socket.is_current() {
                    bail!("the registered cooperation socket ended before attachment");
                }
                let cancel = SetupCancel::new()?;
                let id = self.next_setup;
                self.next_setup += 1;
                self.setups.insert(
                    bus.clone(),
                    PendingSetup {
                        id,
                        cancel: cancel.clone(),
                    },
                );
                self.queued.push(SourceSetup {
                    bus,
                    services,
                    uid: self.uid,
                    id,
                    cancel,
                });
            }
        }
        Ok(std::mem::take(&mut self.pending))
    }

    #[cfg(test)]
    pub fn take_setups(&mut self) -> Vec<SourceSetup> {
        self.take_setups_up_to(usize::MAX)
    }
    pub fn take_setups_up_to(&mut self, maximum: usize) -> Vec<SourceSetup> {
        let count = maximum.min(self.queued.len());
        self.queued.drain(..count).collect()
    }
    #[cfg(test)]
    pub fn has_pending_setups(&self) -> bool {
        !self.setups.is_empty()
    }

    pub fn complete_setup(
        &mut self,
        completed: SourceSetupResult,
        registry: &Registry,
    ) -> Result<Vec<SourceEvent>> {
        completed.cancel.disarm();
        let bus = completed.bus;
        if !self
            .setups
            .get(&bus)
            .is_some_and(|pending| pending.id == completed.id)
        {
            return Ok(Vec::new());
        }
        self.setups.remove(&bus);
        let Some(services) = registry.desired().remove(&bus) else {
            completed.cancel.cancel();
            return Ok(Vec::new());
        };
        completed.cancel.check()?;
        let mut source = match completed.result {
            Ok(source) => source,
            Err(error) => {
                self.pending.push(SourceEvent::Removed { bus });
                return Err(error);
            }
        };
        if !bus.socket.is_current() {
            self.pending.push(SourceEvent::Removed { bus });
            bail!("the source ended before setup completion");
        }
        source.set_services(services)?;
        completed.cancel.disarm();
        self.pending.push(SourceEvent::Added {
            bus: bus.clone(),
            unique_name: source.peer.connection.unique_name.clone(),
            names: source.names.iter().cloned().collect::<Vec<_>>().into(),
            recipients: Arc::new(source.peer.recipients.clone()),
        });
        self.sources.insert(bus, source);
        Ok(std::mem::take(&mut self.pending))
    }

    pub fn ready(&self, bus: &PeerIdentity) -> bool {
        self.sources
            .get(bus)
            .is_some_and(|source| source.queries.is_empty() && bus.socket.is_current())
    }

    /// Ready once requested interests are applied and their owner/PID discovery settles (including
    /// settled absence or another domain's interests); stale or unrelated queries do not block.
    pub fn services_ready(&self, bus: &PeerIdentity, services: &BTreeSet<String>) -> bool {
        self.sources.get(bus).is_some_and(|source| {
            bus.socket.is_current()
                && !source.peer.connection.is_closed()
                && services.is_subset(&source.services)
                && !source.queries.values().any(|query| match query {
                    Query::Owner { service, epoch } => {
                        services.contains(service) && source.epoch(service) == *epoch
                    }
                    Query::Process { owner, epoch } => {
                        source.epoch(owner) == *epoch
                            && services
                                .iter()
                                .any(|service| source.owners.get(service) == Some(owner))
                    }
                })
        })
    }

    /// All source reads and all daemon query phases remain on this bounded
    /// nonblocking path. No per-owner or service refresh awaits a reply.
    pub fn pump(&mut self) -> Vec<SourceEvent> {
        for bus in self.sources.keys().cloned().collect::<Vec<_>>() {
            let result = (|| -> Result<Option<SourceEvent>> {
                let source = self.sources.get_mut(&bus).expect("the source exists");
                if !bus.socket.is_current() {
                    bail!("the cooperation source socket ended");
                }
                let messages = source.peer.connection.receive()?;
                let owners = source.observe(&messages)?;
                source.peer.connection.flush()?;
                if messages.is_empty() {
                    return Ok(None);
                }
                Ok(Some(SourceEvent::Batch {
                    bus: bus.clone(),
                    messages: messages.into(),
                    owners: owners.into(),
                    recipients: Arc::new(source.peer.recipients.clone()),
                }))
            })();
            match result {
                Ok(Some(event)) => self.pending.push(event),
                Ok(None) => {}
                Err(error) => {
                    eprintln!("cooperation_source_ended: {error:#}");
                    self.remove(&bus);
                }
            }
        }
        std::mem::take(&mut self.pending)
    }

    pub fn send(&mut self, bus: &PeerIdentity, message: Message) -> Result<u32> {
        let result = self.with_source(bus, |source| {
            let serial = source.send(message)?;
            if serial == 0 {
                bail!("the cooperation source connection ended");
            }
            Ok(serial)
        });
        if result.is_err() {
            self.remove(bus);
        }
        result
    }

    /// Sends only. Native callers never issue synchronous daemon queries in
    /// this bridge; owner and process authority come from the fenced cache.
    pub fn with_source<T>(
        &mut self,
        bus: &PeerIdentity,
        action: impl FnOnce(&mut Bus) -> Result<T>,
    ) -> Result<T> {
        if !bus.socket.is_current() {
            self.remove(bus);
            bail!("the cooperation source socket changed");
        }
        let source = self
            .sources
            .get_mut(bus)
            .context("the cooperation source ended")?;
        let result = action(&mut source.peer.connection);
        if source.peer.connection.is_closed() || !bus.socket.is_current() {
            self.remove(bus);
            bail!("the cooperation source ended during delivery");
        }
        result
    }

    pub fn unique_name(&self, bus: &PeerIdentity) -> Option<&str> {
        self.sources
            .get(bus)
            .map(|source| source.peer.connection.unique_name.as_str())
    }
    pub fn recipient(&self, bus: &PeerIdentity, service: &str) -> Option<&Recipient> {
        self.sources.get(bus)?.peer.recipients.get(service)
    }
    pub fn owner(&self, bus: &PeerIdentity, name: &str) -> Option<&str> {
        let source = self.sources.get(bus)?;
        if name.starts_with(':') {
            source.names.get(name).map(String::as_str)
        } else {
            source.owners.get(name).map(String::as_str)
        }
    }
    pub fn process(&self, bus: &PeerIdentity, owner: &str) -> Option<ProcessBirth> {
        self.sources
            .get(bus)?
            .processes
            .get(owner)
            .copied()
            .filter(|birth| birth.is_current())
    }

    pub fn poll_entries(&self) -> Vec<libc::pollfd> {
        self.sources
            .values()
            .map(|source| {
                super::poll_entry(
                    source.peer.connection.fd(),
                    source.peer.connection.wants_write(),
                )
            })
            .collect()
    }
    pub fn has_buffered_messages(&self) -> bool {
        !self.pending.is_empty()
            || self
                .sources
                .values()
                .any(|source| source.peer.connection.has_buffered_message())
    }

    fn remove(&mut self, bus: &PeerIdentity) {
        let mut removed = self.sources.remove(bus).is_some();
        if let Some(setup) = self.setups.remove(bus) {
            setup.cancel.cancel();
            removed = true;
        }
        self.queued.retain(|setup| &setup.bus != bus);
        if removed {
            self.pending.push(SourceEvent::Removed { bus: bus.clone() });
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        for setup in self.setups.values() {
            setup.cancel.cancel();
        }
    }
}
