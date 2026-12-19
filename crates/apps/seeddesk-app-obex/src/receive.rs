//! Worker-owned Agent1 transport on the exclusively owned provider route.
//! No synchronous method wait runs after registration: AuthorizePush must be
//! dispatched while property queries and registration replies are pending.

use super::owned_provider::{
    ClosePreparation, ClosedStage, OwnedProvider, OwnedRoute, ProviderReaped, ProviderStop,
    ReceiveStage, StagePreparation,
};
use seeddesk_app_services::{
    dbus::{self, asynchronous::Channel, Message, Value},
    obex_protocol::{
        Destination, DeviceId, IncomingOffer, Progress, ProviderId, ReceiveConsent, RequestId,
        TransferId,
    },
    wait::{self, Interest},
};
use std::{
    collections::{BTreeMap, VecDeque},
    os::fd::{AsFd, BorrowedFd},
    time::{Duration, Instant},
};

const SERVICE: &str = "org.bluez.obex";
const ROOT: &str = "/org/bluez/obex";
const AGENT_PATH: &str = "/org/seeddesk/Settings/ObexAgent";
const AGENT: &str = "org.bluez.obex.Agent1";
const MANAGER: &str = "org.bluez.obex.AgentManager1";
const TRANSFER: &str = "org.bluez.obex.Transfer1";
const SESSION: &str = "org.bluez.obex.Session1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const REJECTED: &str = "org.bluez.obex.Error.Rejected";
const BUDGET: Duration = Duration::from_secs(5);
// Stock provider authorization expires at 60 seconds. Rejection must precede
// that provider fallback; this is not a bound on transfer size or duration.
const APPROVAL_BUDGET: Duration = Duration::from_secs(45);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OfferMetadata {
    pub provider: ProviderId,
    pub authorization_serial: u32,
    pub transfer_path: String,
    pub session_path: String,
    pub source_address: String,
    pub destination_address: String,
    pub remote_name: String,
    pub size: Option<u64>,
    pub incarnation: u64,
}

pub(super) enum ReceiveEvent {
    Registered,
    Offer(OfferMetadata),
    Progress {
        transfer: TransferId,
        progress: Progress,
    },
    StreamClosed(StreamClosed),
    AuthorizationEnded {
        serial: u32,
        reason: String,
    },
    AgentReleased,
    ProviderLost,
    Unregistered,
}

/// Minted only from a terminal signal sent after the exact admitted
/// authorization by the pinned provider. It proves close ordering,
/// never successful OBEX finalization or content completeness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StreamClosed {
    launch: RequestId,
    offer: IncomingOffer,
    failed: bool,
}

impl StreamClosed {
    pub(super) fn transfer(&self) -> &TransferId {
        &self.offer.transfer
    }
    pub(super) fn failed(&self) -> bool {
        self.failed
    }
    pub(super) fn matches(&self, launch: RequestId, offer: &IncomingOffer) -> bool {
        self.launch == launch && &self.offer == offer
    }
}

trait Wire {
    fn send(&mut self, message: Message) -> Result<u32, String>;
    fn wants_write(&self) -> bool {
        false
    }
}

impl Wire for Channel {
    fn send(&mut self, message: Message) -> Result<u32, String> {
        Channel::send(self, message).map_err(|error| error.to_string())
    }
    fn wants_write(&self) -> bool {
        Channel::wants_write(self)
    }
}

#[derive(Clone, Copy)]
enum Query {
    Subscribe,
    PropertiesWatch,
    Owner,
    Register,
    Unregister,
    Transfer(u32),
    Session(u32),
}
struct Pending {
    call: Message,
    path: String,
    incarnation: u64,
    deadline: Instant,
    metadata: Option<OfferMetadata>,
    offer: Option<IncomingOffer>,
}
struct Active {
    offer: IncomingOffer,
    progress: Progress,
    terminal: bool,
    grant_serial: Option<u32>,
    grant_revoked_unsent: bool,
}
struct State {
    provider: ProviderId,
    launch: RequestId,
    consent: ReceiveConsent,
    root: String,
    accepting: bool,
    registered: bool,
    registering: bool,
    unregistering: bool,
    control_deadline: Option<Instant>,
    incarnation: u64,
    pending: Option<Pending>,
    queries: BTreeMap<u32, Query>,
    active: BTreeMap<String, Active>,
}

/// Dropping the Agent connection does not stop an admitted server stream; force_close or consume
/// close evidence first.
pub(super) struct NativeAgent {
    route: OwnedRoute,
    connection: Option<Channel>,
    incoming: VecDeque<Message>,
    output_since: Option<Instant>,
    state: State,
    stages: StageLedger,
}

