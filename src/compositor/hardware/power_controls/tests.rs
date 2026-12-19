use super::super::session_brightness::AttributeWriter;
use super::*;
use crate::{
    dbus::{
        Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE, PROPERTIES_INTERFACE,
    },
    desktop_protocol::{BrightnessKind, PowerProfile},
};
use std::{
    fs,
    os::unix::{fs::symlink, net::UnixStream},
    time::Instant,
};

fn dictionary(entries: &[(&str, Value)]) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: entries
            .iter()
            .map(|(key, value)| {
                Value::DictEntry(
                    Box::new(Value::Str((*key).into())),
                    Box::new(Value::Variant(Box::new(value.clone()))),
                )
            })
            .collect(),
    }
}

fn inventory(items: Vec<Value>) -> Value {
    Value::Array {
        element: "a{sv}".into(),
        items,
    }
}

fn properties(active: &str) -> Vec<Value> {
    vec![dictionary(&[
        (
            "Profiles",
            inventory(
                ["power-saver", "balanced", "performance"]
                    .map(|profile| {
                        dictionary(&[
                            ("Profile", Value::Str(profile.into())),
                            ("Driver", Value::Str("fixture".into())),
                        ])
                    })
                    .to_vec(),
            ),
        ),
        ("ActiveProfile", Value::Str(active.into())),
        ("PerformanceDegraded", Value::Str("lap-detected".into())),
        (
            "ActiveProfileHolds",
            inventory(vec![dictionary(&[
                ("Profile", Value::Str("power-saver".into())),
                ("ApplicationId", Value::Str("fixture.app".into())),
                ("Reason", Value::Str("fixture hold".into())),
            ])]),
        ),
    ])]
}

fn power_result(request: u64, outcome: PowerOutcome) -> PowerResult {
    PowerResult { request, outcome }
}

/// Deterministic single-threaded fixture over a private socket with manual clock-driven call expiry
/// (no worker threads or sleeps).
/// Daemon-stamped replies are injected at the decoded-message boundary because the account-side
/// encoder must never forge `Sender`.
struct BusFixture {
    bus: Connection,
    peer: Connection,
    client: profiles::ProfileClient,
    desired: Desired,
    now: Instant,
    incoming: Vec<Message>,
}

impl Drop for BusFixture {
    fn drop(&mut self) {
        crate::socket_end::end_socket(&self.bus);
        crate::socket_end::end_socket(&self.peer);
    }
}

impl BusFixture {
    fn new() -> Self {
        let (bus, peer) = UnixStream::pair().unwrap();
        let mut bus = Connection::from_peer(bus).unwrap();
        let peer = Connection::from_peer(peer).unwrap();
        let now = crate::clock::behaviour();
        let client = profiles::ProfileClient::start_at(&mut bus, now).unwrap();
        let desired = Desired::default();
        desired.active.store(true, Ordering::Release);
        let mut fixture = Self {
            bus,
            peer,
            client,
            desired,
            now,
            incoming: Vec::new(),
        };
        let calls = fixture.calls();
        assert_eq!(calls.len(), 2);
        for call in calls {
            assert!(call.is(BUS_INTERFACE, "AddMatch"));
            fixture.reply(&call, BUS_SERVICE, Vec::new());
        }
        fixture.step();
        fixture
    }

    fn calls(&mut self) -> Vec<Message> {
        self.bus.flush().unwrap();
        let mut messages = self.peer.receive().unwrap();
        while self.peer.has_buffered_message() {
            messages.extend(self.peer.receive().unwrap());
        }
        messages
    }

    fn take_call(&mut self) -> Message {
        let calls = self.calls();
        assert_eq!(calls.len(), 1, "expected one call: {calls:?}");
        calls.into_iter().next().unwrap()
    }

    fn reply(&mut self, call: &Message, sender: &str, body: Vec<Value>) {
        let mut reply = Message::reply_to(call, body);
        reply.sender = Some(sender.into());
        self.incoming.push(reply);
    }

    fn reply_and_step(&mut self, call: &Message, sender: &str, body: Vec<Value>) {
        self.reply(call, sender, body);
        self.step();
    }

    fn reply_empty(&mut self, call: &Message, sender: &str) {
        self.reply_and_step(call, sender, Vec::new());
    }

    fn error_and_step(&mut self, call: &Message, sender: &str, name: &str, message: &str) {
        let mut error = Message::error_to(call, name, message);
        error.sender = Some(sender.into());
        self.incoming.push(error);
        self.step();
    }

