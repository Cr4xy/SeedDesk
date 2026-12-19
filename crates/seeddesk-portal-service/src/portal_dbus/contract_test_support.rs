//! Shared D-Bus protocol contract helpers for `seeddesk-portal-service` tests.
//!
//! Factoring the repeated `Properties`, `Introspect`, error-reply, owner-only
//! `Close`, and `NameOwnerChanged` assertions here keeps each portal test suite
//! focused on its own domain invariants while exercising identical wire checks.

use crate::{
    dbus::{
        Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE, PROPERTIES_INTERFACE,
    },
    dbus_endpoint::{has_signature, PROPERTY_READ_ONLY, UNKNOWN_PROPERTY},
    test_dbus::{object_call, property_get, property_get_all},
};

#[derive(Clone, Copy)]
pub(crate) enum ForeignInterface {
    Ignored,
    Error(&'static str),
}

#[derive(Clone, Copy)]
pub(crate) struct PropertiesContract<'a> {
    pub sender: &'a str,
    pub path: &'a str,
    pub interface: &'a str,
    pub expected: &'a [(&'a str, Value)],
    pub unknown_properties: &'a [&'a str],
    pub check_read_only: bool,
    pub malformed_error: Option<&'a str>,
    pub foreign_interface: Option<ForeignInterface>,
}

impl<'a> PropertiesContract<'a> {
    pub(crate) const fn new(
        sender: &'a str,
        path: &'a str,
        interface: &'a str,
        expected: &'a [(&'a str, Value)],
    ) -> Self {
        Self {
            sender,
            path,
            interface,
            expected,
            unknown_properties: &[],
            check_read_only: false,
            malformed_error: None,
            foreign_interface: None,
        }
    }
}

#[track_caller]
pub(crate) fn assert_single_error(message: &Message, expected_error: &str) {
    assert_eq!(
        message.kind,
        MessageKind::Error,
        "expected error: {message:?}"
    );
    assert_eq!(
        message.error_name.as_deref(),
        Some(expected_error),
        "unexpected error name: {message:?}"
    );
    assert!(
        message.path.is_none(),
        "error carries object path: {message:?}"
    );
    assert!(
        !message.body.is_empty(),
        "error missing message body: {message:?}"
    );
}

#[track_caller]
pub(crate) fn assert_error_reply(messages: &[Message], expected_error: &str) {
    assert_eq!(messages.len(), 1, "expected one error reply: {messages:?}");
    assert_single_error(&messages[0], expected_error);
}

#[track_caller]
pub(crate) fn assert_properties_contract(
    mut dispatch: impl FnMut(&Message) -> Option<Vec<Message>>,
    contract: &PropertiesContract<'_>,
) {
    for (index, (name, value)) in contract.expected.iter().enumerate() {
        let call = property_get(
            contract.sender,
            index as u32 + 1,
            contract.path,
            contract.interface,
            name,
        );
        let reply = dispatch(&call).expect("Properties.Get handled");
        assert_eq!(reply.len(), 1, "{name}: {reply:?}");
        assert_eq!(
            reply[0].kind,
            MessageKind::MethodReturn,
            "{name}: {reply:?}"
        );
        assert_eq!(reply[0].error_name, None, "{name}: {reply:?}");
        assert!(has_signature(&reply[0], "v"), "{name}: {reply:?}");
        assert_eq!(
            reply[0].body,
            vec![Value::Variant(Box::new(value.clone()))],
            "property {name}"
        );
    }

    let get_all = property_get_all(contract.sender, 100, contract.path, contract.interface);
    let reply = dispatch(&get_all).expect("Properties.GetAll handled");
    assert_eq!(reply.len(), 1, "GetAll: {reply:?}");
    assert_eq!(
        reply[0].kind,
        MessageKind::MethodReturn,
        "GetAll: {reply:?}"
    );
    assert!(has_signature(&reply[0], "a{sv}"), "GetAll: {reply:?}");
    let dict = &reply[0].body[0];
    assert_eq!(
        dict.as_array().map(<[Value]>::len),
        Some(contract.expected.len()),
        "GetAll entry count mismatch: {dict:?}"
    );
    for (name, value) in contract.expected {
        assert_eq!(dict.entry(name), Some(value), "GetAll entry {name}");
    }

    for (index, unknown) in contract.unknown_properties.iter().enumerate() {
        let call = property_get(
            contract.sender,
            200 + index as u32,
            contract.path,
            contract.interface,
            unknown,
        );
        let reply = dispatch(&call).expect("unknown property handled");
        assert_error_reply(&reply, UNKNOWN_PROPERTY);
    }

    if contract.check_read_only {
        if let Some((name, value)) = contract.expected.first() {
            let set = object_call(
                contract.sender,
                300,
                contract.path,
                PROPERTIES_INTERFACE,
                "Set",
                vec![
                    Value::Str(contract.interface.to_owned()),
                    Value::Str((*name).to_owned()),
                    Value::Variant(Box::new(value.clone())),
                ],
            );
            let reply = dispatch(&set).expect("Properties.Set handled");
            assert_error_reply(&reply, PROPERTY_READ_ONLY);
        }
    }

    if let Some(expected_error) = contract.malformed_error {
        let mut extra = property_get_all(contract.sender, 400, contract.path, contract.interface);
        extra.body.push(Value::Str("extra".into()));
        let reply = dispatch(&extra).expect("malformed GetAll handled");
        assert_error_reply(&reply, expected_error);

        let wrong_get = object_call(
            contract.sender,
            401,
            contract.path,
            PROPERTIES_INTERFACE,
            "Get",
            vec![Value::Str(contract.interface.to_owned())],
        );
        let reply = dispatch(&wrong_get).expect("malformed Get handled");
        assert_error_reply(&reply, expected_error);
    }

    if let Some(expectation) = &contract.foreign_interface {
        let foreign_get_all = property_get_all(
            contract.sender,
            500,
            contract.path,
            "org.freedesktop.portal.Other",
        );
        let reply = dispatch(&foreign_get_all);
        match expectation {
            ForeignInterface::Ignored => assert!(reply.is_none(), "foreign interface: {reply:?}"),
            ForeignInterface::Error(err) => {
                assert_error_reply(&reply.expect("foreign error reply"), err);
            }
        }
    }
}