impl NativeAgent {
    /// No synchronous method call or frame write occurs on this live path.
    /// The helper retains the exact sealed OwnedRoute worker before handing
    /// its authenticated, GUID/owner-pinned connection to this constructor.
    pub(super) fn begin_prepared(
        provider: &OwnedProvider,
        consent: ReceiveConsent,
        connection: dbus::Connection,
    ) -> Result<Self, String> {
        let route = provider
            .trusted_route()
            .map_err(|_| "The owned receive provider has not been verified.".to_owned())?;
        if consent.provider != *route.provider()
            || !consent.id.valid()
            || consent.directory.lease == 0
        {
            return Err("Receive consent belongs to another provider or directory lease.".into());
        }
        route.socket().map_err(|error| error.to_string())?;
        let root = provider
            .receive_root()
            .to_str()
            .ok_or("The provider staging root is not a D-Bus filename.")?
            .to_owned();
        let mut connection = Channel::new(connection).map_err(|error| error.to_string())?;
        let mut state = State::new(route.provider().clone(), route.launch(), consent, root);
        // Export dispatch before registration. A premature callback always
        // receives explicit Rejected while subscription/owner ACKs are pending.
        state.subscribe(&mut connection, Instant::now())?;
        Ok(Self {
            route,
            connection: Some(connection),
            incoming: VecDeque::new(),
            output_since: Some(Instant::now()),
            state,
            stages: StageLedger::default(),
        })
    }

