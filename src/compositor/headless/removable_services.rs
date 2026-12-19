//! The actual removable service and generation, with an owned UDisks peer.
//!
//! The seal supplies private `/run`, PID and network namespaces. The daemon
//! listens at the product's unchanged system-bus path with one private, inert
//! UDisks activation entry. The holder runs its ordinary service entry point;
//! only the UDisks ObjectManager and disk methods are scripted. No kernel device
//! or mount is created. Publication, observer consumption, generation consumption
//! and operation completion are separate receipts, never sleeps.

use super::bus_client::BusClient;
use super::*;
use crate::dbus::{Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
use seeddesk_core::removable_devices_protocol as wire;
use seeddesk_test_seal::process::{OwnedProcess, ProcessSpec};
use std::collections::VecDeque;
use std::io::Read;

const SERVICE: &str = "org.freedesktop.UDisks2";
const ROOT: &str = "/org/freedesktop/UDisks2";
const MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DRIVE_INTERFACE: &str = "org.freedesktop.UDisks2.Drive";
const BLOCK_INTERFACE: &str = "org.freedesktop.UDisks2.Block";
const FILESYSTEM_INTERFACE: &str = "org.freedesktop.UDisks2.Filesystem";
const FENCE: &str = "org.seeddesk.Test.RemovableObserver";
const SOCKET: &str = "/run/dbus/system_bus_socket";
pub(super) const DRIVE: &str = "/org/freedesktop/UDisks2/drives/OwnedStick";
pub(super) const BLOCK: &str = "/org/freedesktop/UDisks2/block_devices/owned1";
pub(super) const MOUNT: &str = "/media/owned-removable-fixture";

/// The peer's ordered publication is not yet proof of observer consumption.
pub(super) struct Publication {
    peer: String,
    observer: String,
    serial: u32,
}

/// The service observer processed all signals preceding this exact fence,
/// and scheduled every automatic worker they caused before producing it.
#[derive(Debug)]
pub(super) struct ObservedRevision {
    pub(super) service: String,
    pub(super) revision: u64,
    pub(super) operations: u64,
    pub(super) unlocked: bool,
}

/// A method belongs to the sender's connection and serial, not merely a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MethodIdentity {
    pub(super) sender: String,
    pub(super) serial: u32,
    pub(super) path: String,
    pub(super) member: String,
}

pub(super) struct HeldMethod {
    identity: MethodIdentity,
    peer: String,
    message: Message,
}

impl HeldMethod {
    pub(super) fn identity(&self) -> &MethodIdentity {
        &self.identity
    }

    pub(super) fn body(&self) -> &[Value] {
        &self.message.body
    }
}

/// The socket itself binds this completion to exactly one admitted request.
/// Polling never resubmits that request, even if its reply is lost.
pub(super) struct PendingCall {
    pub(super) request: wire::Request,
    stream: UnixStream,
    received: Vec<u8>,
}

impl PendingCall {
    pub(super) fn begin(request: wire::Request) -> Self {
        request.validate().expect("a valid fixture request");
        let mut stream = wire::connect().expect("connect to the owned removable service");
        wire::write_packet(&mut stream, &request).expect("submit the request once");
        stream.set_nonblocking(true).unwrap();
        Self {
            request,
            stream,
            received: Vec::new(),
        }
    }

    pub(super) fn poll(&mut self) -> Option<Result<wire::Reply, String>> {
        let mut bytes = [0; 4096];
        let mut ended = false;
        loop {
            match self.stream.read(&mut bytes) {
                Ok(0) => {
                    ended = true;
                    break;
                }
                Ok(count) => self.received.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Some(Err(error.to_string())),
            }
        }
        if self.received.len() < 4 {
            return ended.then(|| Err("the service closed before a complete reply".into()));
        }
        let size = u32::from_le_bytes(self.received[..4].try_into().unwrap()) as usize;
        assert!(size <= wire::MAX_PACKET, "an oversized service answer");
        if self.received.len() < size + 4 {
            return ended.then(|| Err("the service closed before a complete reply".into()));
        }
        assert_eq!(self.received.len(), size + 4, "one reply per socket");
        let reply: wire::Reply = serde_json::from_slice(&self.received[4..]).unwrap();
        reply
            .snapshot
            .validate()
            .expect("a complete valid service snapshot");
        Some(Ok(reply))
    }

