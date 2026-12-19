//! The D-Bus a desktop shell needs for session services and the system's
//! PolicyKit authority.
//!
//! A program that has an icon for a status area does not draw it. It publishes
//! it: it owns a name on its session bus, exports an object under
//! `org.kde.StatusNotifierItem`, and tells whatever shell is watching that the
//! object exists. Nothing renders until a shell reads it back. So the desktop
//! has to speak the bus itself, and this module is the part of that protocol a
//! shell actually uses — connect, authenticate, own a name, call a method, read
//! a property, answer the calls made to it, and listen for signals.
//!
//! It is written here rather than taken from a library for the same reason the
//! broker's PNG encoder is: what it needs is one wire format and one
//! authentication handshake, and keeping them in this repository keeps the exact
//! bytes the desktop sends under this repository's own tests while leaving the
//! dependency set — and with it the stable boundary a preview may not cross —
//! untouched.
//!
//! Everything here begins as a bus client. The desktop is a client of every
//! bus it joins, even while it is serving calls made to the tray watcher or
//! PolicyKit agent it owns: on D-Bus a server is just a client that answers.

pub mod owned_value;

use std::{
    collections::VecDeque,
    fmt,
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};

pub const BUS_SERVICE: &str = "org.freedesktop.DBus";
pub const BUS_PATH: &str = "/org/freedesktop/DBus";
pub const BUS_INTERFACE: &str = "org.freedesktop.DBus";
pub const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
pub const INTROSPECTABLE_INTERFACE: &str = "org.freedesktop.DBus.Introspectable";
pub const PEER_INTERFACE: &str = "org.freedesktop.DBus.Peer";

/// A test bus address whose name alone is longer than the compact Unix
/// addresses delegated by an enclosing SeedDesk application's X11 guard.
pub const TEST_SESSION_BUS_SOCKET_NAME: &str = "seeddesk-desktop-test-session-bus";

/// Cap incoming messages at 8 MiB instead of the 128 MiB D-Bus spec limit; peers control wire
/// lengths and a tray item sends at most its icon sizes.
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
/// D-Bus limits a complete outgoing message to 2^27 bytes, and each
/// encoded array to 2^26 bytes. These are wire limits, not decoded work
/// budgets: the number of files the person chose has no separate ceiling.
pub const MAX_OUTBOUND_MESSAGE_BYTES: usize = 134_217_728;
const MAX_OUTBOUND_ARRAY_BYTES: usize = 67_108_864;
/// Work admitted in one nonblocking pump. A caller can fill its own private
/// bus, but it cannot turn one trip through a service loop into an unbounded
/// read or decode pass.
const MAX_READS_PER_RECEIVE: usize = 32;
const MAX_MESSAGES_PER_RECEIVE: usize = 128;

/// Cap SCM_RIGHTS descriptors per message at 16: portal calls need one PipeWire FD, leaving
/// headroom for standard interfaces without letting peers exhaust FDs.
const MAX_UNIX_FDS: usize = 16;
/// Cap materialized container values (not packed byte arrays, which use one buffer under
/// MAX_MESSAGE_BYTES) to prevent millions of heap allocations per message.
const MAX_CONTAINER_VALUES: usize = 256 * 1024;
const MAX_DECODED_VALUES: usize = 2 * MAX_CONTAINER_VALUES;
/// Variants nest values without nesting 'v' in the signature, bypassing signature depth limits.
const MAX_VALUE_NESTING: usize = 64;

/// The fixed part of every message: endianness, kind, flags, protocol version,
/// body length, serial, and the byte length of the header field array.
const HEADER_BYTES: usize = 16;

/// How long the authentication handshake may take. It is a few lines over a
/// local socket with a bus that has already accepted the connection, so this is
/// a bound on a hang rather than a delay anything real approaches.
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a daemon started for a test has to answer on its socket. It is a
/// bound on a machine that never brought the bus up rather than a wait anything
/// real approaches: a daemon under no load listens within a millisecond.
const BUS_STARTUP_GRACE: Duration = Duration::from_secs(20);
const BUS_STARTUP: crate::clock::Watchdog = crate::clock::Watchdog::named("dbus.bus_startup");
const BUS_REPLY: crate::clock::Watchdog = crate::clock::Watchdog::named("dbus.reply");
const BUS_HANDSHAKE: crate::clock::Watchdog = crate::clock::Watchdog::named("dbus.handshake");

/// Single marshalling/unmarshalling wire representation keeps encode and decode aligned and
/// preserves unknown property types without breaking the connection.
#[derive(Clone)]
pub struct UnixFd(Arc<OwnedFd>);

impl UnixFd {
    pub fn new(fd: OwnedFd) -> Self {
        Self(Arc::new(fd))
    }

    fn raw(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// A caller receives its own close-on-exec descriptor rather than a
    /// borrowed number whose lifetime is tied to this message.
    pub fn try_clone(&self) -> Result<OwnedFd> {
        self.0
            .try_clone()
            .context("duplicate a D-Bus Unix file descriptor")
    }
}

impl fmt::Debug for UnixFd {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("UnixFd").field(&self.raw()).finish()
    }
}

impl PartialEq for UnixFd {
    fn eq(&self, other: &Self) -> bool {
        self.raw() == other.raw()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Byte(u8),
    /// Byte arrays retain their wire-size storage rather than one enum per byte.
    Bytes(Vec<u8>),
    Bool(bool),
    Int16(i16),
    Uint16(u16),
    Int32(i32),
    Uint32(u32),
    Int64(i64),
    Uint64(u64),
    Double(f64),
    Str(String),
    ObjectPath(String),
    Signature(String),
    /// An index in the message's attached Unix descriptor table. D-Bus puts
    /// the descriptor itself in SCM_RIGHTS and only this index in the body.
    UnixFd(u32),
    /// An array and the complete type of one element. The element type is held
    /// even for an empty array because the wire form states it: an empty `as`
    /// and an empty `ai` are different values.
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
            Value::Byte(_) => "y".to_owned(),
            Value::Bytes(_) => "ay".to_owned(),
            Value::Bool(_) => "b".to_owned(),
            Value::Int16(_) => "n".to_owned(),
            Value::Uint16(_) => "q".to_owned(),
            Value::Int32(_) => "i".to_owned(),
            Value::Uint32(_) => "u".to_owned(),
            Value::Int64(_) => "x".to_owned(),
            Value::Uint64(_) => "t".to_owned(),
            Value::Double(_) => "d".to_owned(),
            Value::Str(_) => "s".to_owned(),
            Value::ObjectPath(_) => "o".to_owned(),
            Value::Signature(_) => "g".to_owned(),
            Value::UnixFd(_) => "h".to_owned(),
            Value::Array { element, .. } => format!("a{element}"),
            Value::Struct(fields) => {
                let mut signature = String::from("(");
                for field in fields {
                    signature.push_str(&field.signature());
                }
                signature.push(')');
                signature
            }
            Value::DictEntry(key, value) => {
                format!("{{{}{}}}", key.signature(), value.signature())
            }
            Value::Variant(_) => "v".to_owned(),
        }
    }

    pub fn strings<I: IntoIterator<Item = String>>(items: I) -> Self {
        Value::Array {
            element: "s".to_owned(),
            items: items.into_iter().map(Value::Str).collect(),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(text) | Value::ObjectPath(text) | Value::Signature(text) => Some(text),
            Value::Variant(inner) => inner.as_str(),
            _ => None,
        }
    }

    /// This value as a whole number, whatever width it was sent at. A property
    /// declared `i` and sent as `u` is the same reading.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Byte(value) => Some(i64::from(*value)),
            Value::Int16(value) => Some(i64::from(*value)),
            Value::Uint16(value) => Some(i64::from(*value)),
            Value::Int32(value) => Some(i64::from(*value)),
            Value::Uint32(value) => Some(i64::from(*value)),
            Value::Int64(value) => Some(*value),
            Value::Uint64(value) => i64::try_from(*value).ok(),
            Value::Variant(inner) => inner.as_i64(),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array { items, .. } => Some(items),
            Value::Variant(inner) => inner.as_array(),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<Vec<u8>> {
        match self {
            Value::Bytes(bytes) => return Some(bytes.clone()),
            Value::Variant(inner) => return inner.as_bytes(),
            _ => {}
        }
        let Value::Array { element, items } = self else {
            return None;
        };
        if element != "y" {
            return None;
        }
        items
            .iter()
            .map(|item| match item {
                Value::Byte(byte) => Some(*byte),
                _ => None,
            })
            .collect()
    }

    pub fn as_struct(&self) -> Option<&[Value]> {
        match self {
            Value::Struct(fields) => Some(fields),
            Value::Variant(inner) => inner.as_struct(),
            _ => None,
        }
    }

    /// The value stored under `key` in a dictionary, unwrapped from the variant
    /// a dictionary of variants holds it in.
    pub fn entry(&self, key: &str) -> Option<&Value> {
        self.as_array()?.iter().find_map(|entry| match entry {
            Value::DictEntry(entry_key, value) if entry_key.as_str() == Some(key) => {
                Some(match value.as_ref() {
                    Value::Variant(inner) => inner.as_ref(),
                    other => other,
                })
            }
            _ => None,
        })
    }
}

fn alignment(signature: &str) -> Result<usize> {
    let Some(kind) = signature.chars().next() else {
        bail!("an empty D-Bus signature names no type");
    };
    Ok(match kind {
        'y' | 'g' | 'v' => 1,
        'n' | 'q' => 2,
        'b' | 'i' | 'u' | 'h' | 's' | 'o' | 'a' => 4,
        'x' | 't' | 'd' | '(' | '{' => 8,
        other => bail!("D-Bus signature names no type {other:?}"),
    })
}

/// Splits a concatenated D-Bus signature into complete types and validates container balance, dict
/// entry arity, and type codes.
pub fn split_signature(signature: &str) -> Result<Vec<String>> {
    let bytes = signature.as_bytes();
    let mut types = Vec::new();
    let mut position = 0;
    while position < bytes.len() {
        let length = complete_type_length(signature, position, 0, 0, false)?;
        types.push(signature[position..position + length].to_owned());
        position += length;
    }
    Ok(types)
}

fn complete_type_length(
    signature: &str,
    start: usize,
    array_depth: usize,
    struct_depth: usize,
    allow_dict_entry: bool,
) -> Result<usize> {
    let bytes = signature.as_bytes();
    let Some(kind) = bytes.get(start).copied() else {
        bail!("D-Bus signature {signature:?} ends inside a type");
    };
    match kind {
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g'
        | b'v' | b'h' => Ok(1),
        b'a' => {
            if array_depth >= 32 {
                bail!("D-Bus signature {signature:?} exceeds the array nesting limit");
            }
            Ok(
                1 + complete_type_length(
                    signature,
                    start + 1,
                    array_depth + 1,
                    struct_depth,
                    true,
                )?,
            )
        }
        b'(' | b'{' => {
            if kind == b'{' && !allow_dict_entry {
                bail!("D-Bus signature {signature:?} puts a dictionary entry outside an array");
            }
            if struct_depth >= 32 {
                bail!("D-Bus signature {signature:?} exceeds the structure nesting limit");
            }
            let close = if kind == b'(' { b')' } else { b'}' };
            let mut position = start + 1;
            let mut fields = 0;
            loop {
                match bytes.get(position).copied() {
                    Some(byte) if byte == close => break,
                    Some(_) => {
                        if kind == b'{' && fields == 0 && !is_basic_type(bytes[position]) {
                            bail!("D-Bus signature {signature:?} has a non-basic dictionary key");
                        }
                        position += complete_type_length(
                            signature,
                            position,
                            array_depth,
                            struct_depth + 1,
                            false,
                        )?;
                        fields += 1;
                    }
                    None => bail!("D-Bus signature {signature:?} never closes a container"),
                }
            }
            if kind == b'{' && fields != 2 {
                bail!("D-Bus signature {signature:?} has a dictionary entry of {fields} types");
            }
            if kind == b'(' && fields == 0 {
                bail!("D-Bus signature {signature:?} has an empty structure");
            }
            Ok(position + 1 - start)
        }
        other => bail!(
            "D-Bus signature {signature:?} names no type {:?}",
            char::from(other)
        ),
    }
}

fn is_basic_type(kind: u8) -> bool {
    matches!(
        kind,
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g' | b'h'
    )
}

/// The exact grammar of a D-Bus object path. Keeping it in the generic wire
/// reader prevents a malformed body path from reaching any interface parser.
fn valid_object_path(path: &str) -> bool {
    path == "/"
        || (path.starts_with('/')
            && !path.ends_with('/')
            && path.split('/').skip(1).all(|element| {
                !element.is_empty()
                    && element
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            }))
}

fn wipe_value(value: &mut Value) {
    match value {
        Value::Str(text) | Value::ObjectPath(text) | Value::Signature(text) => {
            crate::authentication::wipe(text)
        }
        Value::Bytes(bytes) => crate::authentication::zero_bytes(bytes),
        Value::Array { element, items } => {
            crate::authentication::wipe(element);
            for item in items {
                wipe_value(item);
            }
        }
        Value::Struct(items) => {
            for item in items {
                wipe_value(item);
            }
        }
        Value::DictEntry(key, value) => {
            wipe_value(key);
            wipe_value(value);
        }
        Value::Variant(value) => wipe_value(value),
        _ => {}
    }
    *value = Value::Byte(0);
}
struct PrivateReadChunk([u8; 8192]);
impl Drop for PrivateReadChunk {
    fn drop(&mut self) {
        crate::authentication::zero_bytes(&mut self.0);
    }
}
struct PrivateValue(Value);
impl PrivateValue {
    fn take(mut self) -> Value {
        std::mem::replace(&mut self.0, Value::Byte(0))
    }
}
impl Drop for PrivateValue {
    fn drop(&mut self) {
        wipe_value(&mut self.0);
    }
}
#[derive(Default)]
struct PrivateValues(Vec<Value>);
impl Drop for PrivateValues {
    fn drop(&mut self) {
        for value in &mut self.0 {
            wipe_value(value);
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
    /// D-Bus buses relay messages in the sender's endianness without converting, so the reader must
    /// handle both.
    big_endian: bool,
    remaining_values: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], big_endian: bool) -> Self {
        Self {
            bytes,
            position: 0,
            big_endian,
            remaining_values: MAX_DECODED_VALUES,
        }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .context("a D-Bus value reaches past the message that holds it")?;
        let taken = &self.bytes[self.position..end];
        self.position = end;
        Ok(taken)
    }

    /// Steps over the padding a value of this alignment stands behind. Padding
    /// must be zero, and a producer that filled it with something else is
    /// stating a message this reader would not be reading the same way.
    fn align(&mut self, alignment: usize) -> Result<()> {
        let padding = (alignment - self.position % alignment) % alignment;
        for byte in self.take(padding)? {
            if *byte != 0 {
                bail!("a D-Bus message pads a value with something other than zero");
            }
        }
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16> {
        self.align(2)?;
        let bytes: [u8; 2] = self.take(2)?.try_into().expect("two bytes");
        Ok(if self.big_endian {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        })
    }

    fn read_u32(&mut self) -> Result<u32> {
        self.align(4)?;
        let bytes: [u8; 4] = self.take(4)?.try_into().expect("four bytes");
        Ok(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }

    fn read_u64(&mut self) -> Result<u64> {
        self.align(8)?;
        let bytes: [u8; 8] = self.take(8)?.try_into().expect("eight bytes");
        Ok(if self.big_endian {
            u64::from_be_bytes(bytes)
        } else {
            u64::from_le_bytes(bytes)
        })
    }

    fn read_text(&mut self, length: usize) -> Result<String> {
        let bytes = self.take(length)?;
        if self.read_u8()? != 0 {
            bail!("a D-Bus string is not terminated where its length says it ends");
        }
        if bytes.contains(&0) {
            bail!("a D-Bus string contains a zero byte before its terminator");
        }
        Ok(std::str::from_utf8(bytes)
            .context("a D-Bus string is not UTF-8")?
            .to_owned())
    }

    fn read_value(&mut self, signature: &str) -> Result<Value> {
        self.read_value_at(signature, 0)
    }

    fn read_value_at(&mut self, signature: &str, depth: usize) -> Result<Value> {
        if depth > MAX_VALUE_NESTING {
            bail!("a D-Bus value exceeds the nesting limit");
        }
        self.remaining_values = self
            .remaining_values
            .checked_sub(1)
            .context("a D-Bus message exceeds the decoded-value limit")?;
        let kind = signature.chars().next().context("an empty D-Bus type")?;
        match kind {
            'y' => Ok(Value::Byte(self.read_u8()?)),
            'b' => match self.read_u32()? {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                other => bail!("a D-Bus boolean is {other}, which is neither false nor true"),
            },
            'n' => Ok(Value::Int16(self.read_u16()? as i16)),
            'q' => Ok(Value::Uint16(self.read_u16()?)),
            'i' => Ok(Value::Int32(self.read_u32()? as i32)),
            'u' => Ok(Value::Uint32(self.read_u32()?)),
            'x' => Ok(Value::Int64(self.read_u64()? as i64)),
            't' => Ok(Value::Uint64(self.read_u64()?)),
            'd' => Ok(Value::Double(f64::from_bits(self.read_u64()?))),
            's' | 'o' => {
                let length = self.read_u32()? as usize;
                let mut text = self.read_text(length)?;
                Ok(if kind == 's' {
                    Value::Str(text)
                } else {
                    if !valid_object_path(&text) {
                        crate::authentication::wipe(&mut text);
                        bail!("a D-Bus object path is malformed");
                    }
                    Value::ObjectPath(text)
                })
            }
            'g' => {
                let length = self.read_u8()? as usize;
                let mut signature = self.read_text(length)?;
                if let Err(error) = split_signature(&signature) {
                    crate::authentication::wipe(&mut signature);
                    return Err(error);
                }
                Ok(Value::Signature(signature))
            }
            'h' => Ok(Value::UnixFd(self.read_u32()?)),
            'a' => {
                let element = signature[1..].to_owned();
                let length = self.read_u32()? as usize;
                self.align(alignment(&element)?)?;
                let end = self
                    .position
                    .checked_add(length)
                    .filter(|end| *end <= self.bytes.len())
                    .context("a D-Bus array is longer than the message holding it")?;
                if element == "y" {
                    if length > MAX_MESSAGE_BYTES {
                        bail!("a D-Bus byte array exceeds the message byte limit");
                    }
                    return Ok(Value::Bytes(self.take(length)?.to_vec()));
                }
                let mut items = PrivateValues::default();
                while self.position < end {
                    if items.0.len() >= MAX_CONTAINER_VALUES {
                        bail!("a D-Bus array exceeds the element-count limit");
                    }
                    items.0.push(self.read_value_at(&element, depth + 1)?);
                }
                if self.position != end {
                    bail!("a D-Bus array's elements overrun the length it declared");
                }
                Ok(Value::Array {
                    element,
                    items: std::mem::take(&mut items.0),
                })
            }
            '(' => {
                self.align(8)?;
                let inner = &signature[1..signature.len() - 1];
                let mut fields = PrivateValues::default();
                for field in split_signature(inner)? {
                    fields.0.push(self.read_value_at(&field, depth + 1)?);
                }
                Ok(Value::Struct(std::mem::take(&mut fields.0)))
            }
            '{' => {
                self.align(8)?;
                let inner = split_signature(&signature[1..signature.len() - 1])?;
                let key = PrivateValue(self.read_value_at(&inner[0], depth + 1)?);
                let value = self.read_value_at(&inner[1], depth + 1)?;
                Ok(Value::DictEntry(Box::new(key.take()), Box::new(value)))
            }
            'v' => {
                let length = self.read_u8()? as usize;
                let inner = self.read_text(length)?;
                let types = split_signature(&inner)?;
                if types.len() != 1 {
                    bail!("a D-Bus variant holds {} types, not one", types.len());
                }
                Ok(Value::Variant(Box::new(
                    self.read_value_at(&types[0], depth + 1)?,
                )))
            }
            other => bail!("a D-Bus message names no type {other:?}"),
        }
    }
}

/// Writes marshalled values, always in this machine's own byte order stated as
/// little-endian, which every bus and every peer accepts.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    private: bool,
}

impl Drop for Writer {
    fn drop(&mut self) {
        if self.private {
            crate::authentication::zero_bytes(&mut self.bytes);
        }
    }
}

impl Writer {
    fn reserve(&mut self, additional: usize) {
        if !self.private || additional <= self.bytes.capacity() - self.bytes.len() {
            return;
        }
        let required = self
            .bytes
            .len()
            .checked_add(additional)
            .expect("D-Bus writer capacity overflow");
        let capacity = required.max(self.bytes.capacity().checked_mul(2).unwrap_or(required));
        drop(self.grow_private(capacity));
    }