    pub(super) fn readiness_fd(&self) -> Option<BorrowedFd<'_>> {
        self.connection.as_ref().map(AsFd::as_fd)
    }

    pub(super) fn wants_write(&self) -> bool {
        self.connection.as_ref().is_some_and(Channel::wants_write)
    }
    pub(super) fn has_buffered_message(&self) -> bool {
        self.connection.as_ref().is_some_and(|connection| {
            !connection.wants_write()
                && (!self.incoming.is_empty() || connection.has_buffered_message())
        })
    }

    /// Ending this exact stream is not a Cancel ACK or a writer-close receipt.
    /// Retain every admitted stage and its correlations for owned reap+Data.
    pub(super) fn retire_io(&mut self) {
        self.state.accepting = false;
        if let Some(mut connection) = self.connection.take() {
            if let Some(serials) = connection.discard_pending() {
                self.state.revoke_unsent(&serials);
            }
            // A partial front cannot be retracted/spliced. Drop the exact
            // stream immediately in both cases; never flush a revoked grant.
            drop(connection);
        }
        self.output_since = None;
    }

    pub(super) fn prepare_shutdown(
        &mut self,
        provider: &mut OwnedProvider,
    ) -> Result<ProviderStop, String> {
        if !provider.owns_route(&self.route) {
            return Err("Another provider owns this Agent stream.".into());
        }
        self.retire_io();
        Ok(provider.prepare_shutdown())
    }

    pub(super) fn poll(&mut self, timeout: Duration) -> Result<Vec<ReceiveEvent>, String> {
        let result = self.poll_live(timeout);
        if result.is_err() {
            self.retire_io();
        }
        result
    }

    fn poll_live(&mut self, timeout: Duration) -> Result<Vec<ReceiveEvent>, String> {
        if self.connection.is_none() {
            return Err("The Bluetooth Agent stream is retired.".into());
        }
        self.route.socket().map_err(|error| error.to_string())?;
        let now = Instant::now();
        let mut events = self
            .state
            .expire(self.connection.as_mut().expect("live stream checked"), now)?;
        self.turn(&mut events)?;
        if events.is_empty() && !self.has_buffered_message() && !timeout.is_zero() {
            let mut deadline = now + timeout;
            if let Some(pending) = &self.state.pending {
                deadline = deadline.min(pending.deadline);
            }
            if let Some(control) = self.state.control_deadline {
                deadline = deadline.min(control);
            }
            if let Some(output) = self.output_since {
                deadline = deadline.min(output + BUDGET);
            }
            let interest = if self.wants_write() {
                Interest::Writable
            } else {
                Interest::Readable
            };
            // Output backpressure waits for output capacity. Reading more
            // callbacks would grow a second queue while replies cannot drain.
            wait::ready(
                self.connection.as_ref().expect("live stream checked"),
                interest,
                &|| deadline.checked_duration_since(Instant::now()),
            )
            .map_err(|error| error.to_string())?;
            self.turn(&mut events)?;
        }
        events.extend(self.state.expire(
            self.connection.as_mut().expect("live stream checked"),
            Instant::now(),
        )?);
        Ok(events)
    }

    fn turn(&mut self, events: &mut Vec<ReceiveEvent>) -> Result<(), String> {
        self.check_output(Instant::now())?;
        let connection = self
            .connection
            .as_mut()
            .ok_or("The Agent stream is retired.")?;
        connection.flush().map_err(|error| error.to_string())?;
        if connection.wants_write() {
            return Ok(());
        }
        self.output_since = None;
        if self.incoming.is_empty() {
            self.incoming
                .extend(connection.receive().map_err(|error| error.to_string())?);
        }
        events.extend(dispatch_ready(
            &mut self.state,
            connection,
            &mut self.incoming,
            Instant::now(),
        )?);
        connection.flush().map_err(|error| error.to_string())?;
        self.check_output(Instant::now())
    }

    fn check_output(&mut self, now: Instant) -> Result<(), String> {
        if self.wants_write() {
            let since = self.output_since.get_or_insert(now);
            if now.saturating_duration_since(*since) >= BUDGET {
                return Err(
                    "The Bluetooth Agent output did not drain; owned provider closure is required."
                        .into(),
                );
            }
        } else {
            self.output_since = None;
        }
        Ok(())
    }

    pub(super) fn build_offer(
        &mut self,
        metadata: &OfferMetadata,
        request: RequestId,
        device: DeviceId,
        local_adapter_address: &str,
    ) -> Result<IncomingOffer, String> {
        self.route.socket().map_err(|error| error.to_string())?;
        self.state.build_offer(
            metadata,
            request,
            device,
            local_adapter_address,
            Instant::now(),
        )
    }

    pub(super) fn approve_prepared(
        &mut self,
        provider: &OwnedProvider,
        offer: &IncomingOffer,
        destination: &Destination,
        preparation: &StagePreparation,
    ) -> Result<(), String> {
        if self.connection.is_none() || !provider.owns_route(&self.route) {
            return Err("The Agent stream is retired.".into());
        }
        self.route.socket().map_err(|error| error.to_string())?;
        self.state.check_approval(offer, Instant::now())?;
        if self.stages.entries.contains_key(&offer.transfer) {
            return Err("This authorization already owns a reserved stage.".into());
        }
        let stage = provider
            .take_prepared(offer, destination, preparation)
            .map_err(|error| error.to_string())?;
        // Retain before any subsequent fallible validation or D-Bus write.
        self.stages
            .entries
            .insert(offer.transfer.clone(), StageSlot::Open(Box::new(stage)));
        let StageSlot::Open(stage) = self
            .stages
            .entries
            .get(&offer.transfer)
            .expect("stage was retained")
        else {
            return Err("This receive stage is already closing.".into());
        };
        let filename = provider
            .prepared_filename(stage, destination)
            .map_err(|error| error.to_string())?
            .to_str()
            .ok_or("The receive stage is not a D-Bus filename.")?
            .to_owned();
        // Retain the file capability before granting a pathname to obexd.
        let result = self
            .state
            .approve(
                self.connection
                    .as_mut()
                    .expect("stream checked before stage take"),
                offer,
                filename,
                Instant::now(),
            )
            .and_then(|()| self.check_output(Instant::now()));
        if result.is_err() {
            self.retire_io();
        }
        result
    }

    pub(super) fn reject(&mut self, metadata: &OfferMetadata, reason: &str) -> Result<(), String> {
        self.state.check_metadata(metadata)?;
        let result = (|| {
            self.state.reject_pending(
                self.connection
                    .as_mut()
                    .ok_or("The Agent stream is retired.")?,
                reason,
            )?;
            self.check_output(Instant::now())
        })();
        if result.is_err() {
            self.retire_io();
        }
        result
    }

    pub(super) fn end_mode(&mut self) -> Result<Vec<ReceiveEvent>, String> {
        self.state.accepting = false;
        let result = (|| {
            let events = self.state.reject_pending(
                self.connection
                    .as_mut()
                    .ok_or("The Agent stream is retired.")?,
                "Receiving was stopped.",
            )?;
            self.state.maybe_unregister(
                self.connection
                    .as_mut()
                    .ok_or("The Agent stream is retired.")?,
                Instant::now(),
            )?;
            self.check_output(Instant::now())?;
            Ok(events)
        })();
        if result.is_err() {
            self.retire_io();
        }
        result
    }

    pub(super) fn prepare_closed(
        &mut self,
        provider: &OwnedProvider,
        evidence: &StreamClosed,
    ) -> Result<ClosePreparation, String> {
        if !provider.owns_route(&self.route) {
            return Err("Another provider owns this Agent stage ledger.".into());
        }
        self.stages.prepare_terminal(provider, evidence)
    }

    pub(super) fn prepare_reaped(
        &mut self,
        provider: &OwnedProvider,
        reaped: &ProviderReaped,
    ) -> Result<Vec<ClosePreparation>, String> {
        if self.connection.is_some() {
            return Err("Retire Agent I/O before accepting reaped-stage work.".into());
        }
        if !provider.owns_route(&self.route) {
            return Err("Another provider owns this Agent stage ledger.".into());
        }
        provider.validate_reaped(reaped)?;
        // Exact owned reap settles outstanding Agent calls, not an imagined
        // unregister ACK. Stage ownership remains in the retained close jobs.
        self.state.pending = None;
        self.state.queries.clear();
        self.state.registering = false;
        self.state.registered = false;
        self.state.unregistering = false;
        self.state.control_deadline = None;
        self.stages.prepare_reaped(provider, reaped)
    }

    pub(super) fn take_closed_prepared(
        &mut self,
        provider: &OwnedProvider,
        prepared: &ClosePreparation,
    ) -> Result<ClosedStage, String> {
        if !provider.owns_route(&self.route) {
            return Err("Another provider owns this Agent stage ledger.".into());
        }
        let closed = self.stages.accept(provider, prepared)?;
        self.state.consume_offer(closed.offer());
        Ok(closed)
    }

    /// Approved-but-unconsumed preparation still belongs to the exact attempt.
    /// Retire I/O and reap first, then obtain Data even when approval errored
    /// before the usual stage-ledger insertion. Never discard it from a String.
    pub(super) fn prepare_unconsumed_after_reap(
        &mut self,
        provider: &OwnedProvider,
        offer: &IncomingOffer,
        destination: &Destination,
        preparation: &StagePreparation,
        reaped: &ProviderReaped,
    ) -> Result<ClosePreparation, String> {
        if self.connection.is_some() || !provider.owns_route(&self.route) {
            return Err("Retire the exact Agent stream before reconciling its reservation.".into());
        }
        if self.stages.entries.contains_key(&offer.transfer) {
            return Err("This attempt already owns Agent close work.".into());
        }
        let close = provider.prepare_reaped_preparation(offer, destination, preparation, reaped)?;
        self.stages
            .entries
            .insert(offer.transfer.clone(), StageSlot::Closing(close.clone()));
        Ok(close)
    }
}

