//! Synthetic provider only. No test opens a bus or consumes a real SIM attempt.

use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;

use seeddesk_app_services::dbus::{Error, Message, Value};

use super::sim::*;
use super::{nm, sim_client as wire};

fn sample(lock: Lock, remaining: Option<u32>) -> Snapshot {
    Snapshot {
        target: Target {
            network_owner: ":1.21".into(),
            device: "/org/freedesktop/NetworkManager/Devices/8".into(),
            modem_owner: ":1.42".into(),
            modem: "/org/freedesktop/ModemManager1/Modem/3".into(),
            sim: "/org/freedesktop/ModemManager1/SIM/7".into(),
            sim_identifier: Some("synthetic-iccid-a".into()),
        },
        lock,
        retries: remaining.map(|n| (lock.code(), n)).into_iter().collect(),
        active: Some(true),
    }
}

fn pin(text: &str) -> Credentials {
    Credentials::Pin(Secret::new(text.into()))
}
fn submit(shown: Snapshot, credentials: Credentials) -> Action {
    Action::Submit {
        shown: Box::new(shown),
        credentials,
    }
}
fn puk(puk: &str, new_pin: &str, confirmation: &str) -> Credentials {
    Credentials::Puk {
        puk: Secret::new(puk.into()),
        new_pin: Secret::new(new_pin.into()),
        confirmation: Secret::new(confirmation.into()),
    }
}

struct Fake {
    readings: VecDeque<Result<Snapshot, Failure>>,
    reply: Reply,
    events: Vec<&'static str>,
    cancel_on_read: Option<Rc<Cell<bool>>>,
    cancel_on_send: Option<Rc<Cell<bool>>>,
}

impl Fake {
    fn new(readings: impl IntoIterator<Item = Result<Snapshot, Failure>>, reply: Reply) -> Self {
        Self {
            readings: readings.into_iter().collect(),
            reply,
            events: vec![],
            cancel_on_read: None,
            cancel_on_send: None,
        }
    }
}

impl Provider for Fake {
    fn read(&mut self, _: &str) -> Result<Snapshot, Failure> {
        self.events.push("read");
        if let Some(flag) = &self.cancel_on_read {
            flag.set(true);
        }
        self.readings.pop_front().expect("unexpected extra reading")
    }
    fn send(&mut self, target: &Target, _: &Credentials) -> Reply {
        assert_eq!(target.modem_owner, ":1.42");
        self.events.push("send");
        if let Some(flag) = &self.cancel_on_send {
            flag.set(true);
        }
        self.reply
    }
}

#[test]
fn supported_locks_and_authoritative_counts_are_not_guessed() {
    assert_eq!(Lock::from_code(2), Lock::Pin);
    assert_eq!(Lock::from_code(4), Lock::Puk);
    for code in [3, 5, 6, 16, 999] {
        assert_eq!(Lock::from_code(code), Lock::Unsupported(code));
    }
    let mut current = sample(Lock::Pin, None);
    current.retries.insert(Lock::Puk.code(), 10);
    assert_eq!(current.remaining(), None);
    assert_eq!(current.can_submit(), Err(Failure::UnknownRetries));
    current.retries.insert(Lock::Pin.code(), 0);
    assert_eq!(current.can_submit(), Err(Failure::Exhausted));
    current.retries.insert(Lock::Pin.code(), 1);
    assert_eq!(current.can_submit(), Ok(()));
    for unknown in [999, u32::MAX] {
        current.retries.insert(Lock::Pin.code(), unknown);
        assert_eq!(current.remaining(), None);
        assert_eq!(current.can_submit(), Err(Failure::UnknownRetries));
    }
    current.retries.insert(Lock::Pin.code(), 1);
    current.target.sim_identifier = None;
    assert_eq!(current.can_submit(), Err(Failure::UnknownIdentity));
}

#[test]
fn empty_unlocked_unsupported_and_inactive_states_cannot_send() {
    for (lock, failure) in [
        (Lock::None, Failure::AlreadyUnlocked),
        (Lock::Unknown, Failure::UnknownLock),
        (Lock::Unsupported(3), Failure::UnsupportedLock),
    ] {
        assert_eq!(sample(lock, Some(3)).can_submit(), Err(failure));
    }
    let mut current = sample(Lock::Puk, Some(10));
    current.active = Some(false);
    assert_eq!(current.can_submit(), Err(Failure::InactiveSim));
    current.active = None; // Older MM omits Active; this is still Modem.Sim.
    assert_eq!(current.can_submit(), Ok(()));
}