    /// Return only an erased old allocation. Keeping it owned until after the
    /// wipe also makes the before-deallocation invariant directly testable.
    fn grow_private(&mut self, capacity: usize) -> Vec<u8> {
        let mut replacement = Vec::with_capacity(capacity);
        replacement.extend_from_slice(&self.bytes);
        crate::authentication::zero_bytes(&mut self.bytes);
        std::mem::replace(&mut self.bytes, replacement)
    }

    fn clear(&mut self) {
        crate::authentication::zero_bytes(&mut self.bytes);
        self.bytes.clear();
    }

    fn consume(&mut self, length: usize) {
        let remaining = self.bytes.len() - length;
        self.bytes.copy_within(length.., 0);
        crate::authentication::zero_bytes(&mut self.bytes[remaining..]);
        self.bytes.truncate(remaining);
    }

    fn push(&mut self, byte: u8) {
        self.reserve(1);
        self.bytes.push(byte);
    }

    fn extend(&mut self, bytes: &[u8]) {
        self.reserve(bytes.len());
        self.bytes.extend_from_slice(bytes);
    }

    fn align(&mut self, alignment: usize) {
        let padding = (alignment - self.bytes.len() % alignment) % alignment;
        self.reserve(padding);
        self.bytes.resize(self.bytes.len() + padding, 0);
    }

    fn write_u8(&mut self, value: u8) {
        self.push(value);
    }

    fn write_u32(&mut self, value: u32) {
        self.align(4);
        self.extend(&value.to_le_bytes());
    }

    fn write_text(&mut self, text: &str, long_length: bool) -> Result<()> {
        if text.as_bytes().contains(&0) {
            bail!("a D-Bus string may not hold a zero byte");
        }
        let length = text.len();
        let prefix = if long_length {
            (4 - self.bytes.len() % 4) % 4 + 4
        } else {
            1
        };
        outbound_message_size(
            self.bytes
                .len()
                .checked_add(prefix)
                .and_then(|n| n.checked_add(length))
                .and_then(|n| n.checked_add(1))
                .context("D-Bus string length overflow")?,
        )?;
        if long_length {
            self.write_u32(u32::try_from(length).context("a D-Bus string exceeds four gibibytes")?);
        } else {
            self.write_u8(u8::try_from(length).context("a D-Bus signature exceeds 255 bytes")?);
        }
        self.extend(text.as_bytes());
        self.push(0);
        Ok(())
    }

    fn write_value(&mut self, value: &Value) -> Result<()> {
        match value {
            Value::Byte(byte) => self.write_u8(*byte),
            Value::Bytes(bytes) => {
                if bytes.len() > MAX_OUTBOUND_ARRAY_BYTES {
                    bail!(
                        "a D-Bus array exceeds the protocol's {MAX_OUTBOUND_ARRAY_BYTES}-byte maximum"
                    );
                }
                self.write_u32(
                    u32::try_from(bytes.len())
                        .context("a D-Bus byte array exceeds four gibibytes")?,
                );
                self.extend(bytes);
            }
            Value::Bool(flag) => self.write_u32(u32::from(*flag)),
            Value::Int16(number) => {
                self.align(2);
                self.extend(&number.to_le_bytes());
            }
            Value::Uint16(number) => {
                self.align(2);
                self.extend(&number.to_le_bytes());
            }
            Value::Int32(number) => self.write_u32(*number as u32),
            Value::Uint32(number) => self.write_u32(*number),
            Value::Int64(number) => {
                self.align(8);
                self.extend(&number.to_le_bytes());
            }
            Value::Uint64(number) => {
                self.align(8);
                self.extend(&number.to_le_bytes());
            }
            Value::Double(number) => {
                self.align(8);
                self.extend(&number.to_bits().to_le_bytes());
            }
            Value::Str(text) => self.write_text(text, true)?,
            Value::ObjectPath(path) => {
                if !valid_object_path(path) {
                    bail!("a D-Bus object path is malformed");
                }
                self.write_text(path, true)?;
            }
            Value::Signature(text) => {
                split_signature(text)?;
                self.write_text(text, false)?;
            }
            Value::UnixFd(index) => self.write_u32(*index),
            Value::Array { element, items } => {
                // D-Bus array length excludes alignment padding before the first element.
                self.write_u32(0);
                let length_at = self.bytes.len() - 4;
                self.align(alignment(element)?);
                let content_at = self.bytes.len();
                for item in items {
                    if item.signature() != *element {
                        bail!(
                            "a D-Bus array of {element} holds a {} element",
                            item.signature()
                        );
                    }
                    self.write_value(item)?;
                    if self.bytes.len() - content_at > MAX_OUTBOUND_ARRAY_BYTES {
                        bail!(
                            "a D-Bus array exceeds the protocol's {MAX_OUTBOUND_ARRAY_BYTES}-byte maximum"
                        );
                    }
                }
                let length = u32::try_from(self.bytes.len() - content_at)
                    .context("a D-Bus array exceeds four gibibytes")?;
                self.bytes[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
            }
            Value::Struct(fields) => {
                self.align(8);
                for field in fields {
                    self.write_value(field)?;
                }
            }
            Value::DictEntry(key, entry) => {
                self.align(8);
                self.write_value(key)?;
                self.write_value(entry)?;
            }
            Value::Variant(inner) => {
                let signature = inner.signature();
                if split_signature(&signature)?.len() != 1 {
                    bail!("a D-Bus variant must hold exactly one complete type");
                }
                self.write_text(&signature, false)?;
                self.write_value(inner)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    MethodCall,
    MethodReturn,
    Error,
    Signal,
}

impl MessageKind {
    fn code(self) -> u8 {
        match self {
            MessageKind::MethodCall => 1,
            MessageKind::MethodReturn => 2,
            MessageKind::Error => 3,
            MessageKind::Signal => 4,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(MessageKind::MethodCall),
            2 => Some(MessageKind::MethodReturn),
            3 => Some(MessageKind::Error),
            4 => Some(MessageKind::Signal),
            _ => None,
        }
    }
}

/// The flag on a call that wants no answer. A signal the desktop emits and a
/// subscription it registers are both told so, which keeps the bus from
/// queueing replies nothing reads.
const NO_REPLY_EXPECTED: u8 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub kind: MessageKind,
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
    unix_fds: Vec<UnixFd>,
}

/// An owned private message. Unmatched replies, nested values, and headers
/// are wiped on drop. Debug and private remote-refusal errors omit payloads.
pub struct PrivateMessage(Option<Message>);
impl From<Message> for PrivateMessage {
    fn from(message: Message) -> Self {
        Self::new(message)
    }
}
impl PrivateMessage {
    pub fn new(message: Message) -> Self {
        Self(Some(message))
    }
    fn into_message(mut self) -> Message {
        self.0.take().expect("owned private message")
    }
    fn erase(&mut self) {
        if let Some(message) = &mut self.0 {
            for value in &mut message.body {
                wipe_value(value);
            }
            for text in [
                &mut message.path,
                &mut message.interface,
                &mut message.member,
                &mut message.error_name,
                &mut message.destination,
                &mut message.sender,
            ]
            .into_iter()
            .flatten()
            {
                crate::authentication::wipe(text);
            }
        }
    }
}
impl std::ops::Deref for PrivateMessage {
    type Target = Message;
    fn deref(&self) -> &Message {
        self.0.as_ref().expect("owned private message")
    }
}
impl std::ops::DerefMut for PrivateMessage {
    fn deref_mut(&mut self) -> &mut Message {
        self.0.as_mut().expect("owned private message")
    }
}
impl fmt::Debug for PrivateMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivateMessage(<hidden>)")
    }
}
impl Drop for PrivateMessage {
    fn drop(&mut self) {
        self.erase();
    }
}

#[derive(Clone, Copy)]
struct WireMessageLayout {
    big_endian: bool,
    body_length: usize,
    serial: u32,
    fields_end: usize,
    body_start: usize,
    total: usize,
    /// Above [`MAX_MESSAGE_BYTES`] but within the specification's ceiling: a
    /// frame the connection steps over without holding it.
    over_limit: bool,
}

/// Caps recvmsg at message boundaries so SCM_RIGHTS tables stay aligned to exact messages.
fn wire_message_layout(bytes: &[u8]) -> Result<Option<WireMessageLayout>> {
    if bytes.len() < HEADER_BYTES {
        return Ok(None);
    }
    let big_endian = match bytes[0] {
        b'l' => false,
        b'B' => true,
        other => bail!(
            "a D-Bus message declares byte order {:?}",
            char::from(other)
        ),
    };
    if bytes[3] != 1 {
        bail!("a D-Bus message declares protocol version {}", bytes[3]);
    }
    let mut fixed = Reader::new(&bytes[4..HEADER_BYTES], big_endian);
    let body_length = fixed.read_u32()? as usize;
    let serial = fixed.read_u32()?;
    let fields_length = fixed.read_u32()? as usize;
    let fields_end = HEADER_BYTES
        .checked_add(fields_length)
        .context("a D-Bus header field array overflows the message length")?;
    let body_start = fields_end.next_multiple_of(8);
    let total = body_start
        .checked_add(body_length)
        .context("a D-Bus body overflows the message length")?;
    if total > MAX_OUTBOUND_MESSAGE_BYTES {
        bail!(
            "a D-Bus message of {total} bytes exceeds the protocol's {MAX_OUTBOUND_MESSAGE_BYTES}-byte maximum"
        );
    }
    Ok(Some(WireMessageLayout {
        big_endian,
        body_length,
        serial,
        fields_end,
        body_start,
        total,
        over_limit: total > MAX_MESSAGE_BYTES,
    }))
}

const LIMITS_EXCEEDED: &str = "org.freedesktop.DBus.Error.LimitsExceeded";
/// Some peers disconnect on D-Bus errors with empty bodies.
const LIMITS_EXCEEDED_TEXT: &str = "The message exceeded what this connection accepts.";
const MAX_DROPPED_HEADER_BYTES: usize = 64 * 1024;
/// The unwritten output under which a dropped call is still answered, so
/// other peers cannot grow a connection that rarely flushes.
const MAX_REFUSAL_OUTPUT_BYTES: usize = 1024 * 1024;

/// What a dropped message still decides: whether it was a reply someone waits
/// for or a call someone expects an answer to, and where that answer goes.
struct DroppedMessage {
    kind: u8,
    flags: u8,
    serial: u32,
    /// `None` when the header field array could not even be stepped through.
    routing: Option<ReplyRouting>,
}

#[derive(Default)]
struct ReplyRouting {
    reply_serial: Option<u32>,
    destination: Option<String>,
    sender: Option<String>,
}

impl DroppedMessage {
    /// Reads fixed header and routing fields (5, 6, 7), stepping over other fields without
    /// validating values so an error elsewhere still routes a refusal.
    fn read(bytes: &[u8], layout: &WireMessageLayout) -> Self {
        Self {
            kind: bytes[1],
            flags: bytes[2],
            serial: layout.serial,
            routing: bytes
                .get(..layout.fields_end)
                .and_then(|header| step_reply_routing(header, layout.big_endian)),
        }
    }

    fn is_reply(&self) -> bool {
        matches!(self.kind, 2 | 3)
    }

    /// The error that stands in for a dropped reply, so the caller waiting
    /// for it fails at once instead of waiting for an answer that never comes.
    fn stand_in(&self) -> Option<PrivateMessage> {
        let routing = self.routing.as_ref()?;
        let reply_serial = routing.reply_serial.filter(|serial| *serial != 0)?;
        if !self.is_reply() {
            return None;
        }
        Some(PrivateMessage::new(Message {
            kind: MessageKind::Error,
            flags: NO_REPLY_EXPECTED,
            serial: self.serial,
            path: None,
            interface: None,
            member: None,
            error_name: Some(LIMITS_EXCEEDED.to_owned()),
            reply_serial: Some(reply_serial),
            destination: routing.destination.clone(),
            sender: routing.sender.clone(),
            body: vec![Value::Str(LIMITS_EXCEEDED_TEXT.to_owned())],
            unix_fds: Vec::new(),
        }))
    }

    fn answer(&self) -> Option<Message> {
        let routing = self.routing.as_ref()?;
        if self.kind != 1 || self.flags & NO_REPLY_EXPECTED != 0 || self.serial == 0 {
            return None;
        }
        Some(Message {
            kind: MessageKind::Error,
            flags: NO_REPLY_EXPECTED,
            serial: 0,
            path: None,
            interface: None,
            member: None,
            error_name: Some(LIMITS_EXCEEDED.to_owned()),
            reply_serial: Some(self.serial),
            destination: routing.sender.clone(),
            sender: None,
            body: vec![Value::Str(LIMITS_EXCEEDED_TEXT.to_owned())],
            unix_fds: Vec::new(),
        })
    }
}

fn step_reply_routing(header: &[u8], big_endian: bool) -> Option<ReplyRouting> {
    let mut step = Stepper {
        bytes: header,
        position: 12,
        big_endian,
    };
    let length = usize::try_from(step.u32()?).ok()?;
    let end = HEADER_BYTES.checked_add(length)?;
    if end != header.len() {
        return None;
    }
    let mut routing = ReplyRouting::default();
    while step.position < end {
        step.align(8)?;
        let code = step.u8()?;
        let signature = step.signature()?;
        match (code, signature) {
            (5, b"u") => {
                let serial = step.u32()?;
                routing.reply_serial.get_or_insert(serial);
            }
            (6 | 7, b"s") => {
                let text = step.text()?;
                let text = std::str::from_utf8(text).ok().map(ToOwned::to_owned);
                let slot = if code == 6 {
                    &mut routing.destination
                } else {
                    &mut routing.sender
                };
                if slot.is_none() {
                    *slot = text;
                }
            }
            _ => {
                let mut at = 0;
                step.value(signature, &mut at, 0)?;
                if at != signature.len() {
                    return None;
                }
            }
        }
    }
    (step.position == end).then_some(routing)
}

/// Walks wire values by their lengths alone. Every value takes at least one
/// byte and arrays are stepped over whole, so the work is bounded by the bytes.
struct Stepper<'a> {
    bytes: &'a [u8],
    position: usize,
    big_endian: bool,
}

impl<'a> Stepper<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.position.checked_add(count)?;
        let taken = self.bytes.get(self.position..end)?;
        self.position = end;
        Some(taken)
    }

    fn align(&mut self, alignment: usize) -> Option<()> {
        let padding = (alignment - self.position % alignment) % alignment;
        self.take(padding).map(drop)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.align(4)?;
        let bytes: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(if self.big_endian {
            u32::from_be_bytes(bytes)
        } else {
            u32::from_le_bytes(bytes)
        })
    }

    fn text(&mut self) -> Option<&'a [u8]> {
        let length = usize::try_from(self.u32()?).ok()?;
        let text = self.take(length)?;
        self.take(1)?;
        Some(text)
    }

    fn signature(&mut self) -> Option<&'a [u8]> {
        let length = usize::from(self.u8()?);
        let signature = self.take(length)?;
        self.take(1)?;
        Some(signature)
    }

    fn value(&mut self, signature: &[u8], at: &mut usize, depth: usize) -> Option<()> {
        if depth > MAX_VALUE_NESTING {
            return None;
        }
        let code = *signature.get(*at)?;
        *at += 1;
        match code {
            b'y' => self.take(1).map(drop),
            b'n' | b'q' => self.align(2).and_then(|()| self.take(2)).map(drop),
            b'b' | b'i' | b'u' | b'h' => self.align(4).and_then(|()| self.take(4)).map(drop),
            b'x' | b't' | b'd' => self.align(8).and_then(|()| self.take(8)).map(drop),
            b's' | b'o' => self.text().map(drop),
            b'g' => self.signature().map(drop),
            b'v' => {
                let inner = self.signature()?;
                let mut inner_at = 0;
                self.value(inner, &mut inner_at, depth + 1)?;
                (inner_at == inner.len()).then_some(())
            }
            b'a' => {
                let length = usize::try_from(self.u32()?).ok()?;
                let element = *signature.get(*at)?;
                self.align(signature_alignment(element)?)?;
                skip_signature(signature, at, depth + 1)?;
                self.take(length).map(drop)
            }
            b'(' | b'{' => {
                let close = if code == b'(' { b')' } else { b'}' };
                self.align(8)?;
                let mut members = 0;
                while *signature.get(*at)? != close {
                    self.value(signature, at, depth + 1)?;
                    members += 1;
                }
                *at += 1;
                (members > 0).then_some(())
            }
            _ => None,
        }
    }
}

fn signature_alignment(code: u8) -> Option<usize> {
    match code {
        b'y' | b'g' | b'v' => Some(1),
        b'n' | b'q' => Some(2),
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => Some(4),
        b'x' | b't' | b'd' | b'(' | b'{' => Some(8),
        _ => None,
    }
}

fn skip_signature(signature: &[u8], at: &mut usize, depth: usize) -> Option<()> {
    if depth > MAX_VALUE_NESTING {
        return None;
    }
    let code = *signature.get(*at)?;
    *at += 1;
    match code {
        b'a' => skip_signature(signature, at, depth + 1),
        b'(' | b'{' => {
            let close = if code == b'(' { b')' } else { b'}' };
            while *signature.get(*at)? != close {
                skip_signature(signature, at, depth + 1)?;
            }
            *at += 1;
            Some(())
        }
        _ => signature_alignment(code).map(drop),
    }
}

impl Message {
    pub fn call(destination: &str, path: &str, interface: &str, member: &str) -> Self {
        Self {
            kind: MessageKind::MethodCall,
            flags: 0,
            serial: 0,
            path: Some(path.to_owned()),
            interface: Some(interface.to_owned()),
            member: Some(member.to_owned()),
            error_name: None,
            reply_serial: None,
            destination: Some(destination.to_owned()),
            sender: None,
            body: Vec::new(),
            unix_fds: Vec::new(),
        }
    }

