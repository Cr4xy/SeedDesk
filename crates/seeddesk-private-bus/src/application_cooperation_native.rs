//! Native application cooperation on the account host's common sources.
//!
//! A declaration at both ends admits an exact route. Each local unique sender
//! keeps one separate remote connection to a captured recipient owner; source
//! connections and their reads belong exclusively to the common transport.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Context, Result};
use seeddesk_core::{
    application_cooperation::{CooperationRegistry, NativeRoute},
    dbus::{
        Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
        MAX_OUTBOUND_MESSAGE_BYTES,
    },
};

use super::{
    discovery::{self, Bus, PeerIdentity, ProcessBirth, Recipient},
    registry::{Domain, LeaseId, Registry, SourceEvent, Transport},
    relay::{self, Conversation},
    setup::SetupCancel,
};

#[cfg(test)]
#[path = "application_cooperation_native_tests.rs"]
mod tests;

struct Registration {
    declaration: CooperationRegistry,
    /// The registry application the broker found this launch to be.
    application: String,
    leases: BTreeSet<LeaseId>,
    routes: BTreeMap<String, NativeRoute>,
    unique_name: Option<String>,
    owners: BTreeMap<String, String>,
    advertised: BTreeSet<String>,
    /// Queued calls and toolkit-captured unique destinations can outlive a
    /// proxy's well-known name. Remember only this declaration's previously
    /// exported names so those calls receive unavailable instead of hanging.
    withdrawn: BTreeSet<String>,
    names_pending: BTreeMap<u32, NameChange>,
    names_blocked: BTreeSet<String>,
    failed: bool,
}

struct NameChange {
    service: String,
    acquire: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LinkKey {
    local: PeerIdentity,
    sender: String,
    remote: PeerIdentity,
    owner: String,
}

struct RoutePin {
    recipient: Recipient,
    route: NativeRoute,
    conversation: Conversation,
}

struct Link {
    sender_birth: ProcessBirth,
    remote: Bus,
    routes: BTreeMap<String, RoutePin>,
}

struct QueuedCall {
    local: PeerIdentity,
    route: NativeRoute,
    recipient: Recipient,
    message: Message,
    bytes: usize,
}

struct PendingLink {
    id: u64,
    cancel: SetupCancel,
    sender_birth: ProcessBirth,
    calls: Vec<QueuedCall>,
    bytes: usize,
}

pub struct NativeSetup {
    key: LinkKey,
    recipient: Recipient,
    id: u64,
    cancel: SetupCancel,
}

pub struct NativeSetupResult {
    key: LinkKey,
    id: u64,
    cancel: SetupCancel,
    result: Result<Bus>,
}

impl NativeSetup {
    pub fn cancel_handle(&self) -> SetupCancel {
        self.cancel.clone()
    }

    pub fn open(self) -> NativeSetupResult {
        let result = (|| -> Result<Bus> {
            self.cancel.check()?;
            if !self.recipient.is_current() {
                bail!("the captured native recipient ended");
            }
            // SAFETY: getuid reads this host's account identity.
            let mut connection = self
                .cancel
                .open(&self.recipient.bus.socket.path, unsafe { libc::getuid() })?;
            discovery::subscribe(&mut connection)?;
            if discovery::guid(&mut connection)? != self.recipient.bus.guid
                || discovery::owner(&mut connection, &self.recipient.service)?.as_deref()
                    != Some(&self.recipient.owner)
                || discovery::process(&mut connection, &self.recipient.owner)?
                    != self.recipient.process
                || !self.recipient.is_current()
            {
                bail!("the captured native recipient changed during setup");
            }
            self.cancel.check()?;
            Ok(connection)
        })();
        NativeSetupResult {
            key: self.key,
            id: self.id,
            cancel: self.cancel,
            result,
        }
    }
}

#[derive(Default)]
pub struct NativeDomain {
    registrations: BTreeMap<PeerIdentity, Registration>,
    links: BTreeMap<LinkKey, Link>,
    pending: BTreeMap<LinkKey, PendingLink>,
    queued: Vec<NativeSetup>,
    waiting: Vec<QueuedCall>,
    next_setup: u64,
}

impl NativeDomain {
    /// The authenticated host owns the lease. Disabled launches never call
    /// this function and consequently neither advertise nor consume routes.
    pub fn register(
        &mut self,
        lease: LeaseId,
        bus: PeerIdentity,
        declaration: CooperationRegistry,
        application: String,
    ) -> Result<()> {
        declaration.validate()?;
        if self
            .registrations
            .iter()
            .any(|(current_bus, registration)| {
                registration.leases.contains(&lease) && current_bus != &bus
            })
        {
            bail!("a native cooperation lease cannot change buses");
        }
        if let Some(current) = self.registrations.get_mut(&bus) {
            if current.declaration != declaration || current.application != application {
                bail!("a live native cooperation declaration cannot change");
            }
            current.leases.insert(lease);
        } else {
            self.registrations.insert(
                bus,
                Registration {
                    routes: declaration
                        .native_routes
                        .iter()
                        .cloned()
                        .map(|route| (route.service.clone(), route))
                        .collect(),
                    declaration,
                    application,
                    leases: BTreeSet::from([lease]),
                    unique_name: None,
                    owners: BTreeMap::new(),
                    advertised: BTreeSet::new(),
                    withdrawn: BTreeSet::new(),
                    names_pending: BTreeMap::new(),
                    names_blocked: BTreeSet::new(),
                    failed: false,
                },
            );
        }
        Ok(())
    }