enum StageSlot {
    Open(Box<ReceiveStage>),
    Closing(ClosePreparation),
}
#[derive(Default)]
struct StageLedger {
    entries: BTreeMap<TransferId, StageSlot>,
}
impl StageLedger {
    fn prepare_terminal(
        &mut self,
        provider: &OwnedProvider,
        evidence: &StreamClosed,
    ) -> Result<ClosePreparation, String> {
        let key = evidence.transfer();
        let slot = self
            .entries
            .remove(key)
            .ok_or("The receive stage belongs to another attempt or already settled.")?;
        match slot {
            StageSlot::Closing(job) => {
                let matches = job.matches_terminal(evidence);
                self.entries
                    .insert(key.clone(), StageSlot::Closing(job.clone()));
                if matches {
                    Ok(job)
                } else {
                    Err("Another witness owns this retained close job.".into())
                }
            }
            StageSlot::Open(stage) => match provider.prepare_terminal_close(stage, evidence) {
                Ok(job) => {
                    self.entries
                        .insert(key.clone(), StageSlot::Closing(job.clone()));
                    Ok(job)
                }
                Err((stage, reason)) => {
                    self.entries.insert(key.clone(), StageSlot::Open(stage));
                    Err(reason)
                }
            },
        }
    }

    fn prepare_reaped(
        &mut self,
        provider: &OwnedProvider,
        reaped: &ProviderReaped,
    ) -> Result<Vec<ClosePreparation>, String> {
        let keys: Vec<_> = self.entries.keys().cloned().collect();
        let mut ready = Vec::new();
        for key in keys {
            let slot = self.entries.remove(&key).expect("stage key retained");
            match slot {
                StageSlot::Closing(job) => {
                    self.entries.insert(key, StageSlot::Closing(job.clone()));
                    ready.push(job);
                }
                StageSlot::Open(stage) => match provider.prepare_reaped_close(stage, reaped) {
                    Ok(job) => {
                        self.entries.insert(key, StageSlot::Closing(job.clone()));
                        ready.push(job);
                    }
                    Err((stage, reason)) => {
                        self.entries.insert(key, StageSlot::Open(stage));
                        return Err(reason);
                    }
                },
            }
        }
        // Every earlier successful job also remains in this ledger on error.
        Ok(ready)
    }

    fn accept(
        &mut self,
        provider: &OwnedProvider,
        prepared: &ClosePreparation,
    ) -> Result<ClosedStage, String> {
        let key = &prepared.offer().transfer;
        if !self
            .entries
            .get(key)
            .is_some_and(|slot| matches!(slot, StageSlot::Closing(job) if job.same_job(prepared)))
        {
            return Err("The exact close job is no longer owned by this Agent.".into());
        }
        let closed = provider.accept_closed(prepared)?;
        self.entries.remove(key);
        Ok(closed)
    }
}

/// Stop dispatch as soon as a response is queued. Channel retains partial
/// writes, while this queue retains the untouched decoded messages (at most
/// one bounded Channel receive turn). Never recreate an already sent reply.
fn dispatch_ready(
    state: &mut State,
    wire: &mut dyn Wire,
    incoming: &mut VecDeque<Message>,
    now: Instant,
) -> Result<Vec<ReceiveEvent>, String> {
    let mut events = Vec::new();
    while !wire.wants_write() {
        let Some(message) = incoming.pop_front() else {
            break;
        };
        events.extend(state.message(wire, message, now)?);
    }
    Ok(events)
}

impl State {
    fn revoke_unsent(&mut self, serials: &[u32]) {
        self.queries.retain(|serial, _| !serials.contains(serial));
        for active in self.active.values_mut() {
            if active
                .grant_serial
                .is_some_and(|serial| serials.contains(&serial))
            {
                active.grant_revoked_unsent = true;
            }
        }
    }

    fn consume_offer(&mut self, offer: &IncomingOffer) {
        if self
            .active
            .get(&offer.transfer.transfer_path)
            .is_some_and(|active| &active.offer == offer)
        {
            self.active.remove(&offer.transfer.transfer_path);
        }
    }

    #[cfg(test)]
    fn consume_closed(&mut self, evidence: &StreamClosed) {
        let path = &evidence.transfer().transfer_path;
        if self
            .active
            .get(path)
            .is_some_and(|active| active.terminal && evidence.matches(self.launch, &active.offer))
        {
            self.active.remove(path);
        }
    }

    fn new(provider: ProviderId, launch: RequestId, consent: ReceiveConsent, root: String) -> Self {
        Self {
            provider,
            launch,
            consent,
            root,
            accepting: true,
            registered: false,
            registering: false,
            unregistering: false,
            control_deadline: None,
            incarnation: 0,
            pending: None,
            queries: BTreeMap::new(),
            active: BTreeMap::new(),
        }
    }

    fn subscribe(&mut self, wire: &mut dyn Wire, now: Instant) -> Result<(), String> {
        let rule = "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.bluez.obex'";
        let serial = wire.send(bus_call("AddMatch", vec![Value::Str(rule.into())]))?;
        self.queries.insert(serial, Query::Subscribe);
        self.control_deadline = Some(now + BUDGET);
        Ok(())
    }