    pub fn signal(path: &str, interface: &str, member: &str) -> Self {
        Self {
            kind: MessageKind::Signal,
            flags: NO_REPLY_EXPECTED,
            serial: 0,
            path: Some(path.to_owned()),
            interface: Some(interface.to_owned()),
            member: Some(member.to_owned()),
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: None,
            body: Vec::new(),
            unix_fds: Vec::new(),
        }
    }

    pub fn reply_to(call: &Message, body: Vec<Value>) -> Self {
        Self {
            kind: MessageKind::MethodReturn,
            flags: NO_REPLY_EXPECTED,
            serial: 0,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: Some(call.serial),
            destination: call.sender.clone(),
            sender: None,
            body,
            unix_fds: Vec::new(),
        }
    }

    /// The refusal of `call`, naming why. A caller left without either an
    /// answer or a refusal waits for its own timeout, so every call this
    /// desktop does not serve is answered with one of these.
    pub fn error_to(call: &Message, name: &str, message: &str) -> Self {
        Self {
            kind: MessageKind::Error,
            flags: NO_REPLY_EXPECTED,
            serial: 0,
            path: None,
            interface: None,
            member: None,
            error_name: Some(name.to_owned()),
            reply_serial: Some(call.serial),
            destination: call.sender.clone(),
            sender: None,
            body: vec![Value::Str(message.to_owned())],
            unix_fds: Vec::new(),
        }
    }

    pub fn with_body(mut self, body: Vec<Value>) -> Self {
        self.body = body;
        self
    }

    pub fn without_reply(mut self) -> Self {
        self.flags |= NO_REPLY_EXPECTED;
        self
    }

    /// Attaches a descriptor and returns the `h` value that names it in this
    /// message's body. The connection retains the descriptor until the message
    /// has crossed the socket, including across partial nonblocking writes.
    pub fn attach_unix_fd(&mut self, fd: OwnedFd) -> Result<Value> {
        if self.unix_fds.len() >= MAX_UNIX_FDS {
            bail!("a D-Bus message carries more than {MAX_UNIX_FDS} Unix file descriptors");
        }
        let index = u32::try_from(self.unix_fds.len()).expect("the descriptor limit fits u32");
        self.unix_fds.push(UnixFd::new(fd));
        Ok(Value::UnixFd(index))
    }

    /// Number of descriptors attached to this message, including descriptors
    /// not referenced by its body. Services can enforce their exact FD shape.
    pub fn unix_fd_count(&self) -> usize {
        self.unix_fds.len()
    }

    /// Duplicates one descriptor named by an `h` value. Ownership never leaks
    /// out as a bare integer, and the duplicate is close-on-exec.
    pub fn unix_fd(&self, index: u32) -> Result<OwnedFd> {
        self.unix_fds
            .get(usize::try_from(index).context("a D-Bus descriptor index exceeds usize")?)
            .with_context(|| {
                format!(
                    "D-Bus descriptor index {index} is outside a {}-descriptor message",
                    self.unix_fds.len()
                )
            })?
            .try_clone()
    }

    /// Returns whether a call expects a return or error; callers/relays must not retain reply
    /// bookkeeping when NO_REPLY_EXPECTED is set, as nothing will release it.
    pub fn expects_reply(&self) -> bool {
        self.kind == MessageKind::MethodCall && self.flags & NO_REPLY_EXPECTED == 0
    }

    pub fn is(&self, interface: &str, member: &str) -> bool {
        self.interface.as_deref() == Some(interface) && self.member.as_deref() == Some(member)
    }

    pub fn encode(&self, serial: u32) -> Result<Vec<u8>> {
        self.encode_message(serial, false, false)
            .map_err(protocol_error)
    }

    /// Encodes a transient private body. Wipes the encoder's scratch buffers
    /// on every return path and the returned packet when its owner retires it. The
    /// caller still owns, and must wipe, the original values in `self.body`.
    pub fn encode_private(&self, serial: u32) -> Result<crate::authentication::PrivateBytes> {
        self.encode_message(serial, true, false)
            .map(crate::authentication::PrivateBytes)
            .map_err(protocol_error)
    }

    fn encode_message(&self, serial: u32, private: bool, peer_sender: bool) -> Result<Vec<u8>> {
        if serial == 0 || self.reply_serial == Some(0) {
            bail!("a D-Bus message uses reserved serial zero");
        }
        if self.unix_fds.len() > MAX_UNIX_FDS {
            bail!("a D-Bus message carries more than {MAX_UNIX_FDS} Unix file descriptors");
        }
        for value in &self.body {
            validate_unix_fd_indices(value, self.unix_fds.len())?;
        }
        let mut body = Writer {
            private,
            bytes: Vec::new(),
        };
        let mut signature = String::new();
        for value in &self.body {
            let value_signature = value.signature();
            if split_signature(&value_signature)?.len() != 1 {
                bail!("a D-Bus body value does not name exactly one complete type");
            }
            signature.push_str(&value_signature);
            body.write_value(value)?;
        }

        // Header values clone caller-owned text too. Keep them guarded both
        // before and after the array handoff, including a later header refusal.
        let mut fields = PrivateValues::default();
        let mut field = |code: u8, value: Value| {
            fields.0.push(Value::Struct(vec![
                Value::Byte(code),
                Value::Variant(Box::new(value)),
            ]));
        };
        if let Some(path) = &self.path {
            field(1, Value::ObjectPath(path.clone()));
        }
        if let Some(interface) = &self.interface {
            field(2, Value::Str(interface.clone()));
        }
        if let Some(member) = &self.member {
            field(3, Value::Str(member.clone()));
        }
        if let Some(name) = &self.error_name {
            field(4, Value::Str(name.clone()));
        }
        if let Some(reply_serial) = self.reply_serial {
            field(5, Value::Uint32(reply_serial));
        }
        if let Some(destination) = &self.destination {
            field(6, Value::Str(destination.clone()));
        }
        // Only an explicit peer-driver send may speak for the bus. Ordinary
        // client encodes always leave Sender for the authenticated daemon.
        if peer_sender {
            if let Some(sender) = &self.sender {
                field(7, Value::Str(sender.clone()));
            }
        }
        if !signature.is_empty() {
            field(8, Value::Signature(signature));
        }
        if !self.unix_fds.is_empty() {
            field(
                9,
                Value::Uint32(
                    u32::try_from(self.unix_fds.len()).expect("the descriptor limit fits u32"),
                ),
            );
        }

        let mut message = Writer {
            private,
            bytes: Vec::new(),
        };
        message.write_u8(b'l');
        message.write_u8(self.kind.code());
        message.write_u8(self.flags);
        message.write_u8(1);
        message.write_u32(
            u32::try_from(body.bytes.len()).context("a D-Bus body exceeds four gibibytes")?,
        );
        message.write_u32(serial);
        let headers = PrivateValue(Value::Array {
            element: "(yv)".to_owned(),
            items: std::mem::take(&mut fields.0),
        });
        message.write_value(&headers.0)?;
        message.align(8);
        outbound_message_size(
            message
                .bytes
                .len()
                .checked_add(body.bytes.len())
                .context("D-Bus message length overflow")?,
        )?;
        message.extend(&body.bytes);
        Ok(std::mem::take(&mut message.bytes))
    }

    /// The first message in `bytes`, and how many bytes it took, or nothing at
    /// all while the buffer does not hold a whole one yet.
    #[cfg(test)]
    pub fn decode(bytes: &[u8]) -> Result<Option<(Message, usize)>> {
        Self::decode_with_unix_fds(bytes, Vec::new())
    }

    #[cfg(test)]
    fn decode_with_unix_fds(
        bytes: &[u8],
        unix_fds: Vec<UnixFd>,
    ) -> Result<Option<(Message, usize)>> {
        Self::decode_message(bytes, unix_fds).map_err(protocol_error)
    }

    fn decode_message(bytes: &[u8], unix_fds: Vec<UnixFd>) -> Result<Option<(Message, usize)>> {
        let Some(layout) = wire_message_layout(bytes)? else {
            return Ok(None);
        };
        let WireMessageLayout {
            big_endian,
            body_length,
            serial,
            fields_end,
            body_start,
            total,
            over_limit,
        } = layout;
        if over_limit {
            bail!(
                "a D-Bus message of {total} bytes exceeds the {MAX_MESSAGE_BYTES} this desktop reads"
            );
        }
        if serial == 0 {
            bail!("a D-Bus message uses reserved serial zero");
        }
        let kind = MessageKind::from_code(bytes[1]);
        let flags = bytes[2];
        if bytes.len() < total {
            return Ok(None);
        }

        // Read from offset 0 (position = 12) so header alignment is relative to message start.
        let mut reader = Reader::new(&bytes[..fields_end], big_endian);
        reader.position = 12;
        let fields = PrivateValue(reader.read_value("a(yv)")?);
        if reader.position != fields_end {
            bail!("a D-Bus header field array does not consume its declared length");
        }
        if bytes[fields_end..body_start].iter().any(|byte| *byte != 0) {
            bail!("a D-Bus message pads its header with something other than zero");
        }
        let mut message = PrivateMessage::new(Message {
            // D-Bus spec requires ignoring unknown message types.
            kind: kind.unwrap_or(MessageKind::Signal),
            flags,
            serial,
            path: None,
            interface: None,
            member: None,
            error_name: None,
            reply_serial: None,
            destination: None,
            sender: None,
            body: Vec::new(),
            unix_fds,
        });
        let mut signature = String::new();
        let mut declared_unix_fds = None;
        let mut seen_fields = [false; 10];
        for entry in fields.0.as_array().unwrap_or_default() {
            let Some([Value::Byte(code), Value::Variant(value)]) = entry.as_struct() else {
                bail!("a D-Bus header field is not a code and a value");
            };
            if (1..=9).contains(code) {
                if seen_fields[usize::from(*code)] {
                    bail!("a D-Bus header repeats field {code}");
                }
                seen_fields[usize::from(*code)] = true;
            }
            match (*code, value.as_ref()) {
                (1, Value::ObjectPath(path)) => message.path = Some(path.clone()),
                (2, Value::Str(interface)) => message.interface = Some(interface.clone()),
                (3, Value::Str(member)) => message.member = Some(member.clone()),
                (4, Value::Str(name)) => message.error_name = Some(name.clone()),
                (5, Value::Uint32(reply)) => message.reply_serial = Some(*reply),
                (6, Value::Str(destination)) => message.destination = Some(destination.clone()),
                (7, Value::Str(sender)) => message.sender = Some(sender.clone()),
                (8, Value::Signature(body)) => signature.clone_from(body),
                (9, Value::Uint32(count)) => declared_unix_fds = Some(*count),
                // Unknown fields are extensible. A known field under the
                // wrong variant type is malformed rather than absent.
                (known @ 1..=9, _) => {
                    bail!("D-Bus header field {known} has the wrong type")
                }
                _ => {}
            }
        }
        let declared_unix_fds = usize::try_from(declared_unix_fds.unwrap_or(0))
            .context("a D-Bus descriptor count exceeds usize")?;
        if declared_unix_fds > MAX_UNIX_FDS {
            bail!(
                "a D-Bus message declares {declared_unix_fds} Unix file descriptors, more than the {MAX_UNIX_FDS} allowed"
            );
        }
        if declared_unix_fds != message.unix_fds.len() {
            bail!(
                "a D-Bus message declares {declared_unix_fds} Unix file descriptors but arrived with {}",
                message.unix_fds.len()
            );
        }
        if message.reply_serial == Some(0) {
            bail!("a D-Bus message replies to reserved serial zero");
        }
        // Only a method return or an error is ever a reply. A bus may forward
        // a signal or call that names a reply serial, and no reply matcher may
        // take one for the answer it waits on.
        if !matches!(kind, Some(MessageKind::MethodReturn | MessageKind::Error)) {
            message.reply_serial = None;
        }
        if kind.is_none() {
            return Ok(Some((message.into_message(), total)));
        }
        match kind.expect("known message kind") {
            MessageKind::MethodCall if message.path.is_none() || message.member.is_none() => {
                bail!("a D-Bus method call has no path or member")
            }
            MessageKind::MethodReturn if message.reply_serial.is_none() => {
                bail!("a D-Bus method return has no reply serial")
            }
            MessageKind::Error
                if message.error_name.is_none() || message.reply_serial.is_none() =>
            {
                bail!("a D-Bus error has no error name or reply serial")
            }
            MessageKind::Signal
                if message.path.is_none()
                    || message.interface.is_none()
                    || message.member.is_none() =>
            {
                bail!("a D-Bus signal has no path, interface, or member")
            }
            _ => {}
        }
        let remaining_values = reader.remaining_values;
        let mut reader = Reader::new(&bytes[..total], big_endian);
        reader.remaining_values = remaining_values;
        reader.position = body_start;
        for value in split_signature(&signature)? {
            message.body.push(reader.read_value(&value)?);
        }
        if reader.position != total {
            bail!(
                "a D-Bus body consumed {} bytes but declared {body_length}",
                reader.position.saturating_sub(body_start)
            );
        }
        for value in &message.body {
            validate_unix_fd_indices(value, message.unix_fds.len())?;
        }
        Ok(Some((message.into_message(), total)))
    }
}

fn outbound_message_size(total: usize) -> Result<()> {
    if total > MAX_OUTBOUND_MESSAGE_BYTES {
        bail!(
            "a D-Bus message of {total} bytes exceeds the protocol's {MAX_OUTBOUND_MESSAGE_BYTES}-byte maximum"
        );
    }
    Ok(())
}

fn validate_unix_fd_indices(value: &Value, descriptor_count: usize) -> Result<()> {
    match value {
        Value::UnixFd(index) => {
            if usize::try_from(*index)
                .ok()
                .filter(|index| *index < descriptor_count)
                .is_none()
            {
                bail!(
                    "D-Bus descriptor index {index} is outside a {descriptor_count}-descriptor message"
                );
            }
        }
        Value::Array { items, .. } | Value::Struct(items) => {
            for item in items {
                validate_unix_fd_indices(item, descriptor_count)?;
            }
        }
        Value::DictEntry(key, entry) => {
            validate_unix_fd_indices(key, descriptor_count)?;
            validate_unix_fd_indices(entry, descriptor_count)?;
        }
        Value::Variant(inner) => validate_unix_fd_indices(inner, descriptor_count)?,
        _ => {}
    }
    Ok(())
}

fn descriptor_control_space(count: usize) -> usize {
    let bytes = count
        .checked_mul(std::mem::size_of::<RawFd>())
        .expect("the descriptor limit has a bounded control size");
    // SAFETY: CMSG_SPACE is pure alignment arithmetic for this bounded payload.
    unsafe {
        libc::CMSG_SPACE(u32::try_from(bytes).expect("the descriptor control size fits u32"))
            as usize
    }
}

fn send_outgoing(socket: RawFd, outgoing: &mut OutgoingMessage) -> std::io::Result<usize> {
    let bytes = &outgoing.bytes[outgoing.position..];
    if outgoing.descriptors_sent || outgoing.unix_fds.is_empty() {
        // SAFETY: `bytes` remains live for the call and `socket` is the
        // connection's owned stream descriptor.
        let written = unsafe {
            libc::send(
                socket,
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if written < 0 {
            return Err(std::io::Error::last_os_error());
        }
        return Ok(written as usize);
    }

    let mut control = vec![0u8; descriptor_control_space(outgoing.unix_fds.len())];
    let mut iovec = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: a zeroed msghdr is the documented starting state; every pointer
    // installed below refers to storage that remains live through sendmsg.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut iovec;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    header.msg_controllen = control.len();
    // SAFETY: `control` has exactly CMSG_SPACE for this descriptor table.
    unsafe {
        let control_header = libc::CMSG_FIRSTHDR(&header);
        if control_header.is_null() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                "SCM_RIGHTS control storage has no header",
            ));
        }
        (*control_header).cmsg_level = libc::SOL_SOCKET;
        (*control_header).cmsg_type = libc::SCM_RIGHTS;
        (*control_header).cmsg_len = libc::CMSG_LEN(
            u32::try_from(outgoing.unix_fds.len() * std::mem::size_of::<RawFd>())
                .expect("the descriptor control size fits u32"),
        ) as usize;
        let descriptor_data = libc::CMSG_DATA(control_header).cast::<RawFd>();
        for (index, descriptor) in outgoing.unix_fds.iter().enumerate() {
            descriptor_data.add(index).write(descriptor.raw());
        }
    }

    // SAFETY: the header, iovec, data, and ancillary storage are valid for the
    // duration of this nonblocking call.
    let written =
        unsafe { libc::sendmsg(socket, &header, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
    if written < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if written > 0 {
        // SCM_RIGHTS is associated with the first byte accepted by sendmsg and
        // must never be sent again after a partial write.
        outgoing.descriptors_sent = true;
    }
    Ok(written as usize)
}

/// One bounded read. A descriptor table the kernel had to truncate is marked
/// rather than failing the read: the message it starts is then dropped whole,
/// and the bytes stay in step with the stream.
fn receive_chunk(socket: RawFd, bytes: &mut [u8]) -> std::io::Result<(usize, Vec<UnixFd>, bool)> {
    let mut control = vec![0u8; descriptor_control_space(MAX_UNIX_FDS)];
    let mut iovec = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: a zeroed msghdr is the documented starting state; its pointers
    // refer to the two live buffers above for the entire recvmsg call.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut iovec;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    header.msg_controllen = control.len();
    // SAFETY: the kernel writes only within the declared iovec and control
    // lengths. MSG_CMSG_CLOEXEC makes every received descriptor safe across an
    // exec before userspace can observe it.
    let read = unsafe {
        libc::recvmsg(
            socket,
            &mut header,
            libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
        )
    };
    if read < 0 {
        return Err(std::io::Error::last_os_error());
    }

    let mut unix_fds = Vec::new();
    let mut ancillary_error = None;
    // SAFETY: the kernel produced a bounded cmsghdr chain in `control`.
    unsafe {
        let mut control_header = libc::CMSG_FIRSTHDR(&header);
        while !control_header.is_null() {
            if (*control_header).cmsg_level != libc::SOL_SOCKET
                || (*control_header).cmsg_type != libc::SCM_RIGHTS
            {
                ancillary_error.get_or_insert_with(|| {
                    std::io::Error::new(
                        ErrorKind::InvalidData,
                        "a D-Bus socket delivered ancillary data other than SCM_RIGHTS",
                    )
                });
            } else {
                let empty_length = libc::CMSG_LEN(0) as usize;
                if (*control_header).cmsg_len < empty_length {
                    ancillary_error.get_or_insert_with(|| {
                        std::io::Error::new(
                            ErrorKind::InvalidData,
                            "an SCM_RIGHTS header is shorter than its fixed header",
                        )
                    });
                    control_header = libc::CMSG_NXTHDR(&header, control_header);
                    continue;
                }
                let payload_length = (*control_header).cmsg_len - empty_length;
                if !payload_length.is_multiple_of(std::mem::size_of::<RawFd>()) {
                    ancillary_error.get_or_insert_with(|| {
                        std::io::Error::new(
                            ErrorKind::InvalidData,
                            "an SCM_RIGHTS payload ends inside a descriptor",
                        )
                    });
                    control_header = libc::CMSG_NXTHDR(&header, control_header);
                    continue;
                }
                let count = payload_length / std::mem::size_of::<RawFd>();
                let descriptor_data = libc::CMSG_DATA(control_header).cast::<RawFd>();
                for index in 0..count {
                    let raw = descriptor_data.add(index).read();
                    // SAFETY: every integer in an SCM_RIGHTS payload is a new
                    // file descriptor owned by this process. Wrapping
                    // immediately makes every later validation failure close
                    // it, including a different invalid ancillary header.
                    let descriptor = OwnedFd::from_raw_fd(raw);
                    unix_fds.push(UnixFd::new(descriptor));
                }
            }
            control_header = libc::CMSG_NXTHDR(&header, control_header);
        }
    }
    if let Some(error) = ancillary_error {
        return Err(error);
    }
    if header.msg_flags & libc::MSG_TRUNC != 0 {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "a D-Bus message was truncated",
        ));
    }
    let truncated = header.msg_flags & libc::MSG_CTRUNC != 0;
    if unix_fds.len() > MAX_UNIX_FDS {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "a D-Bus receive carried {} descriptors, more than {MAX_UNIX_FDS}",
                unix_fds.len()
            ),
        ));
    }
    if read == 0 && (!unix_fds.is_empty() || truncated) {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "SCM_RIGHTS arrived without a D-Bus message byte",
        ));
    }
    Ok((read as usize, unix_fds, truncated))
}

