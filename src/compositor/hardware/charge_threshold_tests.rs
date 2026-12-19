use super::*;
use crate::desktop_protocol::{
    validate_power_operation, validate_power_state, PowerOperation, PowerState,
};

const BAT0: &str = "/org/freedesktop/UPower/devices/battery_BAT0";
const BAT1: &str = "/org/freedesktop/UPower/devices/battery_BAT1";
const OWNER: &str = ":1.42";

fn dictionary(entries: Vec<(&str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: entries
            .into_iter()
            .map(|(key, value)| {
                Value::DictEntry(
                    Box::new(Value::Str(key.into())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            })
            .collect(),
    }
}
fn properties(enabled: bool) -> Vec<Value> {
    vec![dictionary(vec![
        ("Type", Value::Uint32(2)),
        ("NativePath", Value::Str("BAT0".into())),
        ("Model", Value::Str("Fixture battery".into())),
        ("Serial", Value::Str("fixture-0".into())),
        ("PowerSupply", Value::Bool(true)),
        ("IsPresent", Value::Bool(true)),
        ("IsRechargeable", Value::Bool(true)),
        ("ChargeThresholdSupported", Value::Bool(true)),
        ("ChargeThresholdEnabled", Value::Bool(enabled)),
        ("ChargeStartThreshold", Value::Uint32(60)),
        ("ChargeEndThreshold", Value::Uint32(80)),
    ])]
}
fn replace(body: &mut [Value], key: &str, value: Option<Value>) {
    let Value::Array { items, .. } = &mut body[0] else {
        unreachable!()
    };
    items.retain(|row| !matches!(row, Value::DictEntry(k,_) if k.as_str() == Some(key)));
    if let Some(value) = value {
        items.push(Value::DictEntry(
            Box::new(Value::Str(key.into())),
            Box::new(Value::Variant(Box::new(value))),
        ));
    }
}

fn properties_with(enabled: bool, key: &str, value: Option<Value>) -> Vec<Value> {
    let mut body = properties(enabled);
    replace(&mut body, key, value);
    body
}

fn properties_changed_signal(path: &str, key: &str) -> Message {
    let mut signal =
        Message::signal(path, PROPERTIES_INTERFACE, "PropertiesChanged").with_body(vec![
            Value::Str(INTERFACE.into()),
            dictionary(vec![]),
            Value::strings([key.into()]),
        ]);
    signal.sender = Some(OWNER.into());
    signal
}

#[derive(Default)]
struct FakeBus {
    serial: u32,
    calls: Vec<Message>,
}
impl Bus for FakeBus {
    fn send(&mut self, mut message: Message) -> Result<u32> {
        self.serial += 1;
        message.serial = self.serial;
        self.calls.push(message);
        Ok(self.serial)
    }
}
struct Fixture {
    bus: FakeBus,
    client: Client,
    now: Instant,
    admission: Admission,
}
impl Fixture {
    fn new() -> Self {
        let now = crate::clock::behaviour();
        let mut bus = FakeBus::default();
        let client = Client::start(&mut bus, now).unwrap();
        let mut f = Self {
            bus,
            client,
            now,
            admission: Admission {
                active: true,
                epoch: 1,
            },
        };
        let calls = f.calls();
        assert_eq!(calls.len(), 3);
        for call in calls {
            assert!(call.is(BUS_INTERFACE, "AddMatch"));
            f.reply(&call, BUS_SERVICE, vec![]);
        }
        f
    }
    fn calls(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.bus.calls)
    }
    fn only(&mut self, interface: &str, member: &str) -> Message {
        let calls = self.calls();
        assert_eq!(calls.len(), 1, "expected {member}: {calls:?}");
        assert!(calls[0].is(interface, member), "{:?}", calls[0]);
        calls.into_iter().next().unwrap()
    }
    fn step(&mut self) {
        self.client
            .step(&mut self.bus, self.admission, self.now)
            .unwrap();
    }
    fn message(&mut self, message: &Message) -> bool {
        let handled = self
            .client
            .message(&mut self.bus, message, self.admission, self.now)
            .unwrap();
        self.step();
        handled
    }
    fn reply(&mut self, call: &Message, sender: &str, body: Vec<Value>) {
        let mut reply = Message::reply_to(call, body);
        reply.sender = Some(sender.into());
        assert!(self.message(&reply));
    }
    fn error(&mut self, call: &Message, sender: &str, name: &str) {
        let mut reply = Message::error_to(call, name, "fixture refusal");
        reply.sender = Some(sender.into());
        assert!(self.message(&reply));
    }
    fn online(&mut self, paths: &[&str]) {
        let lookup = self.only(BUS_INTERFACE, "GetNameOwner");
        assert_eq!(lookup.body, vec![Value::Str(SERVICE.into())]);
        self.reply(&lookup, BUS_SERVICE, vec![Value::Str(OWNER.into())]);
        self.enumerate(paths);
        let reads = self.calls();
        assert_eq!(
            reads.len(),
            paths.iter().filter(|path| **path != DISPLAY).count()
        );
        for read in reads {
            assert!(read.is(PROPERTIES_INTERFACE, "GetAll"));
            self.reply(&read, OWNER, properties(false));
        }
    }
    fn enumerate(&mut self, paths: &[&str]) {
        let call = self.only(SERVICE, "EnumerateDevices");
        self.reply(
            &call,
            OWNER,
            vec![Value::Array {
                element: "o".into(),
                items: paths
                    .iter()
                    .map(|p| Value::ObjectPath((*p).into()))
                    .collect(),
            }],
        );
    }
    fn id(&self) -> String {
        self.client.snapshot()[0].id.clone()
    }
    fn select_id(&mut self, request: u64, id: &str, enabled: bool) {
        self.client
            .submit(
                &mut self.bus,
                request,
                id,
                enabled,
                self.admission,
                self.now,
            )
            .unwrap();
    }
    fn select(&mut self, request: u64, enabled: bool) {
        self.select_id(request, &self.id(), enabled);
    }
    fn read(&mut self, enabled: bool) {
        let call = self.only(PROPERTIES_INTERFACE, "GetAll");
        assert_eq!(call.destination.as_deref(), Some(OWNER));
        assert_eq!(call.path.as_deref(), Some(BAT0));
        self.reply(&call, OWNER, properties(enabled));
    }
    fn outcome(&mut self, request: u64, outcome: PowerOutcome) {
        assert_eq!(
            self.client.take_results(),
            vec![PowerResult { request, outcome }]
        );
    }
    fn owner(&mut self, new: &str) {
        let mut signal =
            Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
                Value::Str(SERVICE.into()),
                Value::Str(OWNER.into()),
                Value::Str(new.into()),
            ]);
        signal.sender = Some(BUS_SERVICE.into());
        assert!(self.message(&signal));
    }
    fn removed(&mut self) {
        let mut signal = Message::signal(PATH, SERVICE, "DeviceRemoved")
            .with_body(vec![Value::ObjectPath(BAT0.into())]);
        signal.sender = Some(OWNER.into());
        assert!(self.message(&signal));
    }
    fn online_bat0() -> Self {
        let mut f = Self::new();
        f.online(&[BAT0]);
        f
    }
    fn advance(&mut self, duration: Duration) {
        self.now += duration;
        self.step();
    }
    #[track_caller]
    fn reply_ignored(&mut self, call: &Message, body: Vec<Value>) {
        let mut reply = Message::reply_to(call, body);
        reply.sender = Some(OWNER.into());
        assert!(!self.message(&reply));
    }
    fn begin_write(
        &mut self,
        request: u64,
        current_enabled: bool,
        desired_enabled: bool,
    ) -> Message {
        self.select(request, desired_enabled);
        self.read(current_enabled);
        self.only(INTERFACE, "EnableChargeThreshold")
    }
    fn complete_write(&mut self, request: u64, current_enabled: bool, desired_enabled: bool) {
        let write = self.begin_write(request, current_enabled, desired_enabled);
        self.reply(&write, OWNER, vec![]);
    }
    fn changed(&mut self, key: &str) {
        assert!(self.message(&properties_changed_signal(BAT0, key)));
    }
}