    pub(super) fn finish(mut self, session: &mut HeadlessSession) -> wire::Reply {
        let mut answer = None;
        session.wait_for("the original removable request's terminal reply", |_| {
            answer = self.poll();
            answer.is_some()
        });
        answer
            .unwrap()
            .unwrap_or_else(|error| panic!("{:?}: {error}", self.request))
    }
}

/// A generation consumed this exact service+hardware+arrival notice and the
/// service acknowledged its retirement. Only then may absence of a launch be
/// attributed to handling the arrival.
pub(super) struct ConsumedArrival {
    pub(super) arrival: wire::Arrival,
    pub(super) acknowledged_revision: u64,
    launches_before: usize,
}

pub(super) struct RemovableServices {
    peer: BusClient,
    observer: Option<String>,
    calls: VecDeque<HeldMethod>,
    ledger: Vec<MethodIdentity>,
    held: BTreeMap<(String, u32), ()>,
    objects: BTreeMap<String, Value>,
    service: OwnedProcess,
    daemon: OwnedProcess,
}

impl RemovableServices {
    pub(super) fn start(session: &mut HeadlessSession) -> Self {
        seeddesk_test_seal::assert_sealed("the removable service fixture");
        fs::create_dir_all("/run/dbus").unwrap();
        assert!(
            !Path::new(SOCKET).exists(),
            "this fixture owns the whole private bus"
        );
        let activations = session.directory().join("removable-activations");
        fs::create_dir(&activations).unwrap();
        let configuration = session.directory().join("removable-bus.conf");
        seeddesk_atomic_file::write(&configuration, format!(r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>system</type><listen>unix:path={SOCKET}</listen><auth>EXTERNAL</auth>
<servicedir>{}</servicedir>
<policy context="default"><allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy>
</busconfig>"#, activations.display())).unwrap();
        let mut command = Command::new("/usr/bin/dbus-daemon");
        command
            .arg("--nofork")
            .arg("--nopidfile")
            .arg(format!("--config-file={}", configuration.display()));
        let mut daemon = spawn(command, session);
        session.wait_for("the owned private UDisks bus", |_| {
            assert_running(&mut daemon);
            UnixStream::connect(SOCKET).is_ok()
        });
        let mut peer = BusClient::connect(Path::new(SOCKET));
        own_name(&mut peer);
        // A name owner alone does not satisfy the production activation call:
        // dbus-daemon resolves its service entry before testing who owns it.
        // Keep that missing-entry negative control on this same live peer.
        let missing = peer
            .call(start_service())
            .expect_err("an owned name without an activation entry is not activatable");
        assert!(
            missing
                .to_string()
                .starts_with("org.freedesktop.DBus.Error.ServiceUnknown:"),
            "the missing activation entry failed unexpectedly: {missing:#}"
        );
        assert_name_owner(&mut peer);
        // The scripted peer is already running; this entry only lets the real
        // StartServiceByName answer ALREADY_RUNNING. Losing it cannot launch an
        // installed disk manager: the only configured executable refuses.
        // SAFETY: getuid always succeeds and reads only the caller's identity.
        let uid = unsafe { libc::getuid() };
        seeddesk_atomic_file::write(
            activations.join(format!("{SERVICE}.service")),
            format!("[D-BUS Service]\nName={SERVICE}\nExec=/bin/false\nUser={uid}\n"),
        )
        .unwrap();
        assert!(peer
            .call_ok(Message::call(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "ReloadConfig"
            ))
            .is_empty());
        assert_activation_ready(&mut peer);
        let holder = generation_executable()
            .unwrap()
            .with_file_name("seeddesk-session-bus-holder");
        assert!(
            holder.is_file(),
            "the fault runtime's session-bus holder is missing"
        );
        let mut command = Command::new(holder);
        command.arg(wire::SERVICE_ARGUMENT);
        let service = spawn(command, session);
        let mut fixture = Self {
            peer,
            observer: None,
            calls: VecDeque::new(),
            ledger: Vec::new(),
            held: BTreeMap::new(),
            objects: BTreeMap::new(),
            service,
            daemon,
        };
        session.wait_for(
            "the production observer's initial ObjectManager request",
            |_| {
                fixture.pump();
                fixture.observer.is_some()
            },
        );
        let fence = fixture.fence(session);
        assert_eq!(fence.operations, 0);
        let snapshot = fixture.snapshot(session);
        assert_eq!(snapshot.service, fence.service);
        assert!(snapshot.management.as_ref().unwrap().available());
        assert!(snapshot.drives.is_empty());
        // Waits for the post-Restore service to actually receive the initial lock state before
        // publishing an arrival (later unlocks cannot retroactively emit its notice; do not fake
        // input/clock).
        session.wait_for(
            "the initial restored lock state reaching the device service",
            |session| fixture.fence(session).unlocked,
        );
        fixture
    }

    fn pump(&mut self) {
        assert_running(&mut self.service);
        assert_running(&mut self.daemon);
        for call in self.peer.take_calls() {
            if call.is(MANAGER, "GetManagedObjects") {
                assert_eq!(call.path.as_deref(), Some(ROOT));
                self.observer = call.sender.clone();
                self.peer.send(Message::reply_to(
                    &call,
                    vec![Value::Array {
                        element: "{oa{sa{sv}}}".into(),
                        items: self
                            .objects
                            .iter()
                            .map(|(path, interfaces)| {
                                entry(Value::ObjectPath(path.clone()), interfaces.clone())
                            })
                            .collect(),
                    }],
                ));
                continue;
            }
            let path = call.path.clone().expect("an operation path");
            let member = call.member.clone().expect("an operation method");
            assert!(
                (path == BLOCK
                    && call.interface.as_deref() == Some(FILESYSTEM_INTERFACE)
                    && matches!(member.as_str(), "Mount" | "Unmount"))
                    || (path == DRIVE
                        && call.interface.as_deref() == Some(DRIVE_INTERFACE)
                        && matches!(member.as_str(), "PowerOff" | "Eject")),
                "unexpected UDisks method: {call:?}"
            );
            let identity = MethodIdentity {
                sender: call.sender.clone().unwrap(),
                serial: call.serial,
                path,
                member,
            };
            assert!(self
                .held
                .insert((identity.sender.clone(), identity.serial), ())
                .is_none());
            self.ledger.push(identity.clone());
            self.calls.push_back(HeldMethod {
                identity,
                peer: self.peer.unique_name().into(),
                message: call,
            });
        }
    }

    pub(super) fn next_method(
        &mut self,
        session: &mut HeadlessSession,
        member: &str,
    ) -> HeldMethod {
        session.wait_for("the admitted request reaching the UDisks peer", |_| {
            self.pump();
            !self.calls.is_empty()
        });
        let method = self.calls.pop_front().unwrap();
        assert_eq!(
            method.identity.member, member,
            "operation order and single dispatch"
        );
        method
    }

    pub(super) fn reply(&mut self, method: HeldMethod) {
        self.retire_method(&method);
        let body = if method.identity.member == "Mount" {
            vec![Value::Str(MOUNT.into())]
        } else {
            Vec::new()
        };
        self.peer.send(Message::reply_to(&method.message, body));
    }

    pub(super) fn refuse(&mut self, method: HeldMethod, reason: &str) {
        self.retire_method(&method);
        self.peer.send(Message::error_to(
            &method.message,
            "org.freedesktop.UDisks2.Error.DeviceBusy",
            reason,
        ));
    }

    fn retire_method(&mut self, method: &HeldMethod) {
        assert_eq!(
            method.peer,
            self.peer.unique_name(),
            "a reply cannot cross peer incarnations"
        );
        assert!(
            self.held
                .remove(&(method.identity.sender.clone(), method.identity.serial))
                .is_some(),
            "exactly one terminal reply per request"
        );
    }

    pub(super) fn ledger(&mut self) -> &[MethodIdentity] {
        self.pump();
        &self.ledger
    }

    pub(super) fn publish_arrival(&mut self, mounted: bool) -> Publication {
        assert!(
            self.objects.is_empty(),
            "remove the previous incarnation before replugging"
        );
        for (path, interfaces) in drive_graph(mounted) {
            self.objects.insert(path.to_owned(), interfaces.clone());
            self.peer.send(
                Message::signal(ROOT, MANAGER, "InterfacesAdded")
                    .with_body(vec![Value::ObjectPath(path.into()), interfaces]),
            );
        }
        self.begin_fence()
    }

    pub(super) fn publish_mount(&mut self, mounted: bool) -> Publication {
        assert!(self.objects.contains_key(BLOCK));
        self.objects.insert(BLOCK.into(), block_interfaces(mounted));
        self.peer.send(
            Message::signal(BLOCK, PROPERTIES, "PropertiesChanged").with_body(vec![
                Value::Str(FILESYSTEM_INTERFACE.into()),
                properties(vec![("MountPoints", mount_points(mounted))]),
                Value::Array {
                    element: "s".into(),
                    items: Vec::new(),
                },
            ]),
        );
        self.begin_fence()
    }

    pub(super) fn publish_removal(&mut self) -> Publication {
        for (path, interfaces) in [
            (BLOCK, vec![BLOCK_INTERFACE, FILESYSTEM_INTERFACE]),
            (DRIVE, vec![DRIVE_INTERFACE]),
        ] {
            assert!(self.objects.remove(path).is_some());
            self.peer.send(
                Message::signal(ROOT, MANAGER, "InterfacesRemoved").with_body(vec![
                    Value::ObjectPath(path.into()),
                    Value::Array {
                        element: "s".into(),
                        items: interfaces
                            .into_iter()
                            .map(|name| Value::Str(name.into()))
                            .collect(),
                    },
                ]),
            );
        }
        self.begin_fence()
    }

    pub(super) fn publish_volume_removal(&mut self) -> Publication {
        assert!(self.objects.remove(BLOCK).is_some());
        self.peer.send(
            Message::signal(ROOT, MANAGER, "InterfacesRemoved").with_body(vec![
                Value::ObjectPath(BLOCK.into()),
                Value::Array {
                    element: "s".into(),
                    items: vec![
                        Value::Str(BLOCK_INTERFACE.into()),
                        Value::Str(FILESYSTEM_INTERFACE.into()),
                    ],
                },
            ]),
        );
        self.begin_fence()
    }

    pub(super) fn publish_volume(&mut self, mounted: bool) -> Publication {
        assert!(self.objects.contains_key(DRIVE) && !self.objects.contains_key(BLOCK));
        let interfaces = block_interfaces(mounted);
        self.objects.insert(BLOCK.into(), interfaces.clone());
        self.peer.send(
            Message::signal(ROOT, MANAGER, "InterfacesAdded")
                .with_body(vec![Value::ObjectPath(BLOCK.into()), interfaces]),
        );
        self.begin_fence()
    }

    /// The custodian confirms a kernel stop of the real service, including
    /// its observer. Signals can be published but cannot yet be consumed.
    pub(super) fn pause(&mut self) {
        self.service
            .pause()
            .expect("hold the real removable service");
    }

    pub(super) fn resume(&mut self) {
        self.service
            .resume()
            .expect("release the real removable service");
    }

    fn begin_fence(&mut self) -> Publication {
        let observer = self
            .observer
            .clone()
            .expect("the ObjectManager named its observing connection");
        let serial = self
            .peer
            .begin_call(Message::call(&observer, ROOT, FENCE, "Fence"));
        Publication {
            peer: self.peer.unique_name().into(),
            observer,
            serial,
        }
    }

    pub(super) fn consume(
        &mut self,
        session: &mut HeadlessSession,
        publication: Publication,
    ) -> ObservedRevision {
        assert_eq!(publication.peer, self.peer.unique_name());
        assert_eq!(Some(&publication.observer), self.observer.as_ref());
        let mut answer = None;
        session.wait_for(
            "the production observer consuming the exact publication",
            |_| {
                self.pump();
                answer = self.peer.poll_reply(publication.serial);
                answer.is_some()
            },
        );
        let reply = answer.unwrap().unwrap();
        assert_eq!(reply.sender.as_deref(), Some(publication.observer.as_str()));
        match reply.body.as_slice() {
            [Value::Str(service), Value::Uint64(revision), Value::Uint64(operations), Value::Bool(unlocked)] => {
                ObservedRevision {
                    service: service.clone(),
                    revision: *revision,
                    operations: *operations,
                    unlocked: *unlocked,
                }
            }
            other => panic!("the observer's fence had no receipt: {other:?}"),
        }
    }

    pub(super) fn fence(&mut self, session: &mut HeadlessSession) -> ObservedRevision {
        let publication = self.begin_fence();
        self.consume(session, publication)
    }

    pub(super) fn idle(&mut self, session: &mut HeadlessSession) -> ObservedRevision {
        let mut receipt = None;
        session.wait_for(
            "the service completing every scheduled disk worker",
            |session| {
                let observed = self.fence(session);
                assert!(
                    self.calls.is_empty() && self.held.is_empty(),
                    "an unexpected or unreleased disk request prevents a no-replay assertion"
                );
                let done = observed.operations == 0;
                receipt = Some(observed);
                done
            },
        );
        receipt.unwrap()
    }

    pub(super) fn snapshot(&mut self, session: &mut HeadlessSession) -> wire::Snapshot {
        let reply = PendingCall::begin(wire::Request::List).finish(session);
        assert!(reply.error.is_none());
        reply.snapshot
    }

    pub(super) fn preferences(&mut self, session: &mut HeadlessSession, automatic_mount: bool) {
        let reply = PendingCall::begin(wire::Request::SetPreferences {
            preferences: wire::Preferences {
                automatic_mount,
                open_window: false,
            },
        })
        .finish(session);
        assert!(reply.error.is_none(), "{:?}", reply.error);
    }

    /// Check both ends of the actual Announced exchange. A service snapshot
    /// alone cannot prove the generation ever accepted the arrival.
    pub(super) fn consumed_arrival(
        &mut self,
        session: &mut HeadlessSession,
        volume: &wire::Attachment,
        launches_before: usize,
    ) -> Option<ConsumedArrival> {
        // Watch data is folded into the shell on a generation event. Collect
        // that real response before reading its retained origin; settling the
        // broker alone cannot consume a worker update while time is stopped.
        let _ = session.ui_inventory();
        let generation = session.generation_state();
        let items = generation["notifications"]["items"].as_array()?;
        let arrival = items.iter().find_map(|record| {
            let origin = &record["origin"];
            if origin["kind"] != "removable_arrival" {
                return None;
            }
            let arrival: wire::Arrival = serde_json::from_value(origin["arrival"].clone()).ok()?;
            (arrival.volume.as_ref() == Some(volume)).then_some(arrival)
        })?;
        let snapshot = self.snapshot(session);
        if snapshot.service != volume.service
            || snapshot
                .arrivals
                .iter()
                .any(|pending| pending.identity() == arrival.identity())
        {
            return None;
        }
        Some(ConsumedArrival {
            arrival,
            acknowledged_revision: snapshot.revision,
            launches_before,
        })
    }

    pub(super) fn wait_arrival(
        &mut self,
        session: &mut HeadlessSession,
        volume: &wire::Attachment,
        launches_before: usize,
    ) -> ConsumedArrival {
        let mut receipt = None;
        session.wait_for(
            "the exact arrival accepted by the generation and retired by the service",
            |session| {
                receipt = self.consumed_arrival(session, volume, launches_before);
                receipt.is_some()
            },
        );
        receipt.unwrap()
    }

    pub(super) fn assert_no_auto_open(
        &mut self,
        session: &mut HeadlessSession,
        receipt: &ConsumedArrival,
    ) {
        let completed = self.idle(session);
        assert_eq!(completed.service, receipt.arrival.drive.service);
        assert!(completed.revision >= receipt.acknowledged_revision);
        session.settle();
        assert_eq!(
            session.launches().len(),
            receipt.launches_before,
            "consuming an arrival must not open an application"
        );
    }

    /// A dead peer closes every unanswered call. The service must consume the
    /// owner change and obtain a complete graph before publishing it again.
    pub(super) fn replace_peer(&mut self) {
        let mut new_peer = BusClient::connect(Path::new(SOCKET));
        // Queue the successor before releasing the old name. The bus transfers
        // ownership directly, so an observer reconnect cannot race activation
        // through an accidental ownerless gap in this scripted replacement.
        assert_eq!(
            new_peer.call_ok(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                    .with_body(vec![Value::Str(SERVICE.into()), Value::Uint32(0)])
            ),
            vec![Value::Uint32(2)]
        );
        let mut old = std::mem::replace(&mut self.peer, new_peer);
        assert_eq!(
            old.call_ok(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "ReleaseName")
                    .with_body(vec![Value::Str(SERVICE.into())])
            ),
            vec![Value::Uint32(1)]
        );
        drop(old);
        assert_activation_ready(&mut self.peer);
        self.observer = None;
        self.calls.clear();
        self.held.clear();
    }

    pub(super) fn await_reconnected(&mut self, session: &mut HeadlessSession) -> ObservedRevision {
        // The desktop asks udisks2 again after its reconnect backoff, a timer
        // on the session's clock: once it waits on it, the clock moves past.
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(120));
        assert!(
            session
                .clock()
                .still_waiting_on(crate::clock::Timer::named(wire::RECONNECT_TIMER), &|| {
                    seeddesk_test_seal::hang_guard::remaining(guard)
                }),
            "the desktop never waited to ask the restarted udisks2 again"
        );
        session.advance(wire::RECONNECT_INTERVAL);
        session.wait_for(
            "the restarted UDisks owner receiving a fresh complete graph request",
            |_| {
                self.pump();
                self.observer.is_some()
            },
        );
        self.fence(session)
    }