/// Connection sockets run non-blocking after handshake so slow peers never stall the desktop loop;
/// partial reads/writes buffer here.
struct OutgoingMessage {
    bytes: crate::authentication::PrivateBytes,
    position: usize,
    unix_fds: Vec<UnixFd>,
    descriptors_sent: bool,
}

struct IncomingDescriptors {
    /// Byte offset in Connection::incoming where SCM_RIGHTS started, preventing later messages from
    /// claiming earlier FDs.
    offset: usize,
    unix_fds: Vec<UnixFd>,
    /// The kernel truncated this table, so the message it starts is dropped.
    truncated: bool,
}

/// A message over [`MAX_MESSAGE_BYTES`] being read to its end and dropped.
/// Only its header field array is kept, and only when it is short enough.
struct DrainingMessage {
    layout: WireMessageLayout,
    header: Writer,
    read: usize,
}

/// Formats a D-Bus error name plus its body sentence (developer diagnostics only); generic names
/// like UDisks2.Error.Failed carry the real reason in the body.
fn refusal(message: &Message) -> String {
    let name = message.error_name.clone().unwrap_or_default();
    match message.body.first().and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() => {
            format!("the message bus refused a call: {name}: {text}")
        }
        _ => format!("the message bus refused a call: {name}"),
    }
}

/// A codec-detected violation, distinguished from a socket's errno.
#[derive(Debug)]
pub struct ProtocolError(String);
impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ProtocolError {}

/// A remote error reply retains its D-Bus name, independently of socket errors.
#[derive(Debug)]
pub struct RemoteRefusal {
    pub(crate) name: String,
    words: String,
}
impl RemoteRefusal {
    pub fn access_denied(&self) -> bool {
        self.name == "org.freedesktop.DBus.Error.AccessDenied"
    }
}
impl std::fmt::Display for RemoteRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.words)
    }
}
impl std::error::Error for RemoteRefusal {}

fn protocol_error(error: anyhow::Error) -> anyhow::Error {
    ProtocolError(format!("{error:#}")).into()
}

pub fn refusal_error(message: &Message) -> anyhow::Error {
    RemoteRefusal {
        name: message.error_name.clone().unwrap_or_default(),
        words: refusal(message),
    }
    .into()
}

/// A complete message stream ended at a frame boundary. A truncated frame or
/// malformed message is a different error and must never count as clean exit.
#[derive(Debug)]
pub struct ConnectionClosed;

impl std::fmt::Display for ConnectionClosed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the message bus closed the connection")
    }
}

impl std::error::Error for ConnectionClosed {}

pub struct Connection {
    stream: UnixStream,
    incoming: Writer,
    incoming_descriptors: VecDeque<IncomingDescriptors>,
    /// Queues messages arriving during startup waits; D-Bus activation can deliver the activating
    /// call in the same read as the RequestName reply.
    deferred: VecDeque<(PrivateMessage, usize)>,
    deferred_bytes: usize,
    /// The over-limit message whose bytes are being stepped over.
    /// Boxed: it is rare, and every connection would otherwise carry it.
    draining: Option<Box<DrainingMessage>>,
    drop_warned: bool,
    outgoing: VecDeque<OutgoingMessage>,
    next_serial: u32,
    /// Whether this connection has been given up on. A closed connection holds
    /// its socket until it is dropped but sends and reads nothing more.
    closed: bool,
    /// Only from_peer creates a driver which can explicitly speak as a bus.
    /// Ordinary sends still strip Sender, including on such a driver.
    peer_driver: bool,
    pub unique_name: String,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
        // The bus transport is never delegated: fd() supplies polling only;
        // transferred D-Bus Unix descriptors have their own owned table.
        crate::socket_end::end_socket(&self.stream);
    }
}

impl AsRawFd for Connection {
    fn as_raw_fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }
}