#[test]
fn advertised_capability_and_exact_optional_readings_have_typed_bounds() {
    let (_, control) = parse(&properties(true)).unwrap().unwrap();
    assert!(control.supported);
    assert_eq!(
        (control.enabled, control.start, control.end),
        (Some(true), Some(60), Some(80))
    );
    let mut body = properties(false);
    for key in [
        "ChargeThresholdSupported",
        "ChargeThresholdEnabled",
        "ChargeStartThreshold",
        "ChargeEndThreshold",
    ] {
        replace(&mut body, key, None);
    }
    let (_, old) = parse(&body).unwrap().unwrap();
    assert!(!old.supported);
    assert_eq!((old.enabled, old.start, old.end), (None, None, None));
    for number in [0, 100, u32::MAX] {
        let body = properties_with(true, "ChargeEndThreshold", Some(Value::Uint32(number)));
        assert_eq!(
            parse(&body).unwrap().unwrap().1.end,
            (number <= 100).then_some(number as u8)
        );
    }
    for (key, value) in [
        ("ChargeStartThreshold", Value::Uint32(101)),
        ("ChargeEndThreshold", Value::Int32(80)),
        ("ChargeThresholdSupported", Value::Uint32(1)),
        ("ChargeThresholdEnabled", Value::Str("true".into())),
        ("NativePath", Value::Str("x".repeat(257))),
        ("Serial", Value::Str("bad\nidentity".into())),
    ] {
        assert!(
            parse(&properties_with(false, key, Some(value))).is_err(),
            "{key}"
        );
    }
    for key in ["IsPresent", "IsRechargeable", "ChargeThresholdSupported"] {
        assert!(
            !parse(&properties_with(true, key, Some(Value::Bool(false))))
                .unwrap()
                .unwrap()
                .1
                .supported
        );
    }
    let mut duplicate = properties(false);
    let Value::Array { items, .. } = &mut duplicate[0] else {
        unreachable!()
    };
    items.push(items[0].clone());
    assert!(parse(&duplicate).is_err());
    assert!(
        parse(&properties_with(false, "Type", Some(Value::Uint32(1))))
            .unwrap()
            .is_none()
    );
}

