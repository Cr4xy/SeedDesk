//! MPRIS policy for the common cooperation transport. This module opens no
//! bus, watches no directory and starts no worker. The transport supplies an
//! immutable source identity and a separate target connection for each player.
//!
//! Method/property types follow the freedesktop MPRIS interfaces:
//! https://specifications.freedesktop.org/mpris/latest/Player_Interface.html
//! https://specifications.freedesktop.org/mpris/latest/Media_Player.html

use std::collections::BTreeSet;

use anyhow::{bail, ensure, Result};
use seeddesk_core::dbus::{
    Message, MessageKind, Value, BUS_SERVICE, INTROSPECTABLE_INTERFACE, PEER_INTERFACE,
    PROPERTIES_INTERFACE,
};

pub use crate::media_relay_names::{source_name, ALIAS_PREFIX, NAME_PREFIX};
pub const PATH: &str = "/org/mpris/MediaPlayer2";
pub const ROOT: &str = "org.mpris.MediaPlayer2";
pub const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

const METHODS: &[(&str, &str)] = &[
    ("Next", ""),
    ("Previous", ""),
    ("Pause", ""),
    ("PlayPause", ""),
    ("Stop", ""),
    ("Play", ""),
    ("Seek", "x"),
    ("SetPosition", "ox"),
];
const PROPERTIES: &[(&str, &str, bool)] = &[
    ("PlaybackStatus", "s", false),
    ("LoopStatus", "s", true),
    ("Rate", "d", true),
    ("Shuffle", "b", true),
    ("Metadata", "a{sv}", false),
    ("Volume", "d", true),
    ("Position", "x", false),
    ("MinimumRate", "d", false),
    ("MaximumRate", "d", false),
    ("CanGoNext", "b", false),
    ("CanGoPrevious", "b", false),
    ("CanPlay", "b", false),
    ("CanPause", "b", false),
    ("CanSeek", "b", false),
    ("CanControl", "b", false),
];
const ROOT_PROPERTIES: &[(&str, &str, bool)] = &[
    ("Identity", "s", false),
    ("DesktopEntry", "s", false),
    ("CanQuit", "b", false),
    ("CanRaise", "b", false),
    ("HasTrackList", "b", false),
    ("CanSetFullscreen", "b", false),
    ("Fullscreen", "b", false),
    ("SupportedUriSchemes", "as", false),
    ("SupportedMimeTypes", "as", false),
];

/// The registry allocates one instance token per source lifetime and refuses
/// a duplicate alias. A readable suffix is retained without relying on it for
/// uniqueness; owner replacement requires a new source snapshot and token.
pub fn alias(service: &str, instance: uuid::Uuid) -> Result<String> {
    ensure!(
        source_name(service),
        "the media source name is not eligible"
    );
    let suffix = &service[NAME_PREFIX.len()..];
    // Every accepted name is ASCII. Trim any trailing separator when a long
    // source label needs shortening, retaining the token in all cases.
    let room = 255 - ALIAS_PREFIX.len() - 2 - 32;
    let shortened = suffix[..suffix.len().min(room)].trim_end_matches('.');
    Ok(format!("{ALIAS_PREFIX}{shortened}.x{}", instance.simple()))
}

/// S is the common registry's complete source identity (Recipient, including
/// socket device/inode, GUID, unique owner and process birth), not a pathname.
#[derive(Clone, Debug)]
pub struct Player<S> {
    source: S,
    source_owner: String,
    alias: String,
    export_owner: String,
}

pub enum Dispatch {
    Reply(Message),
    Forward(Box<Forward>),
}

pub struct Forward {
    request: Message,
    original: Message,
    binding_alias: String,
    shape: ReplyShape,
}

impl Forward {
    pub fn request(&self) -> &Message {
        &self.request
    }
    pub fn caller(&self) -> &str {
        self.original
            .sender
            .as_deref()
            .expect("the media caller was checked before forwarding")
    }
    pub fn expects_reply(&self) -> bool {
        self.original.flags & 1 == 0
    }
    pub fn unavailable(&self) -> Message {
        Message::error_to(
            &self.original,
            "org.freedesktop.DBus.Error.Disconnected",
            "The media player is no longer available.",
        )
    }
}

