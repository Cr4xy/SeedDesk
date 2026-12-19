//! Another machine's D-Bus answers, as `busctl --json=short` prints them.
//!
//! This machine asks UDisks for its drives' lifetime figures on its own system
//! bus ([`crate::udisks`]). Another machine's bus is not reachable from here,
//! but its `busctl` can make the same two calls there and print each answer as
//! JSON over the connection a window already holds open (see
//! [`crate::remote`]). This turns that JSON back into the [`Value`]s the same
//! UDisks code reads, guided by the D-Bus signature `busctl` states beside it,
//! so a remote drive is judged exactly as a local one is.
//!
//! `busctl` writes a dictionary as a JSON object keyed by the key's text, an
//! array or a structure as a JSON array, a variant as an object naming its
//! own type and data, and every number as a JSON number. Anything that does
//! not fit its signature is refused whole rather than guessed at.

use seeddesk_app_services::dbus::Value;
use serde_json::Value as Json;

/// One whole `busctl --json=short` answer: the values of the reply's body.
#[must_use]
pub fn answer(text: &str) -> Option<Vec<Value>> {
    let json: Json = serde_json::from_str(text).ok()?;
    let signature = json.get("type")?.as_str()?;
    let data = json.get("data")?.as_array()?;
    let mut types = signature;
    let mut values = Vec::new();
    for item in data {
        let (one, rest) = single(types)?;
        values.push(value(one, item)?);
        types = rest;
    }
    types.is_empty().then_some(values)
}

fn single(signature: &str) -> Option<(&str, &str)> {
    let first = signature.chars().next()?;
    let length = match first {
        'a' => 1 + single(&signature[1..])?.0.len(),
        '(' | '{' => {
            let close = if first == '(' { ')' } else { '}' };
            let mut inner = &signature[1..];
            let mut length = 1;
            loop {
                if inner.starts_with(close) {
                    break length + 1;
                }
                let (one, rest) = single(inner)?;
                length += one.len();
                inner = rest;
            }
        }
        'y' | 'b' | 'n' | 'q' | 'i' | 'u' | 'x' | 't' | 'd' | 's' | 'o' | 'g' | 'v' | 'h' => 1,
        _ => return None,
    };
    (signature.len() >= length).then(|| signature.split_at(length))
}

fn value(signature: &str, json: &Json) -> Option<Value> {
    Some(match signature {
        "y" => Value::Byte(u8::try_from(json.as_u64()?).ok()?),
        "b" => Value::Bool(json.as_bool()?),
        "n" => Value::I16(i16::try_from(json.as_i64()?).ok()?),
        "q" => Value::U16(u16::try_from(json.as_u64()?).ok()?),
        "i" => Value::I32(i32::try_from(json.as_i64()?).ok()?),
        "u" => Value::U32(u32::try_from(json.as_u64()?).ok()?),
        "x" => Value::I64(json.as_i64()?),
        "t" => Value::U64(json.as_u64()?),
        "d" => Value::Double(json.as_f64()?),
        "s" => Value::Str(json.as_str()?.to_owned()),
        "o" => Value::ObjectPath(json.as_str()?.to_owned()),
        "g" => Value::Signature(json.as_str()?.to_owned()),
        "v" => {
            let inner = json.get("type")?.as_str()?;
            let (one, rest) = single(inner)?;
            if !rest.is_empty() {
                return None;
            }
            Value::Variant(Box::new(value(one, json.get("data")?)?))
        }
        "ay" => Value::Bytes(
            json.as_array()?
                .iter()
                .map(|byte| u8::try_from(byte.as_u64()?).ok())
                .collect::<Option<_>>()?,
        ),
        _ if signature.starts_with("a{") => {
            let entry = &signature[1..];
            let (key, rest) = single(&entry[1..])?;
            let (item, close) = single(rest)?;
            if close != "}" {
                return None;
            }
            let items = json
                .as_object()?
                .iter()
                .map(|(name, item_json)| {
                    Some(Value::DictEntry(
                        Box::new(dictionary_key(key, name)?),
                        Box::new(value(item, item_json)?),
                    ))
                })
                .collect::<Option<_>>()?;
            Value::Array {
                element: entry.to_owned(),
                items,
            }
        }
        _ if signature.starts_with('a') => {
            let element = &signature[1..];
            Value::Array {
                element: element.to_owned(),
                items: json
                    .as_array()?
                    .iter()
                    .map(|item| value(element, item))
                    .collect::<Option<_>>()?,
            }
        }
        _ if signature.starts_with('(') => {
            let mut fields = &signature[1..signature.len() - 1];
            let mut values = Vec::new();
            for item in json.as_array()? {
                let (one, rest) = single(fields)?;
                values.push(value(one, item)?);
                fields = rest;
            }
            if !fields.is_empty() {
                return None;
            }
            Value::Struct(values)
        }
        _ => return None,
    })
}

