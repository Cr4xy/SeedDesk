//! Bounded, descriptor-free values retained beyond a D-Bus message's lifetime.
//!
//! Admission checks two independent 16 KiB budgets: the value encoded inside
//! one D-Bus variant, starting at wire offset zero (including its signature,
//! lengths and padding), and its compact serde JSON representation (including
//! tags and escaping). JSON can be larger than the wire value, notably for
//! bytes and control characters; passing the wire budget alone is insufficient.
//! Message headers and an enclosing application's JSON envelope are excluded.
//! Callers must separately bound that envelope and the number of retained values.
//!
//! At most eight containers may nest and 256 materialized value nodes may be
//! held. Packed `Bytes` uses one node, with its elements covered by byte budgets.
//! Empty arrays retain their declared element type, including its nesting. A
//! dictionary entry is legal only as an array element, as on the D-Bus wire.
//! Deserialization bounds traversal and scalar storage while constructing the
//! owned tree, then validates its types and both encodings. The limits describe
//! canonical compact JSON, not arbitrary whitespace in the input; callers must
//! bound raw input too. No descriptors, GVariant text or float JSON are retained.

use std::{fmt, io};

use anyhow::{bail, Context, Result};
use serde::{
    de::{self, DeserializeSeed, EnumAccess, SeqAccess, VariantAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};

use super::{
    alignment, complete_type_length, is_basic_type, split_signature, valid_object_path, Value,
};

pub const MAX_ENCODED_BYTES: usize = 16 * 1024;
pub const MAX_JSON_BYTES: usize = 16 * 1024;
pub const MAX_NESTING: usize = 8;
pub const MAX_NODES: usize = 256;

/// Validated D-Bus value; private inner representation enforces validation on every construction
/// path.
/// Doubles store IEEE 754 bits as u64 to preserve signed zero, infinities, and NaN payloads through
/// JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct OwnedValue(Data);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
enum Data {
    Byte(u8),
    Bytes(Vec<u8>),
    Bool(bool),
    Int16(i16),
    Uint16(u16),
    Int32(i32),
    Uint32(u32),
    Int64(i64),
    Uint64(u64),
    Double(u64),
    Str(String),
    ObjectPath(String),
    Signature(String),
    Array(String, Vec<Data>),
    Struct(Vec<Data>),
    DictEntry(Box<Data>, Box<Data>),
    Variant(Box<Data>),
}

impl OwnedValue {
    pub fn from_value(value: &Value) -> Result<Self> {
        let owned = Self(Data::copy_from(value, 0, &mut Budget::default())?);
        owned.validate()?;
        Ok(owned)
    }

    pub fn to_value(&self) -> Result<Value> {
        // Validate before allocating the connection-facing tree, including
        // when an internal caller accidentally constructs an invalid value.
        self.validate()?;
        Ok(self.0.to_value())
    }

    pub fn validate(&self) -> Result<()> {
        let signature = self.0.validate_at(0, false, &mut Budget::default())?;
        let mut wire = WireSize(0);
        wire.add(signature.len() + 2)?; // variant signature length and NUL
        self.0.measure(&mut wire)?;
        serde_json::to_writer(JsonSize(0), self)
            .context("retained D-Bus value exceeds its JSON budget")?;
        Ok(())
    }
}

#[derive(Default)]
struct Budget {
    nodes: usize,
    bytes: usize,
}

impl Budget {
    fn node(&mut self, depth: usize) -> Result<()> {
        if depth > MAX_NESTING {
            bail!("retained D-Bus value exceeds eight nested containers");
        }
        if self.nodes >= MAX_NODES {
            bail!("retained D-Bus value exceeds 256 nodes");
        }
        self.nodes += 1;
        Ok(())
    }

    fn bytes(&mut self, length: usize) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(length)
            .context("retained D-Bus storage overflow")?;
        if self.bytes > MAX_ENCODED_BYTES {
            bail!("retained D-Bus value exceeds its scalar storage budget");
        }
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<String> {
        self.bytes(text.len())?;
        Ok(text.to_owned())
    }
}

impl Data {
    fn copy_from(value: &Value, depth: usize, budget: &mut Budget) -> Result<Self> {
        budget.node(depth)?;
        Ok(match value {
            Value::Byte(x) => Self::Byte(*x),
            Value::Bytes(x) => {
                budget.bytes(x.len())?;
                Self::Bytes(x.clone())
            }
            Value::Bool(x) => Self::Bool(*x),
            Value::Int16(x) => Self::Int16(*x),
            Value::Uint16(x) => Self::Uint16(*x),
            Value::Int32(x) => Self::Int32(*x),
            Value::Uint32(x) => Self::Uint32(*x),
            Value::Int64(x) => Self::Int64(*x),
            Value::Uint64(x) => Self::Uint64(*x),
            Value::Double(x) => Self::Double(x.to_bits()),
            Value::Str(x) => Self::Str(budget.text(x)?),
            Value::ObjectPath(x) => Self::ObjectPath(budget.text(x)?),
            Value::Signature(x) => Self::Signature(budget.text(x)?),
            Value::UnixFd(_) => bail!("a retained D-Bus value cannot hold a Unix file descriptor"),
            Value::Array { element, items } => Self::Array(
                budget.text(element)?,
                items
                    .iter()
                    .map(|x| Self::copy_from(x, depth + 1, budget))
                    .collect::<Result<_>>()?,
            ),
            Value::Struct(fields) => Self::Struct(
                fields
                    .iter()
                    .map(|x| Self::copy_from(x, depth + 1, budget))
                    .collect::<Result<_>>()?,
            ),
            Value::DictEntry(key, value) => Self::DictEntry(
                Box::new(Self::copy_from(key, depth + 1, budget)?),
                Box::new(Self::copy_from(value, depth + 1, budget)?),
            ),
            Value::Variant(inner) => {
                Self::Variant(Box::new(Self::copy_from(inner, depth + 1, budget)?))
            }
        })
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Byte(x) => Value::Byte(*x),
            Self::Bytes(x) => Value::Bytes(x.clone()),
            Self::Bool(x) => Value::Bool(*x),
            Self::Int16(x) => Value::Int16(*x),
            Self::Uint16(x) => Value::Uint16(*x),
            Self::Int32(x) => Value::Int32(*x),
            Self::Uint32(x) => Value::Uint32(*x),
            Self::Int64(x) => Value::Int64(*x),
            Self::Uint64(x) => Value::Uint64(*x),
            Self::Double(x) => Value::Double(f64::from_bits(*x)),
            Self::Str(x) => Value::Str(x.clone()),
            Self::ObjectPath(x) => Value::ObjectPath(x.clone()),
            Self::Signature(x) => Value::Signature(x.clone()),
            Self::Array(element, items) => Value::Array {
                element: element.clone(),
                items: items.iter().map(Self::to_value).collect(),
            },
            Self::Struct(fields) => Value::Struct(fields.iter().map(Self::to_value).collect()),
            Self::DictEntry(key, value) => {
                Value::DictEntry(Box::new(key.to_value()), Box::new(value.to_value()))
            }
            Self::Variant(inner) => Value::Variant(Box::new(inner.to_value())),
        }
    }

    fn signature(&self) -> String {
        match self {
            Self::Byte(_) => "y".into(),
            Self::Bytes(_) => "ay".into(),
            Self::Bool(_) => "b".into(),
            Self::Int16(_) => "n".into(),
            Self::Uint16(_) => "q".into(),
            Self::Int32(_) => "i".into(),
            Self::Uint32(_) => "u".into(),
            Self::Int64(_) => "x".into(),
            Self::Uint64(_) => "t".into(),
            Self::Double(_) => "d".into(),
            Self::Str(_) => "s".into(),
            Self::ObjectPath(_) => "o".into(),
            Self::Signature(_) => "g".into(),
            Self::Array(element, _) => format!("a{element}"),
            Self::Struct(fields) => format!(
                "({})",
                fields.iter().map(Self::signature).collect::<String>()
            ),
            Self::DictEntry(key, value) => format!("{{{}{}}}", key.signature(), value.signature()),
            Self::Variant(_) => "v".into(),
        }
    }

    fn validate_at(&self, depth: usize, dict_allowed: bool, budget: &mut Budget) -> Result<String> {
        budget.node(depth)?;
        match self {
            Self::Bytes(bytes) => budget.bytes(bytes.len())?,
            Self::Str(text) | Self::ObjectPath(text) | Self::Signature(text) => {
                budget.bytes(text.len())?;
                if text.contains('\0') {
                    bail!("a D-Bus string cannot contain NUL");
                }
                if matches!(self, Self::ObjectPath(_)) && !valid_object_path(text) {
                    bail!("a D-Bus object path is malformed");
                }
                if matches!(self, Self::Signature(_)) {
                    if text.len() > 255 {
                        bail!("a D-Bus signature exceeds 255 bytes");
                    }
                    split_signature(text)?;
                }
            }
            Self::Array(element, items) => {
                budget.bytes(element.len())?;
                check_type(&format!("a{element}"), depth, false)?;
                for item in items {
                    if item.validate_at(depth + 1, true, budget)? != *element {
                        bail!("a retained D-Bus array has an inconsistent element type");
                    }
                }
            }
            Self::Struct(fields) => {
                if fields.is_empty() {
                    bail!("a D-Bus structure cannot be empty");
                }
                for field in fields {
                    field.validate_at(depth + 1, false, budget)?;
                }
            }
            Self::DictEntry(key, value) => {
                if !dict_allowed {
                    bail!("a D-Bus dictionary entry must be an array element");
                }
                let key_type = key.validate_at(depth + 1, false, budget)?;
                if key_type.len() != 1 || !is_basic_type(key_type.as_bytes()[0]) {
                    bail!("a D-Bus dictionary key must have a basic type");
                }
                value.validate_at(depth + 1, false, budget)?;
            }
            Self::Variant(inner) => {
                inner.validate_at(depth + 1, false, budget)?;
            }
            _ => {}
        }
        let signature = self.signature();
        check_type(&signature, depth, dict_allowed)?;
        Ok(signature)
    }

    fn measure(&self, wire: &mut WireSize) -> Result<()> {
        wire.align(alignment(&self.signature())?)?;
        match self {
            Self::Byte(_) => wire.add(1)?,
            Self::Int16(_) | Self::Uint16(_) => wire.add(2)?,
            Self::Bool(_) | Self::Int32(_) | Self::Uint32(_) => wire.add(4)?,
            Self::Int64(_) | Self::Uint64(_) | Self::Double(_) => wire.add(8)?,
            Self::Bytes(bytes) => wire.add(4 + bytes.len())?,
            Self::Str(text) | Self::ObjectPath(text) => wire.add(4 + text.len() + 1)?,
            Self::Signature(text) => wire.add(1 + text.len() + 1)?,
            Self::Array(element, items) => {
                wire.add(4)?;
                wire.align(alignment(element)?)?;
                for item in items {
                    item.measure(wire)?;
                }
            }
            Self::Struct(fields) => {
                for field in fields {
                    field.measure(wire)?;
                }
            }
            Self::DictEntry(key, value) => {
                key.measure(wire)?;
                value.measure(wire)?;
            }
            Self::Variant(inner) => {
                wire.add(inner.signature().len() + 2)?;
                inner.measure(wire)?;
            }
        }
        Ok(())
    }
}