    /// The host separately releases this lease from the common Registry.
    pub fn deregister(&mut self, lease: LeaseId, transport: &mut Transport) -> Result<()> {
        let ended = self
            .registrations
            .iter_mut()
            .find_map(|(bus, registration)| {
                (registration.leases.remove(&lease) && registration.leases.is_empty())
                    .then(|| bus.clone())
            });
        if let Some(bus) = ended {
            self.remove_registration(&bus, transport);
        }
        self.fence_links(transport);
        self.advertise(transport)
    }

    /// Call after attaching registrations, including a domain joining a bus
    /// already retained by another domain. Only this domain's leases change.
    pub fn reconcile(&mut self, registry: &mut Registry, transport: &mut Transport) -> Result<()> {
        for (bus, registration) in &mut self.registrations {
            let services = registration.routes.keys().cloned().collect::<BTreeSet<_>>();
            for lease in &registration.leases {
                registry.set_services(*lease, services.clone())?;
            }
            registration.unique_name = transport.unique_name(bus).map(str::to_owned);
            registration.owners = registration
                .routes
                .keys()
                .filter_map(|service| {
                    transport
                        .owner(bus, service)
                        .map(|owner| (service.clone(), owner.to_owned()))
                })
                .collect();
        }
        self.fence_links(transport);
        self.advance_waiting(transport)?;
        self.advertise(transport)
    }

    pub fn ready(&self, lease: LeaseId) -> bool {
        self.registrations.values().any(|registration| {
            registration.leases.contains(&lease)
                && registration.unique_name.is_some()
                && registration.names_pending.is_empty()
                && !registration.failed
        })
    }

    #[cfg(test)]
    pub fn take_setups(&mut self) -> Vec<NativeSetup> {
        self.take_setups_up_to(usize::MAX)
    }
    pub fn take_setups_up_to(&mut self, maximum: usize) -> Vec<NativeSetup> {
        let count = maximum.min(self.queued.len());
        self.queued.drain(..count).collect()
    }

    pub fn complete_setup(
        &mut self,
        completed: NativeSetupResult,
        transport: &mut Transport,
    ) -> Result<()> {
        completed.cancel.disarm();
        if !self
            .pending
            .get(&completed.key)
            .is_some_and(|pending| pending.id == completed.id)
        {
            return Ok(());
        }
        let pending = self
            .pending
            .remove(&completed.key)
            .expect("the native setup exists");
        let live = !completed.cancel.is_cancelled()
            && pending.sender_birth.is_current()
            && transport.process(&completed.key.local, &completed.key.sender)
                == Some(pending.sender_birth)
            && pending
                .calls
                .iter()
                .all(|call| self.call_live(call, transport));
        match completed.result {
            Ok(remote) if live => {
                self.links.insert(
                    completed.key,
                    Link {
                        sender_birth: pending.sender_birth,
                        remote,
                        routes: BTreeMap::new(),
                    },
                );
                for call in pending.calls {
                    self.forward_captured(call, pending.sender_birth, transport)?;
                }
            }
            _ => {
                for call in pending.calls {
                    Self::refuse(
                        transport,
                        &call.local,
                        &call.message,
                        "org.freedesktop.DBus.Error.Disconnected",
                        "The captured native application connection ended before delivery.",
                    )?;
                }
            }
        }
        Ok(())
    }