#[test]
fn pin_and_puk_validation_preserve_leading_zeroes_and_require_ascii_digits() {
    for valid in ["0000", "01234567"] {
        assert_eq!(pin(valid).validate(Lock::Pin), Ok(()));
    }
    for invalid in [
        "",
        "123",
        "123456789",
        "12 34",
        "１２３４",
        "+1234",
        "1234\n",
    ] {
        assert_eq!(pin(invalid).validate(Lock::Pin), Err(Failure::InvalidPin));
    }
    assert_eq!(puk("00123456", "0000", "0000").validate(Lock::Puk), Ok(()));
    for invalid in ["1234567", "123456789", "1234 678", "1234567x"] {
        assert_eq!(
            puk(invalid, "1234", "1234").validate(Lock::Puk),
            Err(Failure::InvalidPuk)
        );
    }
    assert_eq!(
        puk("00123456", "123", "123").validate(Lock::Puk),
        Err(Failure::InvalidPin)
    );
    assert_eq!(
        puk("00123456", "1234", "1235").validate(Lock::Puk),
        Err(Failure::ConfirmationMismatch)
    );
    assert_eq!(pin("1234").validate(Lock::Puk), Err(Failure::LockChanged));
    assert_eq!(
        puk("00123456", "1234", "1234").validate(Lock::Pin),
        Err(Failure::LockChanged)
    );
}

#[test]
fn invalid_input_never_even_reads_the_provider() {
    let mut provider = Fake::new([], Reply::Accepted);
    let action = submit(sample(Lock::Pin, Some(3)), pin("bad-code"));
    assert!(matches!(
        perform(&mut provider, &action, || false),
        Outcome::NotSent {
            reason: Failure::InvalidPin,
            ..
        }
    ));
    assert!(provider.events.is_empty());
}

#[test]
fn every_service_device_modem_sim_and_identity_change_refuses_without_send() {
    let shown = sample(Lock::Pin, Some(3));
    let action = submit(shown.clone(), pin("1234"));
    let mut replacements = vec![];
    for field in 0..6 {
        let mut replaced = shown.clone();
        match field {
            0 => replaced.target.network_owner = ":1.22".into(),
            1 => replaced.target.device.push('1'),
            2 => replaced.target.modem_owner = ":1.43".into(),
            3 => replaced.target.modem.push('1'),
            4 => replaced.target.sim.push('1'),
            _ => replaced.target.sim_identifier = Some("synthetic-iccid-b".into()),
        }
        replacements.push(replaced);
    }
    for mut replacement in replacements {
        // A replacement's unlocked state must not look like this SIM recovered.
        replacement.lock = Lock::None;
        let mut provider = Fake::new([Ok(replacement)], Reply::Accepted);
        assert_eq!(
            perform(&mut provider, &action, || false),
            Outcome::NotSent {
                reason: Failure::TargetChanged,
                current: None,
            }
        );
        assert_eq!(provider.events, ["read"]);
    }
}

#[test]
fn a_lock_or_retry_change_requires_a_fresh_deliberate_review() {
    let shown = sample(Lock::Pin, Some(3));
    let action = submit(shown.clone(), pin("1234"));
    for (current, expected) in [
        (sample(Lock::Puk, Some(10)), Failure::LockChanged),
        (sample(Lock::Pin, Some(2)), Failure::RetriesChanged),
        (sample(Lock::Pin, None), Failure::RetriesChanged),
    ] {
        let mut provider = Fake::new([Ok(current)], Reply::Accepted);
        assert!(
            matches!(perform(&mut provider, &action, || false), Outcome::NotSent { reason, .. } if reason == expected)
        );
        assert_eq!(provider.events, ["read"]);
    }
}

#[test]
fn one_attempt_is_followed_by_readback_even_for_denial_or_uncertainty() {
    for reply in [
        Reply::Accepted,
        Reply::Rejected(Failure::Denied),
        Reply::Rejected(Failure::IncorrectCode),
        Reply::Rejected(Failure::Unsupported),
        Reply::Uncertain,
    ] {
        let shown = sample(Lock::Pin, Some(3));
        let after = sample(Lock::Pin, Some(2));
        let action = submit(shown.clone(), pin("1234"));
        let mut provider = Fake::new([Ok(shown), Ok(after.clone())], reply);
        let outcome = perform(&mut provider, &action, || false);
        assert_eq!(
            outcome,
            Outcome::Attempted {
                reply,
                current: Ok(after)
            }
        );
        assert!(!outcome.reports_unlocked());
        assert_eq!(provider.events, ["read", "send", "read"]);
    }
}

