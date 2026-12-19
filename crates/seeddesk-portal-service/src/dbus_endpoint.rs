//! Shared D-Bus endpoint primitives used across portal and desktop services.
//!
//! Each portal retains its own admission, cancellation, and error-name
//! contracts; this module factors only the mechanical wire, property, request,
//! sender-identity, and service-file helpers shared across those endpoints.

use crate::dbus::{
    Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
    INTROSPECTABLE_INTERFACE, PEER_INTERFACE, PROPERTIES_INTERFACE,
};
use anyhow::{bail, Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) const DBUS_INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
pub(crate) const UNKNOWN_PROPERTY: &str = "org.freedesktop.DBus.Error.UnknownProperty";
pub(crate) const UNKNOWN_INTERFACE: &str = "org.freedesktop.DBus.Error.UnknownInterface";
pub(crate) const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
pub(crate) const PROPERTY_READ_ONLY: &str = "org.freedesktop.DBus.Error.PropertyReadOnly";
pub(crate) const INVALID_ARGUMENT: &str = "org.freedesktop.portal.Error.InvalidArgument";
pub(crate) const NOT_ALLOWED: &str = "org.freedesktop.portal.Error.NotAllowed";
pub(crate) const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";

pub(crate) fn dict_entry(key: &str, value: Value) -> Value {
    Value::DictEntry(
        Box::new(Value::Str(key.to_owned())),
        Box::new(Value::Variant(Box::new(value))),
    )
}

pub(crate) fn dictionary<'a>(entries: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries
            .into_iter()
            .map(|(key, value)| dict_entry(key, value))
            .collect(),
    }
}

pub(crate) fn empty_dictionary() -> Value {
    dictionary(std::iter::empty())
}

pub(crate) fn has_signature(call: &Message, expected: &str) -> bool {
    let mut actual = String::new();
    for value in &call.body {
        actual.push_str(&value.signature());
    }
    actual == expected
}

pub(crate) fn strict_unique_sender(call: &Message, max_bytes: usize) -> Option<&str> {
    call.sender.as_deref().filter(|sender| {
        sender.starts_with(':')
            && sender.len() <= max_bytes
            && sender
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'.' | b'_'))
    })
}

pub(crate) fn dotted_unique_sender(sender: &str, max_bytes: usize) -> bool {
    let Some(rest) = sender.strip_prefix(':') else {
        return false;
    };
    sender.len() <= max_bytes
        && rest.contains('.')
        && rest.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
}

pub(crate) fn valid_handle_token(token: &str, max_bytes: usize) -> bool {
    !token.is_empty()
        && token.len() <= max_bytes
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn sanitize_sender_dots(sender: &str) -> String {
    sender.trim_start_matches(':').replace('.', "_")
}

pub(crate) fn handle_path(prefix: &str, owner: &str, token: &str) -> String {
    let sender = owner
        .trim_start_matches(':')
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("{prefix}/{sender}/{token}")
}

pub(crate) fn query_sender_pid(connection: &mut Connection, sender: &str) -> Result<u32> {
    let serial = connection.send(
        Message::call(
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "GetConnectionUnixProcessID",
        )
        .with_body(vec![Value::Str(sender.to_owned())]),
    )?;
    let reply = connection.await_reply(serial)?;
    if reply.kind != MessageKind::MethodReturn || reply.sender.as_deref() != Some(BUS_SERVICE) {
        bail!("the bus supplied no authenticated sender identity");
    }
    match reply.body.as_slice() {
        [Value::Uint32(pid)] if *pid != 0 => Ok(*pid),
        _ => bail!("the bus returned no valid process identity"),
    }
}

pub(crate) fn stage_service_executable(
    root: &Path,
    executable_name: &str,
    argument: &str,
) -> Result<PathBuf> {
    let executable = root.join(executable_name);
    let command = format!("{} {argument}", executable.display());
    if command.split_whitespace().count() != 2 {
        bail!(
            "the service cannot be started from {}: a D-Bus service file states its command as words",
            executable.display()
        );
    }
    let staged = root.join(format!("{executable_name}.staged"));
    let _ = fs::remove_file(&staged);
    std::os::unix::fs::symlink(format!("/proc/{}/exe", std::process::id()), &staged)
        .with_context(|| format!("point {} at this generation", staged.display()))?;
    fs::rename(&staged, &executable)
        .with_context(|| format!("publish the service executable at {}", executable.display()))?;
    Ok(executable)
}

pub(crate) fn write_dbus_service_file(services: &Path, name: &str, exec_line: &str) -> Result<()> {
    let service = services.join(format!("{name}.service"));
    let stated = format!("[D-BUS Service]\nName={name}\nExec={exec_line}\n");
    if fs::read_to_string(&service).ok().as_deref() != Some(stated.as_str()) {
        seeddesk_atomic_file::write(&service, &stated)
            .with_context(|| format!("write the service file {}", service.display()))?;
    }
    Ok(())
}

pub(crate) struct StaticProperties<'a> {
    pub unknown_property: &'a str,
    pub invalid_args_error: &'a str,
    pub invalid_args_message: &'a str,
    pub reject_fds_message: Option<&'a str>,
    pub read_only_message: Option<&'a str>,
}

