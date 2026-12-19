//! Minimal D-Bus wire layer for udisks2/polkit (system bus; polkit agent uses a separate
//! connection) and Secret Service (private session bus), kept crate-free for busless tests.
//! Encodes little-endian only; decodes both byte orders.

#[path = "dbus_async.rs"]
pub mod asynchronous;

use std::collections::VecDeque;
use std::io::{ErrorKind, IoSliceMut, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SYSTEM_BUS_PATH: &str = "/run/dbus/system_bus_socket";

pub const SESSION_BUS_ADDRESS: &str = "DBUS_SESSION_BUS_ADDRESS";

/// 600s default read bound allows interactive passphrase and second-user auth while preventing
/// hangs if a service dies.
/// Callers needing faster failure override via [`Connection::set_read_timeout`].
const READ_TIMEOUT: Duration = Duration::from_secs(600);
/// The shortest wait the socket will take. A zero timeout means *forever* to
/// the kernel, which is the one thing a bounded wait must never become.
const SHORTEST_WAIT: Duration = Duration::from_millis(1);
/// The largest message this app will read. The specification allows 128 MiB;
/// nothing udisks2 or polkit says to a file explorer is remotely this big.
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
/// How deeply a signature may nest. Real signatures here reach four.
const MAX_SIGNATURE_DEPTH: usize = 24;

pub const MESSAGE_TYPE_METHOD_CALL: u8 = 1;
pub const MESSAGE_TYPE_METHOD_RETURN: u8 = 2;
pub const MESSAGE_TYPE_ERROR: u8 = 3;
pub const MESSAGE_TYPE_SIGNAL: u8 = 4;

const FLAG_NO_REPLY_EXPECTED: u8 = 0x1;

const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SENDER: u8 = 7;
const FIELD_SIGNATURE: u8 = 8;
const FIELD_UNIX_FDS: u8 = 9;
/// The descriptors one received message may carry, which is more than any
/// service SeedDesk talks to sends with one.
const MAX_MESSAGE_DESCRIPTORS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Remote { name: String, text: String },
    Transport(String),
    Protocol(String),
}

impl Error {
    fn protocol(text: impl Into<String>) -> Self {
        Self::Protocol(text.into())
    }

    fn transport(text: impl Into<String>) -> Self {
        Self::Transport(text.into())
    }