    fn step(&mut self) {
        for message in std::mem::take(&mut self.incoming) {
            self.client
                .inject_message(&mut self.bus, message, self.now, self.now)
                .unwrap();
        }
        self.client
            .step_at(&mut self.bus, &self.desired, self.now, self.now)
            .unwrap();
    }

    fn advance(&mut self, secs: u64) {
        self.now += Duration::from_secs(secs);
        self.step();
    }

    fn set_active(&self, active: bool) {
        self.desired.active.store(active, Ordering::Release);
    }

    fn online(&mut self, owner: &str) {
        let call = self.take_call();
        assert!(call.is(BUS_INTERFACE, "GetNameOwner"));
        assert_eq!(call.body, vec![Value::Str(profiles::SERVICE.into())]);
        self.reply_and_step(&call, BUS_SERVICE, vec![Value::Str(owner.into())]);
        self.read(owner, "balanced");
    }

    fn read(&mut self, owner: &str, active: &str) {
        let call = self.take_call();
        assert_eq!(call.destination.as_deref(), Some(owner));
        assert_eq!(call.path.as_deref(), Some(profiles::PATH));
        assert!(call.is(PROPERTIES_INTERFACE, "GetAll"));
        assert_eq!(call.body, vec![Value::Str(profiles::INTERFACE.into())]);
        self.reply_and_step(&call, owner, properties(active));
    }

    fn select_at_epoch(&mut self, request: u64, profile: PowerProfile, epoch: u64) {
        self.client
            .submit_at(
                &mut self.bus,
                Command {
                    operation: PowerOperation::Profile { request, profile },
                    epoch,
                },
                &self.desired,
                self.now,
            )
            .unwrap();
    }

    fn select(&mut self, request: u64, profile: PowerProfile) {
        let epoch = self.desired.epoch.load(Ordering::Acquire);
        self.select_at_epoch(request, profile, epoch);
    }

    #[track_caller]
    fn assert_result(&mut self, request: u64, outcome: PowerOutcome) {
        assert_eq!(
            self.client.result.take(),
            Some(power_result(request, outcome))
        );
    }

    #[track_caller]
    fn assert_outcome(&mut self, outcome: PowerOutcome) {
        assert_eq!(self.client.result.take().unwrap().outcome, outcome);
    }

    fn signal(&mut self, message: Message) {
        self.incoming.push(message);
        self.step();
    }

    fn owner(&mut self, old: &str, new: &str) {
        let mut message =
            Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
                Value::Str(profiles::SERVICE.into()),
                Value::Str(old.into()),
                Value::Str(new.into()),
            ]);
        message.sender = Some(BUS_SERVICE.into());
        self.signal(message);
    }

    fn changed(&mut self, sender: &str) {
        let mut message =
            Message::signal(profiles::PATH, PROPERTIES_INTERFACE, "PropertiesChanged").with_body(
                vec![
                    Value::Str(profiles::INTERFACE.into()),
                    dictionary(&[]),
                    Value::strings(["ActiveProfile".into()]),
                ],
            );
        message.sender = Some(sender.into());
        self.signal(message);
    }
}

#[test]
fn profile_parser_requires_known_bounded_typed_complete_properties() {
    let parsed = profiles::parse(&properties("balanced")).unwrap();
    assert_eq!(parsed.active, PowerProfile::Balanced);
    assert_eq!(parsed.performance_degraded.as_deref(), Some("lap-detected"));
    assert_eq!(parsed.holds[0].application, "fixture.app");
    assert_eq!(parsed.holds[0].profile, PowerProfile::PowerSaver);
    for (key, value) in [
        ("ActiveProfile", Value::Str("turbo".into())),
        ("ActiveProfile", Value::ObjectPath("/balanced".into())),
        ("Profiles", inventory(Vec::new())),
        (
            "Profiles",
            inventory(vec![
                dictionary(&[(
                    "Profile",
                    Value::Str("balanced".into())
                )]);
                4
            ]),
        ),
        ("PerformanceDegraded", Value::Str("bad\nreason".into())),
        ("ActiveProfileHolds", inventory(vec![dictionary(&[]); 65])),
    ] {
        let mut body = properties("balanced");
        let Value::Array { items, .. } = &mut body[0] else {
            unreachable!()
        };
        let row = items
            .iter_mut()
            .find(|entry| matches!(entry, Value::DictEntry(k, _) if k.as_str() == Some(key)))
            .unwrap();
        *row = Value::DictEntry(
            Box::new(Value::Str(key.into())),
            Box::new(Value::Variant(Box::new(value))),
        );
        assert!(
            profiles::parse(&body).is_err(),
            "invalid {key} was accepted"
        );
    }
    let mut duplicate = properties("balanced");
    let Value::Array { items, .. } = &mut duplicate[0] else {
        unreachable!()
    };
    items.push(items[1].clone());
    assert!(profiles::parse(&duplicate).is_err());
    assert!(profiles::parse(&[dictionary(&[])]).is_err());
}

