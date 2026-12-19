//! Adapts `seeddesk_core::dbus` to `seeddesk_accessibility::accessibility::Transport` in a separate
//! crate so neither `seeddesk_core` nor the accessibility engine links the other.

use std::{
    collections::VecDeque,
    io,
    os::{fd::BorrowedFd, unix::net::UnixStream},
    path::Path,
    time::Duration,
};

use seeddesk_accessibility::accessibility as engine;

use seeddesk_core::dbus::{Connection, Message, MessageKind, Value};

const BUS_WAIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("accessibility.bus");

pub struct Transport {
    uid: u32,
}

impl Transport {
    pub fn new(uid: u32) -> Self {
        Self { uid }
    }
}

pub struct Bus {
    connection: Connection,
    arrived: VecDeque<Message>,
}

impl engine::Transport for Transport {
    type Bus = Bus;

    fn connect(&mut self, socket: &Path, _budget: Duration) -> io::Result<Bus> {
        // The connection bounds its own handshake and is nonblocking after
        // it; every later wait is bounded by `wait_for_message`.
        let connection = Connection::open(socket, self.uid).map_err(error)?;
        Ok(Bus {
            connection,
            arrived: VecDeque::new(),
        })
    }

    fn interrupter(&self, bus: &Bus) -> io::Result<UnixStream> {
        // SAFETY: the connection owns this descriptor for as long as `bus`
        // lives, which outlives the borrow; the clone is a descriptor of its
        // own.
        let borrowed = unsafe { BorrowedFd::borrow_raw(bus.connection.fd()) };
        Ok(UnixStream::from(borrowed.try_clone_to_owned()?))
    }
}

impl engine::Bus for Bus {
    fn unique_name(&self) -> &str {
        &self.connection.unique_name
    }

    fn send(&mut self, message: engine::Message) -> io::Result<u32> {
        let serial = self.connection.send(outgoing(message)).map_err(error)?;
        self.connection.flush().map_err(error)?;
        Ok(serial)
    }

    fn wait_for_message(&mut self, wait: Duration) -> io::Result<Option<engine::Message>> {
        self.wait_for_message_or_wake(Some(wait), None)
    }

    fn wait_for_message_or_wake(
        &mut self,
        wait: Option<Duration>,
        wake: Option<BorrowedFd<'_>>,
    ) -> io::Result<Option<engine::Message>> {
        let until = wait.map(|wait| BUS_WAIT.deadline(wait));
        let mut waited = false;
        loop {
            if let Some(message) = self.arrived.pop_front() {
                return Ok(Some(incoming(message)));
            }
            if self.connection.is_closed() {
                return Err(io::Error::other("the accessibility bus connection ended"));
            }
            self.connection.flush().map_err(error)?;
            self.arrived
                .extend(self.connection.receive().map_err(error)?);
            if !self.arrived.is_empty() {
                continue;
            }
            if waited {
                return Ok(None);
            }
            let remaining = match until {
                Some(until) => {
                    let now = BUS_WAIT.now();
                    if now >= until {
                        return Ok(None);
                    }
                    Some(until - now)
                }
                None => None,
            };
            match wake {
                Some(wake) => self.connection.wait_with_wake(remaining, wake),
                None => self.connection.wait(remaining),
            }
            waited = wake.is_some();
        }
    }
}

fn error(error: anyhow::Error) -> io::Error {
    let kind = if error.is::<seeddesk_core::dbus::ProtocolError>() {
        io::ErrorKind::InvalidData
    } else if error
        .downcast_ref::<seeddesk_core::dbus::RemoteRefusal>()
        .is_some_and(seeddesk_core::dbus::RemoteRefusal::access_denied)
    {
        io::ErrorKind::PermissionDenied
    } else if error.is::<seeddesk_core::dbus::ConnectionClosed>() {
        io::ErrorKind::UnexpectedEof
    } else {
        // A socket errno, including EACCES/EPERM/EINVAL, is a failed connection.
        io::ErrorKind::Other
    };
    io::Error::new(kind, format!("{error:#}"))
}

fn kind(code: u8) -> MessageKind {
    match code {
        engine::MESSAGE_TYPE_METHOD_RETURN => MessageKind::MethodReturn,
        engine::MESSAGE_TYPE_ERROR => MessageKind::Error,
        engine::MESSAGE_TYPE_SIGNAL => MessageKind::Signal,
        _ => MessageKind::MethodCall,
    }
}

fn code(kind: MessageKind) -> u8 {
    match kind {
        MessageKind::MethodCall => engine::MESSAGE_TYPE_METHOD_CALL,
        MessageKind::MethodReturn => engine::MESSAGE_TYPE_METHOD_RETURN,
        MessageKind::Error => engine::MESSAGE_TYPE_ERROR,
        MessageKind::Signal => engine::MESSAGE_TYPE_SIGNAL,
    }
}