#[test]
fn individual_batteries_exclude_composite_and_inventories_are_bounded() {
    let mut f = Fixture::new();
    f.online(&[BAT0, DISPLAY, BAT1]);
    let controls = f.client.snapshot();
    assert_eq!(controls.len(), 2);
    assert_ne!(controls[0].id, controls[1].id);
    assert!(f.calls().is_empty());
    let call = Message::call(OWNER, PATH, SERVICE, "EnumerateDevices");
    for (element, items) in [
        ("s", vec![Value::Str(BAT0.into())]),
        ("o", vec![Value::ObjectPath(BAT0.into()); 65]),
        ("o", vec![Value::ObjectPath("/outside/BAT0".into())]),
        ("o", vec![Value::ObjectPath(BAT0.into()); 2]),
    ] {
        let reply = Message::reply_to(
            &call,
            vec![Value::Array {
                element: element.into(),
                items,
            }],
        );
        assert!(enumeration(&reply).is_err());
    }
}

#[test]
fn one_deliberate_toggle_requires_fresh_capability_and_matching_readback() {
    let mut f = Fixture::online_bat0();
    f.select(1, true);
    assert!(f.client.take_results().is_empty());
    f.read(false);
    let write = f.only(INTERFACE, "EnableChargeThreshold");
    assert_eq!(write.destination.as_deref(), Some(OWNER));
    assert_eq!(write.path.as_deref(), Some(BAT0));
    assert_eq!(write.body, vec![Value::Bool(true)]);
    f.reply(&write, ":1.99", vec![]);
    assert!(f.calls().is_empty());
    assert!(f.client.take_results().is_empty());
    f.reply(&write, OWNER, vec![]);
    assert!(f.client.take_results().is_empty());
    f.read(true);
    f.outcome(1, PowerOutcome::Accepted);
    let observed = f.client.snapshot();
    assert_eq!(
        (observed[0].enabled, observed[0].start, observed[0].end),
        (Some(true), Some(60), Some(80))
    );
    assert!(f.calls().is_empty());
    f.select(2, true);
    f.read(true);
    f.outcome(2, PowerOutcome::Accepted);
    assert!(
        f.calls().is_empty(),
        "repeated selection must not write again"
    );
    let write = f.begin_write(3, true, false);
    assert_eq!(write.body, vec![Value::Bool(false)]);
    f.reply(&write, OWNER, vec![]);
    f.read(true);
    f.outcome(3, PowerOutcome::Failed);
    assert_eq!(f.client.snapshot()[0].enabled, Some(true));
    assert!(f.calls().is_empty(), "mismatch never causes a rewrite");
}