    fn register(&mut self, wire: &mut dyn Wire, now: Instant) -> Result<(), String> {
        let serial = wire.send(Message::call(
            &self.provider.unique_owner,
            ROOT,
            MANAGER,
            "RegisterAgent",
            vec![Value::ObjectPath(AGENT_PATH.into())],
        ))?;
        self.queries.insert(serial, Query::Register);
        self.registering = true;
        self.control_deadline = Some(now + BUDGET);
        Ok(())
    }

    fn maybe_unregister(&mut self, wire: &mut dyn Wire, now: Instant) -> Result<(), String> {
        if !self.accepting
            && self.registered
            && !self.unregistering
            && self.pending.is_none()
            && self.active.values().all(|active| active.terminal)
        {
            let serial = wire.send(Message::call(
                &self.provider.unique_owner,
                ROOT,
                MANAGER,
                "UnregisterAgent",
                vec![Value::ObjectPath(AGENT_PATH.into())],
            ))?;
            self.queries.insert(serial, Query::Unregister);
            self.unregistering = true;
            self.control_deadline = Some(now + BUDGET);
        }
        Ok(())
    }

    fn message(
        &mut self,
        wire: &mut dyn Wire,
        message: Message,
        now: Instant,
    ) -> Result<Vec<ReceiveEvent>, String> {
        if owner_lost(&message, &self.provider) {
            self.accepting = false;
            self.registered = false;
            self.registering = false;
            self.control_deadline = None;
            self.queries.clear();
            let mut events = self.reject_pending(wire, "The Bluetooth provider ended.")?;
            events.push(ReceiveEvent::ProviderLost);
            return Ok(events);
        }
        if message.kind == dbus::MESSAGE_TYPE_METHOD_CALL {
            return self.method(wire, message, now);
        }
        if matches!(
            message.kind,
            dbus::MESSAGE_TYPE_METHOD_RETURN | dbus::MESSAGE_TYPE_ERROR
        ) {
            let Some(serial) = message.reply_serial else {
                return Ok(Vec::new());
            };
            let Some(query) = self.queries.get(&serial).copied() else {
                return Ok(Vec::new());
            };
            let expected = if matches!(
                query,
                Query::Subscribe | Query::PropertiesWatch | Query::Owner
            ) {
                "org.freedesktop.DBus"
            } else {
                self.provider.unique_owner.as_str()
            };
            if message.sender.as_deref() != Some(expected) {
                return Ok(Vec::new());
            }
            self.queries.remove(&serial);
            if message.kind == dbus::MESSAGE_TYPE_ERROR {
                return match query {
                    Query::Transfer(_) | Query::Session(_) => {
                        self.reject_pending(wire, "The incoming file could not be inspected.")
                    }
                    _ => Err(
                        "The Bluetooth provider refused Agent registration or unregistration."
                            .into(),
                    ),
                };
            }
            return match self.reply(wire, query, message, now) {
                Err(error) if matches!(query, Query::Transfer(_) | Query::Session(_)) => {
                    self.reject_pending(wire, &error)
                }
                result => result,
            };
        }
        if message.sender.as_deref() != Some(self.provider.unique_owner.as_str())
            || message.kind != dbus::MESSAGE_TYPE_SIGNAL
            || message.addressed() != (PROPERTIES, "PropertiesChanged")
        {
            return Ok(Vec::new());
        }
        let Some(path) = message.path.as_deref() else {
            return Ok(Vec::new());
        };
        let Some(active) = self.active.get_mut(path) else {
            return Ok(Vec::new());
        };
        // The owned BlueZ provider uses libdbus's increasing nonzero serials
        // for both AuthorizePush and property signals. Fence a reused server
        // path by that authorization, including wrap; ambiguous ordering must
        // use owned reap instead. This is not a generic D-Bus serial guarantee.
        let distance = message
            .serial
            .wrapping_sub(active.offer.authorization_serial);
        if message.serial == 0 || distance == 0 || distance > i32::MAX as u32 {
            return Ok(Vec::new());
        }
        let [Value::Str(interface), values, Value::Array {
            element,
            items: invalidated,
        }] = message.body.as_slice()
        else {
            return Err("The incoming transfer sent malformed progress.".into());
        };
        if interface != TRANSFER || element != "s" {
            return Ok(Vec::new());
        }
        if active.terminal {
            return Ok(Vec::new()); // Close evidence seals this attempt's progress.
        }
        let properties = properties(values)?;
        if invalidated
            .iter()
            .any(|value| value.as_str() == Some("Status"))
        {
            return Ok(Vec::new()); // Missing status is not close evidence.
        }
        let mut events = Vec::new();
        let status = optional_string(&properties, "Status")?;
        let closing = matches!(status, Some("complete" | "error"));
        let transferred = optional_u64(&properties, "Transferred")?;
        let size = optional_u64(&properties, "Size")?;
        if let Some(size) = size {
            if active.offer.size.is_some_and(|offered| offered != size) {
                return Err("The incoming provider changed the advertised length.".into());
            }
            active.progress.total = Some(size);
        }
        if let Some(transferred) = transferred {
            if transferred < active.progress.transferred {
                // BlueZ reads Transferred from the mutable session offset. Its
                // reset closes the stream and queues Status before zeroing that
                // offset; the coalesced terminal signal can therefore contain 0.
                // Preserve the last observation, never infer received bytes.
                if !closing || transferred != 0 {
                    return Err("The incoming provider moved progress backwards.".into());
                }
            } else {
                active.progress.transferred = transferred;
                events.push(ReceiveEvent::Progress {
                    transfer: active.offer.transfer.clone(),
                    progress: active.progress,
                });
            }
        }
        if let Some(status @ ("complete" | "error")) = status {
            active.terminal = true;
            events.push(ReceiveEvent::StreamClosed(StreamClosed {
                launch: self.launch,
                offer: active.offer.clone(),
                failed: status == "error",
            }));
        }
        self.maybe_unregister(wire, now)?;
        Ok(events)
    }