    /// Explicit cleanup is also a positive test receipt: both custodians
    /// report their complete descendant trees reaped. Drop repeats this on
    /// failures, including children that detached into another session.
    pub(super) fn retire(mut self) {
        self.service
            .cancel()
            .expect("cancel the owned service tree");
        assert!(
            self.service
                .finish()
                .expect("reap the service tree")
                .complete
        );
        self.daemon.cancel().expect("cancel the owned bus tree");
        assert!(self.daemon.finish().expect("reap the bus tree").complete);
    }
}

fn own_name(peer: &mut BusClient) {
    assert_eq!(
        peer.call_ok(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                .with_body(vec![Value::Str(SERVICE.into()), Value::Uint32(0)])
        ),
        vec![Value::Uint32(1)]
    );
    assert_name_owner(peer);
}

fn assert_name_owner(peer: &mut BusClient) {
    assert_eq!(
        peer.call_ok(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                .with_body(vec![Value::Str(SERVICE.into())])
        ),
        vec![Value::Str(peer.unique_name().into())],
        "the exact scripted peer must retain the disk manager name"
    );
}

fn start_service() -> Message {
    Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "StartServiceByName")
        .with_body(vec![Value::Str(SERVICE.into()), Value::Uint32(0)])
}

fn assert_activation_ready(peer: &mut BusClient) {
    assert_eq!(
        peer.call_ok(start_service()),
        vec![Value::Uint32(2)],
        "the production activation request must find the already-running peer"
    );
    assert_name_owner(peer);
}