#[test]
fn profile_operations_pin_owner_and_require_actual_readback_without_holds() {
    let mut fixture = BusFixture::new();
    fixture.online(":1.20");
    fixture.select(1, PowerProfile::Performance);
    let call = fixture.take_call();
    assert_eq!(call.destination.as_deref(), Some(":1.20"));
    assert!(call.is(PROPERTIES_INTERFACE, "Set"));
    assert_eq!(
        call.body,
        vec![
            Value::Str(profiles::INTERFACE.into()),
            Value::Str("ActiveProfile".into()),
            Value::Variant(Box::new(Value::Str("performance".into())))
        ]
    );
    fixture.reply_empty(&call, ":1.99");
    assert!(fixture.client.result.is_none());
    fixture.reply_empty(&call, ":1.20");
    assert!(fixture.client.result.is_none());
    fixture.read(":1.20", "performance");
    fixture.assert_result(1, PowerOutcome::Accepted);
    fixture.select(2, PowerProfile::Balanced);
    let set = fixture.take_call();
    fixture.reply_empty(&set, ":1.20");
    fixture.read(":1.20", "performance");
    fixture.assert_outcome(PowerOutcome::Failed);
    assert!(
        fixture.calls().is_empty(),
        "observation must not restore or hold a profile"
    );
}

#[test]
fn profile_policy_refusal_unknown_service_and_inactive_period_have_no_fallback() {
    let mut absent = BusFixture::new();
    let lookup = absent.take_call();
    absent.error_and_step(
        &lookup,
        BUS_SERVICE,
        "org.freedesktop.DBus.Error.NameHasNoOwner",
        "absent",
    );
    absent.select(4, PowerProfile::Performance);
    absent.assert_outcome(PowerOutcome::Unavailable);
    assert!(absent.calls().is_empty());

    let mut fixture = BusFixture::new();
    fixture.online(":1.20");
    fixture.set_active(false);
    fixture.select(5, PowerProfile::Performance);
    assert!(fixture.calls().is_empty());
    fixture.assert_outcome(PowerOutcome::Unavailable);
    fixture.set_active(true);
    fixture.select(6, PowerProfile::Performance);
    let set = fixture.take_call();
    fixture.error_and_step(
        &set,
        ":1.20",
        "org.freedesktop.DBus.Error.AccessDenied",
        "host policy refused",
    );
    fixture.assert_result(6, PowerOutcome::Failed);
    fixture.read(":1.20", "balanced");
    assert!(fixture.calls().is_empty());
}

#[test]
fn profile_owner_loss_reconnect_and_invalidations_discard_foreign_and_late_replies() {
    let mut fixture = BusFixture::new();
    fixture.online(":1.20");
    fixture.changed(":1.99");
    assert!(fixture.calls().is_empty());
    fixture.select(7, PowerProfile::Performance);
    let old_set = fixture.take_call();
    fixture.owner(":1.20", "");
    assert!(fixture.client.profiles.is_none());
    fixture.assert_outcome(PowerOutcome::DeviceChanged);
    fixture.reply_empty(&old_set, ":1.20");
    assert!(fixture.client.profiles.is_none());
    fixture.owner("", ":1.21");
    fixture.read(":1.21", "balanced");
    fixture.changed(":1.21");
    let old_read = fixture.take_call();
    fixture.changed(":1.21");
    fixture.reply_and_step(&old_read, ":1.21", properties("performance"));
    assert!(fixture.client.profiles.is_none());
    fixture.read(":1.21", "power-saver");
    assert_eq!(
        fixture.client.profiles.as_ref().unwrap().active,
        PowerProfile::PowerSaver
    );
    fixture.select(8, PowerProfile::Performance);
    let _set = fixture.take_call();
    fixture.client.disconnected();
    fixture.assert_result(8, PowerOutcome::Failed);
    assert!(fixture.client.profiles.is_none());
    // A fresh connection starts with a fresh bus serial space and facts.
    let mut fresh = BusFixture::new();
    fresh.online(":1.22");
    assert_eq!(
        fresh.client.profiles.as_ref().unwrap().active,
        PowerProfile::Balanced
    );
}