    fn method(
        &mut self,
        wire: &mut dyn Wire,
        message: Message,
        now: Instant,
    ) -> Result<Vec<ReceiveEvent>, String> {
        let exact = message.sender.as_deref() == Some(self.provider.unique_owner.as_str())
            && message.path.as_deref() == Some(AGENT_PATH)
            && message.interface.as_deref() == Some(AGENT);
        if !exact {
            if !message.expects_reply() {
                return Ok(Vec::new());
            }
            wire.send(Message::error_to(
                &message,
                REJECTED,
                "This Agent call has no receive authority.",
            ))?;
            return Ok(Vec::new());
        }
        match message.member.as_deref() {
            Some("AuthorizePush") => {
                if !message.expects_reply() {
                    return Ok(Vec::new());
                }
                let path = match message.body.as_slice() {
                    [Value::ObjectPath(path)] if session_of(path).is_some() => path.clone(),
                    _ => {
                        wire.send(Message::error_to(
                            &message,
                            REJECTED,
                            "The incoming transfer path is invalid.",
                        ))?;
                        return Ok(Vec::new());
                    }
                };
                if !self.accepting
                    || !self.registered
                    || self.pending.is_some()
                    || self
                        .active
                        .get(&path)
                        .is_some_and(|active| !active.terminal)
                {
                    wire.send(Message::error_to(
                        &message,
                        REJECTED,
                        "Receiving is not available for this authorization.",
                    ))?;
                    return Ok(Vec::new());
                }
                let Some(incarnation) = self.incarnation.checked_add(1) else {
                    wire.send(Message::error_to(
                        &message,
                        REJECTED,
                        "The receive attempt identity is exhausted.",
                    ))?;
                    self.accepting = false;
                    return Ok(Vec::new());
                };
                self.incarnation = incarnation;
                let authorization = message.serial;
                if authorization == 0 {
                    wire.send(Message::error_to(
                        &message,
                        REJECTED,
                        "The authorization has no serial.",
                    ))?;
                    return Ok(Vec::new());
                }
                self.pending = Some(Pending {
                    call: message,
                    path: path.clone(),
                    incarnation: self.incarnation,
                    deadline: now + APPROVAL_BUDGET,
                    metadata: None,
                    offer: None,
                });
                let serial = wire.send(get_all(&self.provider, &path, TRANSFER))?;
                self.queries.insert(serial, Query::Transfer(authorization));
                Ok(Vec::new())
            }
            Some("Cancel" | "Release") if message.body.is_empty() => {
                let released = message.member.as_deref() == Some("Release");
                let mut events =
                    self.reject_pending(wire, "The provider cancelled this authorization.")?;
                if message.expects_reply() {
                    wire.send(Message::reply_to(&message))?;
                }
                if released {
                    self.accepting = false;
                    self.registered = false;
                    self.registering = false;
                    self.control_deadline = None;
                    self.queries.clear();
                    events.push(ReceiveEvent::AgentReleased);
                }
                Ok(events)
            }
            _ => {
                if !message.expects_reply() {
                    return Ok(Vec::new());
                }
                wire.send(Message::error_to(
                    &message,
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "This Agent method is unavailable.",
                ))?;
                Ok(Vec::new())
            }
        }
    }