    fn recipient(
        &self,
        local: &PeerIdentity,
        route: &NativeRoute,
        transport: &Transport,
    ) -> Option<Recipient> {
        self.registrations
            .iter()
            .filter(|(bus, registration)| {
                *bus != local
                    && registration.unique_name.is_some()
                    && registration.routes.get(&route.service) == Some(route)
                    // Only the declared application's own launch provides a
                    // restricted route, whoever else owns the name.
                    && route
                        .provider
                        .as_ref()
                        .is_none_or(|provider| *provider == registration.application)
            })
            .find_map(|(bus, _)| {
                transport
                    .recipient(bus, &route.service)
                    .filter(|recipient| {
                        Some(recipient.owner.as_str()) != transport.unique_name(bus)
                            && recipient.is_current()
                    })
            })
            .cloned()
    }

    fn advertise(&mut self, transport: &mut Transport) -> Result<()> {
        for bus in self.registrations.keys().cloned().collect::<Vec<_>>() {
            if !transport.ready(&bus) {
                continue;
            }
            let changes = {
                let registration = &self.registrations[&bus];
                if registration.unique_name.is_none() || registration.failed {
                    continue;
                }
                registration
                    .routes
                    .iter()
                    .map(|(name, route)| {
                        (
                            name.clone(),
                            self.recipient(&bus, route, transport).is_some(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            for (service, available) in changes {
                let registration = self.registrations.get_mut(&bus).expect("registered bus");
                if registration
                    .names_pending
                    .values()
                    .any(|pending| pending.service == service)
                {
                    continue;
                }
                let acquire = available
                    && !registration.advertised.contains(&service)
                    && !registration.owners.contains_key(&service)
                    && !registration.names_blocked.contains(&service);
                let release = !available && registration.advertised.contains(&service);
                if !acquire && !release {
                    continue;
                }
                let member = if acquire {
                    "RequestName"
                } else {
                    "ReleaseName"
                };
                let mut body = vec![Value::Str(service.clone())];
                if acquire {
                    body.push(Value::Uint32(4));
                }
                let serial = transport.send(
                    &bus,
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, member).with_body(body),
                )?;
                if release {
                    registration.advertised.remove(&service);
                    registration.withdrawn.insert(service.clone());
                }
                registration
                    .names_pending
                    .insert(serial, NameChange { service, acquire });
            }
        }
        Ok(())
    }

    fn name_replies(
        &mut self,
        bus: &PeerIdentity,
        messages: &[Message],
        transport: &Transport,
    ) -> Result<()> {
        let Some(registration) = self.registrations.get_mut(bus) else {
            return Ok(());
        };
        for message in messages {
            if !matches!(message.kind, MessageKind::MethodReturn | MessageKind::Error)
                || message.sender.as_deref() != Some(BUS_SERVICE)
            {
                continue;
            }
            let Some(pending) = message
                .reply_serial
                .and_then(|serial| registration.names_pending.remove(&serial))
            else {
                continue;
            };
            if message.kind == MessageKind::Error || message.unix_fd_count() != 0 {
                registration.failed = true;
                bail!("the native proxy name change was refused");
            }
            let [Value::Uint32(result)] = message.body.as_slice() else {
                registration.failed = true;
                bail!("invalid native proxy name reply");
            };
            if pending.acquire {
                match result {
                    1 | 4
                        if transport.owner(bus, &pending.service).is_none_or(|owner| {
                            Some(owner) == registration.unique_name.as_deref()
                        }) =>
                    {
                        registration.advertised.insert(pending.service.clone());
                        registration.withdrawn.remove(&pending.service);
                    }
                    1..=4 => {
                        registration.names_blocked.insert(pending.service.clone());
                    }
                    _ => {
                        registration.failed = true;
                        bail!("invalid native proxy acquisition result");
                    }
                }
            } else if !matches!(result, 1..=3) {
                registration.failed = true;
                bail!("invalid native proxy release result");
            }
        }
        Ok(())
    }

    fn link_live(&self, key: &LinkKey, link: &Link, transport: &Transport) -> bool {
        transport.unique_name(&key.local).is_some()
            && transport.unique_name(&key.remote).is_some()
            && self.registrations.contains_key(&key.local)
            && link.sender_birth.is_current()
            && transport.process(&key.local, &key.sender) == Some(link.sender_birth)
            && link.routes.values().all(|pin| {
                pin.recipient.is_current()
                    && self
                        .registrations
                        .get(&key.local)
                        .and_then(|registration| registration.routes.get(&pin.route.service))
                        == Some(&pin.route)
                    && self
                        .registrations
                        .get(&key.remote)
                        .and_then(|registration| registration.routes.get(&pin.route.service))
                        == Some(&pin.route)
                    && transport.recipient(&key.remote, &pin.route.service) == Some(&pin.recipient)
                    && transport.unique_name(&key.remote) != Some(key.owner.as_str())
            })
    }

    fn fence_links(&mut self, transport: &mut Transport) {
        let ended = self
            .links
            .iter()
            .filter(|(key, link)| !self.link_live(key, link, transport))
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in ended {
            self.retire(&key, transport);
        }
        let ended = self
            .pending
            .iter()
            .filter(|(key, pending)| {
                !pending.sender_birth.is_current()
                    || transport.process(&key.local, &key.sender) != Some(pending.sender_birth)
                    || pending
                        .calls
                        .iter()
                        .any(|call| !self.call_live(call, transport))
            })
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in ended {
            self.retire(&key, transport);
        }
    }

    fn retire(&mut self, key: &LinkKey, transport: &mut Transport) {
        if let Some(pending) = self.pending.remove(key) {
            pending.cancel.cancel();
            self.queued.retain(|setup| &setup.key != key);
            for call in pending.calls {
                let _ = Self::refuse(
                    transport,
                    &call.local,
                    &call.message,
                    "org.freedesktop.DBus.Error.Disconnected",
                    "The captured native application ended before delivery.",
                );
            }
        }
        if let Some(mut link) = self.links.remove(key) {
            // Missing local sources have nobody left to answer. A live local
            // source receives each pending error once before the remote closes.
            let _ = transport.with_source(&key.local, |source| {
                for pin in link.routes.values_mut() {
                    pin.conversation.retire(source)?;
                }
                Ok(())
            });
        }
    }

    fn remove_registration(&mut self, bus: &PeerIdentity, transport: &mut Transport) {
        if let Some(registration) = self.registrations.remove(bus) {
            let services = registration
                .advertised
                .into_iter()
                .chain(
                    registration
                        .names_pending
                        .into_values()
                        .filter(|change| change.acquire)
                        .map(|change| change.service),
                )
                .collect::<BTreeSet<_>>();
            for service in services {
                let _ = transport.send(
                    bus,
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "ReleaseName")
                        .with_body(vec![Value::Str(service)]),
                );
            }
        }
        let ended = self
            .links
            .keys()
            .chain(self.pending.keys())
            .filter(|key| &key.local == bus || &key.remote == bus)
            .cloned()
            .collect::<Vec<_>>();
        for key in ended {
            self.retire(&key, transport);
        }
        for call in std::mem::take(&mut self.waiting) {
            if &call.local == bus || &call.recipient.bus == bus {
                let _ = Self::refuse(
                    transport,
                    &call.local,
                    &call.message,
                    "org.freedesktop.DBus.Error.Disconnected",
                    "A captured native participant ended before delivery.",
                );
            } else {
                self.waiting.push(call);
            }
        }
    }

    fn refuse(
        transport: &mut Transport,
        bus: &PeerIdentity,
        message: &Message,
        name: &str,
        reason: &str,
    ) -> Result<()> {
        transport.with_source(bus, |source| relay::refuse(source, message, name, reason))
    }

    fn local_call(
        &mut self,
        bus: &PeerIdentity,
        message: Message,
        transport: &mut Transport,
    ) -> Result<()> {
        let Some(registration) = self.registrations.get(bus) else {
            return Ok(());
        };
        let Some(unique_name) = registration.unique_name.as_deref() else {
            return Ok(());
        };
        let exported = registration
            .advertised
            .union(&registration.withdrawn)
            .cloned()
            .collect::<BTreeSet<_>>();
        let Some(route) =
            super::select_route(&registration.routes, &exported, unique_name, &message).cloned()
        else {
            // A common-source frame may belong to media or another adapter.
            // Only a destination already claimed by native gets its error here.
            let native = message.destination.as_ref().is_some_and(|destination| {
                exported.contains(destination)
                    || (destination == unique_name
                        && exported.iter().any(|service| {
                            registration.routes.get(service).is_some_and(|route| {
                                message.path.as_deref() == Some(route.object_path.as_str())
                                    && route.interfaces.iter().any(|interface| {
                                        message.interface.as_deref()
                                            == Some(interface.name.as_str())
                                    })
                            })
                        }))
            });
            return if native {
                Self::refuse(
                    transport,
                    bus,
                    &message,
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "This native method is not declared unambiguously.",
                )
            } else {
                Ok(())
            };
        };
        if !registration.advertised.contains(&route.service) {
            return Self::refuse(
                transport,
                bus,
                &message,
                "org.freedesktop.DBus.Error.ServiceUnknown",
                "The native application is no longer available.",
            );
        }
        let Some(sender) = message
            .sender
            .as_ref()
            .filter(|sender| sender.starts_with(':'))
            .cloned()
        else {
            return Ok(());
        };
        let Some(recipient) = self.recipient(bus, &route, transport) else {
            return Self::refuse(
                transport,
                bus,
                &message,
                "org.freedesktop.DBus.Error.ServiceUnknown",
                "The native application is no longer available.",
            );
        };
        let mut call = QueuedCall {
            local: bus.clone(),
            route,
            recipient,
            message,
            bytes: 0,
        };
        if let Some(birth) = transport.process(bus, &sender) {
            self.forward_captured(call, birth, transport)
        } else if !transport.ready(bus) {
            call.bytes = call.message.encode(1)?.len();
            let queued = self
                .waiting
                .iter()
                .filter(|call| &call.local == bus)
                .map(|call| call.bytes)
                .sum::<usize>();
            if queued.saturating_add(call.bytes) > MAX_OUTBOUND_MESSAGE_BYTES {
                Self::refuse(
                    transport,
                    bus,
                    &call.message,
                    "org.freedesktop.DBus.Error.LimitsExceeded",
                    "The native transport queue is full.",
                )
            } else {
                self.waiting.push(call);
                Ok(())
            }
        } else {
            Self::refuse(
                transport,
                bus,
                &call.message,
                "org.freedesktop.DBus.Error.Disconnected",
                "The native caller's process identity is unavailable.",
            )
        }
    }

    fn call_live(&self, call: &QueuedCall, transport: &Transport) -> bool {
        transport.unique_name(&call.local).is_some()
            && call.recipient.is_current()
            && transport.recipient(&call.recipient.bus, &call.route.service)
                == Some(&call.recipient)
            && transport.unique_name(&call.recipient.bus) != Some(call.recipient.owner.as_str())
            && [&call.local, &call.recipient.bus].iter().all(|bus| {
                self.registrations
                    .get(*bus)
                    .and_then(|registration| registration.routes.get(&call.route.service))
                    == Some(&call.route)
            })
    }

    fn advance_waiting(&mut self, transport: &mut Transport) -> Result<()> {
        for call in std::mem::take(&mut self.waiting) {
            let sender = call
                .message
                .sender
                .as_deref()
                .context("a queued native call has no sender")?;
            if !self.call_live(&call, transport) || transport.owner(&call.local, sender).is_none() {
                Self::refuse(
                    transport,
                    &call.local,
                    &call.message,
                    "org.freedesktop.DBus.Error.Disconnected",
                    "A captured native participant ended before delivery.",
                )?;
            } else if let Some(birth) = transport.process(&call.local, sender) {
                self.forward_captured(call, birth, transport)?;
            } else if transport.ready(&call.local) {
                Self::refuse(
                    transport,
                    &call.local,
                    &call.message,
                    "org.freedesktop.DBus.Error.Disconnected",
                    "The native caller's process identity is unavailable.",
                )?;
            } else {
                self.waiting.push(call);
            }
        }
        Ok(())
    }

    fn forward_captured(
        &mut self,
        mut call: QueuedCall,
        sender_birth: ProcessBirth,
        transport: &mut Transport,
    ) -> Result<()> {
        if !self.call_live(&call, transport) {
            return Self::refuse(
                transport,
                &call.local,
                &call.message,
                "org.freedesktop.DBus.Error.Disconnected",
                "The captured native application ended before delivery.",
            );
        }
        let sender = call
            .message
            .sender
            .clone()
            .context("the captured native caller has no sender")?;
        let key = LinkKey {
            local: call.local.clone(),
            sender: sender.clone(),
            remote: call.recipient.bus.clone(),
            owner: call.recipient.owner.clone(),
        };
        if !self.links.contains_key(&key) {
            // Charge only a message that must remain queued. A live native
            // connection moves the original body/FDs straight into send.
            if call.bytes == 0 {
                call.bytes = call.message.encode(1)?.len();
            }
            if !self.pending.contains_key(&key) {
                let cancel = SetupCancel::new()?;
                let id = self.next_setup;
                self.next_setup += 1;
                self.queued.push(NativeSetup {
                    key: key.clone(),
                    recipient: call.recipient.clone(),
                    id,
                    cancel: cancel.clone(),
                });
                self.pending.insert(
                    key.clone(),
                    PendingLink {
                        id,
                        cancel,
                        sender_birth,
                        calls: Vec::new(),
                        bytes: 0,
                    },
                );
            }
            let pending = self
                .pending
                .get_mut(&key)
                .expect("the native setup was inserted");
            if pending.bytes.saturating_add(call.bytes) > MAX_OUTBOUND_MESSAGE_BYTES {
                return Self::refuse(
                    transport,
                    &call.local,
                    &call.message,
                    "org.freedesktop.DBus.Error.LimitsExceeded",
                    "The native transport queue is full.",
                );
            }
            pending.bytes += call.bytes;
            pending.calls.push(call);
            return Ok(());
        }
        let link = self
            .links
            .get_mut(&key)
            .expect("the native connection exists");
        if !link.routes.contains_key(&call.route.service)
            && Conversation::returns_objects(&call.route)
        {
            // Signals on returned objects reach this connection even if the
            // producer broadcasts them. The bus applies the rule before the
            // call that follows it on the same connection.
            let rule = format!(
                "type='signal',sender='{}',path_namespace='{}'",
                call.recipient.owner,
                common_object_prefix(&call.route)
            );
            if link
                .remote
                .send(
                    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                        .with_body(vec![Value::Str(rule)]),
                )
                .map_or(true, |serial| serial == 0)
            {
                let message = call.message;
                self.retire(&key, transport);
                return Self::refuse(
                    transport,
                    &call.local,
                    &message,
                    "org.freedesktop.DBus.Error.Disconnected",
                    "The native application connection ended before delivery.",
                );
            }
        }
        let pin = link
            .routes
            .entry(call.route.service.clone())
            .or_insert_with(|| RoutePin {
                conversation: Conversation::new(
                    sender,
                    call.recipient.owner.clone(),
                    call.route.clone(),
                ),
                recipient: call.recipient,
                route: call.route,
            });
        let result = transport.with_source(&key.local, |source| {
            pin.conversation
                .forward(source, &mut link.remote, call.message)
        });
        if let Err(error) = result {
            self.retire(&key, transport);
            eprintln!("native_cooperation_delivery_failed: {error:#}");
        }
        Ok(())
    }

    fn reverse_reply(&mut self, bus: &PeerIdentity, message: &Message, transport: &mut Transport) {
        let route = self
            .links
            .iter()
            .filter(|(key, _)| &key.local == bus)
            .find_map(|(key, link)| {
                link.routes
                    .iter()
                    .find(|(_, pin)| pin.conversation.owns_reverse_reply(message))
                    .map(|(service, _)| (key.clone(), service.clone()))
            });
        if let Some((key, service)) = route {
            let link = self
                .links
                .get_mut(&key)
                .expect("the native connection exists");
            if link
                .routes
                .get_mut(&service)
                .expect("the native route exists")
                .conversation
                .reverse_reply(&mut link.remote, message.clone())
                .is_err()
            {
                self.retire(&key, transport);
            }
        }
    }

    /// Only separate conversation connections are read here. The host pumps
    /// and fans out common source events before calling this method.
    pub fn turn_remote(&mut self, transport: &mut Transport) -> Result<()> {
        self.fence_links(transport);
        for key in self.links.keys().cloned().collect::<Vec<_>>() {
            let result = (|| -> Result<()> {
                let link = self
                    .links
                    .get_mut(&key)
                    .context("the native connection ended")?;
                let messages = link.remote.receive()?;
                if messages
                    .iter()
                    .filter_map(discovery::owner_event)
                    .any(|event| {
                        link.routes
                            .values()
                            .any(|pin| pin.recipient.lost_by(&event))
                    })
                    || !link.sender_birth.is_current()
                    || link.routes.values().any(|pin| !pin.recipient.is_current())
                {
                    bail!("a captured native participant ended");
                }
                for message in messages {
                    let mut candidates = link
                        .routes
                        .iter()
                        .filter(|(_, pin)| pin.conversation.accepts_remote(&message));
                    let service = candidates.next().map(|(service, _)| service.clone());
                    let ambiguous = candidates.next().is_some();
                    match service {
                        Some(service) if !ambiguous => {
                            let pin = link
                                .routes
                                .get_mut(&service)
                                .expect("the selected native route exists");
                            transport.with_source(&key.local, |source| {
                                pin.conversation
                                    .receive_remote(source, &mut link.remote, message)
                            })?;
                        }
                        _ if message.kind == MessageKind::MethodCall => relay::refuse(
                            &mut link.remote,
                            &message,
                            "org.freedesktop.DBus.Error.UnknownMethod",
                            "This reverse native method is not declared unambiguously.",
                        )?,
                        _ => {}
                    }
                }
                link.remote.flush()?;
                Ok(())
            })();
            if result.is_err() {
                self.retire(&key, transport);
            }
        }
        Ok(())
    }

    pub fn poll_entries(&self) -> Vec<libc::pollfd> {
        self.links
            .values()
            .map(|link| super::poll_entry(link.remote.fd(), link.remote.wants_write()))
            .collect()
    }

    pub fn has_buffered_messages(&self) -> bool {
        self.links
            .values()
            .any(|link| link.remote.has_buffered_message())
    }
}

/// D-Bus match rules take one path_namespace, so multi-prefix routes subscribe to their common
/// ancestor while Conversation still admits only its own objects.
fn common_object_prefix(route: &NativeRoute) -> String {
    let prefixes = route
        .interfaces
        .iter()
        .flat_map(|interface| &interface.methods)
        .filter_map(|method| method.returned_object.as_ref())
        .map(|object| object.path_prefix.split('/').collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let Some(first) = prefixes.first() else {
        return "/".to_owned();
    };
    let shared = (0..first.len())
        .take_while(|&index| {
            prefixes
                .iter()
                .all(|prefix| prefix.get(index) == first.get(index))
        })
        .count();
    let joined = first[..shared].join("/");
    if joined.is_empty() {
        "/".to_owned()
    } else {
        joined
    }
}

impl Domain for NativeDomain {
    fn source_event(
        &mut self,
        event: &SourceEvent,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()> {
        match event {
            SourceEvent::Removed { bus } => {
                self.remove_registration(bus, transport);
            }
            SourceEvent::Added { .. } => {}
            SourceEvent::Batch { bus, owners, .. } => {
                if let Some(registration) = self.registrations.get_mut(bus) {
                    for event in owners.iter() {
                        if registration.routes.contains_key(&event.name) {
                            registration.names_blocked.remove(&event.name);
                            if event.current.is_empty() {
                                registration.owners.remove(&event.name);
                            } else {
                                registration
                                    .owners
                                    .insert(event.name.clone(), event.current.clone());
                            }
                        }
                        if registration.unique_name.as_ref() == Some(&event.previous)
                            && registration.unique_name.as_ref() != Some(&event.current)
                            && registration.advertised.remove(&event.name)
                        {
                            registration.withdrawn.insert(event.name.clone());
                        }
                    }
                }
                let ended = self
                    .links
                    .keys()
                    .chain(self.pending.keys())
                    .filter(|key| {
                        &key.local == bus
                            && owners
                                .iter()
                                .any(|event| event.name == key.sender && event.current.is_empty())
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                for key in ended {
                    self.retire(&key, transport);
                }
            }
        }
        if let SourceEvent::Batch { bus, messages, .. } = event {
            self.name_replies(bus, messages, transport)?;
        }
        self.reconcile(registry, transport)?;
        if let SourceEvent::Batch {
            bus,
            messages,
            owners,
            ..
        } = event
        {
            for message in messages.iter() {
                if message.sender.as_ref().is_some_and(|sender| {
                    owners
                        .iter()
                        .any(|event| &event.name == sender && event.current.is_empty())
                }) {
                    continue;
                }
                match message.kind {
                    MessageKind::MethodCall => self.local_call(bus, message.clone(), transport)?,
                    MessageKind::MethodReturn | MessageKind::Error => {
                        self.reverse_reply(bus, message, transport)
                    }
                    MessageKind::Signal => {}
                }
            }
        }
        Ok(())
    }
}

impl Drop for NativeDomain {
    fn drop(&mut self) {
        for pending in self.pending.values() {
            pending.cancel.cancel();
        }
    }
}