fn check_type(signature: &str, depth: usize, dict_allowed: bool) -> Result<()> {
    if signature.len() > 255 {
        bail!("a D-Bus type exceeds 255 bytes");
    }
    if complete_type_length(signature, 0, 0, 0, dict_allowed)? != signature.len() {
        bail!("a retained D-Bus value must have exactly one complete type");
    }
    if signature.contains('h') {
        bail!("a retained D-Bus type cannot include Unix file descriptors");
    }
    if depth + type_nesting(signature)? > MAX_NESTING {
        bail!("a retained D-Bus type exceeds eight nested containers");
    }
    Ok(())
}

// The existing wire parser has already validated the grammar. Count the type's
// containers too, because an empty array has a type without any child nodes.
fn type_nesting(signature: &str) -> Result<usize> {
    Ok(match signature.as_bytes()[0] {
        b'a' => 1 + type_nesting(&signature[1..])?,
        b'(' | b'{' => {
            let mut maximum = 0;
            for field in split_signature(&signature[1..signature.len() - 1])? {
                maximum = maximum.max(type_nesting(&field)?);
            }
            1 + maximum
        }
        _ => 0,
    })
}

struct WireSize(usize);
impl WireSize {
    fn add(&mut self, bytes: usize) -> Result<()> {
        self.0 = self
            .0
            .checked_add(bytes)
            .context("retained D-Bus wire size overflow")?;
        if self.0 > MAX_ENCODED_BYTES {
            bail!("retained D-Bus variant exceeds 16 KiB on the wire");
        }
        Ok(())
    }
    fn align(&mut self, alignment: usize) -> Result<()> {
        self.add((alignment - self.0 % alignment) % alignment)
    }
}