#[test]
fn accepted_reply_does_not_fabricate_unlock_or_counter_reset() {
    let shown = sample(Lock::Puk, Some(1));
    for after in [
        sample(Lock::Puk, Some(1)),
        sample(Lock::Puk, None),
        sample(Lock::None, None),
    ] {
        let action = submit(shown.clone(), puk("00123456", "0000", "0000"));
        let mut provider = Fake::new([Ok(shown.clone()), Ok(after.clone())], Reply::Accepted);
        let outcome = perform(&mut provider, &action, || false);
        assert_eq!(outcome.snapshot(), Some(&after));
        assert_eq!(outcome.reports_unlocked(), after.lock == Lock::None);
        assert_eq!(outcome.snapshot().unwrap().remaining(), after.remaining());
    }
}

#[test]
fn unreadable_or_replaced_readback_never_confirms_success() {
    let shown = sample(Lock::Pin, Some(3));
    let action = submit(shown.clone(), pin("1234"));
    let mut replacement = sample(Lock::None, Some(3));
    replacement.target.sim_identifier = Some("synthetic-iccid-b".into());
    for after in [Err(Failure::Transport), Ok(replacement)] {
        let mut provider = Fake::new([Ok(shown.clone()), after], Reply::Accepted);
        let outcome = perform(&mut provider, &action, || false);
        assert!(matches!(
            outcome,
            Outcome::Attempted {
                current: Err(_),
                ..
            }
        ));
        assert!(!outcome.reports_unlocked());
        assert_eq!(provider.events, ["read", "send", "read"]);
    }
}

#[test]
fn cancel_before_dispatch_stops_send_and_cancel_after_dispatch_still_reads() {
    let shown = sample(Lock::Pin, Some(3));
    let action = submit(shown.clone(), pin("1234"));
    let mut never = Fake::new([], Reply::Accepted);
    assert!(matches!(
        perform(&mut never, &action, || true),
        Outcome::NotSent {
            reason: Failure::Cancelled,
            ..
        }
    ));
    assert!(never.events.is_empty());
    let cancelled = Rc::new(Cell::new(false));
    let mut before = Fake::new([Ok(shown.clone())], Reply::Accepted);
    before.cancel_on_read = Some(cancelled.clone());
    assert!(matches!(
        perform(&mut before, &action, || cancelled.get()),
        Outcome::NotSent {
            reason: Failure::Cancelled,
            ..
        }
    ));
    assert_eq!(before.events, ["read"]);
    cancelled.set(false);
    let mut during = Fake::new([Ok(shown), Ok(sample(Lock::None, None))], Reply::Accepted);
    during.cancel_on_send = Some(cancelled.clone());
    assert!(perform(&mut during, &action, || cancelled.get()).reports_unlocked());
    assert_eq!(during.events, ["read", "send", "read"]);
}

fn ready() -> Conversation {
    let mut conversation = Conversation::default();
    let shown = sample(Lock::Pin, Some(3));
    let request = conversation.read(shown.target.device.clone()).unwrap();
    assert!(conversation.finish(request.ticket, Outcome::Read(Ok(shown))));
    conversation
}

#[test]
fn form_tickets_cancel_queued_work_and_ignore_late_answers() {
    let mut conversation = Conversation::default();
    let first = conversation.read("first".into()).unwrap();
    let second = conversation.read("second".into()).unwrap();
    assert!(first.is_cancelled());
    assert!(!second.is_cancelled());
    assert!(!conversation.finish(first.ticket, Outcome::Read(Ok(sample(Lock::Pin, Some(3))))));
    assert_eq!(conversation.phase, Phase::Loading);
    conversation.cancel();
    assert!(second.is_cancelled());
    assert!(!conversation.finish(second.ticket, Outcome::Read(Err(Failure::Transport))));
    assert_eq!(
        conversation.phase,
        Phase::Cancelled {
            submission_was_pending: false
        }
    );
}

#[test]
fn recreated_forms_do_not_accept_an_older_forms_ticket_and_drop_cancels_work() {
    let mut old = ready();
    let request = old.submit(pin("0000")).unwrap();
    drop(old);
    assert!(request.is_cancelled());
    let mut replacement = Conversation::default();
    let fresh = replacement.read("replacement".into()).unwrap();
    assert_ne!(request.ticket, fresh.ticket);
    assert!(!replacement.finish(request.ticket, Outcome::Read(Ok(sample(Lock::None, None)))));
    replacement.cancel();
    replacement.cancel();
    assert!(fresh.is_cancelled());
}

