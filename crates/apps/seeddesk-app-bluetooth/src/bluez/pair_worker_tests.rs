use super::*;
const OWNER: &str = ":1.7";
const ADAPTER: &str = "/org/bluez/hci0";
const DEVICE: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66";
struct Transport {
    machine: Machine,
    serial: u32,
    sent: Vec<(Call, Message)>,
}
impl Transport {
    fn new() -> Self {
        Self {
            machine: Machine::new(1, OWNER.into(), ADAPTER.into(), DEVICE.into()),
            serial: 1,
            sent: vec![],
        }
    }
    fn flush(&mut self) -> Vec<Message> {
        let mut replies = vec![];
        for (kind, message) in std::mem::take(&mut self.machine.outgoing) {
            if let Some(kind) = kind {
                self.machine.sent(self.serial, kind);
                let mut message = message;
                message.serial = self.serial;
                self.sent.push((kind, message));
                self.serial += 1;
            } else {
                replies.push(message);
            }
        }
        replies
    }
    fn reply(&mut self, kind: Call, body: Vec<Value>) {
        let request = &self.sent.iter().rev().find(|(k, _)| *k == kind).unwrap().1;
        assert_eq!(request.destination.as_deref(), Some(OWNER));
        let mut reply = Message::reply_to(request);
        reply.sender = Some(OWNER.into());
        reply.body = body;
        self.machine.receive(reply);
    }
    fn pair(&mut self) {
        self.flush();
        self.reply(Call::Register, vec![]);
        self.flush();
        self.reply(Call::BeforePair, snapshot(false));
        self.flush();
        assert!(self
            .machine
            .pending
            .iter()
            .any(|(_, call)| *call == Call::Pair));
    }
    fn callback(&mut self, member: &str, extra: Vec<Value>) {
        let mut body = vec![Value::ObjectPath(DEVICE.into())];
        body.extend(extra);
        let mut message = Message::call(
            "me",
            &self.machine.conversation.path,
            super::super::AGENT_INTERFACE,
            member,
            body,
        );
        message.sender = Some(OWNER.into());
        message.serial = 100;
        self.machine.receive(message);
    }
}
fn snapshot(paired: bool) -> Vec<Value> {
    fn object(path: &str, interface: &str, properties: Value) -> Value {
        Value::DictEntry(
            Box::new(Value::ObjectPath(path.into())),
            Box::new(Value::Array {
                element: "{sa{sv}}".into(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str(interface.into())),
                    Box::new(properties),
                )],
            }),
        )
    }
    vec![Value::Array {
        element: "{oa{sa{sv}}}".into(),
        items: vec![
            object(
                ADAPTER,
                ADAPTER_INTERFACE,
                Value::options([("Powered".into(), Value::Bool(true))]),
            ),
            object(
                DEVICE,
                DEVICE_INTERFACE,
                Value::options([
                    ("Adapter".into(), Value::ObjectPath(ADAPTER.into())),
                    ("Paired".into(), Value::Bool(paired)),
                ]),
            ),
        ],
    }]
}
#[test]
fn registration_pair_confirmation_verification_and_trust_are_distinct_stages() {
    let mut transport = Transport::new();
    transport.pair();
    assert_eq!(
        transport.sent.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        [Call::Register, Call::BeforePair, Call::Pair]
    );
    assert_eq!(
        transport.sent[0].1.body[1],
        Value::Str("KeyboardDisplay".into())
    );
    transport.callback("RequestConfirmation", vec![Value::U32(42)]);
    assert!(
        transport.flush().is_empty(),
        "Pair itself never confirms a code"
    );
    let id = transport.machine.conversation.prompt.as_ref().unwrap().id;
    transport.machine.respond(Reply {
        id,
        answer: Answer::Confirm,
    });
    assert_eq!(transport.flush()[0].reply_serial, Some(100));
    transport.reply(Call::Pair, vec![]);
    transport.flush();
    assert!(!transport.sent.iter().any(|(k, _)| *k == Call::Trust));
    transport.reply(Call::AfterPair, snapshot(true));
    transport.flush();
    assert_eq!(transport.sent.last().unwrap().0, Call::Trust);
    transport.reply(Call::Trust, vec![]);
    assert_eq!(transport.machine.result, Some(Ok(())));
}
#[test]
fn cancellation_wins_over_queued_answers_and_late_pair_success_never_trusts() {
    let mut transport = Transport::new();
    transport.pair();
    transport.callback("RequestConfirmation", vec![Value::U32(42)]);
    let id = transport.machine.conversation.prompt.as_ref().unwrap().id;
    transport.machine.cancel(Failure::Canceled);
    transport.machine.respond(Reply {
        id,
        answer: Answer::Confirm,
    });
    let replies = transport.flush();
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0].error_name.as_deref(),
        Some("org.bluez.Error.Canceled")
    );
    assert_eq!(transport.sent.last().unwrap().0, Call::Cancel);
    transport.reply(Call::Pair, vec![]);
    assert_eq!(transport.machine.result, Some(Err(Failure::Canceled)));
    assert!(!transport.sent.iter().any(|(k, _)| *k == Call::Trust));
}
#[test]
fn canceling_before_pair_was_sent_never_cancels_another_programs_pairing() {
    let mut transport = Transport::new();
    transport.flush();
    transport.reply(Call::Register, vec![]);
    transport.flush();
    transport.reply(Call::BeforePair, snapshot(false));
    transport.machine.cancel(Failure::Canceled);
    transport.flush();
    assert!(!transport
        .sent
        .iter()
        .any(|(kind, _)| matches!(kind, Call::Pair | Call::Cancel | Call::Trust)));
    assert_eq!(transport.machine.result, Some(Err(Failure::Canceled)));
}
#[test]
fn rejecting_comparison_revokes_the_transaction() {
    let mut transport = Transport::new();
    transport.pair();
    transport.callback("RequestConfirmation", vec![Value::U32(42)]);
    let id = transport.machine.conversation.prompt.as_ref().unwrap().id;
    transport.machine.respond(Reply {
        id,
        answer: Answer::Reject,
    });
    let replies = transport.flush();
    assert_eq!(
        replies[0].error_name.as_deref(),
        Some("org.bluez.Error.Rejected")
    );
    assert_eq!(transport.machine.canceling, Some(Failure::Rejected));
    assert!(transport.machine.conversation.prompt.is_none());
}
#[test]
fn object_loss_cancels_immediately_even_if_the_visible_list_would_be_frozen() {
    let mut transport = Transport::new();
    transport.pair();
    let mut signal = Message::call(
        "me",
        "/",
        OBJECTS,
        "InterfacesRemoved",
        vec![
            Value::ObjectPath(DEVICE.into()),
            Value::Array {
                element: "s".into(),
                items: vec![Value::Str(DEVICE_INTERFACE.into())],
            },
        ],
    );
    signal.kind = MESSAGE_TYPE_SIGNAL;
    signal.sender = Some(OWNER.into());
    transport.machine.receive(signal);
    assert_eq!(transport.machine.canceling, Some(Failure::DeviceGone));
    transport.flush();
    transport.reply(Call::Cancel, vec![]);
    assert_eq!(transport.machine.result, Some(Err(Failure::DeviceGone)));
}
#[test]
fn daemon_replacement_cannot_retarget_an_inflight_transaction() {
    let mut transport = Transport::new();
    transport.pair();
    let mut signal = Message::call(
        "me",
        BUS_PATH,
        BUS,
        "NameOwnerChanged",
        vec![
            Value::Str(SERVICE.into()),
            Value::Str(OWNER.into()),
            Value::Str(":1.8".into()),
        ],
    );
    signal.kind = MESSAGE_TYPE_SIGNAL;
    signal.sender = Some(BUS.into());
    transport.machine.receive(signal);
    assert_eq!(transport.machine.result, Some(Err(Failure::Unavailable)));
    assert!(!transport
        .sent
        .iter()
        .any(|(_, message)| message.destination.as_deref() == Some(":1.8")));
}
#[test]
fn a_foreign_reply_cannot_advance_the_pair_or_grant_trust() {
    let mut transport = Transport::new();
    transport.pair();
    let mut reply = Message::reply_to(&transport.sent.last().unwrap().1);
    reply.sender = Some(":1.99".into());
    transport.machine.receive(reply);
    assert!(transport.machine.result.is_none());
    assert!(transport.machine.outgoing.is_empty());
    assert!(transport
        .machine
        .pending
        .iter()
        .any(|(_, kind)| *kind == Call::Pair));
}
#[test]
fn a_failed_trust_write_reports_partial_success_instead_of_failed_pairing() {
    let mut transport = Transport::new();
    transport.pair();
    transport.reply(Call::Pair, vec![]);
    transport.flush();
    transport.reply(Call::AfterPair, snapshot(true));
    transport.flush();
    let request = &transport.sent.last().unwrap().1;
    let mut reply = Message::error_to(
        request,
        "org.bluez.Error.NotAuthorized",
        "opaque ignored remote text",
    );
    reply.sender = Some(OWNER.into());
    transport.machine.receive(reply);
    assert_eq!(transport.machine.result, Some(Err(Failure::Trust)));
}