struct JsonSize(usize);
impl io::Write for JsonSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let Some(length) = self
            .0
            .checked_add(bytes.len())
            .filter(|length| *length <= MAX_JSON_BYTES)
        else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "retained D-Bus JSON exceeds 16 KiB",
            ));
        };
        self.0 = length;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Decode via DeserializeSeed to bound recursion upfront; never reserve from untrusted size_hint().
impl<'de> Deserialize<'de> for OwnedValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let data = NodeSeed {
            depth: 0,
            budget: &mut Budget::default(),
        }
        .deserialize(deserializer)?;
        let owned = Self(data);
        owned.validate().map_err(de::Error::custom)?;
        Ok(owned)
    }
}

#[derive(Deserialize)]
#[serde(field_identifier)]
enum Kind {
    Byte,
    Bytes,
    Bool,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Int64,
    Uint64,
    Double,
    Str,
    ObjectPath,
    Signature,
    Array,
    Struct,
    DictEntry,
    Variant,
}
const KINDS: &[&str] = &[
    "Byte",
    "Bytes",
    "Bool",
    "Int16",
    "Uint16",
    "Int32",
    "Uint32",
    "Int64",
    "Uint64",
    "Double",
    "Str",
    "ObjectPath",
    "Signature",
    "Array",
    "Struct",
    "DictEntry",
    "Variant",
];