#[test]
fn profile_timeouts_and_seat_epochs_never_replay_a_selection() {
    let mut fixture = BusFixture::new();
    fixture.online(":1.20");
    fixture.select(9, PowerProfile::Performance);
    let late = fixture.take_call();
    fixture.advance(11);
    fixture.assert_result(9, PowerOutcome::Failed);
    fixture.reply_empty(&late, ":1.20");
    fixture.read(":1.20", "balanced");
    assert!(fixture.client.result.is_none());
    let epoch = fixture.desired.epoch.load(Ordering::Acquire);
    fixture.desired.epoch.fetch_add(1, Ordering::AcqRel);
    fixture.select_at_epoch(10, PowerProfile::Performance, epoch);
    assert!(fixture.calls().is_empty());
    fixture.assert_outcome(PowerOutcome::Unavailable);
}

#[test]
fn profile_failed_reads_have_one_manual_clock_recovery_and_never_keep_stale_capabilities() {
    let mut fixture = BusFixture::new();
    fixture.online(":1.20");
    fixture.changed(":1.20");
    let read = fixture.take_call();
    fixture.reply_and_step(&read, ":1.20", vec![dictionary(&[])]);
    assert!(fixture.client.profiles.is_none());
    fixture.select(40, PowerProfile::Performance);
    fixture.assert_outcome(PowerOutcome::Unavailable);
    fixture.advance(4);
    assert!(fixture.calls().is_empty());
    fixture.advance(1);
    let retry = fixture.take_call();
    fixture.reply_and_step(&retry, ":1.20", vec![dictionary(&[])]);
    fixture.advance(100);
    assert!(
        fixture.calls().is_empty(),
        "an incompatible service is not polled forever"
    );
    fixture.changed(":1.20");
    fixture.read(":1.20", "balanced");
    assert!(fixture.client.profiles.is_some());
    fixture.advance(100);
    assert!(fixture.calls().is_empty());
}

#[test]
fn profile_burst_completions_are_lossless_and_late_replies_do_not_complete_new_requests() {
    let mut fixture = BusFixture::new();
    for request in 50..60 {
        fixture.select(request, PowerProfile::Performance);
    }
    assert_eq!(
        fixture.client.take_results(),
        (50..60)
            .map(|request| power_result(request, PowerOutcome::Unavailable))
            .collect::<Vec<_>>()
    );
    fixture.online(":1.20");
    fixture.select(60, PowerProfile::Performance);
    let first = fixture.take_call();
    for request in 61..69 {
        fixture.select(request, PowerProfile::Balanced);
    }
    assert_eq!(
        fixture.client.take_results(),
        (61..69)
            .map(|request| power_result(request, PowerOutcome::Busy))
            .collect::<Vec<_>>()
    );
    fixture.reply_empty(&first, ":1.20");
    fixture.read(":1.20", "performance");
    assert_eq!(
        fixture.client.take_results(),
        vec![power_result(60, PowerOutcome::Accepted)]
    );
    fixture.select(69, PowerProfile::Balanced);
    let second = fixture.take_call();
    fixture.reply_empty(&first, ":1.20");
    assert!(fixture.client.take_results().is_empty());
    fixture.reply_empty(&second, ":1.20");
    fixture.read(":1.20", "balanced");
    assert_eq!(
        fixture.client.take_results(),
        vec![power_result(69, PowerOutcome::Accepted)]
    );
}

fn led(root: &std::path::Path, name: &str, maximum: &str, current: &str) -> PathBuf {
    let path = root.join(name);
    fs::create_dir(&path).unwrap();
    seeddesk_atomic_file::write(path.join("max_brightness"), maximum).unwrap();
    seeddesk_atomic_file::write(path.join("brightness"), current).unwrap();
    path
}

struct KeyboardFixture {
    // Drop open device handles before removing the backing TempDir.
    devices: keyboard::KeyboardDevices,
    logind: AttributeWriter,
    path: PathBuf,
    temporary: tempfile::TempDir,
}