    fn reply(
        &mut self,
        wire: &mut dyn Wire,
        query: Query,
        message: Message,
        now: Instant,
    ) -> Result<Vec<ReceiveEvent>, String> {
        match query {
            Query::Subscribe | Query::PropertiesWatch => {
                if message.sender.as_deref() != Some("org.freedesktop.DBus")
                    || !message.body.is_empty()
                {
                    return Err("The private bus sent an invalid subscription receipt.".into());
                }
                let (query, call) = if matches!(query, Query::Subscribe) {
                    (Query::PropertiesWatch, bus_call("AddMatch", vec![Value::Str(format!("type='signal',sender='{}',interface='{PROPERTIES}',member='PropertiesChanged'", self.provider.unique_owner))]))
                } else {
                    (
                        Query::Owner,
                        bus_call("GetNameOwner", vec![Value::Str(SERVICE.into())]),
                    )
                };
                let serial = wire.send(call)?;
                self.queries.insert(serial, query);
                self.control_deadline = Some(now + BUDGET);
                Ok(Vec::new())
            }
            Query::Owner => {
                if message.sender.as_deref() != Some("org.freedesktop.DBus")
                    || message.body.as_slice() != [Value::Str(self.provider.unique_owner.clone())]
                {
                    return Err(
                        "The owned receive provider changed before Agent registration.".into(),
                    );
                }
                self.control_deadline = None;
                if self.accepting {
                    self.register(wire, now)?;
                    Ok(Vec::new())
                } else {
                    // No RegisterAgent was queued, so there is no installed
                    // Agent registration to retire or acknowledge later.
                    Ok(vec![ReceiveEvent::Unregistered])
                }
            }
            Query::Register => {
                if !message.body.is_empty() {
                    return Err("The provider sent malformed Agent registration.".into());
                }
                self.registering = false;
                self.registered = true;
                self.control_deadline = None;
                self.maybe_unregister(wire, now)?;
                Ok(vec![ReceiveEvent::Registered])
            }
            Query::Unregister => {
                if !message.body.is_empty() {
                    return Err("The provider sent malformed Agent unregistration.".into());
                }
                self.unregistering = false;
                self.registered = false;
                self.control_deadline = None;
                Ok(vec![ReceiveEvent::Unregistered])
            }
            Query::Transfer(authorization) | Query::Session(authorization) => {
                if !self.pending.as_ref().is_some_and(|pending| {
                    pending.call.serial == authorization && now < pending.deadline
                }) {
                    return Ok(Vec::new());
                }
                let [values] = message.body.as_slice() else {
                    return self.reject_pending(wire, "The incoming file properties are invalid.");
                };
                let values = match properties(values) {
                    Ok(values) => values,
                    Err(_) => {
                        return self
                            .reject_pending(wire, "The incoming file properties are invalid.")
                    }
                };
                match query {
                    Query::Transfer(_) => {
                        let pending = self.pending.as_mut().expect("pending serial matched");
                        let session = match values.get("Session") {
                            Some(Value::ObjectPath(path)) => path.as_str(),
                            _ => {
                                return self.reject_pending(
                                    wire,
                                    "The incoming transfer has no typed session path.",
                                )
                            }
                        };
                        let name = optional_string(&values, "Name")?
                            .ok_or("The incoming transfer has no filename.")?;
                        if session_of(&pending.path) != Some(session)
                            || !seeddesk_app_services::obex_protocol::valid_file_name(name)
                        {
                            return self.reject_pending(
                                wire,
                                "The incoming file name or session is invalid.",
                            );
                        }
                        let metadata = OfferMetadata {
                            provider: self.provider.clone(),
                            authorization_serial: authorization,
                            transfer_path: pending.path.clone(),
                            session_path: session.to_owned(),
                            source_address: String::new(),
                            destination_address: String::new(),
                            remote_name: name.to_owned(),
                            size: optional_u64(&values, "Size")?,
                            incarnation: pending.incarnation,
                        };
                        let serial = wire.send(get_all(&self.provider, session, SESSION))?;
                        pending.metadata = Some(metadata);
                        self.queries.insert(serial, Query::Session(authorization));
                        Ok(Vec::new())
                    }
                    Query::Session(_) => {
                        let source = optional_string(&values, "Source")?
                            .ok_or("The incoming session has no local address.")?;
                        let destination = optional_string(&values, "Destination")?
                            .ok_or("The incoming session has no remote address.")?;
                        if !address(source)
                            || !address(destination)
                            || optional_string(&values, "Root")? != Some(self.root.as_str())
                        {
                            return self.reject_pending(
                                wire,
                                "The incoming session does not match the owned provider.",
                            );
                        }
                        let metadata = self
                            .pending
                            .as_mut()
                            .and_then(|pending| pending.metadata.as_mut())
                            .ok_or("The authorization query lost its transfer identity.")?;
                        metadata.source_address = source.to_owned();
                        metadata.destination_address = destination.to_owned();
                        Ok(vec![ReceiveEvent::Offer(metadata.clone())])
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    fn check_metadata(&self, metadata: &OfferMetadata) -> Result<(), String> {
        if self
            .pending
            .as_ref()
            .and_then(|pending| pending.metadata.as_ref())
            != Some(metadata)
        {
            return Err("The incoming authorization changed or ended.".into());
        }
        Ok(())
    }

    fn build_offer(
        &mut self,
        metadata: &OfferMetadata,
        request: RequestId,
        device: DeviceId,
        local_address: &str,
        now: Instant,
    ) -> Result<IncomingOffer, String> {
        self.check_metadata(metadata)?;
        if !self.accepting
            || !request.valid()
            || !device.valid()
            || !address(local_address)
            || !metadata.source_address.eq_ignore_ascii_case(local_address)
            || !metadata
                .destination_address
                .eq_ignore_ascii_case(&device.address)
        {
            return Err(
                "The incoming device does not match the selected Bluetooth identity.".into(),
            );
        }
        let pending = self.pending.as_mut().expect("metadata matched");
        if now >= pending.deadline {
            return Err("The incoming authorization expired.".into());
        }
        let offer = IncomingOffer {
            transfer: TransferId {
                request,
                provider: self.provider.clone(),
                device,
                session_path: metadata.session_path.clone(),
                transfer_path: metadata.transfer_path.clone(),
                incarnation: metadata.incarnation,
            },
            authorization_serial: metadata.authorization_serial,
            consent: self.consent.id,
            remote_name: metadata.remote_name.clone(),
            size: metadata.size,
        };
        if let Some(previous) = &pending.offer {
            if previous != &offer {
                return Err("The incoming offer was already bound to another identity.".into());
            }
        }
        pending.offer = Some(offer.clone());
        Ok(offer)
    }

    fn check_approval(&self, offer: &IncomingOffer, now: Instant) -> Result<(), String> {
        if !self.accepting
            || !self.pending.as_ref().is_some_and(|pending| {
                pending.offer.as_ref() == Some(offer) && now < pending.deadline
            })
        {
            return Err("This receive approval has expired or belongs to another offer.".into());
        }
        Ok(())
    }

    fn approve(
        &mut self,
        wire: &mut dyn Wire,
        offer: &IncomingOffer,
        filename: String,
        now: Instant,
    ) -> Result<(), String> {
        self.check_approval(offer, now)?;
        let pending = self.pending.take().expect("approval matched");
        self.clear_pending_queries();
        let mut reply = Message::reply_to(&pending.call);
        reply.body.push(Value::Str(filename));
        self.active.insert(
            offer.transfer.transfer_path.clone(),
            Active {
                offer: offer.clone(),
                progress: Progress {
                    transferred: 0,
                    total: offer.size,
                },
                terminal: false,
                grant_serial: None,
                grant_revoked_unsent: false,
            },
        );
        let serial = wire.send(reply)?;
        self.active
            .get_mut(&offer.transfer.transfer_path)
            .expect("authorization retained before reply")
            .grant_serial = Some(serial);
        Ok(())
    }

    fn reject_pending(
        &mut self,
        wire: &mut dyn Wire,
        reason: &str,
    ) -> Result<Vec<ReceiveEvent>, String> {
        let Some(pending) = self.pending.take() else {
            return Ok(Vec::new());
        };
        self.clear_pending_queries();
        wire.send(Message::error_to(&pending.call, REJECTED, reason))?;
        Ok(vec![ReceiveEvent::AuthorizationEnded {
            serial: pending.call.serial,
            reason: reason.to_owned(),
        }])
    }

    fn clear_pending_queries(&mut self) {
        self.queries
            .retain(|_, query| !matches!(query, Query::Transfer(_) | Query::Session(_)));
    }

    fn expire(&mut self, wire: &mut dyn Wire, now: Instant) -> Result<Vec<ReceiveEvent>, String> {
        if self
            .control_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            self.accepting = false;
            return Err("The Bluetooth Agent control operation did not settle.".into());
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
        {
            self.reject_pending(wire, "The receive approval expired.")
        } else {
            Ok(Vec::new())
        }
    }
}

fn bus_call(member: &str, body: Vec<Value>) -> Message {
    Message::call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        member,
        body,
    )
}

fn get_all(provider: &ProviderId, path: &str, interface: &str) -> Message {
    Message::call(
        &provider.unique_owner,
        path,
        PROPERTIES,
        "GetAll",
        vec![Value::Str(interface.into())],
    )
}

fn properties(value: &Value) -> Result<BTreeMap<String, Value>, String> {
    let Value::Array { element, items } = value else {
        return Err("The provider sent invalid properties.".into());
    };
    if element != "{sv}" {
        return Err("The provider sent invalid property types.".into());
    }
    let mut values = BTreeMap::new();
    for item in items {
        let Value::DictEntry(key, value) = item else {
            return Err("The provider sent invalid property entries.".into());
        };
        let (Value::Str(key), Value::Variant(value)) = (key.as_ref(), value.as_ref()) else {
            return Err("The provider sent invalid property entries.".into());
        };
        if values.insert(key.clone(), value.as_ref().clone()).is_some() {
            return Err("The provider repeated a property.".into());
        }
    }
    Ok(values)
}

fn optional_string<'a>(
    properties: &'a BTreeMap<String, Value>,
    name: &str,
) -> Result<Option<&'a str>, String> {
    match properties.get(name) {
        None => Ok(None),
        Some(Value::Str(value)) => Ok(Some(value)),
        _ => Err(format!("The provider sent an invalid {name}.")),
    }
}
fn optional_u64(properties: &BTreeMap<String, Value>, name: &str) -> Result<Option<u64>, String> {
    match properties.get(name) {
        None => Ok(None),
        Some(Value::U64(value)) => Ok(Some(*value)),
        _ => Err(format!("The provider sent an invalid {name}.")),
    }
}
fn session_of(path: &str) -> Option<&str> {
    let (session, transfer) = path.rsplit_once('/')?;
    let index = session.strip_prefix("/org/bluez/obex/server/session")?;
    let transfer = transfer.strip_prefix("transfer")?;
    if index.is_empty()
        || transfer.is_empty()
        || !index
            .bytes()
            .chain(transfer.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(session)
}
fn address(value: &str) -> bool {
    value.len() == 17
        && value.split(':').count() == 6
        && value
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
}
fn owner_lost(message: &Message, provider: &ProviderId) -> bool {
    message.kind == dbus::MESSAGE_TYPE_SIGNAL
        && message.sender.as_deref() == Some("org.freedesktop.DBus")
        && message.path.as_deref() == Some("/org/freedesktop/DBus")
        && message.addressed() == ("org.freedesktop.DBus", "NameOwnerChanged")
        && matches!(message.body.as_slice(), [Value::Str(name), Value::Str(old), Value::Str(new)] if name == SERVICE && old == &provider.unique_owner && new != old)
}

#[cfg(test)]
#[path = "receive_tests.rs"]
mod tests;