struct NodeSeed<'a> {
    depth: usize,
    budget: &'a mut Budget,
}
impl<'de> DeserializeSeed<'de> for NodeSeed<'_> {
    type Value = Data;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Data, D::Error> {
        self.budget.node(self.depth).map_err(de::Error::custom)?;
        deserializer.deserialize_enum("Data", KINDS, self)
    }
}
impl<'de> Visitor<'de> for NodeSeed<'_> {
    type Value = Data;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a bounded owned D-Bus value")
    }
    fn visit_enum<A: EnumAccess<'de>>(self, value: A) -> Result<Data, A::Error> {
        let (kind, variant) = value.variant::<Kind>()?;
        Ok(match kind {
            Kind::Byte => Data::Byte(variant.newtype_variant()?),
            Kind::Bytes => Data::Bytes(variant.newtype_variant_seed(BytesSeed(self.budget))?),
            Kind::Bool => Data::Bool(variant.newtype_variant()?),
            Kind::Int16 => Data::Int16(variant.newtype_variant()?),
            Kind::Uint16 => Data::Uint16(variant.newtype_variant()?),
            Kind::Int32 => Data::Int32(variant.newtype_variant()?),
            Kind::Uint32 => Data::Uint32(variant.newtype_variant()?),
            Kind::Int64 => Data::Int64(variant.newtype_variant()?),
            Kind::Uint64 => Data::Uint64(variant.newtype_variant()?),
            Kind::Double => Data::Double(variant.newtype_variant()?),
            Kind::Str => Data::Str(variant.newtype_variant_seed(TextSeed {
                budget: self.budget,
                maximum: MAX_ENCODED_BYTES,
            })?),
            Kind::ObjectPath => Data::ObjectPath(variant.newtype_variant_seed(TextSeed {
                budget: self.budget,
                maximum: MAX_ENCODED_BYTES,
            })?),
            Kind::Signature => Data::Signature(variant.newtype_variant_seed(TextSeed {
                budget: self.budget,
                maximum: 255,
            })?),
            Kind::Array => variant.tuple_variant(
                2,
                PairVisitor {
                    depth: self.depth + 1,
                    budget: self.budget,
                    array: true,
                },
            )?,
            Kind::DictEntry => variant.tuple_variant(
                2,
                PairVisitor {
                    depth: self.depth + 1,
                    budget: self.budget,
                    array: false,
                },
            )?,
            Kind::Struct => Data::Struct(variant.newtype_variant_seed(NodesSeed {
                depth: self.depth + 1,
                budget: self.budget,
            })?),
            Kind::Variant => Data::Variant(Box::new(variant.newtype_variant_seed(NodeSeed {
                depth: self.depth + 1,
                budget: self.budget,
            })?)),
        })
    }
}