#[test]
fn daemon_cancel_ends_authority_and_late_questions_cannot_reopen_it() {
    let mut transport = Transport::new();
    transport.pair();
    transport.callback("RequestPinCode", vec![]);
    let mut cancel = Message::call(
        "me",
        &transport.machine.conversation.path,
        super::super::AGENT_INTERFACE,
        "Cancel",
        vec![],
    );
    cancel.sender = Some(OWNER.into());
    cancel.serial = 101;
    transport.machine.receive(cancel);
    assert_eq!(
        transport.machine.canceling,
        Some(Failure::Ended),
        "BlueZ withdrew its question; nobody here cancelled"
    );
    assert!(transport.machine.conversation.prompt.is_none());
    transport.callback("RequestConfirmation", vec![Value::U32(42)]);
    assert!(transport.machine.conversation.prompt.is_none());
    let replies = transport.flush();
    assert!(replies
        .iter()
        .any(|reply| reply.reply_serial == Some(101) && reply.kind == MESSAGE_TYPE_METHOD_RETURN));
    assert!(!replies
        .iter()
        .any(|reply| reply.reply_serial == Some(100) && reply.kind == MESSAGE_TYPE_METHOD_RETURN));
}

#[test]
fn cancellation_after_pair_completion_never_cancels_another_clients_pair() {
    let mut transport = Transport::new();
    transport.pair();
    transport.reply(Call::Pair, vec![]);
    transport.machine.cancel(Failure::Canceled);
    transport.flush();
    assert_eq!(transport.machine.result, Some(Err(Failure::Canceled)));
    assert!(!transport
        .sent
        .iter()
        .any(|(kind, _)| matches!(kind, Call::Cancel | Call::Trust)));
}