/// Constructs via `Message::signal` (the codec's only constructor) and overwrites every field with
/// the engine message's values.
pub fn outgoing(message: engine::Message) -> Message {
    let mut out = Message::signal("/", "org.seeddesk.Unused", "Unused");
    out.kind = kind(message.kind);
    out.flags = message.flags;
    out.serial = message.serial;
    out.path = message.path;
    out.interface = message.interface;
    out.member = message.member;
    out.error_name = message.error_name;
    out.reply_serial = message.reply_serial;
    out.destination = message.destination;
    out.sender = message.sender;
    out.body = message.body.into_iter().map(outgoing_value).collect();
    out
}

pub fn incoming(message: Message) -> engine::Message {
    engine::Message {
        kind: code(message.kind),
        flags: message.flags,
        serial: message.serial,
        path: message.path,
        interface: message.interface,
        member: message.member,
        error_name: message.error_name,
        reply_serial: message.reply_serial,
        destination: message.destination,
        sender: message.sender,
        body: message.body.into_iter().map(incoming_value).collect(),
    }
}

fn outgoing_value(value: engine::Value) -> Value {
    use engine::Value as V;
    match value {
        V::Byte(value) => Value::Byte(value),
        V::Bytes(value) => Value::Bytes(value),
        V::Bool(value) => Value::Bool(value),
        V::U16(value) => Value::Uint16(value),
        V::I16(value) => Value::Int16(value),
        V::U32(value) => Value::Uint32(value),
        V::I32(value) => Value::Int32(value),
        V::U64(value) => Value::Uint64(value),
        V::I64(value) => Value::Int64(value),
        V::Double(value) => Value::Double(value),
        V::Str(value) => Value::Str(value),
        V::ObjectPath(value) => Value::ObjectPath(value),
        V::Signature(value) => Value::Signature(value),
        V::Array { element, items } => Value::Array {
            element,
            items: items.into_iter().map(outgoing_value).collect(),
        },
        V::Struct(fields) => Value::Struct(fields.into_iter().map(outgoing_value).collect()),
        V::DictEntry(key, value) => Value::DictEntry(
            Box::new(outgoing_value(*key)),
            Box::new(outgoing_value(*value)),
        ),
        V::Variant(value) => Value::Variant(Box::new(outgoing_value(*value))),
    }
}