enum ReplyShape {
    Empty,
    Property { interface: String, name: String },
    All { interface: String },
}

impl<S: Eq> Player<S> {
    pub fn new(
        source: S,
        source_owner: String,
        service: &str,
        instance: uuid::Uuid,
        export_owner: String,
    ) -> Result<Self> {
        ensure!(
            unique(&source_owner) && unique(&export_owner),
            "invalid media connection owner"
        );
        Ok(Self {
            source,
            source_owner,
            alias: alias(service, instance)?,
            export_owner,
        })
    }

    pub fn alias(&self) -> &str {
        &self.alias
    }

    /// The common transport must compare its live source snapshot on every
    /// call, completion and signal, and drop this binding when either bus ends.
    pub fn plan(&self, current: &S, call: &Message) -> Result<Dispatch> {
        ensure!(current == &self.source, "the media source changed");
        ensure!(
            call.kind == MessageKind::MethodCall && call.serial != 0,
            "invalid media call"
        );
        ensure!(
            call.sender.as_deref().is_some_and(unique),
            "the media caller has no unique owner"
        );
        match self.plan_checked(call) {
            Ok(dispatch) => Ok(dispatch),
            Err(error) => Ok(Dispatch::Reply(Message::error_to(
                call,
                self.refusal_name(call),
                &error.to_string(),
            ))),
        }
    }

    fn plan_checked(&self, call: &Message) -> Result<Dispatch> {
        ensure!(
            matches!(call.destination.as_deref(), Some(name) if name == self.alias || name == self.export_owner),
            "wrong media destination"
        );
        ensure!(
            call.path.as_deref() == Some(PATH),
            "the media object is not exposed"
        );
        no_descriptors(call)?;
        let interface = call.interface.as_deref().unwrap_or_default();
        let member = call.member.as_deref().unwrap_or_default();
        let shape = match (interface, member) {
            (PEER_INTERFACE, "Ping") if call.body.is_empty() => {
                return Ok(Dispatch::Reply(Message::reply_to(call, vec![])));
            }
            (INTROSPECTABLE_INTERFACE, "Introspect") if call.body.is_empty() => {
                return Ok(Dispatch::Reply(Message::reply_to(
                    call,
                    vec![Value::Str(introspection())],
                )));
            }
            (PLAYER, member)
                if METHODS.iter().any(|(name, signature)| {
                    *name == member && signature_of(&call.body) == *signature
                }) =>
            {
                if member == "SetPosition" {
                    let Value::ObjectPath(track) = &call.body[0] else {
                        unreachable!()
                    };
                    ensure!(object_path(track), "invalid media TrackId");
                }
                ReplyShape::Empty
            }
            (PROPERTIES_INTERFACE, "Get") => {
                let [Value::Str(interface), Value::Str(name)] = call.body.as_slice() else {
                    bail!("media Get expects an interface and property");
                };
                ensure!(
                    property(interface, name).is_some(),
                    "the media property is not exposed"
                );
                if let Some(value) = local_property(interface, name) {
                    return Ok(Dispatch::Reply(Message::reply_to(
                        call,
                        vec![Value::Variant(Box::new(value))],
                    )));
                }
                ReplyShape::Property {
                    interface: interface.clone(),
                    name: name.clone(),
                }
            }
            (PROPERTIES_INTERFACE, "GetAll") => {
                let [Value::Str(interface)] = call.body.as_slice() else {
                    bail!("media GetAll expects an interface");
                };
                ensure!(
                    interface == PLAYER || interface == ROOT,
                    "the media interface is not exposed"
                );
                ReplyShape::All {
                    interface: interface.clone(),
                }
            }
            (PROPERTIES_INTERFACE, "Set") => {
                let [Value::Str(interface), Value::Str(name), Value::Variant(value)] =
                    call.body.as_slice()
                else {
                    bail!("media Set expects an interface, property and variant");
                };
                let Some((_, signature, true)) = property(interface, name) else {
                    bail!("the media property is not writable");
                };
                valid_value(value, signature)?;
                if name == "LoopStatus" {
                    ensure!(
                        matches!(value.as_str(), Some("None" | "Track" | "Playlist")),
                        "invalid media loop status"
                    );
                }
                ReplyShape::Empty
            }
            _ => bail!("the media method is not exposed"),
        };
        let mut request =
            Message::call(&self.source_owner, PATH, interface, member).with_body(call.body.clone());
        request.flags = call.flags & 1;
        Ok(Dispatch::Forward(Box::new(Forward {
            request,
            original: call.clone(),
            binding_alias: self.alias.clone(),
            shape,
        })))
    }