impl Connection {
    /// Returns kernel peer PID and pidfd; D-Bus daemon PID replies are untrusted, so callers must
    /// verify executable/domain and hold this handle live.
    pub fn peer_process(&self) -> std::io::Result<(u32, OwnedFd)> {
        let handle = crate::unix_socket::peer_pidfd(&self.stream)?;
        let mut credentials = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let expected = std::mem::size_of_val(&credentials) as libc::socklen_t;
        let mut length = expected;
        // SAFETY: the output buffer is a complete ucred with its exact size;
        // getsockopt writes only the live connection's kernel credentials.
        if unsafe {
            libc::getsockopt(
                self.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut credentials).cast(),
                &mut length,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        if length != expected || credentials.pid <= 0 {
            return Err(std::io::Error::other(
                "bus socket has no valid kernel process identity",
            ));
        }
        Ok((credentials.pid as u32, handle))
    }

    pub fn open(socket: &Path, uid: u32) -> Result<Self> {
        let stream = Self::connect_stream(socket)?;
        Self::authenticate_stream(stream, uid)
    }

    /// Connect using the same bounded authentication budget as [`Self::open`].
    /// An owned startup task may publish a cancellation clone before it starts
    /// authentication, without changing the D-Bus authentication implementation.
    pub fn connect_stream(socket: &Path) -> Result<UnixStream> {
        Self::connect_stream_cancellable(socket, None)
    }

    /// Keep the existing connect budget while allowing an owned setup task to
    /// withdraw a connection that has not yet completed authentication.
    pub fn connect_stream_cancellable(
        socket: &Path,
        cancellation: Option<&seeddesk_wait::Flag>,
    ) -> Result<UnixStream> {
        crate::unix_socket::connect_with_timeout_cancellable(socket, AUTH_TIMEOUT, cancellation)
            .with_context(|| format!("connect to the message bus at {}", socket.display()))
    }

    /// Authenticate one already-connected stream and complete Hello exactly
    /// as [`Self::open`] does. The caller retains any cancellation descriptor.
    pub fn authenticate_stream(stream: UnixStream, uid: u32) -> Result<Self> {
        let mut connection = Self::on_stream(stream);
        connection.authenticate(uid)?;
        connection
            .stream
            .set_read_timeout(None)
            .and_then(|()| connection.stream.set_write_timeout(None))
            .and_then(|()| connection.stream.set_nonblocking(true))
            .context("hand the message bus connection to the desktop's own loop")?;
        connection.unique_name = connection.hello()?;
        Ok(connection)
    }

    /// Test-only constructor for an unauthenticated socketpair peer (production must use open); use
    /// send_from_peer to preserve explicit Sender.
    pub fn from_peer(stream: UnixStream) -> Result<Self> {
        let mut connection = Self::from_authenticated_stream(stream)?;
        connection.peer_driver = true;
        Ok(connection)
    }

    /// Adopt a dedicated, already authenticated and Hello-complete connection.
    /// The caller must verify the kernel daemon incarnation first and transfer
    /// exclusive stream ownership with no outstanding replies or buffered data.
    pub fn from_authenticated_stream(stream: UnixStream) -> Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self::on_stream(stream))
    }

    fn on_stream(stream: UnixStream) -> Self {
        Self {
            stream,
            incoming: Writer {
                private: true,
                bytes: Vec::new(),
            },
            incoming_descriptors: VecDeque::new(),
            deferred: VecDeque::new(),
            deferred_bytes: 0,
            draining: None,
            drop_warned: false,
            outgoing: VecDeque::new(),
            next_serial: 1,
            closed: false,
            peer_driver: false,
            unique_name: String::new(),
        }
    }

    /// Probes socket by connecting because daemons bind before calling listen() (returning
    /// ECONNREFUSED in the gap); intended for test callers without a retry loop.
    pub fn wait_until_listening(socket: &Path) -> bool {
        let startup = BUS_STARTUP.within(BUS_STARTUP_GRACE);
        // Watch parent directory before connecting so socket bind is not missed.
        let appearing = socket
            .parent()
            .and_then(|directory| seeddesk_wait::Changes::of(directory).ok());
        loop {
            if UnixStream::connect(socket).is_ok() {
                return true;
            }
            if seeddesk_wait::Bound::remaining(&startup).is_none() {
                return false;
            }
            match &appearing {
                Some(appearing) if !socket.exists() => {
                    if !appearing.wait(&startup).unwrap_or(false) {
                        return UnixStream::connect(socket).is_ok();
                    }
                }
                _ => {
                    #[allow(clippy::disallowed_methods)]
                    // sleep: exempt a socket bound and not yet listening announces
                    // nothing; the daemon's next call, listen, follows at once
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// Uses only SASL EXTERNAL (kernel peer credentials, no user impersonation); I/O uses
    /// unix_socket::Watched so BUS_HANDSHAKE governs total timeout under CPU starvation.
    fn authenticate(&mut self, uid: u32) -> Result<()> {
        let mut wire = crate::unix_socket::Watched::new(
            &self.stream,
            BUS_HANDSHAKE,
            Some(AUTH_TIMEOUT),
            Some(AUTH_TIMEOUT),
        )
        .context("bound the message bus handshake")?;
        let mut opening = vec![0u8];
        let identity = uid
            .to_string()
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        opening.extend_from_slice(format!("AUTH EXTERNAL {identity}\r\n").as_bytes());
        wire.write_all(&opening)
            .context("offer the message bus this desktop's credentials")?;
        let reply = read_auth_line(&mut wire)?;
        let Some(rest) = reply.strip_prefix("OK ") else {
            bail!("the message bus answered the credential offer with {reply:?}");
        };
        if rest.is_empty() {
            bail!("the message bus accepted the connection without naming itself");
        }
        wire.write_all(b"NEGOTIATE_UNIX_FD\r\n")
            .context("ask the message bus to carry Unix file descriptors")?;
        let reply = read_auth_line(&mut wire)?;
        if reply != "AGREE_UNIX_FD" {
            bail!("the message bus refused Unix file-descriptor passing with {reply:?}");
        }
        wire.write_all(b"BEGIN\r\n")
            .context("begin the message bus session")?;
        Ok(())
    }

    /// Asks the bus for this connection's unique name, which is also what makes
    /// the connection usable: a bus serves nothing before Hello.
    fn hello(&mut self) -> Result<String> {
        let serial = self.send(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "Hello"))?;
        let reply = self.await_reply(serial)?;
        reply
            .body
            .first()
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .context("the message bus greeted this connection without naming it")
    }

    /// Startup-only bounded wait retaining non-matching messages (e.g. D-Bus activation calls
    /// alongside RequestName) in order; uses poll + nonblocking reads so partial-read draining
    /// never stalls a full SO_RCVTIMEO in front of window activation.
    pub fn await_reply(&mut self, serial: u32) -> Result<Message> {
        self.await_reply_by(serial, Some(BUS_REPLY.deadline(AUTH_TIMEOUT)), false)
            .map(PrivateMessage::into_message)
    }

    /// Unbounded reply wait for slow user/device work (disk unmount, password prompt); safe because
    /// the bus returns an error if the destination disappears or closes the socket if the bus
    /// exits.
    pub fn await_reply_however_long(&mut self, serial: u32) -> Result<Message> {
        self.await_reply_by(serial, None, false)
            .map(PrivateMessage::into_message)
    }

    fn await_reply_by(
        &mut self,
        serial: u32,
        deadline: Option<Instant>,
        private: bool,
    ) -> Result<PrivateMessage> {
        if let Some(position) = self
            .deferred
            .iter()
            .position(|(message, _)| answers(message, serial))
        {
            let (message, length) = self
                .deferred
                .remove(position)
                .expect("the position came from this queue");
            self.deferred_bytes = self.deferred_bytes.saturating_sub(length);
            if message.kind == MessageKind::Error {
                return Err(if private {
                    anyhow::anyhow!("the private message bus call was refused")
                } else {
                    refusal_error(&message)
                });
            }
            return Ok(message);
        }
        loop {
            // A retired connection reads nothing and polls as ready forever,
            // so a wait with no deadline has to stop here rather than spin.
            if self.closed {
                bail!("the message bus closed the connection");
            }
            if let Err(error) = self.flush() {
                self.close();
                return Err(error);
            }
            // When the deferral queue fills while awaiting a reply, evict only addressed calls
            // (answered) and addressed signals; never drop match-rule broadcasts or replies.
            let mut reply = None;
            for (message, length) in self.receive_from_socket()? {
                if answers(&message, serial) {
                    reply = Some(message);
                } else {
                    if let Err(error) = self.defer(message, length) {
                        self.close();
                        return Err(error);
                    }
                }
            }
            if let Some(message) = reply {
                if message.kind == MessageKind::Error {
                    return Err(if private {
                        anyhow::anyhow!("the private message bus call was refused")
                    } else {
                        refusal_error(&message)
                    });
                }
                return Ok(message);
            }
            let remaining = match deadline {
                Some(deadline) => {
                    let remaining = BUS_REPLY.remaining(deadline);
                    if remaining.is_zero() {
                        // Close on timeout so partial frames or SCM_RIGHTS FDs in the socket buffer
                        // cannot corrupt later calls.
                        self.close();
                        bail!("the message bus never answered a call this desktop made");
                    }
                    Some(remaining)
                }
                None => None,
            };
            // Poll socket directly instead of self.wait so existing deferred messages do not cause
            // a busy loop.
            self.wait_on_socket(remaining);
        }
    }

    pub fn wait(&self, timeout: Option<Duration>) {
        if self.has_buffered_message() {
            return;
        }
        self.wait_on_socket(timeout);
    }

    /// Waits for the bus or a caller-owned readable wake descriptor. The
    /// caller owns allocation, signalling and consumption; this method never
    /// reads the wake descriptor or changes the connection's buffered messages.
    pub fn wait_with_wake(&self, timeout: Option<Duration>, wake: BorrowedFd<'_>) {
        self.wait_with_wakes(timeout, &[wake]);
    }

    pub fn wait_with_wakes(&self, timeout: Option<Duration>, wakes: &[BorrowedFd<'_>]) {
        if self.has_buffered_message() {
            return;
        }
        self.wait_on_inputs(timeout, wakes);
    }

    fn wait_on_socket(&self, timeout: Option<Duration>) {
        self.wait_on_inputs(timeout, &[]);
    }
    fn wait_on_inputs(&self, timeout: Option<Duration>, wakes: &[BorrowedFd<'_>]) {
        let mut watched = Vec::with_capacity(wakes.len() + 1);
        watched.push(libc::pollfd {
            fd: self.fd(),
            events: libc::POLLIN | if self.wants_write() { libc::POLLOUT } else { 0 },
            revents: 0,
        });
        watched.extend(wakes.iter().map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }));
        let milliseconds = match timeout {
            // A wait that rounds down to no wait at all would spin, so the
            // shortest one is the shortest a poll can express.
            Some(timeout) => i32::try_from(timeout.as_millis())
                .unwrap_or(i32::MAX)
                .max(1),
            None => -1,
        };
        // SAFETY: every descriptor stays borrowed for this call; poll receives
        // the complete initialized vector and does not retain its pointers.
        unsafe { libc::poll(watched.as_mut_ptr(), watched.len() as _, milliseconds) };
    }

    pub fn fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }

    /// Gives up on this connection. A bus whose program has exited, or which
    /// stopped speaking the protocol, is one nothing more is sent to; the
    /// socket itself is closed when the connection is dropped.
    pub fn close(&mut self) {
        self.closed = true;
        self.outgoing.clear();
        self.incoming.clear();
        self.incoming_descriptors.clear();
        self.deferred.clear();
        self.deferred_bytes = 0;
        self.draining = None;
    }

    pub fn unique_name(&self) -> &str {
        &self.unique_name
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn wants_write(&self) -> bool {
        !self.outgoing.is_empty()
    }

    /// True if a full message (including one that will be dropped, but not a still-draining
    /// over-limit frame) is in userspace, so callers take another turn instead of blocking in poll.
    pub fn has_buffered_message(&self) -> bool {
        !self.deferred.is_empty()
            || match wire_message_layout(&self.incoming.bytes) {
                Ok(Some(layout)) => !layout.over_limit && self.incoming.bytes.len() >= layout.total,
                Ok(None) => false,
                Err(_) => true,
            }
    }

    pub fn send(&mut self, message: Message) -> Result<u32> {
        if self.closed {
            return Ok(0);
        }
        let serial = self.next_serial;
        // Serial zero is reserved, so the counter wraps past it rather than
        // through it.
        self.next_serial = self.next_serial.checked_add(1).unwrap_or(1);
        let bytes = crate::authentication::PrivateBytes(message.encode(serial)?);
        let queued_bytes = self.queued_output_bytes();
        if queued_bytes.saturating_add(bytes.len()) > MAX_OUTBOUND_MESSAGE_BYTES {
            bail!(
                "the buffered D-Bus output exceeds the {MAX_OUTBOUND_MESSAGE_BYTES}-byte message limit"
            );
        }
        self.outgoing.push_back(OutgoingMessage {
            bytes,
            position: 0,
            unix_fds: message.unix_fds,
            descriptors_sent: false,
        });
        Ok(serial)
    }

    fn queued_output_bytes(&self) -> usize {
        self.outgoing.iter().fold(0_usize, |total, queued| {
            total.saturating_add(queued.bytes.len().saturating_sub(queued.position))
        })
    }

    /// Queue one authority-bearing message with wiped encoder/queue ownership.
    /// The original body is wiped on success, refusal, and encoding failure.
    pub fn send_private(&mut self, message: impl Into<PrivateMessage>) -> Result<u32> {
        self.send_private_message(message.into(), false)
    }

    /// Test-driver send preserving explicit Sender (forbidden unless created via from_peer so
    /// clients cannot spoof Sender); uses private encoder and queue bounds.
    pub fn send_from_peer(&mut self, message: impl Into<PrivateMessage>) -> Result<u32> {
        let message = message.into();
        if !self.peer_driver {
            bail!("a bus-authored send requires a peer driver");
        }
        self.send_private_message(message, true)
    }

    fn send_private_message(
        &mut self,
        mut message: PrivateMessage,
        peer_sender: bool,
    ) -> Result<u32> {
        if self.closed {
            return Ok(0);
        }
        let serial = self.next_serial;
        self.next_serial = self.next_serial.checked_add(1).unwrap_or(1);
        let bytes = crate::authentication::PrivateBytes(
            message
                .encode_message(serial, true, peer_sender)
                .map_err(protocol_error)?,
        );
        let queued_bytes = self.queued_output_bytes();
        if queued_bytes.saturating_add(bytes.len()) > MAX_OUTBOUND_MESSAGE_BYTES {
            bail!("the private D-Bus output exceeds its queue bound");
        }
        self.outgoing.push_back(OutgoingMessage {
            bytes,
            position: 0,
            unix_fds: std::mem::take(&mut message.unix_fds),
            descriptors_sent: false,
        });
        Ok(serial)
    }

    pub fn await_private_reply(&mut self, serial: u32) -> Result<PrivateMessage> {
        self.await_reply_by(serial, Some(BUS_REPLY.deadline(AUTH_TIMEOUT)), true)
    }

    pub fn flush(&mut self) -> Result<()> {
        while !self.closed {
            let Some(outgoing) = self.outgoing.front_mut() else {
                break;
            };
            match send_outgoing(self.stream.as_raw_fd(), outgoing) {
                Ok(0) => bail!("the message bus stopped accepting anything written to it"),
                Ok(written) => {
                    outgoing.position += written;
                    if outgoing.position == outgoing.bytes.len() {
                        self.outgoing.pop_front();
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error).context("write to the message bus"),
            }
        }
        Ok(())
    }

    /// Drains a bounded run of whole messages; requires the socket to be nonblocking (call
    /// Self::wait between turns).
    pub fn receive(&mut self) -> Result<Vec<Message>> {
        self.receive_private().map(|messages| {
            messages
                .into_iter()
                .map(PrivateMessage::into_message)
                .collect()
        })
    }

    pub fn receive_private(&mut self) -> Result<Vec<PrivateMessage>> {
        if self.closed {
            return Ok(Vec::new());
        }
        let result = self.receive_inner();
        if result.is_err() {
            // Only framing loss or mid-message FDs close the connection; per-message refusals drop
            // only that message (answering calls or standing in for replies) so one peer cannot
            // sever a shared bus connection.
            self.close();
        }
        result
    }

    fn receive_inner(&mut self) -> Result<Vec<PrivateMessage>> {
        let mut messages = Vec::new();
        while messages.len() < MAX_MESSAGES_PER_RECEIVE {
            let Some((message, length)) = self.deferred.pop_front() else {
                break;
            };
            self.deferred_bytes = self.deferred_bytes.saturating_sub(length);
            messages.push(message);
        }
        // Return deferred batch before reading socket to avoid doubling bounded input memory.
        if !messages.is_empty() {
            return Ok(messages);
        }
        messages.extend(
            self.receive_from_socket_with_limit(MAX_MESSAGES_PER_RECEIVE)?
                .into_iter()
                .map(|(message, _)| message),
        );
        Ok(messages)
    }

    /// Reads only the socket without draining deferred messages, preventing await_reply from
    /// spinning on its own deferred queue.
    fn receive_from_socket(&mut self) -> Result<Vec<(PrivateMessage, usize)>> {
        let result = self.receive_from_socket_with_limit(MAX_MESSAGES_PER_RECEIVE);
        if result.is_err() {
            // Enforces the same SCM_RIGHTS boundary as receive: any read error closes the
            // connection so descriptors cannot attach to a later message.
            self.close();
        }
        result
    }

    fn receive_from_socket_with_limit(
        &mut self,
        limit: usize,
    ) -> Result<Vec<(PrivateMessage, usize)>> {
        if self.closed || limit == 0 {
            return Ok(Vec::new());
        }
        let mut messages = Vec::new();
        // Dropped messages count against the bound too, so a run of them is
        // bounded work.
        let mut handled = 0;
        let mut reads = 0;
        while handled < limit {
            if self.draining.is_none() {
                // A broken frame is a protocol error like any other codec
                // refusal, so callers can tell it apart from a socket error.
                if let Some(layout) =
                    wire_message_layout(&self.incoming.bytes).map_err(protocol_error)?
                {
                    if layout.over_limit {
                        self.begin_draining(layout)?;
                        if self.finish_draining(&mut messages) {
                            handled += 1;
                        }
                        continue;
                    }
                    if self.incoming.bytes.len() >= layout.total {
                        self.take_whole_message(layout, &mut messages)?;
                        handled += 1;
                        continue;
                    }
                }
            }
            if reads >= MAX_READS_PER_RECEIVE {
                break;
            }

            // Cap each recvmsg at the current frame's remaining bytes (or fixed header) so one read
            // never merges a message tail with the next message's SCM_RIGHTS descriptors.
            let remaining = if let Some(draining) = &self.draining {
                draining.layout.total - draining.read
            } else if let Some(layout) =
                wire_message_layout(&self.incoming.bytes).map_err(protocol_error)?
            {
                layout
                    .total
                    .checked_sub(self.incoming.bytes.len())
                    .filter(|remaining| *remaining > 0)
                    .context("an incomplete D-Bus message has no bytes left to read")?
            } else {
                HEADER_BYTES - self.incoming.bytes.len()
            };
            let mut chunk = PrivateReadChunk([0u8; 8192]);
            let capacity = remaining.min(chunk.0.len());
            match receive_chunk(self.stream.as_raw_fd(), &mut chunk.0[..capacity]) {
                Ok((0, _, _)) => {
                    if self.incoming.bytes.is_empty()
                        && self.incoming_descriptors.is_empty()
                        && self.draining.is_none()
                    {
                        if !messages.is_empty() {
                            return Ok(messages);
                        }
                        return Err(ConnectionClosed.into());
                    }
                    bail!("the message bus closed during an incomplete message");
                }
                Ok((read, unix_fds, truncated)) => {
                    reads += 1;
                    if let Some(draining) = &mut self.draining {
                        if !unix_fds.is_empty() || truncated {
                            bail!("Unix file descriptors arrive in the middle of a D-Bus message");
                        }
                        let wanted = header_bytes_kept(&draining.layout)
                            .saturating_sub(draining.header.bytes.len());
                        draining.header.extend(&chunk.0[..wanted.min(read)]);
                        draining.read += read;
                        // Finalize draining immediately on the final byte so the stand-in error
                        // emits without waiting on an idle socket.
                        if self.finish_draining(&mut messages) {
                            handled += 1;
                        }
                        continue;
                    }
                    if !unix_fds.is_empty() || truncated {
                        self.incoming_descriptors.push_back(IncomingDescriptors {
                            offset: self.incoming.bytes.len(),
                            unix_fds,
                            truncated,
                        });
                    }
                    self.incoming.extend(&chunk.0[..read]);
                    // Enforces an aggregate input bound so a peer cannot grow buffers indefinitely
                    // with an incomplete frame; evicts deferred addressed calls/signals before
                    // failing.
                    while self
                        .incoming
                        .bytes
                        .len()
                        .saturating_add(self.deferred_bytes)
                        > MAX_MESSAGE_BYTES
                        && self.drop_oldest_droppable_deferred()
                    {}
                    if self
                        .incoming
                        .bytes
                        .len()
                        .saturating_add(self.deferred_bytes)
                        > MAX_MESSAGE_BYTES
                    {
                        bail!(
                            "the buffered D-Bus input exceeds the {MAX_MESSAGE_BYTES}-byte message limit"
                        );
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error).context("read from the message bus"),
            }
        }
        Ok(messages)
    }

    /// Decodes the whole message at the front of the input, or drops it with
    /// its own descriptor table when a check refuses it. Only descriptors
    /// arriving inside the message break the stream.
    fn take_whole_message(
        &mut self,
        layout: WireMessageLayout,
        messages: &mut Vec<(PrivateMessage, usize)>,
    ) -> Result<()> {
        let length = layout.total;
        let mut table = None;
        if let Some(descriptors) = self.incoming_descriptors.front() {
            if descriptors.offset > 0 && descriptors.offset < length {
                bail!("Unix file descriptors arrive in the middle of a D-Bus message");
            }
            if descriptors.offset == 0 {
                table = self.incoming_descriptors.pop_front();
            }
        }
        let (unix_fds, truncated) = table
            .map(|table| (table.unix_fds, table.truncated))
            .unwrap_or_default();
        let decoded = if truncated {
            drop(unix_fds);
            Err(anyhow::anyhow!(
                "a D-Bus message's descriptor table was truncated"
            ))
        } else {
            Message::decode_message(&self.incoming.bytes[..length], unix_fds)
        };
        let outcome = match decoded {
            Ok(Some((message, _))) => Ok(PrivateMessage::new(message)),
            Ok(None) => Err(anyhow::anyhow!("a whole D-Bus message did not decode")),
            Err(error) => Err(error),
        }
        .map_err(|error| {
            (
                DroppedMessage::read(&self.incoming.bytes[..length], &layout),
                format!("{error:#}"),
            )
        });
        self.incoming.consume(length);
        for descriptors in &mut self.incoming_descriptors {
            descriptors.offset = descriptors
                .offset
                .checked_sub(length)
                .context("a D-Bus descriptor table precedes its message")?;
        }
        match outcome {
            Ok(message) => messages.push((message, length)),
            Err((dropped, reason)) => self.dropped(dropped, &reason, messages),
        }
        Ok(())
    }

    /// Drains an over-limit message in bounded reads while closing its FDs and keeping only the
    /// header array; excluded from the aggregate input bound.
    fn begin_draining(&mut self, layout: WireMessageLayout) -> Result<()> {
        if let Some(descriptors) = self.incoming_descriptors.front() {
            if descriptors.offset > 0 && descriptors.offset < self.incoming.bytes.len() {
                bail!("Unix file descriptors arrive in the middle of a D-Bus message");
            }
            if descriptors.offset == 0 {
                drop(self.incoming_descriptors.pop_front());
            }
        }
        let read = self.incoming.bytes.len().min(layout.total);
        let mut header = Writer {
            private: true,
            bytes: Vec::new(),
        };
        header.extend(&self.incoming.bytes[..read.min(header_bytes_kept(&layout))]);
        self.incoming.consume(read);
        for descriptors in &mut self.incoming_descriptors {
            descriptors.offset = descriptors
                .offset
                .checked_sub(read)
                .context("a D-Bus descriptor table precedes its message")?;
        }
        self.draining = Some(Box::new(DrainingMessage {
            layout,
            header,
            read,
        }));
        Ok(())
    }

    fn finish_draining(&mut self, messages: &mut Vec<(PrivateMessage, usize)>) -> bool {
        if self
            .draining
            .as_ref()
            .is_none_or(|draining| draining.read < draining.layout.total)
        {
            return false;
        }
        let draining = self.draining.take().expect("a draining message");
        let dropped = DroppedMessage::read(&draining.header.bytes, &draining.layout);
        self.dropped(
            dropped,
            &format!(
                "a D-Bus message of {} bytes exceeds the {MAX_MESSAGE_BYTES} this desktop reads",
                draining.layout.total
            ),
            messages,
        );
        true
    }

    /// What a dropped message leaves behind: a stand-in error for a reply, an
    /// answer for a call that expects one, and one warning per connection.
    fn dropped(
        &mut self,
        dropped: DroppedMessage,
        reason: &str,
        messages: &mut Vec<(PrivateMessage, usize)>,
    ) {
        let mut outcome = "dropped";
        if let Some(stand_in) = dropped.stand_in() {
            let length = HEADER_BYTES + LIMITS_EXCEEDED.len() + LIMITS_EXCEEDED_TEXT.len();
            messages.push((stand_in, length));
            outcome = "replaced by a refusal for its waiting caller";
        } else if let Some(answer) = dropped.answer() {
            outcome = if self.answer_dropped_call(answer) {
                "answered with a refusal"
            } else {
                "dropped unanswered, because the connection's output is full"
            };
        }
        self.warn_dropped(reason, outcome);
    }

    fn answer_dropped_call(&mut self, answer: Message) -> bool {
        if self.queued_output_bytes() >= MAX_REFUSAL_OUTPUT_BYTES {
            return false;
        }
        self.send(answer).is_ok()
    }

    fn warn_dropped(&mut self, reason: &str, outcome: &str) {
        if std::mem::replace(&mut self.drop_warned, true) {
            return;
        }
        tracing::warn!(
            event = "dbus_message_dropped",
            reason,
            outcome,
            "a D-Bus connection dropped a message it does not accept and stays open"
        );
    }

    fn drop_oldest_droppable_deferred(&mut self) -> bool {
        let Some(position) = self
            .deferred
            .iter()
            .position(|(message, _)| droppable_while_waiting(message))
        else {
            return false;
        };
        let (message, length) = self
            .deferred
            .remove(position)
            .expect("the position came from this queue");
        self.deferred_bytes = self.deferred_bytes.saturating_sub(length);
        self.drop_while_waiting(&message);
        true
    }

    fn drop_while_waiting(&mut self, message: &Message) {
        let mut outcome = "dropped";
        if message.expects_reply() {
            outcome = if self.answer_dropped_call(Message::error_to(
                message,
                LIMITS_EXCEEDED,
                LIMITS_EXCEEDED_TEXT,
            )) {
                "answered with a refusal"
            } else {
                "dropped unanswered, because the connection's output is full"
            };
        }
        self.warn_dropped("the queue of a wait for a reply is full", outcome);
    }

    fn deferral_fits(&self, length: usize) -> bool {
        self.deferred.len() < MAX_MESSAGES_PER_RECEIVE
            && self
                .deferred_bytes
                .saturating_add(self.incoming.bytes.len())
                .saturating_add(length)
                <= MAX_MESSAGE_BYTES
    }

    /// Queues a message during a reply wait; when full, drops oldest deferred addressed calls
    /// (answered) or signals, then the incoming one, or closes the connection if only
    /// replies/broadcasts remain.
    fn defer(&mut self, message: PrivateMessage, length: usize) -> Result<()> {
        while !self.deferral_fits(length) && self.drop_oldest_droppable_deferred() {}
        if !self.deferral_fits(length) {
            if droppable_while_waiting(&message) {
                self.drop_while_waiting(&message);
                return Ok(());
            }
            bail!("the buffered D-Bus input exceeds its startup queue bound");
        }
        self.deferred.push_back((message, length));
        self.deferred_bytes += length;
        Ok(())
    }
}

fn answers(message: &Message, serial: u32) -> bool {
    matches!(message.kind, MessageKind::MethodReturn | MessageKind::Error)
        && message.reply_serial == Some(serial)
}

fn droppable_while_waiting(message: &Message) -> bool {
    match message.kind {
        MessageKind::MethodCall => true,
        MessageKind::Signal => message.destination.is_some(),
        MessageKind::MethodReturn | MessageKind::Error => false,
    }
}

fn header_bytes_kept(layout: &WireMessageLayout) -> usize {
    if layout.fields_end <= MAX_DROPPED_HEADER_BYTES {
        layout.fields_end
    } else {
        HEADER_BYTES
    }
}

/// One `\r\n`-terminated line of the handshake, which is the only part of
/// the protocol that is text.
fn read_auth_line(wire: &mut impl Read) -> Result<String> {
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        let read = wire
            .read(&mut byte)
            .context("read the message bus handshake")?;
        if read == 0 {
            bail!("the message bus closed the connection during the handshake");
        }
        line.push(byte[0]);
        if line.ends_with(b"\r\n") {
            line.truncate(line.len() - 2);
            return String::from_utf8(line)
                .context("the message bus handshake is not text")
                .map(|line| line.trim_end().to_owned());
        }
        if line.len() > 4096 {
            bail!("the message bus handshake line never ends");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compact_array_message(signature: &str, body: &[u8], big: bool) -> Vec<u8> {
        fn number(value: usize, big: bool) -> [u8; 4] {
            if big {
                (value as u32).to_be_bytes()
            } else {
                (value as u32).to_le_bytes()
            }
        }
        let mut bytes = vec![0; 16];
        bytes[..4].copy_from_slice(&[if big { b'B' } else { b'l' }, 4, 0, 1]);
        for (code, kind, text) in [
            (1, b'o', "/fixture"),
            (2, b's', "org.example.Fixture"),
            (3, b's', "Changed"),
            (8, b'g', signature),
        ] {
            while !bytes.len().is_multiple_of(8) {
                bytes.push(0);
            }
            bytes.extend_from_slice(&[code, 1, kind, 0]);
            if kind == b'g' {
                bytes.push(text.len() as u8);
            } else {
                while !bytes.len().is_multiple_of(4) {
                    bytes.push(0);
                }
                bytes.extend_from_slice(&number(text.len(), big));
            }
            bytes.extend_from_slice(text.as_bytes());
            bytes.push(0);
        }
        let header = bytes.len() - 16;
        while !bytes.len().is_multiple_of(8) {
            bytes.push(0);
        }
        bytes[4..8].copy_from_slice(&number(body.len(), big));
        bytes[8..12].copy_from_slice(&number(1, big));
        bytes[12..16].copy_from_slice(&number(header, big));
        bytes.extend_from_slice(body);
        bytes
    }
    #[test]
    fn wire_codec_values_calls_framing_refusals_and_big_endian_fixture() {
        let values = vec![
            Value::Byte(7),
            Value::Bool(true),
            Value::Int16(-3),
            Value::Uint16(9),
            Value::Int32(-70_000),
            Value::Uint32(70_000),
            Value::Int64(-5_000_000_000),
            Value::Uint64(5_000_000_000),
            Value::Double(0.5),
            Value::Str("tray".into()),
            Value::ObjectPath("/StatusNotifierItem".into()),
            Value::Signature("a{sv}".into()),
            Value::strings(["one".into(), "two".into()]),
            Value::Array {
                element: "(iiay)".into(),
                items: vec![Value::Struct(vec![
                    Value::Int32(2),
                    Value::Int32(1),
                    Value::Bytes((0..8).collect()),
                ])],
            },
            Value::Array {
                element: "{sv}".into(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("IconName".into())),
                    Box::new(Value::Variant(Box::new(Value::Str("seed".into())))),
                )],
            },
        ];
        let msg = Message::signal("/StatusNotifierWatcher", "org.example", "Everything")
            .with_body(values.clone());
        let encoded = msg.encode(11).unwrap();
        assert_eq!(
            msg.encode_private(11).unwrap().as_slice(),
            encoded.as_slice()
        );
        let (decoded, len) = Message::decode(&encoded).unwrap().unwrap();
        assert_eq!(
            (len, decoded.serial, decoded.member.as_deref()),
            (encoded.len(), 11, Some("Everything"))
        );
        assert_eq!(decoded.body, values);
        let refused = Message::signal("/invalid//path", "org.example", "Everything")
            .with_body(vec![Value::Bytes(b"synthetic private body".to_vec())]);
        assert!(!refused
            .encode_private(11)
            .err()
            .unwrap()
            .to_string()
            .contains("synthetic private body"));

        let call =
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName").with_body(vec![
                Value::Str("org.kde.StatusNotifierWatcher".into()),
                Value::Uint32(0),
            ]);
        let (dcall, _) = Message::decode(&call.encode(2).unwrap()).unwrap().unwrap();
        assert_eq!(dcall.kind, MessageKind::MethodCall);
        assert_eq!(dcall.destination.as_deref(), Some(BUS_SERVICE));
        assert_eq!(dcall.path.as_deref(), Some(BUS_PATH));
        assert!(dcall.is(BUS_INTERFACE, "RequestName"));
        assert_eq!(
            dcall.body[0].as_str(),
            Some("org.kde.StatusNotifierWatcher")
        );

        let partial = Message::signal("/a", "org.example", "Tick")
            .with_body(vec![Value::Str("x".repeat(40))])
            .encode(3)
            .unwrap();
        for l in 0..partial.len() {
            assert_eq!(Message::decode(&partial[..l]).unwrap(), None);
        }
        assert!(Message::decode(&partial).unwrap().is_some());

        let mut two = Message::signal("/a", "org.example", "First")
            .encode(1)
            .unwrap();
        two.extend_from_slice(
            &Message::signal("/b", "org.example", "Second")
                .with_body(vec![Value::Uint32(2)])
                .encode(2)
                .unwrap(),
        );
        let (m1, l1) = Message::decode(&two).unwrap().unwrap();
        let (m2, l2) = Message::decode(&two[l1..]).unwrap().unwrap();
        assert_eq!(
            (m1.member.as_deref(), m2.member.as_deref(), l1 + l2),
            (Some("First"), Some("Second"), two.len())
        );
        assert_eq!(m2.body, [Value::Uint32(2)]);

        // Hand-marshalled big-endian binary header wire fixture.
        let mut wire = vec![b'B', 4, NO_REPLY_EXPECTED, 1];
        wire.extend_from_slice(&4u32.to_be_bytes());
        wire.extend_from_slice(&7u32.to_be_bytes());
        wire.extend_from_slice(&55u32.to_be_bytes());
        let mut field = |code: u8, kind: u8, text: &str| {
            while wire.len() % 8 != 0 {
                wire.push(0);
            }
            wire.extend_from_slice(&[code, 1, kind, 0]);
            if kind == b'g' {
                wire.push(u8::try_from(text.len()).unwrap());
            } else {
                while wire.len() % 4 != 0 {
                    wire.push(0);
                }
                wire.extend_from_slice(&u32::try_from(text.len()).unwrap().to_be_bytes());
            }
            wire.extend_from_slice(text.as_bytes());
            wire.push(0);
        };
        field(1, b'o', "/a");
        field(2, b's', "o.e");
        field(3, b's', "T");
        field(8, b'g', "u");
        assert_eq!(wire.len(), 71);
        wire.push(0);
        wire.extend_from_slice(&0x0102_0304u32.to_be_bytes());
        let (be, be_len) = Message::decode(&wire).unwrap().unwrap();
        assert_eq!(
            (be_len, be.kind, be.serial, be.path.as_deref()),
            (wire.len(), MessageKind::Signal, 7, Some("/a"))
        );
        assert!(be.is("o.e", "T") && be.body == [Value::Uint32(0x0102_0304)]);

        let dict = Value::Array {
            element: "{sv}".into(),
            items: vec![
                Value::DictEntry(
                    Box::new(Value::Str("Status".into())),
                    Box::new(Value::Variant(Box::new(Value::Str("Active".into())))),
                ),
                Value::DictEntry(
                    Box::new(Value::Str("WindowId".into())),
                    Box::new(Value::Variant(Box::new(Value::Int32(4)))),
                ),
            ],
        };
        assert_eq!(dict.entry("Status").and_then(Value::as_str), Some("Active"));
        assert_eq!(dict.entry("WindowId").and_then(Value::as_i64), Some(4));
        assert_eq!(dict.entry("IconName"), None);

        let c = Message::call("org.example.Service", "/", "org.example.Face", "Act");
        assert_eq!(
            refusal(&Message::error_to(
                &c,
                "org.example.Error.Failed",
                "the tray is empty"
            )),
            "the message bus refused a call: org.example.Error.Failed: the tray is empty"
        );
        let empty_err = Message {
            body: Vec::new(),
            ..Message::error_to(&c, "org.example.Error.Failed", "")
        };
        assert_eq!(
            refusal(&empty_err),
            "the message bus refused a call: org.example.Error.Failed"
        );
        assert_eq!(
            refusal(&Message::error_to(&c, "org.example.Error.Failed", "   ")),
            "the message bus refused a call: org.example.Error.Failed"
        );
        for name in [
            "org.freedesktop.DBus.Error.AccessDenied",
            "org.example.Error.Failed",
        ] {
            let reply = Message::error_to(&c, name, "the tray is empty");
            let err = refusal_error(&reply);
            let r = err.downcast_ref::<RemoteRefusal>().unwrap();
            assert_eq!(r.name, name);
            assert_eq!(err.to_string(), super::refusal(&reply));
            assert_eq!(
                r.access_denied(),
                name == "org.freedesktop.DBus.Error.AccessDenied"
            );
        }
    }

    #[test]
    fn signatures_limits_packed_arrays_nesting_and_private_writer_growth() {
        assert!(
            outbound_message_size(MAX_OUTBOUND_MESSAGE_BYTES - 1).is_ok()
                && outbound_message_size(MAX_OUTBOUND_MESSAGE_BYTES).is_ok()
                && outbound_message_size(MAX_OUTBOUND_MESSAGE_BYTES + 1).is_err()
        );
        let large = Message::signal("/fixture", "org.example.Fixture", "Selected")
            .with_body(vec![Value::Bytes(vec![7; MAX_MESSAGE_BYTES + 1])])
            .encode(1)
            .unwrap();
        assert!(large.len() > MAX_MESSAGE_BYTES && Message::decode(&large).is_err());
        let many = Message::signal("/fixture", "org.example.Fixture", "Selected").with_body(vec![
            Value::strings((0..MAX_CONTAINER_VALUES + 1).map(|i| format!("file:///folder/{i}"))),
        ]);
        assert!(many.encode(1).is_ok());
        let mut w = Writer::default();
        assert!(
            w.write_value(&Value::Bytes(vec![0; MAX_OUTBOUND_ARRAY_BYTES + 1]))
                .is_err()
                && w.bytes.is_empty()
        );

        for big in [false, true] {
            let num = |v: usize| {
                if big {
                    (v as u32).to_be_bytes()
                } else {
                    (v as u32).to_le_bytes()
                }
            };
            let mut payload = Vec::new();
            for _ in 0..31 {
                payload.extend_from_slice(&num(MAX_CONTAINER_VALUES));
                payload.resize(payload.len() + MAX_CONTAINER_VALUES, 42);
            }
            let mut body = num(payload.len()).to_vec();
            body.extend_from_slice(&payload);
            let (dec, _) = Message::decode(&compact_array_message("aay", &body, big))
                .unwrap()
                .unwrap();
            let arrays = dec.body[0].as_array().unwrap();
            assert_eq!(arrays.len(), 31);
            assert!(arrays
                .iter()
                .all(|a| matches!(a, Value::Bytes(b) if b.len() == MAX_CONTAINER_VALUES)));
            for length in [MAX_CONTAINER_VALUES + 1, 512 * 512 * 4, 1024 * 1024 * 4] {
                let mut b = num(length).to_vec();
                b.resize(b.len() + length, 37);
                assert_eq!(
                    Message::decode(&compact_array_message("ay", &b, big))
                        .unwrap()
                        .unwrap()
                        .0
                        .body,
                    vec![Value::Bytes(vec![37; length])]
                );
            }
            let mut too_large = num(MAX_MESSAGE_BYTES).to_vec();
            too_large.resize(too_large.len() + MAX_MESSAGE_BYTES, 0);
            assert!(Message::decode(&compact_array_message("ay", &too_large, big)).is_err());
            for (sig, width) in [("aan", 2), ("aai", 4)] {
                let mut p = Vec::new();
                for count in [MAX_CONTAINER_VALUES, MAX_CONTAINER_VALUES - 3] {
                    p.extend_from_slice(&num(count * width));
                    p.resize(p.len() + count * width, 0);
                }
                let mut b = num(p.len()).to_vec();
                b.extend_from_slice(&p);
                assert!(Message::decode(&compact_array_message(sig, &b, big))
                    .unwrap_err()
                    .to_string()
                    .contains("decoded-value limit"));
            }
        }
        let nested_arr = Value::Array {
            element: "ai".into(),
            items: (0..2)
                .map(|_| Value::Array {
                    element: "i".into(),
                    items: vec![Value::Int32(0); MAX_CONTAINER_VALUES],
                })
                .collect(),
        };
        assert!(Message::decode(
            &Message::signal("/fixture", "org.example.Fixture", "Changed")
                .with_body(vec![nested_arr])
                .encode(1)
                .unwrap()
        )
        .unwrap_err()
        .to_string()
        .contains("decoded-value limit"));
        let pixmaps = Value::Array {
            element: "(iiay)".into(),
            items: [16, 32, 64, 128, 256, 512, 1024]
                .into_iter()
                .map(|e| {
                    Value::Struct(vec![
                        Value::Int32(e),
                        Value::Int32(e),
                        Value::Bytes(vec![0; e as usize * e as usize * 4]),
                    ])
                })
                .collect(),
        };
        let pix_msg =
            Message::signal("/fixture", "org.example.Fixture", "Changed").with_body(vec![
                Value::Array {
                    element: "{sv}".into(),
                    items: vec![Value::DictEntry(
                        Box::new(Value::Str("IconPixmap".into())),
                        Box::new(Value::Variant(Box::new(pixmaps))),
                    )],
                },
            ]);
        assert_eq!(
            Message::decode(&pix_msg.encode(1).unwrap())
                .unwrap()
                .unwrap()
                .0
                .body,
            pix_msg.body
        );

        let two_half = Message::signal("/fixture", "org.example.Fixture", "Changed")
            .with_body(vec![Value::Array {
                element: "ay".into(),
                items: vec![Value::Bytes(vec![0; MAX_MESSAGE_BYTES / 2]); 2],
            }])
            .encode(1)
            .unwrap();
        assert!(Message::decode(&two_half).is_err());
        let wide = Message::signal("/fixture", "org.example.Fixture", "Changed")
            .with_body(vec![Value::Array {
                element: "u".into(),
                items: vec![Value::Uint32(0); MAX_CONTAINER_VALUES + 1],
            }])
            .encode(1)
            .unwrap();
        assert!(Message::decode(&wide)
            .unwrap_err()
            .to_string()
            .contains("element-count limit"));

        for (sig, expected) in [
            ("", &[][..]),
            ("ss", &["s", "s"][..]),
            ("a{sv}", &["a{sv}"][..]),
            ("a(iiay)s", &["a(iiay)", "s"][..]),
            ("(y(bv))", &["(y(bv))"][..]),
        ] {
            assert_eq!(split_signature(sig).unwrap(), expected);
        }
        for refused in [
            "a",
            "(s",
            "{sv}",
            "{sv}s}",
            "s)",
            "{s}",
            "()",
            "z",
            "a{s}",
            "a{vs}",
            "a{(s)s}",
            &format!("{}u", "a".repeat(33)),
            &format!("{}u{}", "(".repeat(33), ")".repeat(33)),
        ] {
            assert!(split_signature(refused).is_err(), "{refused:?}");
        }
        assert!(Reader::new(b"a\0b\0", false).read_text(3).is_err());

        let mut nested = Value::Byte(1);
        for _ in 0..=MAX_VALUE_NESTING {
            nested = Value::Variant(Box::new(nested));
        }
        assert!(Message::decode(
            &Message::signal("/a", "org.example", "Nested")
                .with_body(vec![nested])
                .encode(1)
                .unwrap()
        )
        .is_err());

        let mut bad_len = Message::signal("/a", "org.example", "Tick")
            .encode(1)
            .unwrap();
        bad_len[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Message::decode(&bad_len).is_err());

        let mut pw = Writer {
            bytes: vec![0x5a; 7],
            private: true,
        };
        for ext in [1, 17, 257, 4097] {
            let (before, old_ptr) = (pw.bytes.clone(), pw.bytes.as_ptr());
            let retired = pw.grow_private(pw.bytes.capacity().checked_add(ext).unwrap());
            assert_eq!(retired.as_ptr(), old_ptr);
            assert_ne!(pw.bytes.as_ptr(), old_ptr);
            assert!(retired.iter().all(|b| *b == 0) && pw.bytes == before);
            let fill = pw.bytes.capacity() - pw.bytes.len();
            pw.extend(&vec![0x6b; fill]);
            pw.write_u8(0x7c);
            assert_eq!(pw.bytes.last(), Some(&0x7c));
        }
    }

    #[test]
    fn malformed_headers_and_unix_fd_validation_never_panic_or_leak_fds() {
        let mut msg = Message::signal("/a", "org.example", "Descriptor");
        assert_eq!(msg.unix_fd_count(), 0);
        let handle = msg
            .attach_unix_fd(OwnedFd::from(tempfile::tempfile().unwrap()))
            .unwrap();
        assert_eq!(msg.unix_fd_count(), 1);
        msg.body.push(handle);
        assert!(Message::decode(&msg.encode(1).unwrap()).is_err());
        assert!(Message::signal("/a", "org.example", "Descriptor")
            .with_body(vec![Value::UnixFd(0)])
            .encode(1)
            .is_err());

        let mut counted = Message::signal("/a", "org.example", "Count");
        counted
            .attach_unix_fd(std::fs::File::open("/").unwrap().into())
            .unwrap();
        assert_eq!((counted.unix_fd_count(), counted.unix_fd_count()), (1, 1));
        drop(counted);
        let (sent, mut peer) = UnixStream::pair().unwrap();
        let no_fd = Message::signal("/a", "org.example", "NoDescriptor")
            .encode(1)
            .unwrap();
        assert!(
            Message::decode_with_unix_fds(&no_fd, vec![UnixFd::new(OwnedFd::from(sent))]).is_err()
        );
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);

        let (mut conn, _bus) = pair_socket_connection();
        let (sent2, mut peer2) = UnixStream::pair().unwrap();
        conn.incoming.bytes = no_fd;
        conn.incoming_descriptors = VecDeque::from([IncomingDescriptors {
            offset: 0,
            unix_fds: vec![UnixFd::new(OwnedFd::from(sent2))],
            truncated: false,
        }]);
        // A descriptor table the message does not declare drops that one
        // message and closes its descriptors; the connection stays open.
        assert!(conn.receive().unwrap().is_empty() && !conn.is_closed());
        assert_eq!(peer2.read(&mut [0; 1]).unwrap(), 0);

        let encoded = Message::signal("/org/example/Test", "org.example.Test", "Changed")
            .with_body(vec![Value::Array {
                element: "{sv}".into(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("answer".into())),
                    Box::new(Value::Variant(Box::new(Value::Uint32(42)))),
                )],
            }])
            .encode(7)
            .unwrap();
        for end in 0..encoded.len() {
            assert!(std::panic::catch_unwind(|| Message::decode(&encoded[..end])).is_ok());
        }
        let mut state = 0x9e37_79b9_u32;
        for _ in 0..2_000 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let mut changed = encoded.clone();
            let idx = usize::try_from(state).unwrap() % changed.len();
            changed[idx] ^= (state >> 24) as u8 | 1;
            assert!(std::panic::catch_unwind(|| Message::decode(&changed)).is_ok());
        }
        let mut serial_zero = encoded;
        serial_zero[8..12].fill(0);
        assert!(Message::decode(&serial_zero).is_err());
        assert!(Message::signal("not/a/path", "org.example.Test", "Changed")
            .encode(1)
            .is_err());
    }

    #[test]
    fn connection_backpressure_batching_wakes_eof_and_reply_ordering() {
        use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
        use std::os::fd::AsFd;

        // Backpressure resume without truncation.
        let (stream, mut peer) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        let size: libc::c_int = 4096;
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    (&raw const size).cast(),
                    std::mem::size_of_val(&size) as libc::socklen_t,
                )
            },
            0
        );
        let mut conn = pair_connection(stream);
        let big_msg = Message::signal("/fixture", "org.example.Fixture", "Selected")
            .with_body(vec![Value::Bytes(vec![23; MAX_MESSAGE_BYTES + 1])]);
        let expected = big_msg.encode(1).unwrap();
        conn.send(big_msg).unwrap();
        conn.flush().unwrap();
        assert!(
            conn.outgoing[0].position > 0
                && conn.outgoing[0].position < conn.outgoing[0].bytes.len()
        );
        let reader = std::thread::spawn(move || {
            let mut out = Vec::new();
            peer.read_to_end(&mut out).unwrap();
            out
        });
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
        while !conn.outgoing.is_empty() {
            conn.flush().unwrap();
            if !conn.outgoing.is_empty() {
                assert!(seeddesk_wait::ready(
                    &conn.stream,
                    seeddesk_wait::Interest::Writable,
                    &|| seeddesk_test_seal::hang_guard::remaining(guard)
                )
                .unwrap());
            }
        }
        drop(conn);
        assert_eq!(reader.join().unwrap(), expected);

        // Output queue bound and receive batch bound.
        let (mut qconn, _other) = pair_socket_connection();
        qconn.outgoing.push_back(OutgoingMessage {
            bytes: crate::authentication::PrivateBytes(vec![0; MAX_OUTBOUND_MESSAGE_BYTES]),
            position: 0,
            unix_fds: Vec::new(),
            descriptors_sent: false,
        });
        assert!(qconn
            .send(Message::signal("/a", "org.example", "Tick"))
            .is_err());
        assert_eq!(
            (qconn.outgoing.len(), qconn.outgoing[0].bytes.len()),
            (1, MAX_OUTBOUND_MESSAGE_BYTES)
        );

        let (mut bconn, _other) = pair_socket_connection();
        for serial in 1..=u32::try_from(MAX_MESSAGES_PER_RECEIVE + 1).unwrap() {
            bconn.incoming.bytes.extend(
                Message::signal("/a", "org.example", "Tick")
                    .encode(serial)
                    .unwrap(),
            );
        }
        assert_eq!(bconn.receive().unwrap().len(), MAX_MESSAGES_PER_RECEIVE);
        assert!(bconn.has_buffered_message());
        assert_eq!(bconn.receive().unwrap().len(), 1);
        assert!(!bconn.has_buffered_message());

        // Startup reply preserves surrounding messages in arrival order.
        let (mut oconn, mut obus) = pair_socket_connection();
        let svc_call = |m: &str| {
            Message::call(
                "org.example.Service",
                "/org/example/Service",
                "org.example.Service",
                m,
            )
        };
        let mut r41 = Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName");
        r41.serial = 41;
        let mut r42 = Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner");
        r42.serial = 42;
        let mut packet = svc_call("Before").encode(80).unwrap();
        packet.extend(
            Message::reply_to(&r41, vec![Value::Uint32(1)])
                .encode(81)
                .unwrap(),
        );
        packet.extend(svc_call("After").encode(82).unwrap());
        packet.extend(
            Message::reply_to(&r42, vec![Value::Str(":1.2".into())])
                .encode(83)
                .unwrap(),
        );
        obus.write_all(&packet).unwrap();
        assert_eq!(oconn.await_reply(41).unwrap().body, [Value::Uint32(1)]);
        assert_eq!(
            oconn.await_reply(42).unwrap().body,
            [Value::Str(":1.2".into())]
        );
        let members: Vec<_> = oconn
            .receive()
            .unwrap()
            .into_iter()
            .map(|m| m.member)
            .collect();
        assert_eq!(members, [Some("Before".into()), Some("After".into())]);
        assert!(!oconn.has_buffered_message());

        // External wake, hangup, and buffered messages.
        let (mut wconn, mut wbus) = pair_socket_connection();
        let (mut wake, mut signal) = UnixStream::pair().unwrap();
        let (idle, _idle_sig) = UnixStream::pair().unwrap();
        signal.write_all(b"wake").unwrap();
        wconn.wait_with_wakes(None, &[idle.as_fd(), wake.as_fd()]);
        let mut bytes = [0; 4];
        wake.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"wake");
        assert!(wconn.receive().unwrap().is_empty());
        wbus.write_all(
            &Message::signal("/a", "org.example", "Tick")
                .encode(1)
                .unwrap(),
        )
        .unwrap();
        wconn.wait_with_wake(None, wake.as_fd());
        assert_eq!(wconn.receive().unwrap()[0].member.as_deref(), Some("Tick"));

        let (mut hconn, hbus) = pair_socket_connection();
        let (hwake, hsig) = UnixStream::pair().unwrap();
        drop(hsig);
        hconn.wait_with_wake(None, hwake.as_fd());
        let (hwake2, _hsig2) = UnixStream::pair().unwrap();
        drop(hbus);
        hconn.wait_with_wake(None, hwake2.as_fd());
        assert!(hconn.receive().unwrap_err().is::<ConnectionClosed>());

        let (mut dconn, _dbus) = pair_socket_connection();
        let (dwake, _dsig) = UnixStream::pair().unwrap();
        let dmsg = Message::signal("/a", "org.example", "Buffered");
        let dlen = dmsg.encode(1).unwrap().len();
        dconn.defer(dmsg.into(), dlen).unwrap();
        assert_eq!(dconn.deferred_bytes, dlen);
        dconn.wait_with_wake(None, dwake.as_fd());
        assert_eq!(
            dconn.receive().unwrap()[0].member.as_deref(),
            Some("Buffered")
        );
        assert_eq!(dconn.deferred_bytes, 0);

        // Clean EOF, reply before EOF, and partial frame EOF.
        let (mut econn, mut ebus) = pair_socket_connection();
        for s in [1, 2] {
            ebus.write_all(
                &Message::signal("/a", "org.example", "Tick")
                    .encode(s)
                    .unwrap(),
            )
            .unwrap();
        }
        ebus.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(
            econn
                .receive()
                .unwrap()
                .iter()
                .map(|m| m.serial)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert!(
            !econn.is_closed()
                && econn.receive().unwrap_err().is::<ConnectionClosed>()
                && econn.is_closed()
        );

        let (mut rconn, mut rbus) = pair_socket_connection();
        let mut call = Message::call("org.example.Disks", "/", "org.example.Disk", "Unmount");
        call.serial = 7;
        rbus.write_all(
            &Message::reply_to(&call, vec![Value::Str("done".into())])
                .encode(90)
                .unwrap(),
        )
        .unwrap();
        rbus.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(
            rconn.await_reply(7).unwrap().body,
            vec![Value::Str("done".into())]
        );
        assert!(rconn.receive().unwrap_err().is::<ConnectionClosed>());

        let (mut pconn, mut pbus) = pair_socket_connection();
        let wire = Message::signal("/a", "org.example", "Tick")
            .encode(1)
            .unwrap();
        pbus.write_all(&wire).unwrap();
        pbus.write_all(&wire[..HEADER_BYTES - 1]).unwrap();
        pbus.shutdown(std::net::Shutdown::Write).unwrap();
        assert!(pconn
            .receive()
            .unwrap_err()
            .to_string()
            .contains("incomplete message"));

        // Unbounded await_reply_however_long, deadline observation, refusal, and bus close.
        let (mut lconn, mut lbus) = pair_socket_connection();
        let patience = crate::clock::patience::observe();
        lbus.write_all(
            &Message::reply_to(&call, vec![Value::Str("done".into())])
                .encode(90)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            lconn.await_reply_however_long(7).unwrap().body,
            vec![Value::Str("done".into())]
        );
        assert_eq!(patience.given(BUS_REPLY), []);
        let mut ord = Message::call("org.example.Disks", "/", "org.example.Disk", "Status");
        ord.serial = 9;
        lbus.write_all(&Message::reply_to(&ord, Vec::new()).encode(92).unwrap())
            .unwrap();
        lconn.await_reply(9).unwrap();
        assert_eq!(patience.given(BUS_REPLY), [AUTH_TIMEOUT]);
        let mut ref_call = Message::call("org.example.Disks", "/", "org.example.Disk", "PowerOff");
        ref_call.serial = 8;
        lbus.write_all(
            &Message::error_to(&ref_call, "org.example.Error.Busy", "Device is mounted")
                .encode(91)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            lconn.await_reply_however_long(8).unwrap_err().to_string(),
            "the message bus refused a call: org.example.Error.Busy: Device is mounted"
        );

        let (mut cconn, cbus) = pair_socket_connection();
        let closing = std::thread::spawn(move || drop(cbus));
        assert!(
            format!("{:#}", cconn.await_reply_however_long(3).unwrap_err())
                .contains("closed the connection")
        );
        closing.join().unwrap();
        assert!(
            cconn.is_closed()
                && format!("{:#}", cconn.await_reply_however_long(4).unwrap_err())
                    .contains("closed the connection")
        );

        // Bound-but-unlistening socket and backlog timeout.
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("bus");
        let bound = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        net::bind(&bound, &SocketAddrUnix::new(&sock_path).unwrap()).unwrap();
        assert!(
            sock_path.exists()
                && UnixStream::connect(&sock_path).unwrap_err().kind()
                    == ErrorKind::ConnectionRefused
        );
        net::listen(&bound, 1).unwrap();
        assert!(Connection::wait_until_listening(&sock_path));
        let full_path = dir.path().join("full");
        let full = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        net::bind(&full, &SocketAddrUnix::new(&full_path).unwrap()).unwrap();
        net::listen(&full, 0).unwrap();
        let _queued =
            crate::unix_socket::connect_with_timeout(&full_path, Duration::from_millis(100))
                .unwrap();
        let started = seeddesk_test_seal::hang_guard::now();
        let err = crate::unix_socket::connect_with_timeout(&full_path, Duration::from_millis(100))
            .unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
                && seeddesk_test_seal::hang_guard::since(started) < Duration::from_secs(2)
        );
    }

    #[track_caller]
    fn pair_connection(stream: UnixStream) -> Connection {
        stream.set_nonblocking(true).unwrap();
        Connection {
            stream,
            incoming: Writer {
                private: true,
                bytes: Vec::new(),
            },
            incoming_descriptors: VecDeque::new(),
            deferred: VecDeque::new(),
            deferred_bytes: 0,
            draining: None,
            drop_warned: false,
            outgoing: VecDeque::new(),
            next_serial: 1,
            closed: false,
            peer_driver: false,
            unique_name: ":1.1".to_owned(),
        }
    }

    #[track_caller]
    fn pair_socket_connection() -> (Connection, UnixStream) {
        let (stream, peer) = UnixStream::pair().unwrap();
        (pair_connection(stream), peer)
    }

    struct TestSessionBus {
        _directory: tempfile::TempDir,
        _clock: Option<&'static crate::clock::harness::HarnessClock>,
        socket: PathBuf,
        uid: u32,
        daemon: std::process::Child,
    }

    impl Drop for TestSessionBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    impl TestSessionBus {
        #[track_caller]
        fn start(clocked: bool) -> Self {
            use std::process::{Command, Stdio};
            let directory = tempfile::tempdir().unwrap();
            let clock =
                clocked.then(|| crate::clock::harness::HarnessClock::install(directory.path()));
            let socket = directory.path().join(TEST_SESSION_BUS_SOCKET_NAME);
            let daemon = Command::new("/usr/bin/dbus-daemon")
                .args([
                    "--session",
                    "--nofork",
                    "--nopidfile",
                    &format!("--address=unix:path={}", socket.display()),
                ])
                .env("XDG_RUNTIME_DIR", directory.path())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            assert!(Connection::wait_until_listening(&socket));
            let uid = unsafe { libc::getuid() };
            Self {
                _directory: directory,
                _clock: clock,
                socket,
                uid,
                daemon,
            }
        }

        #[track_caller]
        fn open(&self) -> Connection {
            Connection::open(&self.socket, self.uid).unwrap()
        }
    }

    #[track_caller]
    fn request_name(connection: &mut Connection, name: &str) {
        let serial = connection
            .send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                    .with_body(vec![Value::Str(name.to_owned()), Value::Uint32(0)]),
            )
            .unwrap();
        assert_eq!(
            connection.await_reply(serial).unwrap().body,
            vec![Value::Uint32(1)]
        );
    }

    #[test]
    fn joining_a_bus_costs_the_exchange_rather_than_a_timeout() {
        let bus = TestSessionBus::start(true);
        let mut connection = bus.open();
        assert!(connection.unique_name.starts_with(':'));
        request_name(&mut connection, "org.kde.StatusNotifierWatcher");
        let serial = connection
            .send(Message::call(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "ListNames",
            ))
            .unwrap();
        let reply = connection.await_reply(serial).unwrap();
        let names: Vec<_> = reply.body[0]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(names.contains(&"org.kde.StatusNotifierWatcher"));
    }

    #[test]
    fn a_real_bus_keeps_one_unix_fd_with_the_message_that_declares_it() {
        use std::{
            fs::File,
            io::{Seek, SeekFrom},
        };
        let bus = TestSessionBus::start(false);
        let mut service = bus.open();
        request_name(&mut service, "org.example.DescriptorService");
        let mut source = tempfile::tempfile().unwrap();
        source.write_all(b"pipewire remote").unwrap();
        source.seek(SeekFrom::Start(0)).unwrap();
        let mut call = Message::call(
            "org.example.DescriptorService",
            "/org/example/Descriptor",
            "org.example.Descriptor",
            "Take",
        );
        let handle = call.attach_unix_fd(OwnedFd::from(source)).unwrap();
        call.body.push(handle);
        let mut client = bus.open();
        client
            .send(Message::call(
                "org.example.DescriptorService",
                "/org/example/Descriptor",
                "org.example.Descriptor",
                "Before",
            ))
            .unwrap();
        client.send(call).unwrap();
        client.flush().unwrap();

        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        let mut saw_before = false;
        let received = 'received: loop {
            for message in service.receive().unwrap() {
                if message.is("org.example.Descriptor", "Before") {
                    assert!(message.unix_fds.is_empty());
                    saw_before = true;
                } else if message.is("org.example.Descriptor", "Take") {
                    assert!(saw_before);
                    break 'received message;
                }
            }
            assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
            service.wait(seeddesk_test_seal::hang_guard::remaining(deadline));
        };
        let Some(Value::UnixFd(index)) = received.body.first() else {
            panic!("expected UnixFd")
        };
        let descriptor = received.unix_fd(*index).unwrap();
        assert_ne!(
            unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        let mut contents = String::new();
        File::from(descriptor)
            .read_to_string(&mut contents)
            .unwrap();
        assert_eq!(contents, "pipewire remote");
    }

    #[test]
    fn under_the_harness_a_bus_slow_to_answer_the_handshake_is_joined() {
        seeddesk_test_seal::seal_test!();
        let directory = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(directory.path());
        let socket = directory.path().join("bus");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let bus = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(&stream);
            let mut line = Vec::new();
            std::io::BufRead::read_until(&mut reader, b'\n', &mut line).unwrap();
            assert!(line.starts_with(b"\0AUTH EXTERNAL "));
            clock.advance(AUTH_TIMEOUT + Duration::from_secs(3600));
            let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(120));
            assert!(clock.still_waiting(BUS_HANDSHAKE, &|| {
                seeddesk_test_seal::hang_guard::remaining(guard)
            }));
            (&stream).write_all(b"OK 0123456789abcdef\r\n").unwrap();
            line.clear();
            std::io::BufRead::read_until(&mut reader, b'\n', &mut line).unwrap();
            assert_eq!(line, b"NEGOTIATE_UNIX_FD\r\n");
            (&stream).write_all(b"AGREE_UNIX_FD\r\n").unwrap();
            line.clear();
            std::io::BufRead::read_until(&mut reader, b'\n', &mut line).unwrap();
            assert_eq!(line, b"BEGIN\r\n");
            let mut incoming = Vec::new();
            let hello = loop {
                let mut chunk = [0_u8; 4096];
                let read = std::io::Read::read(&mut reader, &mut chunk).unwrap();
                assert_ne!(read, 0);
                incoming.extend_from_slice(&chunk[..read]);
                if let Some((message, _)) = Message::decode(&incoming).unwrap() {
                    break message;
                }
            };
            assert!(hello.is(BUS_INTERFACE, "Hello"));
            (&stream)
                .write_all(
                    &Message::reply_to(&hello, vec![Value::Str(":1.42".into())])
                        .encode(1)
                        .unwrap(),
                )
                .unwrap();
            stream
        });
        let connection = Connection::open(&socket, unsafe { libc::getuid() }).unwrap();
        assert_eq!(connection.unique_name, ":1.42");
        drop(bus.join().unwrap());
        assert!(crate::clock::harness::watchdog_report().contains("dbus.handshake"));
    }

    /// A message this reader refuses costs only that message: the connection
    /// stays open, a dropped reply reaches its caller as a refusal, and a
    /// dropped call is answered.
    mod refusals {
        use super::*;

        const OWN_NAME: &str = ":1.1";
        const ANSWERED: u32 = 41;

        fn harness_clock() -> tempfile::TempDir {
            let directory = tempfile::tempdir().unwrap();
            crate::clock::harness::HarnessClock::install(directory.path());
            directory
        }

        fn small(serial: u32) -> Vec<u8> {
            Message::signal("/a", "org.example", "Small")
                .encode(serial)
                .unwrap()
        }

        fn is_small(message: &Message) -> bool {
            message.member.as_deref() == Some("Small")
        }

        fn addressed_signal(serial: u32) -> Vec<u8> {
            let mut signal = Message::signal("/a", "org.example", "Addressed");
            signal.destination = Some(OWN_NAME.into());
            signal.encode(serial).unwrap()
        }

        fn broadcast(serial: u32) -> Vec<u8> {
            Message::signal("/a", "org.example", "Broadcast")
                .encode(serial)
                .unwrap()
        }

        fn own_call() -> Message {
            Message::call(OWN_NAME, "/a", "org.example", "Call")
        }

        fn call(serial: u32) -> Vec<u8> {
            own_call().encode(serial).unwrap()
        }

        fn asked(serial: u32) -> Message {
            let mut call = Message::call("org.example", "/", "org.example", "Ask");
            call.serial = serial;
            call
        }

        fn reply(answered: u32, serial: u32) -> Vec<u8> {
            Message::reply_to(&asked(answered), vec![Value::Str("answer".into())])
                .encode(serial)
                .unwrap()
        }

        /// `message` with a `u` body of zero retyped as `h`: a descriptor
        /// number with no descriptor behind it, which a bus forwards.
        fn with_unbacked_descriptor(message: Message, serial: u32) -> Vec<u8> {
            let mut bytes = message
                .with_body(vec![Value::Uint32(0)])
                .encode(serial)
                .unwrap();
            let field = [8, 1, b'g', 0, 1, b'u', 0];
            let at = bytes
                .windows(field.len())
                .position(|window| window == field)
                .unwrap();
            bytes[at + 5] = b'h';
            bytes
        }

        fn is_limits_refusal(message: &Message, answered: u32) -> bool {
            message.kind == MessageKind::Error
                && message.error_name.as_deref() == Some(LIMITS_EXCEEDED)
                && message.reply_serial == Some(answered)
                && message.body == [Value::Str(LIMITS_EXCEEDED_TEXT.into())]
        }

        /// Collects what `receive` yields until `done` holds, waiting on the
        /// connection only while nothing whole is buffered.
        fn collect_until(
            connection: &mut Connection,
            done: impl Fn(&[Message]) -> bool,
        ) -> Vec<Message> {
            let mut received = Vec::new();
            while !done(&received) {
                assert!(!connection.is_closed());
                if !connection.has_buffered_message() {
                    connection.wait(None);
                }
                received.extend(connection.receive().unwrap());
            }
            received
        }

        fn answers_at_peer(connection: &mut Connection, peer: &mut UnixStream) -> Vec<Message> {
            connection.flush().unwrap();
            assert!(!connection.wants_write());
            peer.set_nonblocking(true).unwrap();
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 65536];
            loop {
                match peer.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => bytes.extend_from_slice(&chunk[..read]),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) => panic!("{error}"),
                }
            }
            peer.set_nonblocking(false).unwrap();
            let mut messages = Vec::new();
            let mut at = 0;
            while at < bytes.len() {
                let (message, length) = Message::decode(&bytes[at..]).unwrap().unwrap();
                messages.push(message);
                at += length;
            }
            messages
        }

        fn write_from_thread(
            mut peer: UnixStream,
            packets: Vec<Vec<u8>>,
        ) -> std::thread::JoinHandle<UnixStream> {
            std::thread::spawn(move || {
                for packet in packets {
                    peer.write_all(&packet).unwrap();
                }
                peer
            })
        }

        fn send_with_descriptors(socket: &UnixStream, bytes: &[u8], descriptors: &[UnixStream]) {
            let mut control = vec![0u8; descriptor_control_space(descriptors.len())];
            let mut iovec = libc::iovec {
                iov_base: bytes.as_ptr().cast_mut().cast(),
                iov_len: bytes.len(),
            };
            // SAFETY: every pointer refers to storage live through sendmsg,
            // and `control` holds exactly this descriptor table.
            let written = unsafe {
                let mut header: libc::msghdr = std::mem::zeroed();
                header.msg_iov = &mut iovec;
                header.msg_iovlen = 1;
                header.msg_control = control.as_mut_ptr().cast();
                header.msg_controllen = control.len();
                let control_header = libc::CMSG_FIRSTHDR(&header);
                (*control_header).cmsg_level = libc::SOL_SOCKET;
                (*control_header).cmsg_type = libc::SCM_RIGHTS;
                (*control_header).cmsg_len = libc::CMSG_LEN(
                    u32::try_from(descriptors.len() * std::mem::size_of::<RawFd>()).unwrap(),
                ) as usize;
                let data = libc::CMSG_DATA(control_header).cast::<RawFd>();
                for (index, descriptor) in descriptors.iter().enumerate() {
                    data.add(index).write(descriptor.as_raw_fd());
                }
                libc::sendmsg(socket.as_raw_fd(), &header, libc::MSG_NOSIGNAL)
            };
            assert_eq!(usize::try_from(written).unwrap(), bytes.len());
        }

        #[test]
        fn a_refused_message_is_dropped_and_the_connection_stays_open() {
            let oversized = Message::signal("/a", "org.example", "Big")
                .with_body(vec![Value::Bytes(vec![7; 9 << 20])])
                .encode(1)
                .unwrap();
            let too_many = Message::signal("/a", "org.example", "Many")
                .with_body(vec![Value::Array {
                    element: "u".into(),
                    items: vec![Value::Uint32(0); MAX_CONTAINER_VALUES + 1],
                }])
                .encode(1)
                .unwrap();
            let unbacked =
                with_unbacked_descriptor(Message::signal("/a", "org.example", "Descriptor"), 1);
            for refused in [oversized, too_many, unbacked] {
                let (mut connection, peer) = pair_socket_connection();
                let writer = write_from_thread(peer, vec![refused, small(2)]);
                let received = collect_until(&mut connection, |got| got.iter().any(is_small));
                assert_eq!(received.len(), 1);
                assert!(!connection.is_closed());
                drop(writer.join().unwrap());
            }
        }

        #[test]
        fn a_broken_frame_closes_the_connection_with_a_protocol_error() {
            // An unknown byte order and an unknown protocol version each leave
            // the reader unable to tell where the next message starts.
            for (offset, value) in [(0, 0), (3, 2)] {
                let (mut connection, peer) = pair_socket_connection();
                let mut broken = small(1);
                broken[offset] = value;
                (&peer).write_all(&broken).unwrap();
                let error = connection.receive().unwrap_err();
                assert!(error.is::<ProtocolError>(), "{error:#}");
                assert!(connection.is_closed());
            }
        }

        #[test]
        fn a_truncated_descriptor_table_drops_its_message_and_closes_every_descriptor() {
            let (mut connection, peer) = pair_socket_connection();
            let (mut sent, mut kept) = (Vec::new(), Vec::new());
            for _ in 0..=MAX_UNIX_FDS {
                let (sent_end, kept_end) = UnixStream::pair().unwrap();
                sent.push(sent_end);
                kept.push(kept_end);
            }
            let crowded = Message::signal("/a", "org.example", "Crowded")
                .encode(1)
                .unwrap();
            send_with_descriptors(&peer, &crowded, &sent);
            drop(sent);
            (&peer).write_all(&small(2)).unwrap();
            let received = collect_until(&mut connection, |got| got.iter().any(is_small));
            assert_eq!(received.len(), 1);
            assert!(!connection.is_closed());
            for end in &mut kept {
                end.set_nonblocking(true).unwrap();
                assert_eq!(end.read(&mut [0; 1]).unwrap(), 0);
            }
        }

        #[test]
        fn a_dropped_reply_reaches_its_caller_as_a_limits_refusal() {
            seeddesk_test_seal::seal_test!();
            let _clock = harness_clock();
            let mut oversized =
                Message::reply_to(&asked(ANSWERED), vec![Value::Bytes(vec![7; 9 << 20])]);
            oversized.sender = Some(":1.9".into());
            oversized.destination = Some(OWN_NAME.into());
            let oversized = oversized.encode_message(5, false, true).unwrap();

            let (mut connection, peer) = pair_socket_connection();
            let writer = write_from_thread(peer, vec![oversized.clone()]);
            let received = collect_until(&mut connection, |got| !got.is_empty());
            assert!(
                matches!(received.as_slice(), [stand_in] if is_limits_refusal(stand_in, ANSWERED)
                    && stand_in.sender.as_deref() == Some(":1.9")
                    && stand_in.destination.as_deref() == Some(OWN_NAME))
            );
            drop(writer.join().unwrap());

            let (mut connection, peer) = pair_socket_connection();
            let writer = write_from_thread(peer, vec![oversized]);
            let refusal = connection.await_reply(ANSWERED).unwrap_err();
            assert_eq!(
                refusal.downcast_ref::<RemoteRefusal>().unwrap().name,
                LIMITS_EXCEEDED
            );
            assert!(!connection.is_closed());
            drop(writer.join().unwrap());

            // The error name (field 4) precedes the reply serial (field 5), so
            // a refused field ahead of it still yields the stand-in.
            let (mut connection, mut peer) = pair_socket_connection();
            let mut refused = Message::error_to(&asked(ANSWERED), "org.example.Refused", "no")
                .encode(5)
                .unwrap();
            let name = refused
                .windows(b"org.example.Refused".len())
                .position(|window| window == b"org.example.Refused")
                .unwrap();
            refused[name] = 0xff;
            peer.write_all(&refused).unwrap();
            let refusal = connection.await_reply(ANSWERED).unwrap_err();
            assert_eq!(
                refusal.downcast_ref::<RemoteRefusal>().unwrap().name,
                LIMITS_EXCEEDED
            );
        }

        #[test]
        fn a_wait_for_a_reply_drops_only_calls_and_addressed_signals() {
            seeddesk_test_seal::seal_test!();
            let _clock = harness_clock();
            type Flood = fn(u32) -> Vec<u8>;
            let floods: [(Flood, bool); 3] =
                [(addressed_signal, true), (call, true), (broadcast, false)];
            for (flood, survives) in floods {
                let (mut connection, mut peer) = pair_socket_connection();
                for serial in 1..=129 {
                    peer.write_all(&flood(serial)).unwrap();
                }
                peer.write_all(&reply(ANSWERED, 500)).unwrap();
                assert_eq!(connection.await_reply(ANSWERED).is_ok(), survives);
                assert_eq!(connection.is_closed(), !survives);
            }

            let (mut connection, mut peer) = pair_socket_connection();
            peer.write_all(&broadcast(1)).unwrap();
            for serial in 2..=129 {
                peer.write_all(&addressed_signal(serial)).unwrap();
            }
            for serial in 130..=257 {
                peer.write_all(&call(serial)).unwrap();
            }
            peer.write_all(&reply(ANSWERED, 300)).unwrap();
            assert_eq!(
                connection.await_reply(ANSWERED).unwrap().body,
                [Value::Str("answer".into())]
            );
            let yielded = connection.receive().unwrap();
            assert!(yielded
                .iter()
                .any(|message| message.serial == 1 && message.destination.is_none()));
            let answers = answers_at_peer(&mut connection, &mut peer);
            assert!(answers
                .iter()
                .all(|answer| answer
                    .reply_serial
                    .is_some_and(
                        |serial| is_limits_refusal(answer, serial) && (130..=257).contains(&serial)
                    )));
            for serial in 130..=257 {
                let answered = answers
                    .iter()
                    .filter(|answer| answer.reply_serial == Some(serial))
                    .count();
                let kept = yielded
                    .iter()
                    .filter(|message| {
                        message.kind == MessageKind::MethodCall && message.serial == serial
                    })
                    .count();
                assert_eq!(answered + kept, 1, "call {serial}");
            }

            // A deferred call gives way to a reply the caller awaits later.
            let (mut connection, mut peer) = pair_socket_connection();
            for serial in 1..=128 {
                peer.write_all(&call(serial)).unwrap();
            }
            peer.write_all(&reply(40, 200)).unwrap();
            peer.write_all(&reply(ANSWERED, 201)).unwrap();
            assert!(connection.await_reply(ANSWERED).is_ok());
            assert!(connection.await_reply(40).is_ok());
            assert!(!connection.is_closed());

            // Addressed signals give way to the aggregate input bound too.
            let addressed_bytes = |serial, size| {
                let mut signal = Message::signal("/a", "org.example", "Bulk")
                    .with_body(vec![Value::Bytes(vec![3; size])]);
                signal.destination = Some(OWN_NAME.into());
                signal.encode(serial).unwrap()
            };
            let (mut connection, peer) = pair_socket_connection();
            let writer = write_from_thread(
                peer,
                vec![
                    addressed_bytes(1, 7 << 20),
                    addressed_bytes(2, 2 << 20),
                    reply(ANSWERED, 3),
                ],
            );
            assert!(connection.await_reply(ANSWERED).is_ok());
            assert!(!connection.is_closed());
            drop(writer.join().unwrap());
        }

        #[test]
        fn only_a_method_return_or_an_error_is_a_reply() {
            seeddesk_test_seal::seal_test!();
            let _clock = harness_clock();
            let mut signal = Message::signal("/a", "org.example", "Pretender");
            signal.destination = Some(OWN_NAME.into());
            signal.reply_serial = Some(ANSWERED);
            let mut pretending_call = own_call();
            pretending_call.reply_serial = Some(ANSWERED);
            let cases = [
                (signal.encode(5).unwrap(), Some(MessageKind::Signal)),
                (with_unbacked_descriptor(signal, 5), None),
                (
                    pretending_call.encode(5).unwrap(),
                    Some(MessageKind::MethodCall),
                ),
            ];
            for (pretender, yields) in cases {
                let (mut connection, mut peer) = pair_socket_connection();
                peer.write_all(&pretender).unwrap();
                peer.write_all(&reply(ANSWERED, 6)).unwrap();
                assert_eq!(
                    connection.await_reply(ANSWERED).unwrap().body,
                    [Value::Str("answer".into())]
                );
                let after = connection.receive().unwrap();
                match yields {
                    Some(kind) => assert!(matches!(after.as_slice(),
                        [message] if message.kind == kind && message.reply_serial.is_none())),
                    None => assert!(after.is_empty()),
                }
            }
        }

        #[test]
        fn a_dropped_call_that_expects_an_answer_is_answered_while_output_is_small() {
            let quiet = with_unbacked_descriptor(own_call().without_reply(), 1);
            let asking = with_unbacked_descriptor(own_call(), 2);

            let (mut connection, mut peer) = pair_socket_connection();
            peer.write_all(&quiet).unwrap();
            peer.write_all(&asking).unwrap();
            peer.write_all(&small(3)).unwrap();
            let received = collect_until(&mut connection, |got| got.iter().any(is_small));
            assert_eq!(received.len(), 1);
            assert!(!connection.is_closed());
            let answers = answers_at_peer(&mut connection, &mut peer);
            assert!(matches!(answers.as_slice(), [answer] if is_limits_refusal(answer, 2)));

            let (mut connection, mut peer) = pair_socket_connection();
            connection
                .send(
                    Message::signal("/a", "org.example", "Pending")
                        .with_body(vec![Value::Bytes(vec![0; MAX_REFUSAL_OUTPUT_BYTES])]),
                )
                .unwrap();
            let queued = (connection.outgoing.len(), connection.queued_output_bytes());
            peer.write_all(&asking).unwrap();
            peer.write_all(&small(3)).unwrap();
            collect_until(&mut connection, |got| got.iter().any(is_small));
            assert_eq!(
                (connection.outgoing.len(), connection.queued_output_bytes()),
                queued
            );
        }
    }
}