struct TextSeed<'a> {
    budget: &'a mut Budget,
    maximum: usize,
}
impl<'de> DeserializeSeed<'de> for TextSeed<'_> {
    type Value = String;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<String, D::Error> {
        deserializer.deserialize_str(self)
    }
}
impl Visitor<'_> for TextSeed<'_> {
    type Value = String;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bounded D-Bus text")
    }
    fn visit_str<E: de::Error>(self, value: &str) -> Result<String, E> {
        if value.len() > self.maximum {
            return Err(E::custom("retained D-Bus text exceeds its length limit"));
        }
        self.budget.text(value).map_err(E::custom)
    }
}

struct BytesSeed<'a>(&'a mut Budget);
impl<'de> DeserializeSeed<'de> for BytesSeed<'_> {
    type Value = Vec<u8>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Vec<u8>, D::Error> {
        deserializer.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for BytesSeed<'_> {
    type Value = Vec<u8>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bounded D-Bus bytes")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
        let mut bytes = Vec::new();
        while let Some(byte) = seq.next_element()? {
            self.0.bytes(1).map_err(de::Error::custom)?;
            bytes.push(byte);
        }
        Ok(bytes)
    }
}

struct NodesSeed<'a> {
    depth: usize,
    budget: &'a mut Budget,
}
impl<'de> DeserializeSeed<'de> for NodesSeed<'_> {
    type Value = Vec<Data>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Vec<Data>, D::Error> {
        deserializer.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for NodesSeed<'_> {
    type Value = Vec<Data>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bounded D-Bus fields")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<Data>, A::Error> {
        let mut nodes = Vec::new();
        while let Some(node) = seq.next_element_seed(NodeSeed {
            depth: self.depth,
            budget: self.budget,
        })? {
            nodes.push(node);
        }
        Ok(nodes)
    }
}

struct PairVisitor<'a> {
    depth: usize,
    budget: &'a mut Budget,
    array: bool,
}
impl<'de> Visitor<'de> for PairVisitor<'_> {
    type Value = Data;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("two D-Bus container fields")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Data, A::Error> {
        let value = if self.array {
            let element = seq
                .next_element_seed(TextSeed {
                    budget: self.budget,
                    maximum: 254,
                })?
                .ok_or_else(|| de::Error::invalid_length(0, &self))?;
            let items = seq
                .next_element_seed(NodesSeed {
                    depth: self.depth,
                    budget: self.budget,
                })?
                .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            Data::Array(element, items)
        } else {
            let key = seq
                .next_element_seed(NodeSeed {
                    depth: self.depth,
                    budget: self.budget,
                })?
                .ok_or_else(|| de::Error::invalid_length(0, &self))?;
            let value = seq
                .next_element_seed(NodeSeed {
                    depth: self.depth,
                    budget: self.budget,
                })?
                .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            Data::DictEntry(Box::new(key), Box::new(value))
        };
        // Refuse an extra field without walking its potentially hostile tree.
        seq.next_element_seed(RejectExtra)?;
        Ok(value)
    }
}

struct RejectExtra;
impl<'de> DeserializeSeed<'de> for RejectExtra {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<(), D::Error> {
        Err(de::Error::custom("a D-Bus container has an extra field"))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Writer;
    use super::*;

    fn array(element: &str, items: Vec<Value>) -> Value {
        Value::Array {
            element: element.into(),
            items,
        }
    }

    fn variant(value: Value) -> Value {
        Value::Variant(Box::new(value))
    }

    fn entry(key: Value, value: Value) -> Value {
        Value::DictEntry(Box::new(key), Box::new(value))
    }

    #[track_caller]
    fn assert_json_err_contains(json: &str, needle: &str) {
        let error = serde_json::from_str::<OwnedValue>(json)
            .unwrap_err()
            .to_string();
        assert!(error.contains(needle), "{error}");
    }