#[track_caller]
pub(crate) fn assert_introspection(
    xml: &str,
    required: &[&str],
    forbidden: &[&str],
    single_interface: Option<&str>,
) {
    if let Some(interface) = single_interface {
        let marker = format!("<interface name=\"{interface}\"");
        assert_eq!(xml.matches(&marker).count(), 1, "expected one {marker}");
    }
    for fragment in required {
        assert!(
            xml.contains(fragment),
            "missing introspection fragment {fragment:?}"
        );
    }
    for fragment in forbidden {
        assert!(
            !xml.contains(fragment),
            "unexpected introspection fragment {fragment:?}"
        );
    }
}

#[track_caller]
pub(crate) fn assert_rejected_calls<'a>(
    mut dispatch: impl FnMut(&Message) -> Option<Vec<Message>>,
    cases: impl IntoIterator<Item = (Message, &'a str)>,
) {
    for (call, expected_error) in cases {
        let reply = dispatch(&call).unwrap_or_else(|| panic!("unhandled call: {call:?}"));
        assert_error_reply(&reply, expected_error);
    }
}

pub(crate) fn close_call(sender: &str, path: &str, interface: &str) -> Message {
    object_call(sender, 91, path, interface, "Close", Vec::new())
}

#[track_caller]
pub(crate) fn assert_owner_only_close(
    mut dispatch: impl FnMut(&Message) -> Option<Vec<Message>>,
    path: &str,
    interface: &str,
    owner: &str,
    other: &str,
    denied_error: &str,
) -> Vec<Message> {
    let denied = dispatch(&close_call(other, path, interface)).expect("other Close handled");
    assert_error_reply(&denied, denied_error);
    let reply = dispatch(&close_call(owner, path, interface)).expect("owner Close handled");
    assert!(!reply.is_empty(), "owner Close returned no reply");
    assert_eq!(
        reply[0].kind,
        MessageKind::MethodReturn,
        "owner Close: {reply:?}"
    );
    assert_eq!(reply[0].error_name, None, "owner Close error: {reply:?}");
    assert!(reply[0].body.is_empty(), "owner Close body: {reply:?}");
    reply
}

pub(crate) fn name_owner_changed(sender: &str, name: &str, old: &str, new: &str) -> Message {
    let mut signal = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
        Value::Str(name.to_owned()),
        Value::Str(old.to_owned()),
        Value::Str(new.to_owned()),
    ]);
    signal.sender = Some(sender.to_owned());
    signal
}

pub(crate) fn disappeared_sender_signal(unique_name: &str) -> Message {
    name_owner_changed(BUS_SERVICE, unique_name, unique_name, "")
}

#[track_caller]
pub(crate) fn assert_portal_response(message: &Message, owner: &str, path: &str, code: u32) {
    assert_eq!(message.destination.as_deref(), Some(owner));
    assert_eq!(message.path.as_deref(), Some(path));
    assert_eq!(message.member.as_deref(), Some("Response"));
    assert!(
        has_signature(message, "ua{sv}"),
        "response signature: {message:?}"
    );
    assert_eq!(message.body[0], Value::Uint32(code));
}
