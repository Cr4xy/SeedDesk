use super::*;
use seeddesk_app_services::dbus::{MESSAGE_TYPE_ERROR, MESSAGE_TYPE_METHOD_RETURN};
const OWNER: &str = ":1.7";
const DEVICE: &str = "/org/bluez/hci0/dev_11_22_33_44_55_66";
fn conversation(operation: u64) -> Conversation {
    Conversation::new(operation, OWNER.into(), DEVICE.into())
}
fn call(session: &Conversation, serial: u32, member: &str, rest: Vec<Value>) -> Message {
    let mut body = if matches!(member, "Cancel" | "Release") {
        vec![]
    } else {
        vec![Value::ObjectPath(DEVICE.into())]
    };
    body.extend(rest);
    let mut request = Message::call("me", &session.path, AGENT_INTERFACE, member, body);
    request.sender = Some(OWNER.into());
    request.serial = serial;
    request
}
fn id(session: &Conversation) -> RequestId {
    session.prompt.as_ref().unwrap().id
}

#[test]
fn pin_and_passkey_validation_preserves_leading_zeros_and_checks_bytes() {
    for pin in ["0", "000012", "AbC-123", "éééééééé"] {
        assert_eq!(Code::pin(pin).unwrap().as_str(), pin);
    }
    for pin in ["", "12345678901234567", "ééééééééé", "a\nb", "a\0b"] {
        assert!(Code::pin(pin).is_none());
    }
    for pin in ["0", "000000", "999999", "000042"] {
        assert!(Code::entered_passkey(pin).is_some());
    }
    for pin in ["", "1000000", "-1", "+1", "1.0", "１２", " 42", "42\n"] {
        assert!(Code::entered_passkey(pin).is_none());
    }
    assert_eq!(Code::number(42).unwrap().as_str(), "000042");
    assert!(Code::number(1_000_000).is_none());
    assert!(!format!("{:?}", Code::pin("private-canary").unwrap()).contains("private-canary"));
}

#[test]
fn numeric_comparison_waits_for_an_explicit_answer_and_replies_once() {
    let mut session = conversation(1);
    let request = call(&session, 10, "RequestConfirmation", vec![Value::U32(42)]);
    assert!(session.handle(request.clone()).reply.is_none());
    assert_eq!(
        session.prompt.as_ref().unwrap().kind,
        Kind::Compare(Code::number(42).unwrap())
    );
    assert!(
        session.handle(request).reply.is_none(),
        "duplicate request is not a second question"
    );
    let id = id(&session);
    assert!(session
        .respond(id, Answer::Input(Code::pin("42").unwrap()))
        .is_none());
    let reply = session.respond(id, Answer::Confirm).unwrap();
    assert_eq!(reply.kind, MESSAGE_TYPE_METHOD_RETURN);
    assert_eq!(reply.reply_serial, Some(10));
    assert!(session.respond(id, Answer::Confirm).is_none());
}

#[test]
fn entry_replies_have_the_exact_wire_type_and_never_approve_on_pair_start() {
    for (member, input, expected) in [
        ("RequestPinCode", "00A7", Value::Str("00A7".into())),
        ("RequestPasskey", "000042", Value::U32(42)),
    ] {
        let mut session = conversation(1);
        let request = call(&session, 20, member, vec![]);
        assert!(session.handle(request).reply.is_none());
        let reply = session
            .respond(id(&session), Answer::Input(Code::pin(input).unwrap()))
            .unwrap();
        assert_eq!(reply.body, [expected]);
    }
}