    #[track_caller]
    fn roundtrip(value: &Value) -> OwnedValue {
        let owned = OwnedValue::from_value(value).unwrap();
        owned.validate().unwrap();
        let json = serde_json::to_vec(&owned).unwrap();
        assert!(json.len() <= MAX_JSON_BYTES);
        let restored: OwnedValue = serde_json::from_slice(&json).unwrap();
        assert_eq!(restored, owned);
        assert_eq!(restored.to_value().unwrap(), *value);
        assert_eq!(restored.to_value().unwrap().signature(), value.signature());
        owned
    }

    #[test]
    fn ordinary_basics_and_integer_extremes_roundtrip() {
        for value in [
            Value::Byte(0),
            Value::Byte(u8::MAX),
            Value::Bool(false),
            Value::Bool(true),
            Value::Int16(i16::MIN),
            Value::Int16(i16::MAX),
            Value::Uint16(u16::MAX),
            Value::Int32(i32::MIN),
            Value::Int32(i32::MAX),
            Value::Uint32(u32::MAX),
            Value::Int64(i64::MIN),
            Value::Int64(i64::MAX),
            Value::Uint64(u64::MAX),
            Value::Str("Unicode 💡 with quotes \" and backslashes \\".into()),
            Value::ObjectPath("/org/example_123".into()),
            Value::ObjectPath("/".into()),
            Value::Signature("".into()),
            Value::Signature("a{sv}(it)v".into()),
            Value::Signature("h".into()),
            Value::Bytes(vec![0, 127, 255]),
        ] {
            roundtrip(&value);
        }
    }

    #[test]
    fn double_bits_survive_json_including_nan_and_negative_zero() {
        for bits in [
            0,
            1 << 63,
            1,
            f64::MAX.to_bits(),
            f64::MIN.to_bits(),
            f64::INFINITY.to_bits(),
            f64::NEG_INFINITY.to_bits(),
            0x7ff8_0000_0000_1234,
            0xfff0_0000_0000_0001,
            u64::MAX,
        ] {
            let owned = OwnedValue::from_value(&Value::Double(f64::from_bits(bits))).unwrap();
            let restored: OwnedValue =
                serde_json::from_slice(&serde_json::to_vec(&owned).unwrap()).unwrap();
            let Value::Double(value) = restored.to_value().unwrap() else {
                panic!("double type changed");
            };
            assert_eq!(value.to_bits(), bits);
        }
    }

    #[test]
    fn nested_dictionary_struct_and_variants_roundtrip() {
        roundtrip(&array(
            "{sv}",
            vec![entry(
                Value::Str("record".into()),
                variant(Value::Struct(vec![
                    Value::Int64(-42),
                    Value::Bytes(vec![0, 1, 2]),
                    array("v", vec![variant(Value::Bool(true))]),
                ])),
            )],
        ));
        // Dictionary keys need not be strings, but do need a basic wire type.
        roundtrip(&array(
            "{ov}",
            vec![entry(
                Value::ObjectPath("/key".into()),
                variant(Value::Uint64(99)),
            )],
        ));
    }

    #[test]
    fn empty_arrays_keep_their_complete_element_type() {
        for element in ["y", "i", "s", "v", "(is)", "{sv}", "a{iv}"] {
            roundtrip(&array(element, vec![]));
        }
        let bytes = roundtrip(&Value::Bytes(vec![]));
        let empty = roundtrip(&array("y", vec![]));
        assert_eq!(
            bytes.to_value().unwrap().signature(),
            empty.to_value().unwrap().signature()
        );
    }

    #[test]
    fn wire_accounting_matches_the_existing_encoder_and_padding() {
        let values = [
            Value::Int64(9),
            Value::Bytes(vec![1; 7]),
            Value::Signature("is".into()),
            Value::Struct(vec![
                Value::Byte(1),
                Value::Double(3.25),
                Value::Str("padding".into()),
            ]),
            array(
                "(yi)",
                vec![
                    Value::Struct(vec![Value::Byte(1), Value::Int32(2)]),
                    Value::Struct(vec![Value::Byte(3), Value::Int32(4)]),
                ],
            ),
            array(
                "{sv}",
                vec![entry(Value::Str("a".into()), variant(Value::Uint64(1)))],
            ),
            variant(variant(array("(t)", vec![]))),
        ];
        for value in values {
            let owned = roundtrip(&value);
            let mut size = WireSize(owned.0.signature().len() + 2);
            owned.0.measure(&mut size).unwrap();
            let mut writer = Writer::default();
            writer.write_value(&variant(value)).unwrap();
            assert_eq!(size.0, writer.bytes.len());
        }
    }