#[test]
fn power_disconnect_and_adapter_changes_revoke_the_selected_device_only() {
    for (path, interface, properties) in [
        (
            ADAPTER,
            ADAPTER_INTERFACE,
            Value::options([("Powered".into(), Value::Bool(false))]),
        ),
        (
            DEVICE,
            DEVICE_INTERFACE,
            Value::options([("Connected".into(), Value::Bool(false))]),
        ),
        (
            DEVICE,
            DEVICE_INTERFACE,
            Value::options([(
                "Adapter".into(),
                Value::ObjectPath("/org/bluez/hci1".into()),
            )]),
        ),
    ] {
        let mut transport = Transport::new();
        transport.pair();
        let mut signal = Message::call(
            "me",
            path,
            PROPERTIES,
            "PropertiesChanged",
            vec![
                Value::Str(interface.into()),
                properties,
                Value::Array {
                    element: "s".into(),
                    items: vec![],
                },
            ],
        );
        signal.kind = MESSAGE_TYPE_SIGNAL;
        signal.sender = Some(OWNER.into());
        let mut foreign = signal.clone();
        foreign.path = Some("/org/bluez/unselected".into());
        transport.machine.receive(foreign);
        assert!(transport.machine.canceling.is_none());
        transport.machine.receive(signal);
        assert_eq!(transport.machine.canceling, Some(Failure::DeviceGone));
    }
}