    pub fn remote_name(&self) -> Option<&str> {
        match self {
            Self::Remote { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Remote { name, text } if text.is_empty() => write!(formatter, "{name}"),
            Self::Remote { name, text } => write!(formatter, "{text} ({name})"),
            Self::Transport(text) | Self::Protocol(text) => formatter.write_str(text),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Byte(u8),
    Bytes(Vec<u8>),
    Bool(bool),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    Double(f64),
    Str(String),
    ObjectPath(String),
    Signature(String),
    /// An array of one element type. The type is carried even when the array
    /// is empty, because that is what the wire needs.
    Array {
        element: String,
        items: Vec<Value>,
    },
    Struct(Vec<Value>),
    DictEntry(Box<Value>, Box<Value>),
    Variant(Box<Value>),
}

impl Value {
    pub fn signature(&self) -> String {
        match self {
            Self::Byte(_) => "y".to_owned(),
            Self::Bytes(_) => "ay".to_owned(),
            Self::Bool(_) => "b".to_owned(),
            Self::U16(_) => "q".to_owned(),
            Self::I16(_) => "n".to_owned(),
            Self::U32(_) => "u".to_owned(),
            Self::I32(_) => "i".to_owned(),
            Self::U64(_) => "t".to_owned(),
            Self::I64(_) => "x".to_owned(),
            Self::Double(_) => "d".to_owned(),
            Self::Str(_) => "s".to_owned(),
            Self::ObjectPath(_) => "o".to_owned(),
            Self::Signature(_) => "g".to_owned(),
            Self::Array { element, .. } => format!("a{element}"),
            Self::Struct(fields) => {
                let mut signature = String::from("(");
                for field in fields {
                    signature.push_str(&field.signature());
                }
                signature.push(')');
                signature
            }
            Self::DictEntry(key, value) => {
                format!("{{{}{}}}", key.signature(), value.signature())
            }
            Self::Variant(_) => "v".to_owned(),
        }
    }

    pub fn empty_options() -> Self {
        Self::Array {
            element: "{sv}".to_owned(),
            items: Vec::new(),
        }
    }

    pub fn options(entries: impl IntoIterator<Item = (String, Self)>) -> Self {
        Self::Array {
            element: "{sv}".to_owned(),
            items: entries
                .into_iter()
                .map(|(key, value)| {
                    Self::DictEntry(
                        Box::new(Self::Str(key)),
                        Box::new(Self::Variant(Box::new(value))),
                    )
                })
                .collect(),
        }
    }

    pub fn pairs(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        Self::Array {
            element: "{ss}".to_owned(),
            items: entries
                .into_iter()
                .map(|(key, value)| {
                    Self::DictEntry(Box::new(Self::Str(key)), Box::new(Self::Str(value)))
                })
                .collect(),
        }
    }

    pub fn bytes(bytes: &[u8]) -> Self {
        Self::Bytes(bytes.to_vec())
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) | Self::ObjectPath(text) | Self::Signature(text) => Some(text.as_str()),
            Self::Variant(inner) => inner.as_str(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Byte(value) => Some(u64::from(*value)),
            Self::U16(value) => Some(u64::from(*value)),
            Self::U32(value) => Some(u64::from(*value)),
            Self::U64(value) => Some(*value),
            Self::Variant(inner) => inner.as_u64(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(flag) => Some(*flag),
            Self::Variant(inner) => inner.as_bool(),
            _ => None,
        }
    }

    pub fn as_items(&self) -> Option<&[Self]> {
        match self {
            Self::Array { items, .. } => Some(items.as_slice()),
            Self::Struct(fields) => Some(fields.as_slice()),
            Self::Variant(inner) => inner.as_items(),
            _ => None,
        }
    }

    /// Returns `None` rather than partial bytes if an `ay` array contains non-byte items.
    pub fn as_bytes(&self) -> Option<Vec<u8>> {
        match self {
            Self::Bytes(bytes) => Some(bytes.clone()),
            Self::Array { element, items } if element == "y" => items
                .iter()
                .map(|item| match item {
                    Self::Byte(byte) => Some(*byte),
                    _ => None,
                })
                .collect(),
            Self::Variant(inner) => inner.as_bytes(),
            _ => None,
        }
    }

    pub fn as_pairs(&self) -> Vec<(String, String)> {
        self.as_items()
            .unwrap_or_default()
            .iter()
            .filter_map(|item| match item {
                Self::DictEntry(key, value) => {
                    Some((key.as_str()?.to_owned(), value.as_str()?.to_owned()))
                }
                _ => None,
            })
            .collect()
    }

    pub fn entry(&self, key: &str) -> Option<&Self> {
        self.as_items()?.iter().find_map(|item| match item {
            Self::DictEntry(entry_key, value) if entry_key.as_str() == Some(key) => {
                Some(value.as_ref())
            }
            _ => None,
        })
    }
}

fn alignment(signature: &str) -> usize {
    match signature.as_bytes().first() {
        Some(b'y' | b'g' | b'v') => 1,
        Some(b'n' | b'q') => 2,
        Some(b'x' | b't' | b'd' | b'(' | b'{') => 8,
        _ => 4,
    }
}

pub fn split_signature(signature: &str) -> Result<Vec<String>> {
    let bytes = signature.as_bytes();
    let mut types = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let end = complete_type_end(bytes, index, 0)?;
        types.push(signature[index..end].to_owned());
        index = end;
    }
    Ok(types)
}

fn complete_type_end(bytes: &[u8], start: usize, depth: usize) -> Result<usize> {
    if depth > MAX_SIGNATURE_DEPTH {
        return Err(Error::protocol("a D-Bus signature nests too deeply"));
    }
    let Some(code) = bytes.get(start) else {
        return Err(Error::protocol(
            "a D-Bus signature ended in the middle of a type",
        ));
    };
    match code {
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g'
        | b'v' | b'h' => Ok(start + 1),
        b'a' => complete_type_end(bytes, start + 1, depth + 1),
        b'(' | b'{' => {
            let closing = if *code == b'(' { b')' } else { b'}' };
            let mut index = start + 1;
            loop {
                match bytes.get(index) {
                    Some(byte) if *byte == closing => return Ok(index + 1),
                    Some(_) => index = complete_type_end(bytes, index, depth + 1)?,
                    None => {
                        return Err(Error::protocol(
                            "a D-Bus signature has an unclosed structure",
                        ))
                    }
                }
            }
        }
        other => Err(Error::protocol(format!(
            "unknown D-Bus type code {:?}",
            char::from(*other)
        ))),
    }
}

#[derive(Debug, Default)]
struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn align(&mut self, to: usize) {
        while !self.bytes.len().is_multiple_of(to) {
            self.bytes.push(0);
        }
    }

    fn u32(&mut self, value: u32) {
        self.align(4);
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn string(&mut self, text: &str) {
        let Ok(length) = u32::try_from(text.len()) else {
            // A string that long cannot be written; write nothing rather than
            // a wrong length. Callers only ever pass paths and names.
            self.u32(0);
            self.bytes.push(0);
            return;
        };
        self.u32(length);
        self.bytes.extend_from_slice(text.as_bytes());
        self.bytes.push(0);
    }

    fn signature(&mut self, text: &str) {
        let length = u8::try_from(text.len()).unwrap_or(0);
        self.bytes.push(length);
        self.bytes
            .extend_from_slice(&text.as_bytes()[..usize::from(length)]);
        self.bytes.push(0);
    }

    fn value(&mut self, value: &Value) {
        match value {
            Value::Byte(byte) => self.bytes.push(*byte),
            Value::Bytes(bytes) => {
                self.u32(bytes.len() as u32);
                self.bytes.extend_from_slice(bytes);
            }
            Value::Bool(flag) => self.u32(u32::from(*flag)),
            Value::U16(number) => {
                self.align(2);
                self.bytes.extend_from_slice(&number.to_le_bytes());
            }
            Value::I16(number) => {
                self.align(2);
                self.bytes.extend_from_slice(&number.to_le_bytes());
            }
            Value::U32(number) => self.u32(*number),
            Value::I32(number) => {
                self.align(4);
                self.bytes.extend_from_slice(&number.to_le_bytes());
            }
            Value::U64(number) => {
                self.align(8);
                self.bytes.extend_from_slice(&number.to_le_bytes());
            }
            Value::I64(number) => {
                self.align(8);
                self.bytes.extend_from_slice(&number.to_le_bytes());
            }
            Value::Double(number) => {
                self.align(8);
                self.bytes.extend_from_slice(&number.to_le_bytes());
            }
            Value::Str(text) | Value::ObjectPath(text) => self.string(text),
            Value::Signature(text) => self.signature(text),
            Value::Array { element, items } => {
                self.align(4);
                let length_at = self.bytes.len();
                self.bytes.extend_from_slice(&0_u32.to_le_bytes());
                self.align(alignment(element));
                let start = self.bytes.len();
                for item in items {
                    self.value(item);
                }
                let length = u32::try_from(self.bytes.len() - start).unwrap_or(0);
                self.bytes[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
            }
            Value::Struct(fields) => {
                self.align(8);
                for field in fields {
                    self.value(field);
                }
            }
            Value::DictEntry(key, entry) => {
                self.align(8);
                self.value(key);
                self.value(entry);
            }
            Value::Variant(inner) => {
                self.signature(&inner.signature());
                self.value(inner);
            }
        }
    }
}

#[derive(Debug)]
struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
    little_endian: bool,
}

impl<'a> Reader<'a> {
    const fn new(bytes: &'a [u8], little_endian: bool) -> Self {
        Self {
            bytes,
            position: 0,
            little_endian,
        }
    }

    fn align(&mut self, to: usize) -> Result<()> {
        while !self.position.is_multiple_of(to) {
            self.take(1)?;
        }
        Ok(())
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(count)
            .ok_or_else(|| Error::protocol("a D-Bus message claimed more bytes than exist"))?;
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or_else(|| Error::protocol("a D-Bus message ended in the middle of a value"))?;
        self.position = end;
        Ok(slice)
    }

    fn u16(&mut self) -> Result<u16> {
        self.align(2)?;
        let bytes: [u8; 2] = self.take(2)?.try_into().expect("two bytes");
        Ok(if self.little_endian {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    }

    fn u32(&mut self) -> Result<u32> {
        self.align(4)?;
        let bytes: [u8; 4] = self.take(4)?.try_into().expect("four bytes");
        Ok(if self.little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    fn u64(&mut self) -> Result<u64> {
        self.align(8)?;
        let bytes: [u8; 8] = self.take(8)?.try_into().expect("eight bytes");
        Ok(if self.little_endian {
            u64::from_le_bytes(bytes)
        } else {
            u64::from_be_bytes(bytes)
        })
    }

    fn text(&mut self, length: usize) -> Result<String> {
        let bytes = self.take(length)?;
        let text = std::str::from_utf8(bytes)
            .map_err(|_| Error::protocol("a D-Bus string was not UTF-8"))?
            .to_owned();
        let terminator = self.take(1)?;
        if terminator != [0] {
            return Err(Error::protocol("a D-Bus string was not terminated"));
        }
        Ok(text)
    }

    fn value(&mut self, signature: &str, depth: usize) -> Result<Value> {
        if depth > MAX_SIGNATURE_DEPTH {
            return Err(Error::protocol("a D-Bus value nests too deeply"));
        }
        let bytes = signature.as_bytes();
        match bytes.first() {
            Some(b'y') => Ok(Value::Byte(self.take(1)?[0])),
            Some(b'b') => Ok(Value::Bool(self.u32()? != 0)),
            Some(b'n') => Ok(Value::I16(self.u16()? as i16)),
            Some(b'q') => Ok(Value::U16(self.u16()?)),
            Some(b'i') => Ok(Value::I32(self.u32()? as i32)),
            Some(b'u' | b'h') => Ok(Value::U32(self.u32()?)),
            Some(b'x') => Ok(Value::I64(self.u64()? as i64)),
            Some(b't') => Ok(Value::U64(self.u64()?)),
            Some(b'd') => Ok(Value::Double(f64::from_bits(self.u64()?))),
            Some(b's' | b'o') => {
                let length = self.u32()? as usize;
                let text = self.text(length)?;
                Ok(if bytes[0] == b's' {
                    Value::Str(text)
                } else {
                    Value::ObjectPath(text)
                })
            }
            Some(b'g') => {
                let length = usize::from(self.take(1)?[0]);
                Ok(Value::Signature(self.text(length)?))
            }
            Some(b'v') => {
                let length = usize::from(self.take(1)?[0]);
                let inner = self.text(length)?;
                let types = split_signature(&inner)?;
                let [only] = types.as_slice() else {
                    return Err(Error::protocol("a D-Bus variant held other than one value"));
                };
                Ok(Value::Variant(Box::new(self.value(only, depth + 1)?)))
            }
            Some(b'a') => {
                let element = &signature[1..];
                let length = self.u32()? as usize;
                self.align(alignment(element))?;
                let end = self
                    .position
                    .checked_add(length)
                    .ok_or_else(|| Error::protocol("a D-Bus array claimed impossible bytes"))?;
                if end > self.bytes.len() {
                    return Err(Error::protocol("a D-Bus array reached past its message"));
                }
                if element == "y" {
                    return Ok(Value::Bytes(self.take(length)?.to_vec()));
                }
                let mut items = Vec::new();
                while self.position < end {
                    items.push(self.value(element, depth + 1)?);
                }
                if self.position != end {
                    return Err(Error::protocol("a D-Bus array overran its own length"));
                }
                Ok(Value::Array {
                    element: element.to_owned(),
                    items,
                })
            }
            Some(b'(') => {
                self.align(8)?;
                let inner = signature
                    .get(1..signature.len().saturating_sub(1))
                    .ok_or_else(|| Error::protocol("a D-Bus structure has no body"))?;
                let mut fields = Vec::new();
                for field in split_signature(inner)? {
                    fields.push(self.value(&field, depth + 1)?);
                }
                Ok(Value::Struct(fields))
            }
            Some(b'{') => {
                self.align(8)?;
                let inner = signature
                    .get(1..signature.len().saturating_sub(1))
                    .ok_or_else(|| Error::protocol("a D-Bus dictionary entry has no body"))?;
                let types = split_signature(inner)?;
                let [key, value] = types.as_slice() else {
                    return Err(Error::protocol(
                        "a D-Bus dictionary entry did not hold a key and a value",
                    ));
                };
                let key = self.value(key, depth + 1)?;
                let value = self.value(value, depth + 1)?;
                Ok(Value::DictEntry(Box::new(key), Box::new(value)))
            }
            _ => Err(Error::protocol(format!(
                "cannot read the D-Bus type {signature:?}"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub kind: u8,
    pub flags: u8,
    pub serial: u32,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error_name: Option<String>,
    pub reply_serial: Option<u32>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub body: Vec<Value>,
}

impl Message {
    /// Whether this incoming method call asks for a reply. Notifications marked
    /// otherwise are dispatched normally without manufacturing a reply.
    pub fn expects_reply(&self) -> bool {
        self.kind == MESSAGE_TYPE_METHOD_CALL && self.flags & FLAG_NO_REPLY_EXPECTED == 0
    }

    pub fn call(
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Self {
        Self {
            kind: MESSAGE_TYPE_METHOD_CALL,
            flags: 0,
            serial: 0,
            path: Some(path.to_owned()),
            interface: Some(interface.to_owned()),
            member: Some(member.to_owned()),
            error_name: None,
            reply_serial: None,
            destination: Some(destination.to_owned()),
            sender: None,
            body,
        }
    }

    pub fn reply_to(request: &Self) -> Self {
        Self {
            kind: MESSAGE_TYPE_METHOD_RETURN,
            flags: FLAG_NO_REPLY_EXPECTED,
            serial: 0,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: Some(request.serial),
            destination: request.sender.clone(),
            sender: None,
            body: Vec::new(),
        }
    }

    pub fn error_to(request: &Self, name: &str, text: &str) -> Self {
        Self {
            kind: MESSAGE_TYPE_ERROR,
            flags: FLAG_NO_REPLY_EXPECTED,
            serial: 0,
            path: None,
            interface: None,
            member: None,
            error_name: Some(name.to_owned()),
            reply_serial: Some(request.serial),
            destination: request.sender.clone(),
            sender: None,
            body: vec![Value::Str(text.to_owned())],
        }
    }

    pub fn addressed(&self) -> (&str, &str) {
        (
            self.interface.as_deref().unwrap_or_default(),
            self.member.as_deref().unwrap_or_default(),
        )
    }

    fn signature(&self) -> String {
        self.body.iter().map(Value::signature).collect()
    }

    pub fn encode(&self, serial: u32) -> Vec<u8> {
        let mut body = Writer::default();
        for value in &self.body {
            body.value(value);
        }

        let mut fields = Vec::new();
        let mut field = |code: u8, value: Value| {
            fields.push(Value::Struct(vec![
                Value::Byte(code),
                Value::Variant(Box::new(value)),
            ]));
        };
        if let Some(path) = &self.path {
            field(FIELD_PATH, Value::ObjectPath(path.clone()));
        }
        if let Some(interface) = &self.interface {
            field(FIELD_INTERFACE, Value::Str(interface.clone()));
        }
        if let Some(member) = &self.member {
            field(FIELD_MEMBER, Value::Str(member.clone()));
        }
        if let Some(name) = &self.error_name {
            field(FIELD_ERROR_NAME, Value::Str(name.clone()));
        }
        if let Some(reply) = self.reply_serial {
            field(FIELD_REPLY_SERIAL, Value::U32(reply));
        }
        if let Some(destination) = &self.destination {
            field(FIELD_DESTINATION, Value::Str(destination.clone()));
        }
        if let Some(sender) = &self.sender {
            field(FIELD_SENDER, Value::Str(sender.clone()));
        }
        let signature = self.signature();
        if !signature.is_empty() {
            field(FIELD_SIGNATURE, Value::Signature(signature));
        }

        let mut writer = Writer::default();
        writer.bytes.push(b'l');
        writer.bytes.push(self.kind);
        writer.bytes.push(self.flags);
        writer.bytes.push(1);
        writer
            .bytes
            .extend_from_slice(&u32::try_from(body.bytes.len()).unwrap_or(0).to_le_bytes());
        writer.bytes.extend_from_slice(&serial.to_le_bytes());
        writer.value(&Value::Array {
            element: "(yv)".to_owned(),
            items: fields,
        });
        writer.align(8);
        writer.bytes.extend_from_slice(&body.bytes);
        writer.bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::decode_counting_descriptors(bytes).map(|(message, _)| message)
    }

    pub fn decode_counting_descriptors(bytes: &[u8]) -> Result<(Self, u32)> {
        let header = bytes
            .get(..16)
            .ok_or_else(|| Error::protocol("a D-Bus message was shorter than its header"))?;
        let little_endian = match header[0] {
            b'l' => true,
            b'B' => false,
            _ => return Err(Error::protocol("a D-Bus message had no byte order")),
        };
        if header[3] != 1 {
            return Err(Error::protocol("a D-Bus message named another protocol"));
        }
        let mut reader = Reader::new(bytes, little_endian);
        reader.position = 4;
        let body_length = reader.u32()? as usize;
        let serial = reader.u32()?;
        let fields = reader.value("a(yv)", 0)?;

        let mut message = Self {
            kind: header[1],
            flags: header[2],
            serial,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: None,
            body: Vec::new(),
        };
        let mut signature = String::new();
        let mut descriptors = 0;
        for entry in fields.as_items().unwrap_or_default() {
            let Value::Struct(pair) = entry else { continue };
            let [Value::Byte(code), value] = pair.as_slice() else {
                continue;
            };
            match *code {
                FIELD_PATH => message.path = value.as_str().map(str::to_owned),
                FIELD_INTERFACE => message.interface = value.as_str().map(str::to_owned),
                FIELD_MEMBER => message.member = value.as_str().map(str::to_owned),
                FIELD_ERROR_NAME => message.error_name = value.as_str().map(str::to_owned),
                FIELD_REPLY_SERIAL => {
                    message.reply_serial =
                        value.as_u64().and_then(|value| u32::try_from(value).ok());
                }
                FIELD_DESTINATION => message.destination = value.as_str().map(str::to_owned),
                FIELD_SENDER => message.sender = value.as_str().map(str::to_owned),
                FIELD_SIGNATURE => signature = value.as_str().unwrap_or_default().to_owned(),
                FIELD_UNIX_FDS => {
                    descriptors = value
                        .as_u64()
                        .and_then(|count| u32::try_from(count).ok())
                        .unwrap_or(u32::MAX);
                }
                _ => {}
            }
        }

        reader.align(8)?;
        let start = reader.position;
        let end = start
            .checked_add(body_length)
            .ok_or_else(|| Error::protocol("a D-Bus body claimed impossible bytes"))?;
        if end > bytes.len() {
            return Err(Error::protocol("a D-Bus body reached past its message"));
        }
        for kind in split_signature(&signature)? {
            message.body.push(reader.value(&kind, 0)?);
        }
        Ok((message, descriptors))
    }

    fn into_error(self) -> Error {
        let text = self
            .body
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Error::Remote {
            name: self
                .error_name
                .unwrap_or_else(|| "unknown error".to_owned()),
            text,
        }
    }
}

/// What answers an unsolicited method call that arrives while this app is
/// waiting for one of its own.
pub trait CallHandler {
    /// Answer one incoming call, or return nothing to refuse it as unknown.
    fn handle(&mut self, request: &Message) -> Option<Message>;
}

pub struct NoCalls;

impl CallHandler for NoCalls {
    fn handle(&mut self, _request: &Message) -> Option<Message> {
        None
    }
}

pub struct Connection {
    stream: UnixStream,
    next_serial: u32,
    unique_name: String,
    read_timeout: Duration,
    deadline: Option<std::time::Instant>,
    /// Signals read while waiting for a reply that has not been handled yet.
    /// Keeping them rather than discarding them is what lets a later
    /// [`Self::wait_for_message`] see them, and see them in order.
    stray: VecDeque<Message>,
    /// Descriptors received and not yet claimed by the message they arrived
    /// with, when this connection agreed to receive any; `None` otherwise.
    descriptors: Option<VecDeque<OwnedFd>>,
    last_descriptors: Vec<OwnedFd>,
}

impl Connection {
    /// A worker's owner can end its socket before joining the worker, even
    /// while the worker is reading a partial message. Closing a clone alone
    /// would leave the original socket alive.
    pub fn interrupter(&self) -> Result<UnixStream> {
        self.stream
            .try_clone()
            .map_err(|error| Error::transport(error.to_string()))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn over_for_test(stream: UnixStream) -> Self {
        Self {
            stream,
            next_serial: 1,
            unique_name: ":1.1".into(),
            read_timeout: Duration::from_secs(1),
            deadline: None,
            stray: VecDeque::new(),
            descriptors: None,
            last_descriptors: Vec::new(),
        }
    }

    pub fn unique_name(&self) -> &str {
        &self.unique_name
    }

    /// Bound a worker's writes when a bus stops consuming messages.
    pub fn set_write_timeout(&mut self, timeout: Duration) -> Result<()> {
        self.stream
            .set_write_timeout(Some(timeout.max(SHORTEST_WAIT)))
            .map_err(|error| Error::transport(error.to_string()))
    }

    pub fn system() -> Result<Self> {
        Self::connect(Path::new(SYSTEM_BUS_PATH))
    }

    pub fn session() -> Result<Self> {
        Self::connect_inner(&Self::session_socket()?, None, false)
    }

    /// Connect to the session bus with file-descriptor passing enabled (required by portals such as
    /// `OpenPipeWireRemote`).
    /// Read returned descriptors with [`Self::call_receiving_descriptors`].
    pub fn session_receiving_descriptors() -> Result<Self> {
        Self::connect_inner(&Self::session_socket()?, None, true)
    }

    fn session_socket() -> Result<PathBuf> {
        let address = std::env::var(SESSION_BUS_ADDRESS)
            .map_err(|_| Error::transport("this program was given no message bus of its own"))?;
        socket_of(&address)
            .ok_or_else(|| Error::transport("this program's message bus is not a local socket"))
    }

    pub fn connect(path: &Path) -> Result<Self> {
        Self::connect_inner(path, None, false)
    }

    /// Authenticate and say Hello within one monotonic I/O budget.
    pub fn connect_with_timeout(path: &Path, timeout: Duration) -> Result<Self> {
        Self::connect_inner(path, Some(timeout), false)
    }

    fn connect_inner(path: &Path, timeout: Option<Duration>, descriptors: bool) -> Result<Self> {
        let deadline = timeout.map(|duration| std::time::Instant::now() + duration);
        let stream = if let Some(deadline) = deadline {
            // Unix connect can block on a full accept queue; bound each attempt with SO_SNDTIMEO
            // from the remaining budget.
            use rustix::net::{
                self, sockopt, AddressFamily, SocketAddrUnix, SocketFlags, SocketType,
            };
            let address = SocketAddrUnix::new(path).map_err(|e| Error::transport(e.to_string()))?;
            let socket = net::socket_with(
                AddressFamily::UNIX,
                SocketType::STREAM,
                SocketFlags::CLOEXEC,
                None,
            )
            .map_err(|e| Error::transport(e.to_string()))?;
            loop {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err(Error::transport("the message bus stopped answering"));
                }
                sockopt::set_socket_timeout(&socket, sockopt::Timeout::Send, Some(remaining))
                    .map_err(|e| Error::transport(e.to_string()))?;
                match net::connect(&socket, &address) {
                    Ok(()) => {
                        // Clear the connect-only send timeout so subsequent writes have no timeout.
                        sockopt::set_socket_timeout(&socket, sockopt::Timeout::Send, None)
                            .map_err(|e| Error::transport(e.to_string()))?;
                        break UnixStream::from(socket);
                    }
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                    Err(error) => {
                        return Err(Error::transport(format!(
                            "cannot reach the message bus: {error}"
                        )))
                    }
                }
            }
        } else {
            UnixStream::connect(path).map_err(|error| {
                Error::transport(format!(
                    "cannot reach the message bus at {}: {error}",
                    path.display()
                ))
            })?
        };
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|error| Error::transport(format!("cannot bound a bus read: {error}")))?;
        let mut connection = Self {
            stream,
            next_serial: 1,
            unique_name: String::new(),
            read_timeout: timeout.unwrap_or(READ_TIMEOUT),
            deadline,
            stray: VecDeque::new(),
            descriptors: None,
            last_descriptors: Vec::new(),
        };
        connection.authenticate(current_uid()?, descriptors)?;
        connection.unique_name = connection
            .call(
                Message::call(
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "Hello",
                    Vec::new(),
                ),
                &mut NoCalls,
            )?
            .body
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        connection.deadline = None;
        connection
            .stream
            .set_write_timeout(None)
            .map_err(|e| Error::transport(e.to_string()))?;
        connection.set_read_timeout(timeout.unwrap_or(READ_TIMEOUT))?;
        Ok(connection)
    }

    /// Override the 600s default read bound; UI callers set a short timeout so an unresponsive
    /// service surfaces an error instead of freezing pointer handling.
    pub fn set_read_timeout(&mut self, timeout: Duration) -> Result<()> {
        let timeout = timeout.max(SHORTEST_WAIT);
        self.stream
            .set_read_timeout(Some(timeout))
            .map_err(|error| Error::transport(format!("cannot bound a bus read: {error}")))?;
        self.read_timeout = timeout;
        Ok(())
    }

    /// Run D-Bus `EXTERNAL` auth using kernel socket credentials, and optionally negotiate FD
    /// passing before `BEGIN` (required by the bus prior to `BEGIN`).
    fn authenticate(&mut self, uid: u32, descriptors: bool) -> Result<()> {
        let mut hello = vec![0_u8];
        hello.extend_from_slice(format!("AUTH EXTERNAL {}\r\n", hex(&uid.to_string())).as_bytes());
        self.write_all(&hello)?;
        let response = self.read_line()?;
        if !response.starts_with("OK") {
            return Err(Error::transport(format!(
                "the message bus refused this session: {response}"
            )));
        }
        if descriptors {
            self.write_all(b"NEGOTIATE_UNIX_FD\r\n")?;
            let response = self.read_line()?;
            if !response.starts_with("AGREE_UNIX_FD") {
                return Err(Error::transport(format!(
                    "the message bus cannot pass file descriptors: {response}"
                )));
            }
            self.descriptors = Some(VecDeque::new());
        }
        self.write_all(b"BEGIN\r\n")
    }

    /// Reads what one read of the socket brings. A connection that receives
    /// descriptors keeps every one that arrives beside the bytes, in order,
    /// for the message they belong to.
    fn receive(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let Some(queue) = self.descriptors.as_mut() else {
            return self.stream.read(bytes);
        };
        use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags};
        let mut space = [std::mem::MaybeUninit::<u8>::uninit();
            rustix::cmsg_space!(ScmRights(MAX_MESSAGE_DESCRIPTORS))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let received = recvmsg(
            &self.stream,
            &mut [IoSliceMut::new(bytes)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        )
        .map_err(std::io::Error::from)?;
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(arrived) = message {
                queue.extend(arrived);
            }
        }
        if received.flags.contains(rustix::net::ReturnFlags::CTRUNC) {
            return Err(std::io::Error::other(
                "the message bus sent more file descriptors than one message may carry",
            ));
        }
        Ok(received.bytes)
    }

    fn remaining_io(&self) -> Result<Duration> {
        let remaining = self.deadline.map_or(self.read_timeout, |deadline| {
            deadline.saturating_duration_since(std::time::Instant::now())
        });
        if remaining.is_zero() {
            return Err(Error::transport("the message bus stopped answering"));
        }
        Ok(remaining)
    }

    fn write_all(&mut self, mut bytes: &[u8]) -> Result<()> {
        if self.deadline.is_none() {
            return self.stream.write_all(bytes).map_err(|error| {
                Error::transport(format!("cannot write to the message bus: {error}"))
            });
        }
        while !bytes.is_empty() {
            self.stream
                .set_write_timeout(Some(self.remaining_io()?))
                .map_err(|e| Error::transport(e.to_string()))?;
            let written = self
                .stream
                .write(bytes)
                .map_err(|e| Error::transport(e.to_string()))?;
            if written == 0 {
                return Err(Error::transport("the message bus connection ended"));
            }
            bytes = &bytes[written..];
        }
        Ok(())
    }

    /// Read one byte at a time so binary D-Bus frames following auth are not over-read.
    fn read_line(&mut self) -> Result<String> {
        let mut line = Vec::new();
        loop {
            let mut byte = [0_u8; 1];
            self.read_exact(&mut byte).map_err(|error| {
                Error::transport(format!(
                    "the message bus closed during the handshake: {error}"
                ))
            })?;
            if byte[0] == b'\n' {
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(String::from_utf8_lossy(&line).into_owned());
            }
            line.push(byte[0]);
            if line.len() > 4096 {
                return Err(Error::transport("the message bus sent an endless line"));
            }
        }
    }

    fn read_exact(&mut self, mut bytes: &mut [u8]) -> Result<()> {
        if self.deadline.is_some() {
            while !bytes.is_empty() {
                self.stream
                    .set_read_timeout(Some(self.remaining_io()?))
                    .map_err(|e| Error::transport(e.to_string()))?;
                let read = self
                    .receive(bytes)
                    .map_err(|e| Error::transport(e.to_string()))?;
                if read == 0 {
                    return Err(Error::transport("the message bus connection ended"));
                }
                bytes = &mut bytes[read..];
            }
            return Ok(());
        }
        if self.descriptors.is_none() {
            return self.stream.read_exact(bytes).map_err(|error| {
                if error.kind() == ErrorKind::WouldBlock || error.kind() == ErrorKind::TimedOut {
                    Error::transport("the message bus stopped answering")
                } else {
                    Error::transport(format!("the message bus connection ended: {error}"))
                }
            });
        }
        while !bytes.is_empty() {
            match self.receive(bytes) {
                Ok(0) => return Err(Error::transport("the message bus connection ended")),
                Ok(read) => bytes = &mut bytes[read..],
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error)
                    if error.kind() == ErrorKind::WouldBlock
                        || error.kind() == ErrorKind::TimedOut =>
                {
                    return Err(Error::transport("the message bus stopped answering"))
                }
                Err(error) => {
                    return Err(Error::transport(format!(
                        "the message bus connection ended: {error}"
                    )))
                }
            }
        }
        Ok(())
    }

    fn read_message(&mut self) -> Result<Message> {
        let mut first = [0_u8; 1];
        self.read_exact(&mut first)?;
        self.read_message_after(first[0])
    }

    /// Splitting byte 0 ensures a timeout before any byte leaves the stream aligned on a message
    /// boundary.
    fn read_message_after(&mut self, first: u8) -> Result<Message> {
        let mut header = [0_u8; 16];
        header[0] = first;
        self.read_exact(&mut header[1..])?;
        let total = asynchronous::frame_size(&header)?.expect("a complete fixed header");
        let mut bytes = vec![0_u8; total];
        bytes[..16].copy_from_slice(&header);
        self.read_exact(&mut bytes[16..])?;
        let (message, carried) = Message::decode_counting_descriptors(&bytes)?;
        self.last_descriptors.clear();
        if let Some(queue) = self.descriptors.as_mut() {
            let carried = usize::try_from(carried).unwrap_or(usize::MAX);
            if carried > queue.len() {
                return Err(Error::protocol(
                    "a D-Bus message named file descriptors that never arrived",
                ));
            }
            self.last_descriptors = queue.drain(..carried).collect();
        }
        Ok(message)
    }

    pub fn call(&mut self, request: Message, handler: &mut dyn CallHandler) -> Result<Message> {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        self.write_all(&request.encode(serial))?;
        loop {
            let message = self.read_message()?;
            if message.reply_serial == Some(serial) {
                return match message.kind {
                    MESSAGE_TYPE_METHOD_RETURN => Ok(message),
                    MESSAGE_TYPE_ERROR => Err(message.into_error()),
                    _ => Err(Error::protocol(
                        "a D-Bus reply was neither a return nor an error",
                    )),
                };
            }
            if message.kind == MESSAGE_TYPE_METHOD_CALL {
                let answer = handler.handle(&message).unwrap_or_else(|| {
                    Message::error_to(
                        &message,
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        "this application does not implement this method",
                    )
                });
                if message.flags & FLAG_NO_REPLY_EXPECTED == 0 {
                    self.send(answer)?;
                }
            } else if message.kind == MESSAGE_TYPE_SIGNAL {
                if self.stray.len() >= 64 {
                    self.stray.pop_front();
                }
                self.stray.push_back(message);
            }
        }
    }

    /// Bound the entire call, including partial messages and unrelated signals.
    /// This is opt-in so existing authentication dialogs keep their contract.
    pub fn call_with_timeout(
        &mut self,
        request: Message,
        handler: &mut dyn CallHandler,
        timeout: Duration,
    ) -> Result<Message> {
        self.deadline = Some(std::time::Instant::now() + timeout);
        let result = self.call(request, handler);
        self.deadline = None;
        self.stream
            .set_read_timeout(Some(self.read_timeout))
            .map_err(|e| Error::transport(e.to_string()))?;
        self.stream
            .set_write_timeout(None)
            .map_err(|e| Error::transport(e.to_string()))?;
        result
    }

    /// [`Self::call_with_timeout`] for an answer that carries file
    /// descriptors, which come back beside it in the order its body names
    /// them. Only a connection made to receive descriptors gets any.
    pub fn call_receiving_descriptors(
        &mut self,
        request: Message,
        handler: &mut dyn CallHandler,
        timeout: Duration,
    ) -> Result<(Message, Vec<OwnedFd>)> {
        let answer = self.call_with_timeout(request, handler, timeout)?;
        Ok((answer, std::mem::take(&mut self.last_descriptors)))
    }

    pub fn send(&mut self, message: Message) -> Result<()> {
        self.send_serial(message).map(|_| ())
    }

    pub fn send_serial(&mut self, message: Message) -> Result<u32> {
        let serial = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        self.write_all(&message.encode(serial))?;
        Ok(serial)
    }

    /// Wait up to `timeout` for an unsolicited message/signal (`Ok(None)` on timeout, not an
    /// error).
    /// Drains buffered `stray` messages first so signals stay in order.
    pub fn wait_for_message(&mut self, timeout: Duration) -> Result<Option<Message>> {
        if let Some(message) = self.stray.pop_front() {
            return Ok(Some(message));
        }
        let waiting = timeout.max(SHORTEST_WAIT);
        self.stream
            .set_read_timeout(Some(waiting))
            .map_err(|error| Error::transport(format!("cannot bound a bus read: {error}")))?;
        let mut first = [0_u8; 1];
        let arrived = self.receive(&mut first);
        self.stream
            .set_read_timeout(Some(self.read_timeout))
            .map_err(|error| Error::transport(format!("cannot bound a bus read: {error}")))?;
        match arrived {
            Ok(0) => Err(Error::transport("the message bus connection ended")),
            Ok(_) => self.read_message_after(first[0]).map(Some),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(Error::transport(format!(
                "the message bus connection ended: {error}"
            ))),
        }
    }

    /// Wait up to `timeout` (forever if `None`) for an unsolicited message, waking early if `wake`
    /// becomes readable and returning `Ok(None)` on timeout or wake.
    /// Caller owns draining `wake`.
    pub fn wait_for_message_or_wake(
        &mut self,
        timeout: Option<Duration>,
        wake: Option<BorrowedFd<'_>>,
    ) -> Result<Option<Message>> {
        if let Some(message) = self.stray.pop_front() {
            return Ok(Some(message));
        }
        let ready = match (wake, timeout) {
            (Some(wake), Some(timeout)) if timeout.is_zero() => seeddesk_wait::first_ready(
                &[
                    (self.stream.as_fd(), seeddesk_wait::Interest::Readable),
                    (wake, seeddesk_wait::Interest::Readable),
                ],
                &seeddesk_wait::Now,
            ),
            (Some(wake), Some(timeout)) => {
                let bound = seeddesk_wait::Once::after(timeout);
                seeddesk_wait::first_ready(
                    &[
                        (self.stream.as_fd(), seeddesk_wait::Interest::Readable),
                        (wake, seeddesk_wait::Interest::Readable),
                    ],
                    &bound,
                )
            }
            (Some(wake), None) => seeddesk_wait::first_ready(
                &[
                    (self.stream.as_fd(), seeddesk_wait::Interest::Readable),
                    (wake, seeddesk_wait::Interest::Readable),
                ],
                &seeddesk_wait::Forever,
            ),
            (None, Some(timeout)) if timeout.is_zero() => seeddesk_wait::ready(
                &self.stream,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now,
            )
            .map(|ready| ready.then_some(0)),
            (None, Some(timeout)) => {
                let bound = seeddesk_wait::Once::after(timeout);
                seeddesk_wait::ready(&self.stream, seeddesk_wait::Interest::Readable, &bound)
                    .map(|ready| ready.then_some(0))
            }
            (None, None) => seeddesk_wait::ready(
                &self.stream,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Forever,
            )
            .map(|ready| ready.then_some(0)),
        }
        .map_err(|error| Error::transport(format!("cannot wait on the message bus: {error}")))?;
        if ready != Some(0) {
            return Ok(None);
        }
        self.stream
            .set_read_timeout(Some(SHORTEST_WAIT))
            .map_err(|error| Error::transport(format!("cannot bound a bus read: {error}")))?;
        let mut first = [0_u8; 1];
        let arrived = self.receive(&mut first);
        self.stream
            .set_read_timeout(Some(self.read_timeout))
            .map_err(|error| Error::transport(format!("cannot bound a bus read: {error}")))?;
        match arrived {
            Ok(0) => Err(Error::transport("the message bus connection ended")),
            Ok(_) => self.read_message_after(first[0]).map(Some),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(Error::transport(format!(
                "the message bus connection ended: {error}"
            ))),
        }
    }
}

/// Extract the socket path from a semicolon-separated D-Bus address list.
/// Intentionally supports only `unix:` local-socket transports, which is all SeedDesk provides.
#[must_use]
pub fn socket_of(address: &str) -> Option<PathBuf> {
    address.split(';').find_map(|alternative| {
        alternative
            .strip_prefix("unix:")?
            .split(',')
            .find_map(|option| option.strip_prefix("path="))
            .map(PathBuf::from)
    })
}

/// Wait on --print-address pipe until listen is ready; caller must keep said open to avoid breaking
/// the daemon's stdout pipe.
pub fn daemon_listening(
    said: &mut std::process::ChildStdout,
    bound: &impl seeddesk_wait::Bound,
) -> bool {
    let mut address = Vec::new();
    while !address.contains(&b'\n') {
        if !seeddesk_wait::ready(&*said, seeddesk_wait::Interest::Readable, bound).unwrap_or(false)
        {
            return false;
        }
        let mut chunk = [0; 256];
        match said.read(&mut chunk) {
            Ok(0) => return false,
            Ok(read) => address.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    true
}

/// The `EXTERNAL` mechanism carries its identity as hexadecimal text.
fn hex(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

/// This process's real user, read out of `/proc` so that the app needs no
/// unsafe code to ask a question the kernel already answered in a file.
pub fn current_uid() -> Result<u32> {
    let status = std::fs::read_to_string("/proc/self/status").map_err(|error| {
        Error::transport(format!("cannot read this process's identity: {error}"))
    })?;
    parse_uid(&status).ok_or_else(|| Error::transport("this process has no readable user identity"))
}

pub fn parse_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

impl Drop for Connection {
    fn drop(&mut self) {
        // End the connection itself, including any descriptor a concurrent
        // child spawn inherited until its exec.
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        alignment, hex, parse_uid, socket_of, split_signature, Error, Message, Reader, Value,
        Writer, MESSAGE_TYPE_ERROR, MESSAGE_TYPE_METHOD_CALL, MESSAGE_TYPE_METHOD_RETURN,
    };
    use std::path::PathBuf;

    fn round_trip(value: &Value) -> Value {
        let mut writer = Writer::default();
        writer.value(value);
        let mut reader = Reader::new(&writer.bytes, true);
        reader
            .value(&value.signature(), 0)
            .expect("the value reads back")
    }

    #[test]
    fn ending_a_connection_ends_its_socket_even_when_an_owner_keeps_a_clone() {
        use super::{Connection, Duration, UnixStream, VecDeque};
        use std::io::Read;
        let (stream, mut peer) = UnixStream::pair().unwrap();
        let connection = Connection {
            stream,
            next_serial: 1,
            unique_name: String::new(),
            read_timeout: Duration::from_secs(1),
            deadline: None,
            stray: VecDeque::new(),
            descriptors: None,
            last_descriptors: Vec::new(),
        };
        let kept = connection.interrupter().unwrap();
        drop(connection);
        let mut byte = [0];
        assert_eq!(peer.read(&mut byte).unwrap(), 0);
        drop(kept);
    }

    #[test]
    fn every_type_this_app_sends_survives_the_wire() {
        for value in [
            Value::Byte(7),
            Value::Bool(true),
            Value::Bool(false),
            Value::U16(65_535),
            Value::I16(-3),
            Value::U32(4_000_000_000),
            Value::I32(-70_000),
            Value::U64(u64::MAX),
            Value::I64(i64::MIN),
            Value::Double(1.5),
            Value::Str("crypto_LUKS".to_owned()),
            Value::ObjectPath("/org/freedesktop/UDisks2/block_devices/sda1".to_owned()),
            Value::Signature("a{sv}".to_owned()),
            Value::Variant(Box::new(Value::Str("locked".to_owned()))),
        ] {
            assert_eq!(round_trip(&value), value, "{value:?} did not survive");
        }
    }

    #[test]
    fn a_nested_structure_survives_the_wire_with_its_types() {
        let identity = Value::Array {
            element: "(sa{sv})".to_owned(),
            items: vec![Value::Struct(vec![
                Value::Str("unix-user".to_owned()),
                Value::options([("uid".to_owned(), Value::U32(1000))]),
            ])],
        };
        assert_eq!(identity.signature(), "a(sa{sv})");
        let read = round_trip(&identity);
        assert_eq!(read, identity);
        let entry = read.as_items().expect("one identity")[0]
            .as_items()
            .expect("its fields");
        assert_eq!(entry[0].as_str(), Some("unix-user"));
        assert_eq!(entry[1].entry("uid").and_then(Value::as_u64), Some(1000));
    }

    #[test]
    fn an_empty_array_keeps_the_type_of_what_it_would_hold() {
        let empty = Value::empty_options();
        assert_eq!(empty.signature(), "a{sv}");
        let read = round_trip(&empty);
        assert_eq!(read, empty);
        assert_eq!(read.as_items().expect("no items").len(), 0);
    }

    #[test]
    fn values_start_on_the_boundary_the_wire_requires() {
        assert_eq!(alignment("y"), 1);
        assert_eq!(alignment("g"), 1);
        assert_eq!(alignment("v"), 1);
        assert_eq!(alignment("q"), 2);
        assert_eq!(alignment("u"), 4);
        assert_eq!(alignment("s"), 4);
        assert_eq!(alignment("a{sv}"), 4);
        assert_eq!(alignment("t"), 8);
        assert_eq!(alignment("(si)"), 8);
        assert_eq!(alignment("{sv}"), 8);

        let mut writer = Writer::default();
        writer.value(&Value::Byte(1));
        writer.value(&Value::U64(2));
        assert_eq!(writer.bytes.len(), 16);
        assert_eq!(writer.bytes[8..], 2_u64.to_le_bytes());
    }

    #[test]
    fn a_signature_splits_into_the_complete_types_it_names() {
        assert_eq!(split_signature("").expect("empty"), Vec::<String>::new());
        assert_eq!(
            split_signature("sssa{ss}sa(sa{sv})").expect("the polkit agent's own signature"),
            vec!["s", "s", "s", "a{ss}", "s", "a(sa{sv})"]
        );
        assert_eq!(split_signature("ao").expect("paths"), vec!["ao"]);
        assert!(matches!(split_signature("a{sv"), Err(Error::Protocol(_)),));
        assert!(matches!(split_signature("Z"), Err(Error::Protocol(_))));
        assert!(matches!(split_signature("a"), Err(Error::Protocol(_))));
        assert!(
            matches!(split_signature(&"a".repeat(200)), Err(Error::Protocol(_))),
            "a signature that nests without end is refused rather than followed"
        );
    }

    #[test]
    fn a_method_call_encodes_and_decodes_to_the_call_it_was() {
        let request = Message::call(
            "org.freedesktop.UDisks2",
            "/org/freedesktop/UDisks2/block_devices/sda1",
            "org.freedesktop.UDisks2.Encrypted",
            "Unlock",
            vec![Value::Str("open sesame".to_owned()), Value::empty_options()],
        );
        let bytes = request.encode(42);
        assert_eq!(bytes[0], b'l');
        assert_eq!(bytes[1], MESSAGE_TYPE_METHOD_CALL);
        assert_eq!(bytes.len() % 8, 0, "the body starts on an eight-byte edge");

        let decoded = Message::decode(&bytes).expect("the call reads back");
        assert_eq!(decoded.serial, 42);
        assert_eq!(
            decoded.addressed(),
            ("org.freedesktop.UDisks2.Encrypted", "Unlock")
        );
        assert_eq!(decoded.path.as_deref(), request.path.as_deref());
        assert_eq!(
            decoded.destination.as_deref(),
            Some("org.freedesktop.UDisks2")
        );
        assert_eq!(decoded.body, request.body);
    }

    #[test]
    fn a_message_with_no_arguments_carries_no_signature() {
        let request = Message::call("a.b", "/", "a.b", "Hello", Vec::new());
        let decoded = Message::decode(&request.encode(1)).expect("reads back");
        assert!(decoded.body.is_empty());
        assert_eq!(decoded.member.as_deref(), Some("Hello"));
    }

    #[test]
    fn a_reply_and_an_error_answer_the_call_they_name() {
        let mut request = Message::call("a.b", "/", "a.b", "Do", Vec::new());
        request.serial = 9;
        request.sender = Some(":1.7".to_owned());

        let reply = Message::reply_to(&request);
        assert_eq!(reply.kind, MESSAGE_TYPE_METHOD_RETURN);
        assert_eq!(reply.reply_serial, Some(9));
        assert_eq!(reply.destination.as_deref(), Some(":1.7"));

        let refusal = Message::error_to(&request, "org.example.No", "not today");
        let decoded = Message::decode(&refusal.encode(3)).expect("reads back");
        assert_eq!(decoded.kind, MESSAGE_TYPE_ERROR);
        assert_eq!(decoded.error_name.as_deref(), Some("org.example.No"));
        assert_eq!(decoded.body[0].as_str(), Some("not today"));
        let failure = decoded.into_error();
        assert_eq!(failure.remote_name(), Some("org.example.No"));
        assert_eq!(failure.to_string(), "not today (org.example.No)");
    }

    #[test]
    fn values_are_read_in_whichever_byte_order_their_sender_chose() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x0102_0304_u32.to_be_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        bytes.extend_from_slice(&0x0102_0304_0506_0708_u64.to_be_bytes());
        bytes.extend_from_slice(&3_u32.to_be_bytes());
        bytes.extend_from_slice(b"dev\0");

        let mut reader = Reader::new(&bytes, false);
        assert_eq!(
            reader.value("u", 0).expect("a number"),
            Value::U32(0x0102_0304)
        );
        assert_eq!(
            reader.value("t", 0).expect("a wide number"),
            Value::U64(0x0102_0304_0506_0708)
        );
        assert_eq!(
            reader.value("s", 0).expect("a string"),
            Value::Str("dev".to_owned())
        );

        let mut mistaken = Reader::new(&bytes, true);
        assert_eq!(
            mistaken.value("u", 0).expect("a number"),
            Value::U32(0x0403_0201)
        );
    }

    #[test]
    fn a_damaged_message_is_refused_rather_than_believed() {
        let request = Message::call("a.b", "/p", "a.b", "M", vec![Value::Str("x".to_owned())]);
        let bytes = request.encode(1);
        assert!(matches!(
            Message::decode(&bytes[..8]),
            Err(Error::Protocol(_))
        ));
        let mut wrong_order = bytes.clone();
        wrong_order[0] = b'?';
        assert!(matches!(
            Message::decode(&wrong_order),
            Err(Error::Protocol(_))
        ));
        let mut wrong_version = bytes.clone();
        wrong_version[3] = 9;
        assert!(matches!(
            Message::decode(&wrong_version),
            Err(Error::Protocol(_))
        ));
        let mut overlong_body = bytes.clone();
        overlong_body[4..8].copy_from_slice(&9999_u32.to_le_bytes());
        assert!(matches!(
            Message::decode(&overlong_body),
            Err(Error::Protocol(_))
        ));
    }

    #[test]
    fn looking_a_name_up_reaches_through_the_variant_it_arrived_in() {
        let details = Value::options([
            (
                "polkit.message".to_owned(),
                Value::Str("Authentication is required".to_owned()),
            ),
            ("uid".to_owned(), Value::U32(1000)),
        ]);
        assert_eq!(
            details.entry("polkit.message").and_then(Value::as_str),
            Some("Authentication is required")
        );
        assert_eq!(details.entry("uid").and_then(Value::as_u64), Some(1000));
        assert!(details.entry("absent").is_none());
        assert!(Value::U32(1).entry("anything").is_none());
    }

    #[test]
    fn a_secret_structure_survives_the_wire_with_its_bytes() {
        let secret = Value::Struct(vec![
            Value::ObjectPath("/org/freedesktop/secrets/session/1".to_owned()),
            Value::bytes(&[]),
            Value::bytes("hunter2".as_bytes()),
            Value::Str("text/plain".to_owned()),
        ]);
        assert_eq!(secret.signature(), "(oayays)");
        let read = round_trip(&secret);
        assert_eq!(read, secret);
        let fields = read.as_items().expect("its fields");
        assert_eq!(fields[1].as_bytes(), Some(Vec::new()));
        assert_eq!(fields[2].as_bytes(), Some(b"hunter2".to_vec()));
        assert_eq!(fields[3].as_str(), Some("text/plain"));

        let raw = Value::bytes(&[0, 255, 128, 10]);
        assert_eq!(round_trip(&raw).as_bytes(), Some(vec![0, 255, 128, 10]));
        assert_eq!(
            Value::Array {
                element: "s".to_owned(),
                items: vec![Value::Str("no".to_owned())],
            }
            .as_bytes(),
            None
        );
    }

    #[test]
    fn the_attribute_dictionary_survives_the_wire_in_order() {
        let attributes = Value::pairs([
            ("service".to_owned(), "example.com".to_owned()),
            ("username".to_owned(), "seeddesk".to_owned()),
        ]);
        assert_eq!(attributes.signature(), "a{ss}");
        let read = round_trip(&attributes);
        assert_eq!(read, attributes);
        assert_eq!(
            read.as_pairs(),
            [
                ("service".to_owned(), "example.com".to_owned()),
                ("username".to_owned(), "seeddesk".to_owned()),
            ]
        );
        assert_eq!(
            read.entry("username").and_then(Value::as_str),
            Some("seeddesk")
        );

        let empty = Value::pairs([]);
        assert_eq!(empty.signature(), "a{ss}");
        assert_eq!(round_trip(&empty), empty);
        assert!(empty.as_pairs().is_empty());
        assert!(Value::U32(1).as_pairs().is_empty());
    }

    /// A message is read back from a first byte somebody else already took,
    /// which is what a bounded wait for a signal is built on.
    #[test]
    fn a_message_reads_back_from_a_first_byte_taken_separately() {
        let signal = Message {
            kind: super::MESSAGE_TYPE_SIGNAL,
            flags: 0,
            serial: 3,
            path: Some("/org/freedesktop/secrets".to_owned()),
            interface: Some("org.freedesktop.Secret.Service".to_owned()),
            member: Some("CollectionCreated".to_owned()),
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: None,
            body: vec![Value::ObjectPath(
                "/org/freedesktop/secrets/collection/login".to_owned(),
            )],
        };
        let bytes = signal.encode(3);
        let decoded = Message::decode(&bytes).expect("the signal reads back");
        assert_eq!(
            decoded.addressed(),
            ("org.freedesktop.Secret.Service", "CollectionCreated")
        );
        assert_eq!(bytes[0], b'l');
    }

    #[test]
    fn a_bus_address_names_the_socket_to_connect_to() {
        assert_eq!(
            socket_of("unix:path=/run/user/1000/seeddesk/bus,guid=8f2c"),
            Some(PathBuf::from("/run/user/1000/seeddesk/bus"))
        );
        assert_eq!(
            socket_of("tcp:host=localhost,port=1;unix:path=/tmp/bus"),
            Some(PathBuf::from("/tmp/bus")),
            "the local socket is chosen out of the alternatives offered"
        );
        assert_eq!(socket_of("unix:abstract=/tmp/dbus-abcd"), None);
        assert_eq!(socket_of("tcp:host=localhost,port=1234"), None);
        assert_eq!(socket_of(""), None);
    }

    #[test]
    fn the_identity_the_handshake_sends_is_the_hexadecimal_of_the_user() {
        assert_eq!(hex("1000"), "31303030");
        assert_eq!(hex(""), "");
    }

    #[test]
    fn the_user_is_read_out_of_the_kernels_own_record() {
        let status = "Name:\tfile-explorer\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\n";
        assert_eq!(parse_uid(status), Some(1000));
        assert_eq!(parse_uid("Name:\tx\n"), None);
        assert_eq!(parse_uid("Uid:\tnobody\n"), None);
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    use std::time::Instant;

    fn under_budget(deadline: Instant, said: &[u8]) -> (Connection, UnixStream) {
        let (stream, mut bus) = UnixStream::pair().unwrap();
        bus.write_all(said).unwrap();
        let mut connection = Connection::over_for_test(stream);
        connection.unique_name.clear();
        connection.read_timeout = Duration::from_secs(2);
        connection.deadline = Some(deadline);
        (connection, bus)
    }

    /// The budget is one deadline for the whole handshake, asked again before
    /// every byte, rather than a wait that each arriving byte starts afresh:
    /// so a budget that is spent refuses even a line that is all there.
    #[test]
    fn a_trickled_authentication_line_cannot_extend_the_absolute_budget() {
        let (mut spent, _bus) = under_budget(Instant::now(), b"OK 8f2c\r\n");
        assert!(spent.read_line().is_err());
        let (mut open, _bus) =
            under_budget(Instant::now() + Duration::from_secs(90), b"OK 8f2c\r\n");
        assert_eq!(open.read_line().unwrap(), "OK 8f2c");
    }

    #[test]
    fn the_io_budget_expires_even_when_bytes_keep_arriving() {
        let (mut spent, _bus) = under_budget(Instant::now(), &[b'x'; 128]);
        assert!(spent.read_exact(&mut [0; 128]).is_err());
        let (mut open, _bus) = under_budget(Instant::now() + Duration::from_secs(90), &[b'x'; 128]);
        assert!(open.read_exact(&mut [0; 128]).is_ok());
    }
}

#[cfg(test)]
mod descriptor_tests {
    use super::*;
    use std::io::IoSlice;
    use std::os::fd::AsFd;

    fn reply_naming_descriptors(serial: u32, carried: u32) -> Vec<u8> {
        let mut body = Writer::default();
        body.value(&Value::U32(0));
        let field = |code: u8, value: Value| {
            Value::Struct(vec![Value::Byte(code), Value::Variant(Box::new(value))])
        };
        let mut writer = Writer::default();
        writer.bytes.extend_from_slice(&[
            b'l',
            MESSAGE_TYPE_METHOD_RETURN,
            FLAG_NO_REPLY_EXPECTED,
            1,
        ]);
        writer
            .bytes
            .extend_from_slice(&(body.bytes.len() as u32).to_le_bytes());
        writer.bytes.extend_from_slice(&7_u32.to_le_bytes());
        writer.value(&Value::Array {
            element: "(yv)".to_owned(),
            items: vec![
                field(FIELD_REPLY_SERIAL, Value::U32(serial)),
                field(FIELD_SIGNATURE, Value::Signature("h".to_owned())),
                field(FIELD_UNIX_FDS, Value::U32(carried)),
            ],
        });
        writer.align(8);
        writer.bytes.extend_from_slice(&body.bytes);
        writer.bytes
    }

    fn receiving(stream: UnixStream) -> Connection {
        let mut connection = Connection::over_for_test(stream);
        connection.descriptors = Some(VecDeque::new());
        connection
    }

    fn call() -> Message {
        Message::call(
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Camera",
            "OpenPipeWireRemote",
            vec![Value::empty_options()],
        )
    }

    #[test]
    fn a_reply_carrying_a_descriptor_hands_it_over_beside_the_message() {
        let (stream, bus) = UnixStream::pair().unwrap();
        let mut connection = receiving(stream);
        let (mut kept, handed) = UnixStream::pair().unwrap();
        let bytes = reply_naming_descriptors(1, 1);
        let mut space = [std::mem::MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = rustix::net::SendAncillaryBuffer::new(&mut space);
        let fds = [handed.as_fd()];
        assert!(control.push(rustix::net::SendAncillaryMessage::ScmRights(&fds)));
        rustix::net::sendmsg(
            &bus,
            &[IoSlice::new(&bytes)],
            &mut control,
            rustix::net::SendFlags::empty(),
        )
        .unwrap();
        drop(handed);
        let (answer, descriptors) = connection
            .call_receiving_descriptors(call(), &mut NoCalls, Duration::from_secs(5))
            .unwrap();
        assert_eq!(answer.body, [Value::U32(0)]);
        assert_eq!(descriptors.len(), 1);
        let mut received = UnixStream::from(descriptors.into_iter().next().unwrap());
        received.write_all(b"camera").unwrap();
        let mut read = [0; 6];
        kept.read_exact(&mut read).unwrap();
        assert_eq!(&read, b"camera");
    }

    #[test]
    fn a_message_naming_descriptors_that_never_came_is_refused() {
        let (stream, mut bus) = UnixStream::pair().unwrap();
        let mut connection = receiving(stream);
        bus.write_all(&reply_naming_descriptors(1, 1)).unwrap();
        assert!(matches!(
            connection.call_receiving_descriptors(call(), &mut NoCalls, Duration::from_secs(5)),
            Err(Error::Protocol(_))
        ));
    }

    #[test]
    fn a_connection_that_never_agreed_receives_no_descriptors() {
        let (stream, mut bus) = UnixStream::pair().unwrap();
        let mut connection = Connection::over_for_test(stream);
        bus.write_all(&reply_naming_descriptors(1, 1)).unwrap();
        let (answer, descriptors) = connection
            .call_receiving_descriptors(call(), &mut NoCalls, Duration::from_secs(5))
            .unwrap();
        assert_eq!(answer.body, [Value::U32(0)]);
        assert!(descriptors.is_empty());
        let (message, carried) =
            Message::decode_counting_descriptors(&reply_naming_descriptors(3, 2)).unwrap();
        assert_eq!((message.reply_serial, carried), (Some(3), 2));
    }

    #[test]
    fn wait_for_message_or_wake_returns_immediately_on_wake_or_message() {
        let (stream, mut bus) = UnixStream::pair().unwrap();
        let mut connection = Connection::over_for_test(stream);
        let wake = seeddesk_wait::Wake::new().unwrap();
        wake.wake().unwrap();
        assert_eq!(
            connection
                .wait_for_message_or_wake(None, Some(wake.as_fd()))
                .unwrap(),
            None
        );
        wake.clear().unwrap();
        let signal = Message {
            kind: MESSAGE_TYPE_SIGNAL,
            flags: 0,
            serial: 0,
            path: Some("/org/example/Object".into()),
            interface: Some("org.example.Interface".into()),
            member: Some("Ping".into()),
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: Some(":1.2".into()),
            body: vec![Value::U32(42)],
        };
        bus.write_all(&signal.encode(9)).unwrap();
        let received = connection
            .wait_for_message_or_wake(None, Some(wake.as_fd()))
            .unwrap()
            .expect("signal delivered");
        assert_eq!(received.member.as_deref(), Some("Ping"));
        assert_eq!(received.body, vec![Value::U32(42)]);
    }
}
