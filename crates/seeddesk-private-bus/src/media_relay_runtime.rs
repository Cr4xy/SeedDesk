//! MPRIS connections owned by the retained cooperation host. Source discovery,
//! source receives and the event loop belong to the common registry. Opening a
//! target runs on the host's startup worker, never on that event loop.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::dbus::{Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};

use crate::{
    application_cooperation::{
        discovery::{self, Bus, PeerIdentity, Recipient},
        registry::{Domain, LeaseId, Registry, SourceEvent, Transport},
    },
    media_relay::{self, Dispatch, Forward, Player},
};

#[cfg(test)]
#[path = "media_relay_runtime_tests.rs"]
mod tests;

// A bound on unanswered network requests, not on launches or players. Charge
// encoded storage plus a floor for the retained routing/identity allocations.
const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;
const SIGNAL_MATCHES: [&str; 2] = [
    "type='signal',path='/org/mpris/MediaPlayer2',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
    "type='signal',path='/org/mpris/MediaPlayer2',interface='org.mpris.MediaPlayer2.Player',member='Seeked'",
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TargetKey {
    controller: PeerIdentity,
    source: PeerIdentity,
    service: String,
    instance: uuid::Uuid,
}

#[derive(Clone)]
struct SourcePlayer {
    recipient: Recipient,
    instance: uuid::Uuid,
}

#[derive(Default)]
enum Subscriptions {
    #[default]
    Unstarted,
    Pending(BTreeSet<u32>),
    Ready,
    Failed(String),
}

impl Subscriptions {
    fn ready(&self) -> Result<bool> {
        match self {
            Self::Ready => Ok(true),
            Self::Failed(error) => bail!("prepare media signal updates: {error}"),
            Self::Unstarted | Self::Pending(_) => Ok(false),
        }
    }
}

#[derive(Default)]
struct Source {
    observer: String,
    names: BTreeSet<String>,
    players: BTreeMap<String, SourcePlayer>,
    subscriptions: Subscriptions,
}

struct Target {
    recipient: Recipient,
    connection: Bus,
    player: Player<Recipient>,
}

/// The host schedules this on its existing startup worker. In particular,
/// neither authentication nor RequestName may wait on the shared event loop.
pub struct TargetSetup {
    key: TargetKey,
    recipient: Recipient,
    cancel: TargetSetupCancel,
}

pub struct TargetSetupResult {
    key: TargetKey,
    recipient: Recipient,
    connection: Result<Bus>,
    cancel: TargetSetupCancel,
}

pub use crate::application_cooperation::setup::SetupCancel as TargetSetupCancel;

impl TargetSetup {
    pub fn cancel_handle(&self) -> TargetSetupCancel {
        self.cancel.clone()
    }

    #[cfg(test)]
    pub fn controller(&self) -> &PeerIdentity {
        &self.key.controller
    }

    pub fn open(self) -> TargetSetupResult {
        let connection = (|| {
            ensure!(
                self.key.controller.socket.is_current() && self.recipient.is_current(),
                "the media connection lifetime ended before setup"
            );
            // SAFETY: getuid reads only this account's identity.
            let uid = unsafe { libc::getuid() };
            ensure!(
                !self.cancel.is_cancelled(),
                "the media connection setup was cancelled"
            );
            let mut connection = self.cancel.open(&self.key.controller.socket.path, uid)?;
            ensure!(
                discovery::guid(&mut connection)? == self.key.controller.guid,
                "the media controller bus changed during setup"
            );
            let alias = media_relay::alias(&self.key.service, self.key.instance)?;
            let reply = discovery::call(
                &mut connection,
                "RequestName",
                vec![Value::Str(alias), Value::Uint32(4)],
            )?;
            ensure!(
                matches!(reply.body.as_slice(), [Value::Uint32(1)]),
                "the media alias already has another owner"
            );
            ensure!(
                self.key.controller.socket.is_current() && self.recipient.is_current(),
                "the media connection lifetime ended during setup"
            );
            Ok(connection)
        })();
        TargetSetupResult {
            key: self.key,
            recipient: self.recipient,
            connection,
            cancel: self.cancel,
        }
    }
}

impl TargetSetupResult {
    pub fn controller(&self) -> &PeerIdentity {
        &self.key.controller
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Owner,
    Reply,
}

struct Pending {
    target: TargetKey,
    forward: Forward,
    phase: Phase,
    charge: usize,
}

struct Retiring {
    controller: PeerIdentity,
    connection: Bus,
}

enum Opening {
    Queued(Recipient),
    Running(TargetSetupCancel),
}

#[derive(Default)]
pub struct MediaDomain {
    leases: BTreeMap<LeaseId, PeerIdentity>,
    sources: BTreeMap<PeerIdentity, Source>,
    interests: BTreeMap<LeaseId, BTreeSet<String>>,
    targets: BTreeMap<TargetKey, Target>,
    opening: BTreeMap<TargetKey, Opening>,
    failed: BTreeMap<TargetKey, String>,
    pending: BTreeMap<(PeerIdentity, u32), Pending>,
    pending_bytes: usize,
    retiring: Vec<Retiring>,
}

impl MediaDomain {
    /// The host registers a separate, initially empty Registry service lease
    /// first. A native domain must never share this LeaseId.
    pub fn register(&mut self, lease: LeaseId, bus: PeerIdentity) -> Result<()> {
        ensure!(
            self.leases
                .get(&lease)
                .is_none_or(|current| current == &bus),
            "a media lease cannot change its bus incarnation"
        );
        self.leases.insert(lease, bus);
        Ok(())
    }

    pub fn deregister(
        &mut self,
        lease: LeaseId,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()> {
        let bus = self.leases.remove(&lease);
        self.interests.remove(&lease);
        registry.release(lease);
        if let Some(bus) = bus.filter(|bus| !self.leases.values().any(|other| other == bus)) {
            if let Some(source) = self.sources.get_mut(&bus) {
                let previous = std::mem::take(&mut source.subscriptions);
                if !matches!(previous, Subscriptions::Unstarted) {
                    for rule in SIGNAL_MATCHES {
                        let _ = transport.send(
                            &bus,
                            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RemoveMatch")
                                .with_body(vec![Value::Str(rule.into())]),
                        );
                    }
                }
            }
        }
        self.turn_targets(registry, transport)
    }

    /// Wait for remote player discovery to finish; controller's transport barrier alone doesn't
    /// prove remote interests applied.
    pub fn ready(&self, lease: LeaseId, transport: &Transport) -> Result<bool> {
        let bus = self.leases.get(&lease).context("the media lease ended")?;
        let Some(controller) = self.sources.get(bus) else {
            return Ok(false);
        };
        if !controller.subscriptions.ready()? {
            return Ok(false);
        }
        for (source_bus, source) in &self.sources {
            if source_bus == bus
                || !self
                    .leases
                    .values()
                    .any(|registered| registered == source_bus)
                || matches!(source.subscriptions, Subscriptions::Failed(_))
            {
                continue;
            }
            let services = source
                .names
                .iter()
                .filter(|name| media_relay::source_name(name))
                .cloned()
                .collect::<BTreeSet<_>>();
            if !services.is_empty()
                && (!matches!(source.subscriptions, Subscriptions::Ready)
                    || !transport.services_ready(source_bus, &services))
            {
                return Ok(false);
            }
        }
        // Failed remote sources are excluded by desired(). Their unavailable
        // players cannot prevent unrelated controller applications from starting.
        for key in self.desired().keys().filter(|key| &key.controller == bus) {
            if let Some(error) = self.failed.get(key) {
                bail!("prepare media discovery: {error}");
            }
            if !self.targets.contains_key(key) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[cfg(test)]
    pub fn take_setups(&mut self) -> Vec<TargetSetup> {
        self.take_setups_up_to(usize::MAX)
    }

    pub fn take_setups_up_to(&mut self, maximum: usize) -> Vec<TargetSetup> {
        let keys = self
            .opening
            .iter()
            .filter(|(_, opening)| matches!(opening, Opening::Queued(_)))
            .map(|(key, _)| key.clone())
            .take(maximum)
            .collect::<Vec<_>>();
        let mut jobs = Vec::new();
        for key in keys {
            let Some(Opening::Queued(recipient)) = self.opening.remove(&key) else {
                unreachable!("only queued setup keys were selected");
            };
            match TargetSetupCancel::new() {
                Ok(cancel) => {
                    self.opening
                        .insert(key.clone(), Opening::Running(cancel.clone()));
                    jobs.push(TargetSetup {
                        key,
                        recipient,
                        cancel,
                    });
                }
                Err(error) => {
                    self.failed
                        .insert(key, format!("prepare media setup cancellation: {error:#}"));
                }
            }
        }
        jobs
    }

    pub fn complete_setup(
        &mut self,
        setup: TargetSetupResult,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()> {
        self.opening.remove(&setup.key);
        if setup.cancel.is_cancelled() {
            self.reconcile_targets();
            return Ok(());
        }
        if self
            .desired()
            .get(&setup.key)
            .map(|player| &player.recipient)
            != Some(&setup.recipient)
        {
            return Ok(());
        }
        let result: Result<Target> = (|| {
            ensure!(
                Self::current(&setup.recipient, transport)
                    && setup.key.controller.socket.is_current()
                    && transport.unique_name(&setup.key.controller).is_some(),
                "the media setup completed after its source or controller ended"
            );
            let connection = setup.connection?;
            setup.cancel.check()?;
            setup.cancel.disarm();
            let player = Player::new(
                setup.recipient.clone(),
                setup.recipient.owner.clone(),
                &setup.key.service,
                setup.key.instance,
                connection.unique_name.clone(),
            )?;
            Ok(Target {
                recipient: setup.recipient,
                connection,
                player,
            })
        })();
        match result {
            Ok(target) => {
                self.failed.remove(&setup.key);
                self.targets.insert(setup.key, target);
                self.turn_targets(registry, transport)
            }
            Err(error) => {
                self.failed.insert(setup.key, format!("{error:#}"));
                Err(error)
            }
        }
    }

    fn current(recipient: &Recipient, transport: &Transport) -> bool {
        recipient.is_current()
            && transport.recipient(&recipient.bus, &recipient.service) == Some(recipient)
    }

    fn subscribe(&mut self, transport: &mut Transport) {
        for (bus, source) in &mut self.sources {
            if !self.leases.values().any(|registered| registered == bus)
                || !matches!(source.subscriptions, Subscriptions::Unstarted)
            {
                continue;
            }
            let result: Result<BTreeSet<u32>> = SIGNAL_MATCHES
                .into_iter()
                .map(|rule| {
                    transport.send(
                        bus,
                        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                            .with_body(vec![Value::Str(rule.into())]),
                    )
                })
                .collect();
            source.subscriptions = match result {
                Ok(serials) => Subscriptions::Pending(serials),
                Err(error) => Subscriptions::Failed(format!("{error:#}")),
            };
        }
    }

    fn subscription_reply(&mut self, bus: &PeerIdentity, message: &Message) -> bool {
        let Some(source) = self.sources.get_mut(bus) else {
            return false;
        };
        let Subscriptions::Pending(pending) = &mut source.subscriptions else {
            return false;
        };
        if message.sender.as_deref() != Some(BUS_SERVICE)
            || message.destination.as_deref() != Some(source.observer.as_str())
            || !message
                .reply_serial
                .is_some_and(|serial| pending.remove(&serial))
        {
            return false;
        }
        if message.kind != MessageKind::MethodReturn
            || !message.body.is_empty()
            || message.unix_fd_count() != 0
        {
            source.subscriptions = Subscriptions::Failed(
                "the private bus did not acknowledge media signal observation".into(),
            );
        } else if pending.is_empty() {
            source.subscriptions = Subscriptions::Ready;
        }
        true
    }

    fn desired(&self) -> BTreeMap<TargetKey, SourcePlayer> {
        let buses = self.leases.values().collect::<BTreeSet<_>>();
        let mut desired = BTreeMap::new();
        for source in &buses {
            let Some(state) = self.sources.get(*source) else {
                continue;
            };
            if !matches!(state.subscriptions, Subscriptions::Ready) {
                continue;
            }
            for controller in &buses {
                if source == controller
                    || !self
                        .sources
                        .get(*controller)
                        .is_some_and(|state| matches!(state.subscriptions, Subscriptions::Ready))
                {
                    continue;
                }
                for (service, player) in &state.players {
                    desired.insert(
                        TargetKey {
                            controller: (**controller).clone(),
                            source: (**source).clone(),
                            service: service.clone(),
                            instance: player.instance,
                        },
                        player.clone(),
                    );
                }
            }
        }
        desired
    }

    fn set_interests(&mut self, registry: &mut Registry) -> Result<()> {
        for (lease, bus) in &self.leases {
            let Some(source) = self.sources.get(bus) else {
                continue;
            };
            let services: BTreeSet<String> = source
                .names
                .iter()
                .filter(|name| media_relay::source_name(name))
                .cloned()
                .collect();
            if self.interests.get(lease) != Some(&services) {
                registry.set_services(*lease, services.clone())?;
                self.interests.insert(*lease, services);
            }
        }
        Ok(())
    }

    fn players(
        &mut self,
        bus: &PeerIdentity,
        recipients: &BTreeMap<String, Recipient>,
    ) -> Result<()> {
        let source = self
            .sources
            .get_mut(bus)
            .expect("the source event inserted its bus");
        let mut previous = std::mem::take(&mut source.players);
        for (service, recipient) in recipients {
            if !source.names.contains(service)
                || !media_relay::source_name(service)
                || !recipient.is_current()
            {
                continue;
            }
            let instance = previous
                .remove(service)
                .filter(|old| &old.recipient == recipient)
                .map_or_else(uuid::Uuid::new_v4, |old| old.instance);
            source.players.insert(
                service.clone(),
                SourcePlayer {
                    recipient: recipient.clone(),
                    instance,
                },
            );
        }
        let mut aliases = BTreeSet::new();
        for source in self.sources.values() {
            for (service, player) in &source.players {
                ensure!(
                    aliases.insert(media_relay::alias(service, player.instance)?),
                    "duplicate media source alias"
                );
            }
        }
        Ok(())
    }

    fn reconcile_targets(&mut self) {
        let desired = self.desired();
        let removed = self
            .targets
            .keys()
            .filter(|key| !desired.contains_key(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in removed {
            self.retire(&key);
        }
        self.failed.retain(|key, _| desired.contains_key(key));
        self.opening.retain(|key, opening| {
            if desired.contains_key(key) {
                return true;
            }
            match opening {
                Opening::Queued(_) => false,
                Opening::Running(cancel) => {
                    cancel.cancel();
                    true
                }
            }
        });
        for (key, source) in desired {
            if !self.targets.contains_key(&key)
                && !self.failed.contains_key(&key)
                && !self.opening.contains_key(&key)
            {
                self.opening.insert(key, Opening::Queued(source.recipient));
            }
        }
    }

    fn remove_pending(&mut self, key: &(PeerIdentity, u32)) -> Option<Pending> {
        let pending = self.pending.remove(key)?;
        self.pending_bytes = self.pending_bytes.saturating_sub(pending.charge);
        Some(pending)
    }

    fn answer(&mut self, pending: &Pending, message: Message) {
        if pending.forward.expects_reply() {
            if let Some(target) = self.targets.get_mut(&pending.target) {
                if target.connection.send(message).is_err() {
                    target.connection.close();
                }
            }
        }
    }

    fn retire(&mut self, key: &TargetKey) {
        let pending = self
            .pending
            .iter()
            .filter(|(_, pending)| &pending.target == key)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in pending {
            let pending = self
                .remove_pending(&key)
                .expect("the pending key came from this map");
            self.answer(&pending, pending.forward.unavailable());
        }
        if let Some(mut target) = self.targets.remove(key) {
            let release = Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "ReleaseName")
                .with_body(vec![Value::Str(target.player.alias().into())])
                .without_reply();
            if target.connection.send(release).is_ok()
                && target.connection.flush().is_ok()
                && target.connection.wants_write()
            {
                self.retiring.push(Retiring {
                    controller: key.controller.clone(),
                    connection: target.connection,
                });
            }
        }
    }

    fn admit(&mut self, key: &TargetKey, call: &Message, transport: &mut Transport) -> Result<()> {
        let target = self
            .targets
            .get_mut(key)
            .context("the media target ended")?;
        ensure!(
            Self::current(&target.recipient, transport),
            "the media source ended before dispatch"
        );
        let forward = match target.player.plan(&target.recipient, call)? {
            Dispatch::Reply(reply) => {
                if call.expects_reply() {
                    target.connection.send(reply)?;
                }
                return Ok(());
            }
            Dispatch::Forward(forward) => *forward,
        };
        let charge = call.encode(1)?.len().saturating_mul(3).max(1024);
        if self.pending_bytes.saturating_add(charge) > MAX_PENDING_BYTES {
            if call.expects_reply() {
                target.connection.send(Message::error_to(
                    call,
                    "org.freedesktop.DBus.Error.LimitsExceeded",
                    "Too many media requests are waiting for an answer.",
                ))?;
            }
            return Ok(());
        }
        // The shared connection owns this query's serial and receives its
        // answer. No adapter awaits or reads a source connection itself.
        let serial = transport.send(
            &key.source,
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                .with_body(vec![Value::Str(key.service.clone())]),
        )?;
        ensure!(
            !self.pending.contains_key(&(key.source.clone(), serial)),
            "a media source serial is still in use"
        );
        self.pending.insert(
            (key.source.clone(), serial),
            Pending {
                target: key.clone(),
                forward,
                phase: Phase::Owner,
                charge,
            },
        );
        self.pending_bytes += charge;
        Ok(())
    }

    fn source_reply(&mut self, bus: &PeerIdentity, message: &Message, transport: &mut Transport) {
        let Some(serial) = message.reply_serial else {
            return;
        };
        let Some(mut pending) = self.remove_pending(&(bus.clone(), serial)) else {
            return;
        };
        let Some(target) = self.targets.get(&pending.target) else {
            return;
        };
        if !Self::current(&target.recipient, transport) {
            self.answer(&pending, pending.forward.unavailable());
            return;
        }
        match pending.phase {
            Phase::Owner => {
                if message.kind != MessageKind::MethodReturn
                    || message.sender.as_deref() != Some(BUS_SERVICE)
                    || !matches!(message.body.as_slice(), [Value::Str(owner)] if owner == &target.recipient.owner)
                    || message.unix_fd_count() != 0
                {
                    self.answer(&pending, pending.forward.unavailable());
                    return;
                }
                match transport.send(bus, pending.forward.request().clone()) {
                    Ok(serial) if pending.forward.expects_reply() => {
                        pending.phase = Phase::Reply;
                        if self.pending.contains_key(&(bus.clone(), serial)) {
                            self.answer(&pending, pending.forward.unavailable());
                            return;
                        }
                        self.pending_bytes += pending.charge;
                        self.pending.insert((bus.clone(), serial), pending);
                    }
                    Ok(_) => {}
                    Err(_) => self.answer(&pending, pending.forward.unavailable()),
                }
            }
            Phase::Reply => {
                let key = pending.target.clone();
                let expects_reply = pending.forward.expects_reply();
                let fallback = pending.forward.unavailable();
                let answer = target
                    .player
                    .finish(&target.recipient, pending.forward, serial, message)
                    .unwrap_or(fallback);
                if expects_reply {
                    if let Some(target) = self.targets.get_mut(&key) {
                        if target.connection.send(answer).is_err() {
                            target.connection.close();
                        }
                    }
                }
            }
        }
    }

    fn source_signal(&mut self, bus: &PeerIdentity, signal: &Message, transport: &Transport) {
        for (key, target) in &mut self.targets {
            if &key.source != bus
                || signal.sender.as_deref() != Some(&target.recipient.owner)
                || !Self::current(&target.recipient, transport)
            {
                continue;
            }
            match target.player.signal(&target.recipient, signal) {
                Ok(Some(signal)) => {
                    if target.connection.send(signal).is_err() {
                        target.connection.close();
                    }
                }
                Ok(None) => {}
                Err(error) => eprintln!("media_signal_refused: {error:#}"),
            }
        }
    }

    /// Nonblocking work only. The host pumps all sources before this turn and
    /// polls these target descriptors alongside the shared source descriptors.
    pub fn turn_targets(
        &mut self,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()> {
        self.subscribe(transport);
        self.set_interests(registry)?;
        self.reconcile_targets();
        for key in self.targets.keys().cloned().collect::<Vec<_>>() {
            let result: Result<()> = (|| {
                let target = self
                    .targets
                    .get_mut(&key)
                    .expect("the key came from this map");
                ensure!(
                    key.controller.socket.is_current() && !target.connection.is_closed(),
                    "the media controller ended"
                );
                let messages = target.connection.receive()?;
                ensure!(
                    !target.connection.is_closed(),
                    "the media controller disconnected"
                );
                for call in messages {
                    if call.kind == MessageKind::MethodCall {
                        self.admit(&key, &call, transport)?;
                    }
                }
                self.targets
                    .get_mut(&key)
                    .expect("admission retains its target")
                    .connection
                    .flush()?;
                Ok(())
            })();
            if let Err(error) = result {
                self.failed.insert(key.clone(), format!("{error:#}"));
                self.retire(&key);
            }
        }
        self.retiring.retain_mut(|retiring| {
            retiring.controller.socket.is_current()
                && retiring.connection.flush().is_ok()
                && retiring.connection.wants_write()
        });
        Ok(())
    }

    pub fn poll_entries(&self) -> Vec<libc::pollfd> {
        self.targets
            .values()
            .map(|target| libc::pollfd {
                fd: target.connection.fd(),
                events: libc::POLLIN
                    | if target.connection.wants_write() {
                        libc::POLLOUT
                    } else {
                        0
                    },
                revents: 0,
            })
            .chain(self.retiring.iter().map(|retiring| libc::pollfd {
                fd: retiring.connection.fd(),
                events: libc::POLLOUT,
                revents: 0,
            }))
            .collect()
    }

    pub fn has_buffered_messages(&self) -> bool {
        // Queued setup intents wait on pool capacity/completion, not a busy
        // turn. The host admits them separately through take_setups_up_to.
        self.targets
            .values()
            .any(|target| target.connection.has_buffered_message())
    }
}

impl Drop for MediaDomain {
    fn drop(&mut self) {
        for opening in self.opening.values() {
            if let Opening::Running(cancel) = opening {
                cancel.cancel();
            }
        }
    }
}

impl Domain for MediaDomain {
    fn source_event(
        &mut self,
        event: &SourceEvent,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()> {
        match event {
            SourceEvent::Added {
                bus,
                unique_name,
                names,
                recipients,
                ..
            } => {
                self.sources.insert(
                    bus.clone(),
                    Source {
                        observer: unique_name.clone(),
                        names: names.iter().cloned().collect(),
                        players: BTreeMap::new(),
                        subscriptions: Subscriptions::Unstarted,
                    },
                );
                self.players(bus, recipients)?;
            }
            SourceEvent::Batch {
                bus,
                owners,
                recipients,
                ..
            } => {
                let cancelled = self
                    .pending
                    .iter()
                    .filter(|(_, pending)| {
                        &pending.target.controller == bus
                            && owners.iter().any(|owner| {
                                owner.name == pending.forward.caller() && owner.current.is_empty()
                            })
                    })
                    .map(|(key, _)| key.clone())
                    .collect::<Vec<_>>();
                for key in cancelled {
                    self.remove_pending(&key);
                }
                let Some(source) = self.sources.get_mut(bus) else {
                    return Ok(());
                };
                for event in owners.iter() {
                    if event.current.is_empty() {
                        source.names.remove(&event.name);
                    } else {
                        source.names.insert(event.name.clone());
                    }
                }
                self.players(bus, recipients)?;
            }
            SourceEvent::Removed { bus } => {
                self.sources.remove(bus);
                self.retiring.retain(|retiring| &retiring.controller != bus);
            }
        }
        self.subscribe(transport);
        self.set_interests(registry)?;
        self.reconcile_targets();
        if let SourceEvent::Batch { bus, messages, .. } = event {
            for message in messages.iter() {
                match message.kind {
                    MessageKind::MethodReturn | MessageKind::Error => {
                        if !self.subscription_reply(bus, message) {
                            self.source_reply(bus, message, transport);
                        }
                    }
                    MessageKind::Signal => self.source_signal(bus, message, transport),
                    MessageKind::MethodCall => {}
                }
            }
            self.reconcile_targets();
        }
        Ok(())
    }
}