#[cfg(test)]
mod private_transport_tests {
    use super::*;

    fn sender_fixture(sender: &str) -> Message {
        let mut msg = Message::signal("/fixture", "org.example.Fixture", "Reply")
            .with_body(vec![Value::Uint32(7)]);
        msg.sender = Some(sender.into());
        msg
    }

    #[track_caller]
    fn peer_pair() -> (Connection, UnixStream) {
        let (stream, peer) = UnixStream::pair().unwrap();
        (Connection::from_peer(stream).unwrap(), peer)
    }

    fn private_token(body: Vec<Value>) -> Message {
        Message::signal("/private", "org.example.Private", "Token").with_body(body)
    }

    #[test]
    fn private_transport_sender_stripping_and_peer_authentication() {
        for peer_driver in [false, true] {
            let (stream, peer) = UnixStream::pair().unwrap();
            let mut conn = if peer_driver {
                Connection::from_peer(stream).unwrap()
            } else {
                Connection::from_authenticated_stream(stream).unwrap()
            };
            let mut recipient = Connection::from_authenticated_stream(peer).unwrap();
            for private in [false, true] {
                let msg = sender_fixture("org.freedesktop.DBus");
                let serial = if private {
                    conn.send_private(msg).unwrap()
                } else {
                    conn.send(msg).unwrap()
                };
                conn.flush().unwrap();
                let rx = recipient.receive_private().unwrap();
                assert_eq!(
                    (rx.len(), rx[0].serial, rx[0].sender.is_none(), &rx[0].body),
                    (1, serial, true, &vec![Value::Uint32(7)])
                );
            }
        }

        let (stream, peer) = UnixStream::pair().unwrap();
        let mut peer_conn = Connection::from_peer(stream).unwrap();
        let mut recipient = Connection::from_authenticated_stream(peer).unwrap();
        for sender in ["org.freedesktop.DBus", ":1.42"] {
            let serial = peer_conn.send_from_peer(sender_fixture(sender)).unwrap();
            peer_conn.flush().unwrap();
            let rx = recipient.receive_private().unwrap();
            assert_eq!(
                (rx.len(), rx[0].serial, rx[0].sender.as_deref(), &rx[0].body),
                (1, serial, Some(sender), &vec![Value::Uint32(7)])
            );
        }

        let (stream, _peer) = UnixStream::pair().unwrap();
        let mut client = Connection::from_authenticated_stream(stream).unwrap();
        assert!(
            client
                .send_from_peer(sender_fixture("org.freedesktop.DBus"))
                .is_err()
                && !client.wants_write()
                && client.next_serial == 1
        );
        assert_eq!(client.send(sender_fixture(":1.42")).unwrap(), 1);
    }