    fn refusal_name(&self, call: &Message) -> &'static str {
        if !matches!(call.destination.as_deref(), Some(name) if name == self.alias || name == self.export_owner)
        {
            return "org.freedesktop.DBus.Error.AccessDenied";
        }
        if call.path.as_deref() != Some(PATH) {
            return "org.freedesktop.DBus.Error.UnknownObject";
        }
        if call.unix_fd_count() != 0 || !call.body.iter().all(safe_value) {
            return "org.freedesktop.DBus.Error.InvalidArgs";
        }
        if call.interface.as_deref() == Some(PROPERTIES_INTERFACE) {
            let expected = match call.member.as_deref() {
                Some("Get") => "ss",
                Some("GetAll") => "s",
                Some("Set") => "ssv",
                _ => return "org.freedesktop.DBus.Error.UnknownMethod",
            };
            if signature_of(&call.body) != expected {
                return "org.freedesktop.DBus.Error.InvalidArgs";
            }
            if let Some(Value::Str(interface)) = call.body.first() {
                if interface != PLAYER && interface != ROOT {
                    return "org.freedesktop.DBus.Error.UnknownInterface";
                }
                if matches!(call.member.as_deref(), Some("Get" | "Set")) {
                    if let Some(Value::Str(name)) = call.body.get(1) {
                        match property(interface, name) {
                            None => return "org.freedesktop.DBus.Error.UnknownProperty",
                            Some((_, _, false)) if call.member.as_deref() == Some("Set") => {
                                return "org.freedesktop.DBus.Error.PropertyReadOnly"
                            }
                            _ => {}
                        }
                    }
                }
            }
        } else if !matches!(
            call.interface.as_deref(),
            Some(PLAYER | PEER_INTERFACE | INTROSPECTABLE_INTERFACE)
        ) || (call.interface.as_deref() == Some(PLAYER)
            && !METHODS
                .iter()
                .any(|(name, _)| Some(*name) == call.member.as_deref()))
            || (call.interface.as_deref() == Some(PEER_INTERFACE)
                && call.member.as_deref() != Some("Ping"))
            || (call.interface.as_deref() == Some(INTROSPECTABLE_INTERFACE)
                && call.member.as_deref() != Some("Introspect"))
        {
            return "org.freedesktop.DBus.Error.UnknownMethod";
        }
        "org.freedesktop.DBus.Error.InvalidArgs"
    }

    /// No retry or owner substitution follows a failed or obsolete call. The
    /// transport also fences the original caller's lifetime before sending.
    pub fn finish(
        &self,
        current: &S,
        forward: Forward,
        source_serial: u32,
        reply: &Message,
    ) -> Result<Message> {
        ensure!(
            current == &self.source,
            "the media source changed before its answer"
        );
        ensure!(
            forward.binding_alias == self.alias
                && forward.request.destination.as_deref() == Some(&self.source_owner),
            "the media answer belongs to another binding"
        );
        ensure!(
            source_serial != 0 && reply.reply_serial == Some(source_serial),
            "wrong media reply serial"
        );
        ensure!(
            reply.sender.as_deref() == Some(&self.source_owner)
                || (reply.kind == MessageKind::Error
                    && reply.sender.as_deref() == Some(BUS_SERVICE)),
            "wrong media reply owner"
        );
        no_descriptors(reply)?;
        if reply.kind == MessageKind::Error {
            let mut error = Message::error_to(
                &forward.original,
                reply
                    .error_name
                    .as_deref()
                    .unwrap_or("org.freedesktop.DBus.Error.Failed"),
                "",
            );
            error.body.clone_from(&reply.body);
            return Ok(error);
        }
        ensure!(
            reply.kind == MessageKind::MethodReturn,
            "invalid media reply kind"
        );
        let body = match forward.shape {
            ReplyShape::Empty => {
                ensure!(
                    reply.body.is_empty(),
                    "media transport returned an unexpected body"
                );
                vec![]
            }
            ReplyShape::Property { interface, name } => {
                let [Value::Variant(value)] = reply.body.as_slice() else {
                    bail!("media Get returned no variant")
                };
                valid_property(&interface, &name, value)?;
                reply.body.clone()
            }
            ReplyShape::All { interface } => {
                let [dictionary] = reply.body.as_slice() else {
                    bail!("media GetAll returned no dictionary")
                };
                vec![project_dictionary(&interface, dictionary, true)?]
            }
        };
        Ok(Message::reply_to(&forward.original, body))
    }

    /// The returned signal has no copied sender/destination. Sending it over
    /// this player's distinct export connection gives it that player's owner.
    pub fn signal(&self, current: &S, signal: &Message) -> Result<Option<Message>> {
        ensure!(current == &self.source, "the media signal source changed");
        ensure!(
            signal.kind == MessageKind::Signal
                && signal.sender.as_deref() == Some(&self.source_owner),
            "wrong media signal owner"
        );
        if signal.path.as_deref() != Some(PATH) {
            return Ok(None);
        }
        if signal.is(PLAYER, "Seeked") {
            no_descriptors(signal)?;
            ensure!(
                matches!(signal.body.as_slice(), [Value::Int64(_)]),
                "invalid media seek signal"
            );
            return Ok(Some(
                Message::signal(PATH, PLAYER, "Seeked").with_body(signal.body.clone()),
            ));
        }
        if !signal.is(PROPERTIES_INTERFACE, "PropertiesChanged") {
            return Ok(None);
        }
        if matches!(signal.body.first(), Some(Value::Str(interface)) if interface != PLAYER && interface != ROOT)
        {
            return Ok(None);
        }
        no_descriptors(signal)?;
        let [Value::Str(interface), changed, Value::Array { element, items }] =
            signal.body.as_slice()
        else {
            bail!("invalid media property signal");
        };
        ensure!(
            element == "s" && (interface == PLAYER || interface == ROOT),
            "invalid media property interface"
        );
        let changed = project_dictionary(interface, changed, false)?;
        let mut invalidated = BTreeSet::new();
        for value in items {
            let Value::Str(name) = value else {
                bail!("invalid media property invalidation")
            };
            if property(interface, name).is_some() && local_property(interface, name).is_none() {
                invalidated.insert(name.clone());
            }
        }
        if changed.as_array().is_some_and(|items| items.is_empty()) && invalidated.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            Message::signal(PATH, PROPERTIES_INTERFACE, "PropertiesChanged").with_body(vec![
                Value::Str(interface.clone()),
                changed,
                Value::strings(invalidated),
            ]),
        ))
    }
}