#[test]
fn submit_returns_invalid_drafts_and_needs_explicit_reread_after_attempt() {
    let mut conversation = ready();
    let invalid = pin("12x4");
    let returned = conversation.submit(invalid.clone()).unwrap_err();
    assert_eq!(returned, (Failure::InvalidPin, invalid));
    assert!(matches!(conversation.phase, Phase::Ready(_)));
    let request = conversation.submit(pin("0000")).unwrap();
    assert_eq!(
        conversation.submit(pin("1111")).unwrap_err().0,
        Failure::Busy
    );
    assert!(!conversation.finish(request.ticket, Outcome::Read(Ok(sample(Lock::None, None)))));
    assert!(conversation.finish(
        request.ticket,
        Outcome::Attempted {
            reply: Reply::Uncertain,
            current: Ok(sample(Lock::Pin, Some(2)))
        }
    ));
    assert_eq!(
        conversation.submit(pin("0000")).unwrap_err().0,
        Failure::ReadRequired
    );
    let reread = conversation
        .read(sample(Lock::Pin, Some(2)).target.device)
        .unwrap();
    assert!(conversation.finish(reread.ticket, Outcome::Read(Ok(sample(Lock::Pin, Some(2))))));
    let pending = conversation.submit(pin("0000")).unwrap();
    conversation.cancel();
    assert!(pending.is_cancelled());
    assert_eq!(
        conversation.phase,
        Phase::Cancelled {
            submission_was_pending: true
        }
    );
}

#[test]
fn redelivery_of_a_cloned_ticket_cannot_try_a_code_twice() {
    let mut conversation = ready();
    let request = conversation.submit(pin("0000")).unwrap();
    let clone = request.clone();
    let shown = sample(Lock::Pin, Some(3));
    let mut provider = Fake::new([Ok(shown.clone()), Ok(shown)], Reply::Uncertain);
    assert!(matches!(
        perform_request(&mut provider, &request),
        Outcome::Attempted {
            reply: Reply::Uncertain,
            ..
        }
    ));
    assert_eq!(
        perform_request(&mut provider, &clone),
        Outcome::NotSent {
            reason: Failure::AlreadyHandled,
            current: None
        }
    );
    assert_eq!(provider.events, ["read", "send", "read"]);
}

#[test]
fn debug_samples_include_recoverable_refused_empty_and_uncertain_states() {
    let samples = synthetic_samples();
    assert!(samples
        .iter()
        .any(|(_, outcome)| matches!(outcome, Outcome::Read(Err(Failure::NoSim)))));
    assert!(samples.iter().any(|(_, outcome)| outcome
        .snapshot()
        .is_some_and(|s| s.can_submit() == Err(Failure::Exhausted))));
    assert!(samples.iter().any(|(_, outcome)| matches!(
        outcome,
        Outcome::Attempted {
            reply: Reply::Uncertain,
            ..
        }
    )));
    assert!(samples
        .iter()
        .any(|(_, outcome)| outcome.reports_unlocked()));
}

#[test]
fn secret_and_action_debug_are_redacted_and_owned_text_can_be_cleared() {
    let action = submit(sample(Lock::Puk, Some(10)), puk("01827364", "9182", "9182"));
    let debug = format!("{action:?}");
    for private in ["01827364", "9182", "synthetic-iccid-a"] {
        assert!(!debug.contains(private));
    }
    let mut text = Secret::new("01827364".into());
    text.clear();
    assert_eq!(text.as_str(), "");
}

fn retries(entries: &[(u32, u32)]) -> Value {
    Value::Array {
        element: "{uu}".into(),
        items: entries
            .iter()
            .map(|(k, v)| Value::DictEntry(Box::new(Value::U32(*k)), Box::new(Value::U32(*v))))
            .collect(),
    }
}
fn modem(sim: &str, lock: Lock, counts: &[(u32, u32)]) -> Value {
    Value::options([
        ("Sim".into(), Value::ObjectPath(sim.into())),
        ("UnlockRequired".into(), Value::U32(lock.code())),
        ("UnlockRetries".into(), retries(counts)),
    ])
}