impl KeyboardFixture {
    fn new(extra_status_led: bool) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let path = led(temporary.path(), "fixture::kbd_backlight", "3\n", "2\n");
        if extra_status_led {
            led(temporary.path(), "fixture::status", "3\n", "1\n");
        }
        let logind = AttributeWriter::new(temporary.path());
        let mut devices = keyboard::KeyboardDevices::new(temporary.path().into());
        devices.refresh();
        Self {
            devices,
            logind,
            path,
            temporary,
        }
    }

    fn current_id(&self) -> String {
        self.devices.snapshot()[0].id.clone()
    }
}

#[test]
fn keyboard_native_levels_off_and_firmware_changes_never_rewrite_on_refresh() {
    let mut f = KeyboardFixture::new(true);
    let controls = f.devices.snapshot();
    assert_eq!(controls.len(), 1);
    assert_eq!(controls[0].kind, BrightnessKind::Keyboard);
    assert_eq!(controls[0].maximum, 3);
    assert!(controls[0].writable);
    assert_eq!(
        f.devices.write(&controls[0].id, 0, &mut f.logind, || true),
        PowerOutcome::Accepted
    );
    assert_eq!(
        f.logind.writes,
        vec![("leds", "fixture::kbd_backlight".to_owned(), 0)]
    );
    assert_eq!(f.devices.snapshot()[0].level, 0);
    // atomic-write: exempt firmware updates the existing pinned kernel attribute.
    #[allow(clippy::disallowed_methods)]
    fs::write(f.path.join("brightness"), "3\n").unwrap();
    f.devices.refresh();
    assert_eq!(f.devices.snapshot()[0].level, 3);
    assert_eq!(
        fs::read_to_string(f.path.join("brightness")).unwrap(),
        "3\n"
    );
    assert_eq!(
        f.devices.write(&controls[0].id, 4, &mut f.logind, || true),
        PowerOutcome::Failed
    );
    assert_eq!(
        f.devices.write(&controls[0].id, 1, &mut f.logind, || false),
        PowerOutcome::Unavailable
    );
    assert_eq!(f.logind.writes.len(), 1, "a refused level reached logind");
    assert_eq!(
        fs::read_to_string(f.path.join("brightness")).unwrap(),
        "3\n"
    );
}

#[test]
fn keyboard_refusals_from_logind_and_a_level_it_did_not_reach_are_reported() {
    struct Refusing(PowerOutcome);
    impl super::super::session_brightness::BrightnessWriter for Refusing {
        fn set(&mut self, _: &'static str, _: &str, _: u32) -> PowerOutcome {
            self.0
        }
    }
    let mut f = KeyboardFixture::new(false);
    let id = f.current_id();
    for outcome in [PowerOutcome::Unavailable, PowerOutcome::Failed] {
        assert_eq!(
            f.devices.write(&id, 1, &mut Refusing(outcome), || true),
            outcome
        );
    }
    // logind answered, but the light still reads its old level.
    assert_eq!(
        f.devices
            .write(&id, 1, &mut Refusing(PowerOutcome::Accepted), || true),
        PowerOutcome::Failed
    );
    assert_eq!(f.devices.snapshot()[0].level, 2);
}

#[test]
fn keyboard_stale_maximum_attribute_and_hotplug_are_refused_before_logind_is_asked() {
    let mut f = KeyboardFixture::new(false);
    let root = f.temporary.path().to_path_buf();
    let old = f.current_id();
    // atomic-write: exempt model a range change without replacing the attribute inode.
    #[allow(clippy::disallowed_methods)]
    fs::write(f.path.join("max_brightness"), "4\n").unwrap();
    assert_eq!(
        f.devices.write(&old, 1, &mut f.logind, || true),
        PowerOutcome::DeviceChanged
    );
    let maximum = f.current_id();
    fs::rename(f.path.join("brightness"), f.path.join("retired_brightness")).unwrap();
    seeddesk_atomic_file::write(f.path.join("brightness"), "3\n").unwrap();
    assert_eq!(
        f.devices.write(&maximum, 1, &mut f.logind, || true),
        PowerOutcome::DeviceChanged
    );
    let current = f.current_id();
    // A light replaced under the same name while the write was admitted is
    // found before logind, which looks lights up by name, is asked.
    assert_eq!(
        f.devices.write(&current, 0, &mut f.logind, || {
            fs::rename(&f.path, root.join("retired")).unwrap();
            led(&root, "fixture::kbd_backlight", "4\n", "3\n");
            true
        }),
        PowerOutcome::DeviceChanged
    );
    assert!(f.logind.writes.is_empty(), "a changed light reached logind");
    assert_eq!(
        fs::read_to_string(f.path.join("brightness")).unwrap(),
        "3\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("retired/brightness")).unwrap(),
        "3\n"
    );
    assert_eq!(
        f.devices.write("../../fixture", 1, &mut f.logind, || true),
        PowerOutcome::DeviceChanged
    );
}