fn unique(name: &str) -> bool {
    name.starts_with(':')
        && name.len() <= 255
        && name[1..].contains('.')
        && name[1..].split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}

fn object_path(path: &str) -> bool {
    path == "/"
        || (path.starts_with('/')
            && path[1..].split('/').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            }))
}

fn signature_of(body: &[Value]) -> String {
    body.iter().map(Value::signature).collect()
}

fn property(interface: &str, name: &str) -> Option<&'static (&'static str, &'static str, bool)> {
    let properties = match interface {
        PLAYER => PROPERTIES,
        ROOT => ROOT_PROPERTIES,
        _ => return None,
    };
    properties.iter().find(|(property, _, _)| *property == name)
}

fn local_property(interface: &str, name: &str) -> Option<Value> {
    if interface != ROOT {
        return None;
    }
    match name {
        // Fullscreen is source state, independent of our disabled write capability.
        "CanQuit" | "CanRaise" | "HasTrackList" | "CanSetFullscreen" => Some(Value::Bool(false)),
        "SupportedUriSchemes" | "SupportedMimeTypes" => Some(Value::strings(Vec::new())),
        _ => None,
    }
}

fn valid_property(interface: &str, name: &str, value: &Value) -> Result<()> {
    let Some((_, signature, _)) = property(interface, name) else {
        bail!("unknown media property")
    };
    valid_value(value, signature)
}