#[test]
fn display_notifications_acknowledge_immediately_and_update_progress_in_place() {
    let mut session = conversation(1);
    for (serial, entered) in [(1, 0), (2, 3), (3, 7)] {
        let request = call(
            &session,
            serial,
            "DisplayPasskey",
            vec![Value::U32(9), Value::U16(entered)],
        );
        assert_eq!(
            session.handle(request).reply.unwrap().kind,
            MESSAGE_TYPE_METHOD_RETURN
        );
        let prompt = session.prompt.as_ref().unwrap();
        assert_eq!(prompt.id.serial, 1);
        assert_eq!(
            prompt.kind,
            Kind::DisplayPasskey {
                code: Code::number(9).unwrap(),
                entered: entered.min(6)
            }
        );
    }
    let cancel = call(&session, 4, "Cancel", vec![]);
    let result = session.handle(cancel);
    assert!(result.changed);
    assert!(!result.released);
    assert!(result.canceled);
    assert!(session.prompt.is_none());
    let next = call(&session, 5, "RequestConfirmation", vec![Value::U32(9)]);
    assert_eq!(
        session.handle(next).reply.unwrap().kind,
        MESSAGE_TYPE_ERROR,
        "a canceled conversation cannot accept a late question"
    );
}

#[test]
fn loss_release_and_local_cancellation_invalidate_pending_answers() {
    for release in [false, true] {
        let mut session = conversation(1);
        let request = call(&session, 1, "RequestPinCode", vec![]);
        session.handle(request);
        let old = id(&session);
        if release {
            let request = call(&session, 2, "Release", vec![]);
            assert!(session.handle(request).released);
        } else {
            let reply = session.cancel().unwrap();
            assert_eq!(reply.error_name.as_deref(), Some(CANCELED));
        }
        assert!(session
            .respond(old, Answer::Input(Code::pin("1234").unwrap()))
            .is_none());
        assert!(session.prompt.is_none());
    }
}

#[test]
fn owner_path_device_and_operation_are_independent_guards() {
    let mut old = conversation(1);
    let old_call = call(&old, 1, "RequestPinCode", vec![]);
    old.handle(old_call.clone());
    let old_id = id(&old);
    let mut next = conversation(2);
    assert_eq!(
        next.handle(old_call).reply.unwrap().kind,
        MESSAGE_TYPE_ERROR
    );
    let request = call(&next, 1, "RequestPinCode", vec![]);
    next.handle(request);
    assert!(next
        .respond(old_id, Answer::Input(Code::pin("1234").unwrap()))
        .is_none());
    for changed in 0..4 {
        let mut request = call(
            &next,
            10 + changed,
            "RequestConfirmation",
            vec![Value::U32(42)],
        );
        match changed {
            0 => request.sender = Some(":1.99".into()),
            1 => request.path = Some("/wrong".into()),
            2 => request.body[0] = Value::ObjectPath("/different/device".into()),
            _ => request.body[0] = Value::Str(DEVICE.into()),
        }
        assert_eq!(next.handle(request).reply.unwrap().kind, MESSAGE_TYPE_ERROR);
    }
    assert_eq!(
        id(&next).serial,
        1,
        "a foreign request cannot replace the pending one"
    );
}

#[test]
fn incoming_authorization_malformed_arguments_and_overlapping_questions_are_refused() {
    for (member, args) in [
        ("RequestAuthorization", vec![]),
        ("AuthorizeService", vec![Value::Str("uuid".into())]),
        ("RequestConfirmation", vec![Value::U32(1_000_000)]),
        ("DisplayPinCode", vec![Value::Str("42".into())]),
        ("RequestPasskey", vec![Value::U32(1)]),
    ] {
        let mut session = conversation(1);
        let request = call(&session, 1, member, args);
        assert_eq!(
            session.handle(request).reply.unwrap().kind,
            MESSAGE_TYPE_ERROR
        );
        assert!(session.prompt.is_none());
    }
    let mut session = conversation(1);
    let request = call(&session, 1, "RequestPinCode", vec![]);
    session.handle(request);
    let request = call(&session, 2, "RequestPasskey", vec![]);
    assert_eq!(
        session.handle(request).reply.unwrap().kind,
        MESSAGE_TYPE_ERROR
    );
    assert_eq!(id(&session).serial, 1);
}