fn spawn(mut command: Command, session: &HeadlessSession) -> OwnedProcess {
    command.env_clear().env("PATH", "/usr/bin:/bin");
    session.harness().generation_environment(&mut command);
    let mut spec =
        ProcessSpec::new(command.get_program(), session.directory()).environment(&command);
    for argument in command.get_args() {
        spec = spec.arg(argument);
    }
    let mut owner =
        OwnedProcess::spawn_held(spec).expect("acquire the program and all its descendants");
    owner.release().expect("release the installed program");
    owner
}

fn assert_running(owner: &mut OwnedProcess) {
    let state = owner.snapshot().expect("read exact process-tree evidence");
    assert!(
        !state.spawn_failed && state.exit_code.is_none() && !state.complete,
        "an owned service exited before its completion receipt: {state:?}"
    );
}

fn entry(key: Value, value: Value) -> Value {
    Value::DictEntry(Box::new(key), Box::new(value))
}

fn properties(values: Vec<(&str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: values
            .into_iter()
            .map(|(key, value)| entry(Value::Str(key.into()), Value::Variant(Box::new(value))))
            .collect(),
    }
}

fn interfaces(values: Vec<(&str, Value)>) -> Value {
    Value::Array {
        element: "{sa{sv}}".into(),
        items: values
            .into_iter()
            .map(|(key, value)| entry(Value::Str(key.into()), value))
            .collect(),
    }
}