fn valid_value(value: &Value, signature: &str) -> Result<()> {
    ensure!(
        value.signature() == signature && safe_value(value),
        "invalid media property type"
    );
    Ok(())
}

fn safe_value(value: &Value) -> bool {
    match value {
        Value::UnixFd(_) => false,
        Value::Double(value) => value.is_finite(),
        Value::ObjectPath(value) => object_path(value),
        Value::Variant(value) => safe_value(value),
        Value::Array { items, .. } | Value::Struct(items) => items.iter().all(safe_value),
        Value::DictEntry(key, value) => safe_value(key) && safe_value(value),
        _ => true,
    }
}

fn no_descriptors(message: &Message) -> Result<()> {
    ensure!(
        message.unix_fd_count() == 0 && message.body.iter().all(safe_value),
        "media forwarding carries no descriptors or invalid values"
    );
    Ok(())
}

fn project_dictionary(interface: &str, value: &Value, all: bool) -> Result<Value> {
    let Value::Array { element, items } = value else {
        bail!("media properties are not a dictionary")
    };
    ensure!(element == "{sv}", "invalid media property dictionary type");
    let mut names = BTreeSet::new();
    let mut projected = Vec::new();
    for item in items {
        let Value::DictEntry(key, value) = item else {
            bail!("invalid media property dictionary entry")
        };
        let (Value::Str(name), Value::Variant(value)) = (key.as_ref(), value.as_ref()) else {
            bail!("invalid media property entry types")
        };
        ensure!(names.insert(name.clone()), "repeated media property");
        if property(interface, name).is_none() {
            continue;
        }
        valid_property(interface, name, value)?;
        if local_property(interface, name).is_none() {
            projected.push(item.clone());
        }
    }
    if all && interface == ROOT {
        for (name, _, _) in ROOT_PROPERTIES {
            if let Some(value) = local_property(interface, name) {
                projected.push(Value::DictEntry(
                    Box::new(Value::Str((*name).to_owned())),
                    Box::new(Value::Variant(Box::new(value))),
                ));
            }
        }
    }
    Ok(Value::Array {
        element: "{sv}".to_owned(),
        items: projected,
    })
}

fn introspection() -> String {
    let mut xml = String::from("<node><interface name=\"org.mpris.MediaPlayer2.Player\">");
    for (member, signature) in METHODS {
        xml.push_str(&format!("<method name=\"{member}\">"));
        for kind in signature.chars() {
            xml.push_str(&format!("<arg type=\"{kind}\" direction=\"in\"/>"));
        }
        xml.push_str("</method>");
    }
    xml.push_str("<signal name=\"Seeked\"><arg type=\"x\"/></signal>");
    append_properties(&mut xml, PROPERTIES);
    xml.push_str("</interface><interface name=\"org.mpris.MediaPlayer2\">");
    append_properties(&mut xml, ROOT_PROPERTIES);
    xml.push_str("</interface><interface name=\"org.freedesktop.DBus.Properties\"><method name=\"Get\"><arg type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/><arg type=\"v\" direction=\"out\"/></method><method name=\"GetAll\"><arg type=\"s\" direction=\"in\"/><arg type=\"a{sv}\" direction=\"out\"/></method><method name=\"Set\"><arg type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/><arg type=\"v\" direction=\"in\"/></method><signal name=\"PropertiesChanged\"><arg type=\"s\"/><arg type=\"a{sv}\"/><arg type=\"as\"/></signal></interface><interface name=\"org.freedesktop.DBus.Peer\"><method name=\"Ping\"/></interface><interface name=\"org.freedesktop.DBus.Introspectable\"><method name=\"Introspect\"><arg type=\"s\" direction=\"out\"/></method></interface></node>");
    xml
}

fn append_properties(xml: &mut String, properties: &[(&str, &str, bool)]) {
    for (name, signature, writable) in properties {
        let access = if *writable { "readwrite" } else { "read" };
        xml.push_str(&format!(
            "<property name=\"{name}\" type=\"{signature}\" access=\"{access}\"/>"
        ));
    }
}

#[cfg(test)]
#[path = "media_relay_tests.rs"]
mod tests;