    #[test]
    fn wire_and_json_budgets_are_independent_and_inclusive() {
        // Three signature bytes, one pad, four length bytes and the NUL.
        let at_wire_limit = Data::Str("a".repeat(MAX_ENCODED_BYTES - 9));
        let mut wire = WireSize(3);
        at_wire_limit.measure(&mut wire).unwrap();
        assert_eq!(wire.0, MAX_ENCODED_BYTES);
        assert!(Data::Str("a".repeat(MAX_ENCODED_BYTES - 8))
            .measure(&mut WireSize(3))
            .is_err());

        let overhead = serde_json::to_vec(&OwnedValue(Data::Str(String::new())))
            .unwrap()
            .len();
        roundtrip(&Value::Str("a".repeat(MAX_JSON_BYTES - overhead)));
        assert!(
            OwnedValue::from_value(&Value::Str("a".repeat(MAX_JSON_BYTES - overhead + 1))).is_err()
        );
        // JSON escapes each control character as six bytes; the wire does not.
        assert!(OwnedValue::from_value(&Value::Str("\u{0001}".repeat(3000))).is_err());
    }

    #[test]
    fn packed_bytes_have_one_node_and_still_obey_both_byte_budgets() {
        roundtrip(&Value::Bytes(vec![255; 3000]));
        assert!(OwnedValue::from_value(&Value::Bytes(vec![255; 5000])).is_err());
        assert!(OwnedValue::from_value(&Value::Bytes(vec![0; MAX_ENCODED_BYTES + 1])).is_err());
        assert!(OwnedValue::from_value(&array("y", vec![Value::Byte(0); MAX_NODES])).is_err());
    }

    #[test]
    fn nested_descriptors_and_empty_descriptor_types_are_rejected() {
        for value in [
            Value::UnixFd(0),
            variant(Value::UnixFd(0)),
            Value::Struct(vec![Value::Str("ok".into()), variant(Value::UnixFd(1))]),
            array("h", vec![]),
            array("(iah)", vec![]),
            array(
                "{sh}",
                vec![entry(Value::Str("fd".into()), Value::UnixFd(0))],
            ),
        ] {
            assert!(OwnedValue::from_value(&value).is_err());
        }
    }

    #[test]
    fn invalid_paths_signatures_and_strings_are_rejected() {
        for path in ["", "relative", "//a", "/a/", "/a//b", "/a-b", "/é"] {
            assert!(OwnedValue::from_value(&Value::ObjectPath(path.into())).is_err());
        }
        for signature in ["a", "()", "{sv}", "a{vv}", "a{sss}", "(i", "💡"] {
            assert!(OwnedValue::from_value(&Value::Signature(signature.into())).is_err());
        }
        assert!(OwnedValue::from_value(&Value::Signature("i".repeat(256))).is_err());
        assert!(OwnedValue::from_value(&Value::Str("embedded\0NUL".into())).is_err());
    }

    #[test]
    fn non_dbus_container_shapes_are_rejected() {
        for value in [
            Value::Struct(vec![]),
            entry(Value::Str("k".into()), Value::Byte(1)),
            array("", vec![]),
            array("ii", vec![]),
            array("i", vec![Value::Uint32(1)]),
            array(
                "{vi}",
                vec![entry(variant(Value::Byte(1)), Value::Int32(1))],
            ),
            array("v", vec![variant(entry(Value::Byte(1), Value::Byte(2)))]),
        ] {
            assert!(OwnedValue::from_value(&value).is_err());
        }
    }

    #[test]
    fn actual_and_empty_declared_container_nesting_are_bounded() {
        let mut value = Value::Byte(1);
        for _ in 0..MAX_NESTING {
            value = variant(value);
        }
        roundtrip(&value);
        assert!(OwnedValue::from_value(&variant(value)).is_err());
        roundtrip(&array(&format!("{}y", "a".repeat(MAX_NESTING - 1)), vec![]));
        assert!(
            OwnedValue::from_value(&array(&format!("{}y", "a".repeat(MAX_NESTING)), vec![]))
                .is_err()
        );
        let mut mixed = array("aaay", vec![]);
        for _ in 0..5 {
            mixed = variant(mixed);
        }
        assert!(OwnedValue::from_value(&mixed).is_err());
    }