#[test]
fn keyboard_invalid_ranges_and_attribute_symlinks_are_not_controls() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    for (name, max, current) in [
        ("zero::kbd_backlight", "0", "0"),
        ("large::kbd_backlight", "4294967296", "0"),
        ("overflow::kbd_backlight", "2", "3"),
        ("bad::kbd_backlight", "2", "bad"),
    ] {
        led(root, name, max, current);
    }
    let path = led(root, "symlink::kbd_backlight", "2", "1");
    fs::rename(path.join("brightness"), root.join("victim")).unwrap();
    symlink(root.join("victim"), path.join("brightness")).unwrap();
    let mut devices = keyboard::KeyboardDevices::new(root.into());
    devices.refresh();
    assert!(devices.snapshot().is_empty());
    assert_eq!(fs::read_to_string(root.join("victim")).unwrap(), "1");
}

#[test]
fn control_monitor_routes_only_closed_operations_and_ends_inertly() {
    let monitor = PowerControlMonitor::inert();
    assert_eq!(monitor.snapshot(), PowerControlSnapshot::default());
    let wake = monitor.publications();
    assert!(!monitor.submit(PowerOperation::Suspend { request: 1 }));
    assert!(!monitor.submit(PowerOperation::Profile {
        request: 0,
        profile: PowerProfile::Balanced
    }));
    assert!(monitor.submit(PowerOperation::Profile {
        request: 11,
        profile: PowerProfile::Performance
    }));
    assert_eq!(
        monitor.snapshot().last_result.unwrap().outcome,
        PowerOutcome::Unavailable
    );
    assert!(!monitor.submit(PowerOperation::Profile {
        request: 11,
        profile: PowerProfile::Balanced
    }));
    assert_eq!(
        monitor.take_results(),
        vec![power_result(11, PowerOutcome::Unavailable)]
    );
    assert!(seeddesk_wait::ready(
        &*wake,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now
    )
    .unwrap());
    monitor.set_active(true);
    assert!(!monitor.submit(PowerOperation::RefreshBrightness {
        request: 12,
        kind: BrightnessKind::Keyboard
    }));
    assert!(
        monitor.shared.results.reserve(12),
        "failed queue admission must release its reservation"
    );
    let desired = Arc::clone(&monitor.desired);
    drop(monitor);
    assert!(desired.stopped.load(Ordering::Acquire));
}

#[test]
fn control_monitor_retains_each_independent_worker_completion_until_the_broker_drains() {
    let monitor = PowerControlMonitor::inert();
    assert!(monitor.shared.results.reserve(70));
    assert!(monitor.shared.results.reserve(71));
    let keyboard = power_result(71, PowerOutcome::Accepted);
    let profile = power_result(70, PowerOutcome::Failed);
    monitor.shared.complete(keyboard);
    monitor.shared.complete(profile);
    monitor.shared.complete(keyboard);
    monitor
        .shared
        .complete(power_result(72, PowerOutcome::Accepted));
    assert_eq!(monitor.take_results(), vec![keyboard, profile]);
    assert!(monitor.take_results().is_empty());
}

#[test]
fn control_monitor_claims_only_keyboard_refreshes_and_keyboard_device_identities() {
    let monitor = PowerControlMonitor::inert();
    assert!(!monitor.submit(PowerOperation::RefreshBrightness {
        request: 80,
        kind: BrightnessKind::Monitor
    }));
    assert!(!monitor.submit(PowerOperation::DeviceBrightness {
        request: 81,
        device: "monitor:1:2".into(),
        level: 1
    }));
    assert!(monitor.take_results().is_empty());
    assert!(monitor.submit(PowerOperation::RefreshBrightness {
        request: 82,
        kind: BrightnessKind::Keyboard
    }));
    assert!(monitor.submit(PowerOperation::DeviceBrightness {
        request: 83,
        device: "kbd:1:2".into(),
        level: 0
    }));
    assert_eq!(
        monitor.take_results(),
        vec![
            power_result(82, PowerOutcome::Unavailable),
            power_result(83, PowerOutcome::Unavailable),
        ]
    );
}