#[test]
fn missing_old_or_refused_providers_never_gain_an_alternate_write_route() {
    let mut absent = Fixture::new();
    let owner = absent.only(BUS_INTERFACE, "GetNameOwner");
    absent.error(
        &owner,
        BUS_SERVICE,
        "org.freedesktop.DBus.Error.NameHasNoOwner",
    );
    absent.select_id(1, "charge:old", true);
    absent.outcome(1, PowerOutcome::Unavailable);
    assert!(absent.calls().is_empty());
    for capability in [None, Some(false)] {
        let mut f = Fixture::online_bat0();
        f.select(2, true);
        let read = f.only(PROPERTIES_INTERFACE, "GetAll");
        let body = properties_with(
            false,
            "ChargeThresholdSupported",
            capability.map(Value::Bool),
        );
        f.reply(&read, OWNER, body);
        f.outcome(2, PowerOutcome::Unavailable);
        assert!(!f.client.snapshot()[0].supported);
        assert!(f.calls().is_empty());
    }
    for (error, outcome) in [
        (
            "org.freedesktop.DBus.Error.AccessDenied",
            PowerOutcome::Inhibited,
        ),
        (
            "org.freedesktop.DBus.Error.UnknownMethod",
            PowerOutcome::Unavailable,
        ),
        (
            "org.freedesktop.UPower.Device.GeneralError",
            PowerOutcome::Failed,
        ),
    ] {
        let mut f = Fixture::online_bat0();
        let write = f.begin_write(3, false, true);
        f.error(&write, OWNER, error);
        f.outcome(3, outcome);
        f.read(false);
        assert!(f.calls().is_empty());
    }
}

#[test]
fn provider_and_battery_replacement_invalidate_old_requests_and_ids() {
    let mut f = Fixture::online_bat0();
    let id = f.id();
    f.select(1, true);
    let before = f.only(PROPERTIES_INTERFACE, "GetAll");
    let replaced = properties_with(false, "Serial", Some(Value::Str("replacement".into())));
    f.reply(&before, OWNER, replaced);
    f.outcome(1, PowerOutcome::DeviceChanged);
    assert_ne!(f.id(), id);
    assert!(f.calls().is_empty());
    f.select_id(2, &id, true);
    f.outcome(2, PowerOutcome::DeviceChanged);
    f.select(3, true);
    let late = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.removed();
    f.outcome(3, PowerOutcome::DeviceChanged);
    f.enumerate(&[BAT0]);
    f.read(false);
    assert_ne!(f.id(), id);
    f.reply_ignored(&late, properties(false));
    assert!(f.calls().is_empty());
    let previous = f.id();
    let late_write = f.begin_write(4, false, true);
    f.owner(":1.43");
    f.outcome(4, PowerOutcome::DeviceChanged);
    assert!(f.client.snapshot().is_empty());
    f.reply_ignored(&late_write, vec![]);
    f.select_id(5, &previous, true);
    f.outcome(5, PowerOutcome::DeviceChanged);
    let calls = f.calls();
    assert!(calls
        .iter()
        .all(|call| call.destination.as_deref() == Some(":1.43")
            && call.is(SERVICE, "EnumerateDevices")));
}

#[test]
fn manual_timeouts_lost_readback_and_seat_epochs_never_replay_writes() {
    for phase in [Read::Before, Read::After] {
        let mut f = Fixture::online_bat0();
        if phase == Read::After {
            f.complete_write(1, false, true);
        } else {
            f.select(1, true);
        }
        let late = f.only(PROPERTIES_INTERFACE, "GetAll");
        f.advance(TIMEOUT);
        f.outcome(1, PowerOutcome::Failed);
        assert!(f.client.snapshot().is_empty());
        f.reply_ignored(&late, properties(true));
        assert!(f.calls().is_empty());
    }
    let mut f = Fixture::online_bat0();
    f.select(2, true);
    let late = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.admission.epoch += 1;
    f.step();
    f.outcome(2, PowerOutcome::Unavailable);
    f.reply_ignored(&late, properties(false));
    f.read(false);
    f.admission.active = false;
    f.select(3, true);
    f.outcome(3, PowerOutcome::Unavailable);
    assert!(f.calls().is_empty());
    f.admission.active = true;
    let _write = f.begin_write(4, false, true);
    f.client.disconnected();
    f.outcome(4, PowerOutcome::Failed);
    assert!(f.client.snapshot().is_empty());
}

#[test]
fn property_events_refresh_only_relevant_facts_and_never_write_preferences() {
    let mut f = Fixture::online_bat0();
    let id = f.id();
    f.changed("Percentage");
    assert!(f.calls().is_empty());
    f.changed("ChargeThresholdEnabled");
    assert!(f.client.snapshot().is_empty());
    let stale = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.changed("ChargeEndThreshold");
    let fresh = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.reply_ignored(&stale, properties(false));
    f.reply(&fresh, OWNER, properties(true));
    assert_eq!(f.id(), id);
    assert_eq!(f.client.snapshot()[0].enabled, Some(true));
    f.advance(Duration::from_secs(10_000));
    assert!(f.calls().is_empty(), "no periodic reads or writes");
    assert!(
        !f.message(&properties_changed_signal(DISPLAY, "Percentage")),
        "the existing composite-battery observer must still receive this"
    );
}

