//! Plain D-Bus value/message model shared across apps (seeddesk-app-commons codec) and
//! desktop/Mutator (root library codec). Each transport converts at its edge; nothing here encodes
//! bytes.

pub const MESSAGE_TYPE_METHOD_CALL: u8 = 1;
pub const MESSAGE_TYPE_METHOD_RETURN: u8 = 2;
pub const MESSAGE_TYPE_ERROR: u8 = 3;
pub const MESSAGE_TYPE_SIGNAL: u8 = 4;

/// No reply is wanted: set on every reply and error the engine writes.
pub const FLAG_NO_REPLY_EXPECTED: u8 = 0x1;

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

    pub fn signal(path: &str, interface: &str, member: &str, body: Vec<Value>) -> Self {
        Self {
            kind: MESSAGE_TYPE_SIGNAL,
            destination: None,
            ..Self::call("", path, interface, member, body)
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
}