    #[test]
    fn private_transport_header_encoding_refusal_erasure_and_drop() {
        let msg = PrivateMessage::new(
            Message::call(
                "org.example.Private",
                "/private/transfer_token",
                "org.example.Private",
                "Retrieve",
            )
            .with_body(vec![Value::Str("body-token".into())]),
        );
        let ordinary = crate::authentication::PrivateBytes(msg.encode(9).unwrap());
        let private = msg.encode_private(9).unwrap();
        assert_eq!(private.as_slice(), ordinary.as_slice());
        let (decoded, consumed) = Message::decode(&private).unwrap().unwrap();
        let decoded = PrivateMessage::new(decoded);
        assert_eq!(consumed, private.len());
        assert_eq!(decoded.path, msg.path);
        assert_eq!(decoded.interface, msg.interface);
        assert_eq!(decoded.member, msg.member);
        assert_eq!(decoded.destination, msg.destination);
        assert_eq!(decoded.body, msg.body);
        assert_eq!(msg.path.as_deref(), Some("/private/transfer_token"));
        assert_eq!(msg.body[0].as_str(), Some("body-token"));

        let bad = PrivateMessage::new(
            Message::call(
                "org.example.secret_destination\0",
                "/private/secret_path",
                "org.example.secret_interface",
                "SecretMember",
            )
            .with_body(vec![Value::Str("secret_body".into())]),
        );
        for err in [
            bad.encode(9).unwrap_err(),
            bad.encode_private(9).err().unwrap(),
        ] {
            let text = format!("{err:#}");
            assert!(!text.contains("secret_") && !text.contains("SecretMember"));
        }
        assert_eq!(
            (
                bad.path.as_deref(),
                bad.destination.as_deref(),
                bad.body[0].as_str()
            ),
            (
                Some("/private/secret_path"),
                Some("org.example.secret_destination\0"),
                Some("secret_body")
            )
        );

        let (conn, mut peer) = peer_pair();
        let retained = conn.stream.try_clone().unwrap();
        drop(conn);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        assert!(retained.as_raw_fd() >= 0);

        let mut hidden = PrivateMessage::new(private_token(vec![Value::Struct(vec![
            Value::Str("transfer-token".into()),
            Value::Bytes(b"bytes-token".to_vec()),
            Value::Variant(Box::new(Value::Str("nested".into()))),
        ])]));
        assert_eq!(format!("{hidden:?}"), "PrivateMessage(<hidden>)");
        hidden.erase();
        assert!(
            matches!(hidden.body.as_slice(), [Value::Byte(0)])
                && hidden.path.as_deref() == Some("")
        );
    }