fn bytes(value: &str) -> Value {
    Value::Array {
        element: "y".into(),
        items: value.bytes().chain([0]).map(Value::Byte).collect(),
    }
}

fn mount_points(mounted: bool) -> Value {
    Value::Array {
        element: "ay".into(),
        items: if mounted {
            vec![bytes(MOUNT)]
        } else {
            Vec::new()
        },
    }
}

fn block_interfaces(mounted: bool) -> Value {
    interfaces(vec![
        (
            BLOCK_INTERFACE,
            properties(vec![
                ("Drive", Value::ObjectPath(DRIVE.into())),
                ("Device", bytes("/dev/owned1")),
                ("PreferredDevice", bytes("/dev/owned1")),
                ("IdUsage", Value::Str("filesystem".into())),
                ("IdType", Value::Str("vfat".into())),
                ("IdUUID", Value::Str("fixture-volume".into())),
                ("IdLabel", Value::Str("OWNED STICK".into())),
                ("HintAuto", Value::Bool(true)),
                ("Size", Value::Uint64(8 * 1024 * 1024)),
            ]),
        ),
        (
            FILESYSTEM_INTERFACE,
            properties(vec![("MountPoints", mount_points(mounted))]),
        ),
    ])
}

fn drive_graph(mounted: bool) -> [(&'static str, Value); 2] {
    [
        (
            DRIVE,
            interfaces(vec![(
                DRIVE_INTERFACE,
                properties(vec![
                    ("ConnectionBus", Value::Str("usb".into())),
                    ("Removable", Value::Bool(true)),
                    ("MediaAvailable", Value::Bool(true)),
                    ("CanPowerOff", Value::Bool(true)),
                    ("Size", Value::Uint64(8 * 1024 * 1024)),
                    ("Model", Value::Str("Owned removable fixture".into())),
                ]),
            )]),
        ),
        (BLOCK, block_interfaces(mounted)),
    ]
}