impl<'a> StaticProperties<'a> {
    pub(crate) const fn simple(
        unknown_property: &'a str,
        invalid_args_error: &'a str,
        invalid_args_message: &'a str,
    ) -> Self {
        Self {
            unknown_property,
            invalid_args_error,
            invalid_args_message,
            reject_fds_message: None,
            read_only_message: None,
        }
    }

    pub(crate) const fn unknown_for_all(message: &'a str) -> Self {
        Self::simple(message, UNKNOWN_PROPERTY, message)
    }
}

pub(crate) fn answer_static_properties(
    call: &Message,
    entries: &[(&str, Value)],
    policy: &StaticProperties<'_>,
) -> Message {
    if let Some(message) = policy.reject_fds_message {
        if call.unix_fd_count() != 0 {
            return Message::error_to(call, policy.invalid_args_error, message);
        }
    }
    if call.is(PROPERTIES_INTERFACE, "GetAll") && has_signature(call, "s") {
        return Message::reply_to(
            call,
            vec![dictionary(
                entries.iter().map(|(name, value)| (*name, value.clone())),
            )],
        );
    }
    if call.is(PROPERTIES_INTERFACE, "Get") && has_signature(call, "ss") {
        let name = call.body[1].as_str().unwrap_or_default();
        return entries
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map_or_else(
                || Message::error_to(call, UNKNOWN_PROPERTY, policy.unknown_property),
                |(_, value)| Message::reply_to(call, vec![Value::Variant(Box::new(value.clone()))]),
            );
    }
    if let Some(message) = policy.read_only_message {
        if call.is(PROPERTIES_INTERFACE, "Set") && has_signature(call, "ssv") {
            return Message::error_to(call, PROPERTY_READ_ONLY, message);
        }
    }
    Message::error_to(call, policy.invalid_args_error, policy.invalid_args_message)
}

pub(crate) enum RequestArgsCheck<'a> {
    EmptyBodyOrInvalid(&'a str),
    EmptyBodyAndNoFdsOrInvalid(&'a str),
    CloseEmptyBodyElseUnknown,
    AllEmptyAndNoFdsElseUnknown,
}

pub(crate) fn dispatch_owned_request(
    call: &Message,
    owner: &str,
    not_owner_message: &str,
    args_check: RequestArgsCheck<'_>,
    introspection_xml: &str,
    on_close: impl FnOnce(),
) -> Message {
    if call.sender.as_deref() != Some(owner) {
        return Message::error_to(call, NOT_ALLOWED, not_owner_message);
    }
    let (close_ok, introspect_ping_ok) = match args_check {
        RequestArgsCheck::EmptyBodyOrInvalid(message) => {
            if !call.body.is_empty() {
                return Message::error_to(call, INVALID_ARGUMENT, message);
            }
            (true, true)
        }
        RequestArgsCheck::EmptyBodyAndNoFdsOrInvalid(message) => {
            if call.unix_fd_count() != 0 || !has_signature(call, "") {
                return Message::error_to(call, INVALID_ARGUMENT, message);
            }
            (true, true)
        }
        RequestArgsCheck::CloseEmptyBodyElseUnknown => (call.body.is_empty(), true),
        RequestArgsCheck::AllEmptyAndNoFdsElseUnknown => {
            let empty = call.unix_fd_count() == 0 && has_signature(call, "");
            (empty, empty)
        }
    };
    if call.is(REQUEST_INTERFACE, "Close") && close_ok {
        on_close();
        Message::reply_to(call, Vec::new())
    } else if call.is(INTROSPECTABLE_INTERFACE, "Introspect") && introspect_ping_ok {
        Message::reply_to(call, vec![Value::Str(introspection_xml.to_owned())])
    } else if call.is(PEER_INTERFACE, "Ping") && introspect_ping_ok {
        Message::reply_to(call, Vec::new())
    } else {
        Message::error_to(
            call,
            UNKNOWN_METHOD,
            "the desktop portal does not implement this method",
        )
    }
}