    #[test]
    fn private_transport_guarded_io_malformed_cleanup_and_redacted_refusals() {
        let (mut conn, mut peer) = peer_pair();
        let signal = private_token(vec![Value::Str("queued-key".into())]);
        let mut reply = Message::signal("/private", "org.example.Private", "Reply")
            .with_body(vec![Value::Str("reply-key".into())]);
        (reply.kind, reply.reply_serial) = (MessageKind::MethodReturn, Some(9));
        peer.write_all(&signal.encode(1).unwrap()).unwrap();
        peer.write_all(&reply.encode(2).unwrap()).unwrap();
        let got = conn.await_private_reply(9).unwrap();
        assert_eq!(
            (got.body[0].as_str(), format!("{got:?}").as_str()),
            (Some("reply-key"), "PrivateMessage(<hidden>)")
        );
        let queued = conn.receive_private().unwrap();
        assert_eq!(
            (
                queued.len(),
                queued[0].body[0].as_str(),
                conn.incoming.bytes.is_empty()
            ),
            (1, Some("queued-key"), true)
        );

        let (mut sconn, mut speer) = peer_pair();
        let smsg = private_token(vec![Value::Str("transfer-token".into())]);
        let expected = smsg.encode(1).unwrap();
        assert_eq!(sconn.send_private(smsg).unwrap(), 1);
        sconn.flush().unwrap();
        let mut received = vec![0; expected.len()];
        speer.read_exact(&mut received).unwrap();
        assert_eq!((received, sconn.wants_write()), (expected, false));
        assert!(
            sconn
                .send_private(private_token(vec![
                    Value::Str("temporary-token".into()),
                    Value::UnixFd(0)
                ]))
                .is_err()
                && !sconn.wants_write()
        );

        let (mut mconn, mut mpeer) = peer_pair();
        let mut bytes = private_token(vec![Value::Str("partial-token".into()), Value::Bool(true)])
            .encode(1)
            .unwrap();
        let len = bytes.len();
        bytes[len - 4..].copy_from_slice(&2u32.to_le_bytes());
        mpeer.write_all(&bytes).unwrap();
        assert!(
            mconn.receive_private().unwrap().is_empty()
                && !mconn.is_closed()
                && mconn.incoming.bytes.is_empty()
                && mconn.deferred.is_empty()
        );

        let (mut econn, mut epeer) = peer_pair();
        let mut err = private_token(vec![Value::Str("bearer-secret-error".into())]);
        (err.kind, err.reply_serial, err.error_name) = (
            MessageKind::Error,
            Some(7),
            Some("org.example.Secret".into()),
        );
        epeer.write_all(&err.encode(1).unwrap()).unwrap();
        assert!(
            !format!("{:#}", econn.await_private_reply(7).unwrap_err()).contains("bearer-secret")
        );
    }
}

/// Returns the first unix: socket from a semicolon-separated D-Bus address list (transports for one
/// bus in preference order, with the desktop's directory first).
pub fn socket_of(address: &str) -> Result<PathBuf> {
    for candidate in address.split(';') {
        let Some(fields) = candidate.trim().strip_prefix("unix:") else {
            continue;
        };
        for field in fields.split(',') {
            let Some(path) = field.strip_prefix("path=") else {
                continue;
            };
            return Ok(PathBuf::from(unescaped(path)?));
        }
    }
    bail!("the message bus named no Unix socket in {address:?}");
}

fn unescaped(field: &str) -> Result<String> {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] != b'%' {
            out.push(bytes[position]);
            position += 1;
            continue;
        }
        let digits = field
            .get(position + 1..position + 3)
            .context("a message bus address ends inside an escape")?;
        out.push(
            u8::from_str_radix(digits, 16)
                .with_context(|| format!("a message bus address escapes {digits:?}"))?,
        );
        position += 3;
    }
    String::from_utf8(out).context("a message bus address is not text")
}

pub fn subscribe_to_name_disappearance(connection: &mut Connection) -> Result<()> {
    connection.send(
        Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
            .with_body(vec![Value::Str(
                "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'"
                    .to_owned(),
            )])
            .without_reply(),
    )?;
    Ok(())
}

pub fn disappeared_sender(message: &Message) -> Option<&str> {
    if message.kind != MessageKind::Signal
        || message.sender.as_deref() != Some(BUS_SERVICE)
        || !message.is(BUS_INTERFACE, "NameOwnerChanged")
        || message.body.len() != 3
    {
        return None;
    }
    let name = message.body[0].as_str()?;
    let old = message.body[1].as_str()?;
    let new = message.body[2].as_str()?;
    (name.starts_with(':') && name == old && new.is_empty()).then_some(name)
}