#[test]
fn revoking_an_enqueued_but_unwritten_pair_does_not_cancel_another_programs_pair() {
    let mut transport = Transport::new();
    transport.pair();
    let pair = transport.sent.last().unwrap().1.serial;
    transport.machine.cancel(Failure::Canceled);
    transport.machine.discarded(pair);
    transport.flush();
    assert_eq!(transport.machine.result, Some(Err(Failure::Canceled)));
    assert!(!transport.sent.iter().any(|(kind, _)| *kind == Call::Cancel));
}

#[test]
fn an_owner_change_discards_a_trust_write_queued_by_an_earlier_reply_in_the_same_turn() {
    let mut transport = Transport::new();
    transport.pair();
    transport.reply(Call::Pair, vec![]);
    transport.flush();
    transport.reply(Call::AfterPair, snapshot(true));
    assert!(transport
        .machine
        .outgoing
        .iter()
        .any(|(kind, _)| *kind == Some(Call::Trust)));
    let mut signal = Message::call(
        "me",
        BUS_PATH,
        BUS,
        "NameOwnerChanged",
        vec![
            Value::Str(SERVICE.into()),
            Value::Str(OWNER.into()),
            Value::Str(":1.8".into()),
        ],
    );
    signal.kind = MESSAGE_TYPE_SIGNAL;
    signal.sender = Some(BUS.into());
    transport.machine.receive(signal);
    transport.flush();
    assert_eq!(transport.machine.result, Some(Err(Failure::Unavailable)));
    assert!(!transport.sent.iter().any(|(kind, _)| *kind == Call::Trust));
}

fn refuse_pair(transport: &mut Transport, name: &str, text: &str) {
    let request = &transport
        .sent
        .iter()
        .rev()
        .find(|(kind, _)| *kind == Call::Pair)
        .unwrap()
        .1;
    let mut reply = Message::error_to(request, name, text);
    reply.sender = Some(OWNER.into());
    transport.machine.receive(reply);
}

#[test]
fn a_refused_pair_keeps_bluez_words_and_names_connection_reasons() {
    for (name, text, failure) in [
        (
            "org.bluez.Error.Failed",
            "br-connection-unknown",
            Failure::Link(Trouble::NotSetUp),
        ),
        (
            "org.bluez.Error.ConnectionAttemptFailed",
            "Page Timeout",
            Failure::Link(Trouble::NoAnswer),
        ),
        (
            "org.bluez.Error.AuthenticationCanceled",
            "Authentication Canceled",
            Failure::RemoteCanceled,
        ),
        (
            "org.bluez.Error.Failed",
            "Input/output error",
            Failure::Pairing,
        ),
    ] {
        let mut transport = Transport::new();
        transport.pair();
        refuse_pair(&mut transport, name, text);
        assert_eq!(
            transport.machine.result,
            Some(Err(failure)),
            "{name} {text}"
        );
        assert_eq!(
            transport.machine.refused,
            Some(Refused {
                name: name.into(),
                text: text.into()
            })
        );
    }
}

#[test]
fn the_pairing_log_line_names_the_address_the_object_and_bluez_words() {
    let line = refusal_log(
        "11:22:33:44:55:66",
        DEVICE,
        &Refused {
            name: "org.bluez.Error.Failed".into(),
            text: "br-connection-unknown".into(),
        },
        Err(Failure::Link(Trouble::NotSetUp)),
    );
    assert!(
        line.starts_with(
            "settings: pairing with 11:22:33:44:55:66 (/org/bluez/hci0/dev_11_22_33_44_55_66)"
        ),
        "{line}"
    );
    assert!(
        line.contains("org.bluez.Error.Failed: br-connection-unknown"),
        "{line}"
    );
}