#[test]
fn unanswered_mutation_and_refused_readback_remain_unconfirmed_without_retry() {
    let mut f = Fixture::online_bat0();
    let late = f.begin_write(1, false, true);
    f.advance(TIMEOUT);
    f.outcome(1, PowerOutcome::Failed);
    f.reply_ignored(&late, vec![]);
    f.read(true);
    assert!(f.client.take_results().is_empty());
    assert!(f.calls().is_empty());

    f.complete_write(2, true, false);
    let readback = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.error(&readback, OWNER, "org.freedesktop.DBus.Error.AccessDenied");
    f.outcome(2, PowerOutcome::Failed);
    assert!(f.client.snapshot().is_empty());
    assert!(f.calls().is_empty());
}

#[test]
fn a_battery_that_disappears_before_dispatch_is_changed_without_a_write() {
    let mut f = Fixture::online_bat0();
    f.select(1, true);
    let before = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.error(&before, OWNER, "org.freedesktop.DBus.Error.UnknownObject");
    f.outcome(1, PowerOutcome::DeviceChanged);
    assert!(f.client.snapshot().is_empty());
    assert!(f.calls().is_empty());
}

#[test]
fn a_write_notification_can_resynchronize_readback_once_without_rewriting() {
    let mut f = Fixture::online_bat0();
    f.complete_write(1, false, true);
    let older = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.changed("ChargeThresholdEnabled");
    assert!(f.calls().is_empty());
    f.reply(&older, OWNER, properties(true));
    assert!(f.client.take_results().is_empty());
    f.read(true);
    f.outcome(1, PowerOutcome::Accepted);
    assert!(f.calls().is_empty());

    f.complete_write(2, true, false);
    let older = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.changed("ChargeThresholdEnabled");
    f.reply(&older, OWNER, properties(false));
    let resampled = f.only(PROPERTIES_INTERFACE, "GetAll");
    f.changed("ChargeEndThreshold");
    f.reply(&resampled, OWNER, properties(false));
    f.outcome(2, PowerOutcome::Failed);
    // An ordinary observation may refresh uncertain state; it never writes.
    f.read(false);
    assert!(f.calls().is_empty());
}

#[test]
fn simultaneous_selections_are_explicitly_busy_and_results_are_lossless() {
    let mut f = Fixture::online_bat0();
    let id = f.id();
    f.select(10, true);
    for request in 11..16 {
        f.select_id(request, &id, false);
    }
    assert_eq!(
        f.client.take_results(),
        (11..16)
            .map(|request| PowerResult {
                request,
                outcome: PowerOutcome::Busy
            })
            .collect::<Vec<_>>()
    );
    f.read(false);
    let write = f.only(INTERFACE, "EnableChargeThreshold");
    f.reply(&write, OWNER, vec![]);
    f.read(true);
    f.outcome(10, PowerOutcome::Accepted);
}

#[test]
fn charge_protocol_preserves_unknowns_and_allows_only_closed_boolean_actions() {
    let f = Fixture::online_bat0();
    let mut state = PowerState {
        charge_thresholds: f.client.snapshot(),
        ..Default::default()
    };
    validate_power_state(&state).unwrap();
    let operation = PowerOperation::ChargeThreshold {
        request: 7,
        device: f.id(),
        enabled: true,
    };
    validate_power_operation(&operation).unwrap();
    assert_eq!(operation.request(), Some(7));
    let encoded = serde_json::to_string(&operation).unwrap();
    assert_eq!(
        serde_json::from_str::<PowerOperation>(&encoded).unwrap(),
        operation
    );
    for body in [
        r#"{"operation":"charge_threshold","request":7,"device":"charge:1","enabled":true,"end":80}"#,
        r#"{"operation":"charge_threshold","request":7,"device":"charge:1","enabled":80}"#,
    ] {
        assert!(serde_json::from_str::<PowerOperation>(body).is_err());
    }
    for device in ["", "../battery", &"a".repeat(257)] {
        assert!(validate_power_operation(&PowerOperation::ChargeThreshold {
            request: 7,
            device: device.into(),
            enabled: true
        })
        .is_err());
    }
    assert!(validate_power_operation(&PowerOperation::ChargeThreshold {
        request: 0,
        device: f.id(),
        enabled: true
    })
    .is_err());
    state.charge_thresholds[0].start = Some(101);
    assert!(validate_power_state(&state).is_err());
    state.charge_thresholds[0].start = None;
    state.charge_thresholds[0].end = None;
    state.charge_thresholds[0].enabled = None;
    validate_power_state(&state).unwrap();
    state
        .charge_thresholds
        .push(state.charge_thresholds[0].clone());
    assert!(validate_power_state(&state).is_err());
}