fn incoming_value(value: Value) -> engine::Value {
    use engine::Value as V;
    match value {
        Value::Byte(value) => V::Byte(value),
        Value::Bytes(value) => V::Bytes(value),
        Value::Bool(value) => V::Bool(value),
        Value::Int16(value) => V::I16(value),
        Value::Uint16(value) => V::U16(value),
        Value::Int32(value) => V::I32(value),
        Value::Uint32(value) => V::U32(value),
        Value::Int64(value) => V::I64(value),
        Value::Uint64(value) => V::U64(value),
        Value::Double(value) => V::Double(value),
        Value::Str(value) => V::Str(value),
        Value::ObjectPath(value) => V::ObjectPath(value),
        Value::Signature(value) => V::Signature(value),
        // A descriptor never addresses an accessible object; its index is
        // carried as the number it is so no call is misread as another.
        Value::UnixFd(index) => V::U32(index),
        Value::Array { element, items } => V::Array {
            element,
            items: items.into_iter().map(incoming_value).collect(),
        },
        Value::Struct(fields) => V::Struct(fields.into_iter().map(incoming_value).collect()),
        Value::DictEntry(key, value) => V::DictEntry(
            Box::new(incoming_value(*key)),
            Box::new(incoming_value(*value)),
        ),
        Value::Variant(value) => V::Variant(Box::new(incoming_value(*value))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> anyhow::Result<Vec<Message>> {
        use std::io::Write;
        let (ours, mut bus) = UnixStream::pair()?;
        bus.write_all(bytes)?;
        let received = Connection::from_peer(ours)?.receive();
        drop(bus);
        received
    }

    fn every_kind_of_value() -> engine::Value {
        use engine::Value as V;
        V::Struct(vec![
            V::Byte(1),
            V::Bool(true),
            V::U16(2),
            V::I16(-3),
            V::U32(4),
            V::I32(-5),
            V::U64(6),
            V::I64(-7),
            V::Double(0.5),
            V::Str("é文".into()),
            V::ObjectPath("/org/a11y/atspi/null".into()),
            V::Signature("a{sv}".into()),
            V::Array {
                element: "{sv}".into(),
                items: vec![V::DictEntry(
                    Box::new(V::Str("key".into())),
                    Box::new(V::Variant(Box::new(V::U32(9)))),
                )],
            },
            V::Array {
                element: "s".into(),
                items: Vec::new(),
            },
        ])
    }

    #[test]
    fn accessibility_transports_large_byte_arrays_without_expanding_values() {
        let bytes = vec![42; 256 * 1024];
        let pointer = bytes.as_ptr();
        let engine::Value::Bytes(bytes) = incoming_value(Value::Bytes(bytes)) else {
            panic!("packed engine value");
        };
        assert_eq!(bytes.as_ptr(), pointer);
        let Value::Bytes(bytes) = outgoing_value(engine::Value::Bytes(bytes)) else {
            panic!("packed root value");
        };
        assert_eq!(bytes.as_ptr(), pointer);
        assert_eq!(bytes.len(), 256 * 1024);
    }
    #[test]
    fn every_message_the_engine_writes_survives_the_root_codec() {
        let mut call = engine::Message::call(
            "org.a11y.atspi.Registry",
            "/org/a11y/atspi/accessible/root",
            "org.a11y.atspi.Socket",
            "Embed",
            vec![every_kind_of_value()],
        );
        call.sender = Some(":1.4".into());
        call.serial = 7;
        let signal = engine::Message::signal(
            "/org/a11y/atspi/accessible/node_1",
            "org.a11y.atspi.Event.Object",
            "StateChanged",
            vec![every_kind_of_value()],
        );
        let mut answer = engine::Message::reply_to(&call);
        answer.body = vec![every_kind_of_value()];
        let refusal =
            engine::Message::error_to(&call, "org.freedesktop.DBus.Error.InvalidArgs", "no");
        for message in [call, signal, answer, refusal] {
            let bytes = outgoing(message.clone())
                .encode(7)
                .expect("the root codec writes every message the engine does");
            let mut decoded = decode(&bytes).expect("the root codec reads what it wrote");
            assert_eq!(decoded.len(), 1, "exactly the one whole message");
            let back = incoming(decoded.remove(0));
            assert_eq!(back.kind, message.kind);
            assert_eq!(back.path, message.path);
            assert_eq!(back.interface, message.interface);
            assert_eq!(back.member, message.member);
            assert_eq!(back.error_name, message.error_name);
            assert_eq!(back.reply_serial, message.reply_serial);
            assert_eq!(back.destination, message.destination);
            assert_eq!(back.body, message.body);
        }
    }
    #[test]
    fn transport_preserves_codec_protocol_and_permission_errors() {
        let malformed = decode(&[0; 16]).unwrap_err();
        assert_eq!(error(malformed).kind(), io::ErrorKind::InvalidData);
        let invalid = Message::call("bus", "/", "interface", "method")
            .encode(0)
            .unwrap_err();
        assert_eq!(error(invalid).kind(), io::ErrorKind::InvalidData);
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::InvalidInput,
            io::ErrorKind::InvalidData,
        ] {
            assert_eq!(
                error(io::Error::new(kind, "socket failed").into()).kind(),
                io::ErrorKind::Other
            );
        }
        assert_eq!(
            error(seeddesk_core::dbus::ConnectionClosed.into()).kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
    #[test]
    fn root_socket_permission_failures_retry_but_named_access_denied_replies_stop() {
        use std::{
            collections::VecDeque,
            io,
            os::unix::net::UnixStream,
            path::Path,
            sync::{mpsc, Arc, Mutex},
            time::Duration,
        };
        struct NeverBus;
        impl engine::Bus for NeverBus {
            fn unique_name(&self) -> &str {
                unreachable!()
            }
            fn send(&mut self, _: engine::Message) -> io::Result<u32> {
                unreachable!()
            }
            fn wait_for_message(&mut self, _: Duration) -> io::Result<Option<engine::Message>> {
                unreachable!()
            }
        }
        struct Script {
            answers: VecDeque<anyhow::Error>,
            events: Arc<Mutex<Vec<&'static str>>>,
            finished: mpsc::Sender<()>,
        }
        impl engine::Transport for Script {
            type Bus = NeverBus;
            fn connect(&mut self, _: &Path, _: Duration) -> io::Result<NeverBus> {
                self.events.lock().unwrap().push("connect");
                Err(error(
                    self.answers
                        .pop_front()
                        .expect("no third connection after AccessDenied"),
                ))
            }
            fn interrupter(&self, _: &NeverBus) -> io::Result<UnixStream> {
                unreachable!()
            }
        }
        impl Drop for Script {
            fn drop(&mut self) {
                self.finished.send(()).unwrap();
            }
        }
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::InvalidInput] {
            let events = Arc::new(Mutex::new(Vec::new()));
            let (finished, ended) = mpsc::channel();
            let transport = Script {
                answers: VecDeque::from([
                    io::Error::new(kind, "socket connect failed").into(),
                    seeddesk_core::dbus::refusal_error(&seeddesk_core::dbus::Message::error_to(
                        &seeddesk_core::dbus::Message::call("bus", "/", "interface", "Hello"),
                        "org.freedesktop.DBus.Error.AccessDenied",
                        "denied by the bus",
                    )),
                ]),
                events: events.clone(),
                finished,
            };
            let observed = events.clone();
            let reported = events.clone();
            let session = engine::Session::start_with_recovery(
                "fixture",
                engine::Discovery::SessionBus("/session".into()),
                transport,
                Arc::new(|| {}),
                move |_, delay| {
                    assert_eq!(delay, Duration::from_secs(5));
                    observed.lock().unwrap().push("retry");
                    Ok(true)
                },
                move || reported.lock().unwrap().push("reported"),
            );
            ended.recv().unwrap();
            drop(session);
            assert_eq!(
                *events.lock().unwrap(),
                ["connect", "reported", "retry", "connect"]
            );
        }
    }
}