/// A dictionary key, which JSON can only write as text.
fn dictionary_key(signature: &str, name: &str) -> Option<Value> {
    let number = || serde_json::from_str::<Json>(name).ok();
    match signature {
        "s" => Some(Value::Str(name.to_owned())),
        "o" => Some(Value::ObjectPath(name.to_owned())),
        "g" => Some(Value::Signature(name.to_owned())),
        "b" => Some(Value::Bool(name.parse().ok()?)),
        _ => value(signature, &number()?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_managed_object_inventory_reads_as_the_bus_would_have_answered() {
        let text = r#"{"type":"a{oa{sa{sv}}}","data":[{"/org/freedesktop/UDisks2/drives/Disk_1":{"org.freedesktop.UDisks2.Drive":{"Model":{"type":"s","data":"Fast SSD"},"Size":{"type":"t","data":512110190592},"Removable":{"type":"b","data":false},"RotationRate":{"type":"i","data":0}}}}]}"#;
        let values = answer(text).expect("one inventory");
        assert_eq!(values.len(), 1);
        let objects = values[0].as_items().expect("an array of objects");
        assert_eq!(objects.len(), 1);
        let drive = values[0]
            .entry("/org/freedesktop/UDisks2/drives/Disk_1")
            .and_then(|object| object.entry("org.freedesktop.UDisks2.Drive"))
            .expect("the drive's properties");
        assert_eq!(
            drive.entry("Size").and_then(Value::as_u64),
            Some(512_110_190_592)
        );
        assert_eq!(
            drive.entry("Model").and_then(Value::as_str),
            Some("Fast SSD")
        );
    }

    #[test]
    fn structures_bytes_and_variants_follow_their_signature() {
        let text = r#"{"type":"a(ysqiiixia{sv})ay","data":[[[241,"total_lbas_written",16,100,100,0,123456,4,{}]],[1,2,255]]}"#;
        let values = answer(text).expect("two values");
        let attribute = &values[0].as_items().unwrap()[0];
        let fields = attribute.as_items().expect("a structure's fields");
        assert_eq!(fields[1].as_str(), Some("total_lbas_written"));
        assert_eq!(fields[6], Value::I64(123_456));
        assert_eq!(values[1], Value::Bytes(vec![1, 2, 255]));
    }

    #[test]
    fn what_does_not_fit_its_signature_is_refused_whole() {
        assert!(answer(r#"{"type":"u","data":[-1]}"#).is_none());
        assert!(answer(r#"{"type":"s","data":["a","b"]}"#).is_none());
        assert!(answer(r#"{"type":"(si","data":[["a",1]]}"#).is_none());
        assert!(answer(r#"{"type":"v","data":[{"type":"ss","data":"a"}]}"#).is_none());
        assert!(answer("not json").is_none());
        assert_eq!(single("a{sv}u"), Some(("a{sv}", "u")));
        assert_eq!(single("(a(yy)s)x"), Some(("(a(yy)s)", "x")));
    }
}