    #[test]
    fn total_node_budget_counts_the_root_and_all_branches() {
        roundtrip(&array("y", vec![Value::Byte(1); MAX_NODES - 1]));
        assert!(OwnedValue::from_value(&Value::Struct(vec![Value::Byte(1); MAX_NODES])).is_err());
        let variants = |count| array("v", vec![variant(Value::Byte(1)); count]);
        roundtrip(&Value::Struct(vec![variants(63), variants(63)])); // 255 nodes
        assert!(OwnedValue::from_value(&Value::Struct(vec![variants(64), variants(63)])).is_err());
    }

    #[test]
    fn malicious_serde_shapes_types_and_numeric_ranges_never_convert() {
        for json in [
            r#"{"UnixFd":0}"#,
            r#"{"Byte":256}"#,
            r#"{"Int16":32768}"#,
            r#"{"Uint64":-1}"#,
            r#"{"Double":1.5}"#,
            r#"{"Bytes":[256]}"#,
            r#"{"Array":["ii",[]]}"#,
            r#"{"Array":["h",[]]}"#,
            r#"{"Array":["i",[{"Uint32":1}]]}"#,
            r#"{"Struct":[]}"#,
            r#"{"ObjectPath":"/bad-path"}"#,
            r#"{"Signature":"a{vv}"}"#,
            r#"{"DictEntry":[{"Str":"k"},{"Byte":1}]}"#,
            r#"{"Array":["y",[],null]}"#,
            r#"{"Array":["y"]}"#,
            r#"{"Str":"bad\u0000text"}"#,
            r#"{"Byte":1,"Bool":true}"#,
        ] {
            assert!(
                serde_json::from_str::<OwnedValue>(json).is_err(),
                "accepted {json}"
            );
        }
    }

    #[test]
    fn malicious_serde_depth_nodes_and_storage_are_bounded() {
        let mut deep = r#"{"Byte":1}"#.to_owned();
        for _ in 0..100 {
            deep = format!("{{\"Variant\":{deep}}}");
        }
        assert_json_err_contains(&deep, "nested");
        let many = format!("{{\"Struct\":[{}]}}", vec![r#"{"Byte":1}"#; 1000].join(","));
        assert_json_err_contains(&many, "nodes");
        let bytes = format!(
            "{{\"Bytes\":[{}]}}",
            vec!["0"; MAX_ENCODED_BYTES + 1].join(",")
        );
        assert!(serde_json::from_str::<OwnedValue>(&bytes).is_err());
        let too_long =
            serde_json::to_string(&OwnedValue(Data::Str("a".repeat(MAX_ENCODED_BYTES + 1))))
                .unwrap();
        assert!(serde_json::from_str::<OwnedValue>(&too_long).is_err());
        let json_expansion =
            serde_json::to_string(&OwnedValue(Data::Bytes(vec![255; 5000]))).unwrap();
        assert!(serde_json::from_str::<OwnedValue>(&json_expansion).is_err());
        let combined = OwnedValue(Data::Struct(vec![
            Data::Str("a".repeat(MAX_ENCODED_BYTES / 2 + 1)),
            Data::Str("b".repeat(MAX_ENCODED_BYTES / 2 + 1)),
        ]));
        assert_json_err_contains(&serde_json::to_string(&combined).unwrap(), "storage");
        assert_json_err_contains(&format!("{{\"Array\":[\"y\",[],{deep}]}}"), "extra field");
    }

    #[test]
    fn validation_guards_conversion_of_crafted_internal_values() {
        for owned in [
            OwnedValue(Data::Array("i".into(), vec![Data::Uint32(1)])),
            OwnedValue(Data::ObjectPath("bad".into())),
            OwnedValue(Data::Struct(vec![Data::Byte(0); MAX_NODES])),
            OwnedValue(Data::Bytes(vec![0; MAX_ENCODED_BYTES + 1])),
        ] {
            assert!(owned.validate().is_err());
            assert!(owned.to_value().is_err());
        }
    }
}