#[test]
fn malformed_or_missing_provider_values_stay_explicit() {
    let shown = sample(Lock::Pin, Some(3));
    let sim = Value::options([("Active".into(), Value::Bool(true))]);
    let unknown = wire::snapshot(
        shown.target.clone(),
        &Value::empty_options(),
        &Value::empty_options(),
    )
    .unwrap();
    assert_eq!(unknown.lock, Lock::Unknown);
    assert_eq!(unknown.remaining(), None);
    for bad in [
        Value::Str("3".into()),
        Value::U32(3),
        retries(&[(2, 3), (2, 1)]),
        Value::Array {
            element: "{uu}".into(),
            items: vec![Value::U32(3)],
        },
    ] {
        let bad_modem = Value::options([
            ("UnlockRequired".into(), Value::U32(2)),
            ("UnlockRetries".into(), bad),
        ]);
        assert_eq!(
            wire::snapshot(shown.target.clone(), &bad_modem, &sim),
            Err(Failure::InvalidReply)
        );
    }
}

struct Bus {
    current: Snapshot,
    requests: Vec<Message>,
    change_at: Option<(usize, &'static str)>,
}

impl Bus {
    fn new() -> Self {
        let mut current = sample(Lock::Pin, Some(3));
        current.retries.insert(4, 10);
        Self {
            current,
            requests: vec![],
            change_at: None,
        }
    }
    fn call(&mut self, request: Message) -> Result<Message, Error> {
        let mut reply = Message::reply_to(&request);
        self.requests.push(request.clone());
        if let Some((at, change)) = self.change_at {
            if self.requests.len() == at {
                match change {
                    "owner" => self.current.target.modem_owner = ":1.99".into(),
                    "sim" => self.current.target.sim.push('1'),
                    "identity" => {
                        self.current.target.sim_identifier = Some("synthetic-iccid-b".into())
                    }
                    "mapping" => self.current.target.modem.push('1'),
                    "lock" => self.current.lock = Lock::Puk,
                    "retries" => {
                        self.current.retries.insert(2, 2);
                    }
                    _ => unreachable!(),
                }
            }
        }
        match request.member.as_deref() {
            Some("GetNameOwner") => {
                assert_eq!(request.destination.as_deref(), Some("org.freedesktop.DBus"));
                let service = request.body[0].as_str().unwrap();
                reply.body.push(Value::Str(if service == nm::SERVICE {
                    self.current.target.network_owner.clone()
                } else {
                    assert_eq!(service, wire::SERVICE);
                    self.current.target.modem_owner.clone()
                }));
            }
            Some("GetAll") => {
                let interface = request.body[0].as_str().unwrap();
                let properties = match interface {
                    nm::DEVICE_INTERFACE => {
                        assert_eq!(request.destination.as_deref(), Some(":1.21"));
                        assert_eq!(
                            request.path.as_deref(),
                            Some(self.current.target.device.as_str())
                        );
                        Value::options([
                            ("DeviceType".into(), Value::U32(8)),
                            ("Udi".into(), Value::Str(self.current.target.modem.clone())),
                        ])
                    }
                    wire::MODEM_INTERFACE => {
                        assert_eq!(
                            request.path.as_deref(),
                            Some(self.current.target.modem.as_str())
                        );
                        modem(
                            &self.current.target.sim,
                            self.current.lock,
                            &self
                                .current
                                .retries
                                .iter()
                                .map(|(key, value)| (*key, *value))
                                .collect::<Vec<_>>(),
                        )
                    }
                    wire::SIM_INTERFACE => {
                        assert_eq!(
                            request.path.as_deref(),
                            Some(self.current.target.sim.as_str())
                        );
                        Value::options([
                            (
                                "SimIdentifier".into(),
                                Value::Str(self.current.target.sim_identifier.clone().unwrap()),
                            ),
                            ("Active".into(), Value::Bool(true)),
                        ])
                    }
                    _ => panic!("unexpected interface"),
                };
                if interface != nm::DEVICE_INTERFACE {
                    assert_eq!(request.destination.as_deref(), Some(":1.42"));
                }
                reply.body.push(properties);
            }
            _ => panic!("reading must never send a code or change a setting"),
        }
        Ok(reply)
    }
}

#[test]
fn wire_reads_fresh_udi_and_addresses_exact_owners_without_service_activation() {
    let mut bus = Bus::new();
    let device = bus.current.target.device.clone();
    let current = wire::read_with(&device, &mut |request| bus.call(request)).unwrap();
    assert_eq!(current.remaining(), Some(3));
    assert_eq!(current.retries.get(&4), Some(&10));
    assert_eq!(bus.requests.len(), 10);
    assert_eq!(
        bus.requests
            .iter()
            .filter(|r| r.body.first().and_then(Value::as_str) == Some(nm::DEVICE_INTERFACE))
            .count(),
        2
    );
    assert!(bus
        .requests
        .iter()
        .all(|r| !matches!(r.destination.as_deref(), Some(nm::SERVICE | wire::SERVICE))));
}

#[test]
fn wire_rejects_owner_mapping_sim_and_lock_changes_during_a_read() {
    for (at, change, expected) in [
        (10, "owner", Failure::TargetChanged),
        (6, "sim", Failure::TargetChanged),
        (7, "identity", Failure::TargetChanged),
        (8, "mapping", Failure::TargetChanged),
        (6, "lock", Failure::LockChanged),
        (6, "retries", Failure::RetriesChanged),
    ] {
        let mut bus = Bus::new();
        bus.change_at = Some((at, change));
        let device = bus.current.target.device.clone();
        assert_eq!(
            wire::read_with(&device, &mut |request| bus.call(request)),
            Err(expected)
        );
    }
}

#[test]
fn absent_mm_stops_discovery_without_starting_a_provider() {
    let mut bus = Bus::new();
    let device = bus.current.target.device.clone();
    let result = wire::read_with(&device, &mut |request| {
        if request.member.as_deref() == Some("GetNameOwner")
            && request.body[0].as_str() == Some(wire::SERVICE)
        {
            return Err(Error::Remote {
                name: "org.freedesktop.DBus.Error.NameHasNoOwner".into(),
                text: "not running".into(),
            });
        }
        bus.call(request)
    });
    assert_eq!(result, Err(Failure::MissingModemManager));
    assert_eq!(bus.requests.len(), 2);
}

#[test]
fn pin_puk_wire_order_is_exact_and_confirmation_is_never_sent() {
    for (credentials, method, expected) in [
        (pin("0123"), "SendPin", vec!["0123"]),
        (
            puk("00123456", "0000", "0000"),
            "SendPuk",
            vec!["00123456", "0000"],
        ),
    ] {
        let target = sample(Lock::Pin, Some(3)).target;
        let mut calls = 0;
        assert_eq!(
            wire::send_with(&target, &credentials, &mut |request| {
                calls += 1;
                assert_eq!(
                    request.destination.as_deref(),
                    Some(target.modem_owner.as_str())
                );
                assert_eq!(request.path.as_deref(), Some(target.sim.as_str()));
                assert_eq!(request.interface.as_deref(), Some(wire::SIM_INTERFACE));
                assert_eq!(request.member.as_deref(), Some(method));
                assert_eq!(
                    request
                        .body
                        .iter()
                        .map(|v| v.as_str().unwrap())
                        .collect::<Vec<_>>(),
                    expected
                );
                Ok(Message::reply_to(&request))
            }),
            Reply::Accepted
        );
        assert_eq!(calls, 1);
    }
}

#[test]
fn secret_bearing_errors_are_closed_and_timeouts_remain_uncertain() {
    for (name, expected) in [
        (
            "org.freedesktop.ModemManager1.Error.Core.Unauthorized",
            Reply::Rejected(Failure::Denied),
        ),
        (
            "org.freedesktop.ModemManager1.Error.Core.Unsupported",
            Reply::Rejected(Failure::Unsupported),
        ),
        (
            "org.freedesktop.ModemManager1.Error.MobileEquipment.IncorrectPassword",
            Reply::Rejected(Failure::IncorrectCode),
        ),
        ("org.freedesktop.DBus.Error.NoReply", Reply::Uncertain),
        ("org.example.Failure", Reply::Rejected(Failure::Refused)),
    ] {
        let reply = wire::send_with(
            &sample(Lock::Pin, Some(3)).target,
            &pin("9182"),
            &mut |_| {
                Err(Error::Remote {
                    name: name.into(),
                    text: "secret echoed: 9182".into(),
                })
            },
        );
        assert_eq!(reply, expected);
        assert!(!format!("{reply:?}").contains("9182"));
    }
    let mut malformed = Message::reply_to(&Message::call(
        ":1.42",
        "/sim",
        wire::SIM_INTERFACE,
        "SendPin",
        vec![],
    ));
    malformed.body.push(Value::Str("9182".into()));
    assert_eq!(
        wire::send_with(
            &sample(Lock::Pin, Some(3)).target,
            &pin("9182"),
            &mut |_| Ok(malformed.clone())
        ),
        Reply::Uncertain
    );
}
