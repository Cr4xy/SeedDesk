//! Bounded facts from the distribution GVfs MountTracker, never presentation identity.
use super::*;
use crate::dbus::Value;
use std::collections::BTreeSet;
pub const PATH: &str = "/org/gtk/vfs/mounttracker";
pub const INTERFACE: &str = "org.gtk.vfs.MountTracker";
pub const RECORD: &str = "(sossssssbay(aya{sv})ay)";
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub owner: String,
    pub path: String,
}
#[derive(Clone, PartialEq, Eq)]
pub struct Record {
    pub key: Key,
    pub advertised: String,
    pub prefix: String,
    pub family: String,
}
pub fn invalid() -> Failure {
    Failure::new(
        FailureKind::Io,
        "The shared connection returned incomplete native routing information.",
    )
}
pub fn unique(s: &str) -> bool {
    s.len() <= 255
        && s.starts_with(':')
        && s[1..].split('.').count() >= 2
        && s[1..].split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}
pub fn object_path(s: &str) -> bool {
    s.len() <= MAX_TEXT
        && (s == "/"
            || s.starts_with('/')
                && s[1..].split('/').all(|part| {
                    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                }))
}
pub fn bytes(value: &Value) -> Result<String, Failure> {
    let Value::Bytes(bytes) = value else {
        return Err(invalid());
    };
    let Some(bytes) = bytes.strip_suffix(&[0]) else {
        return Err(invalid());
    };
    if bytes.len() > MAX_URI || bytes.contains(&0) {
        return Err(invalid());
    }
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| invalid())
}
pub fn byte_string(s: &str) -> Value {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    Value::Bytes(bytes)
}
pub fn absolute(s: &str) -> bool {
    s.starts_with('/')
        && s.len() <= MAX_URI
        && !s.contains('\0')
        && !s.split('/').any(|part| matches!(part, "." | ".."))
}
pub fn record(value: &Value) -> Result<Record, Failure> {
    if value.signature() != RECORD {
        return Err(invalid());
    }
    let Value::Struct(fields) = value else {
        return Err(invalid());
    };
    let (Value::Str(owner), Value::ObjectPath(path)) = (&fields[0], &fields[1]) else {
        return Err(invalid());
    };
    if !unique(owner) || !object_path(path) {
        return Err(invalid());
    }
    for field in &fields[2..8] {
        if !matches!(field,Value::Str(s) if s.len() <= MAX_URI) {
            return Err(invalid());
        }
    }
    let advertised = bytes(&fields[9])?;
    if !advertised.is_empty() && !absolute(&advertised) {
        return Err(invalid());
    }
    let Value::Struct(spec) = &fields[10] else {
        return Err(invalid());
    };
    let prefix = bytes(&spec[0])?;
    let prefix = if prefix.is_empty() {
        "/".into()
    } else {
        prefix
    };
    if !absolute(&prefix) {
        return Err(invalid());
    }
    let Value::Array { items, .. } = &spec[1] else {
        return Err(invalid());
    };
    if items.len() > 64 {
        return Err(invalid());
    }
    let mut keys = BTreeSet::new();
    let mut family = None;
    for item in items {
        let Value::DictEntry(k, v) = item else {
            return Err(invalid());
        };
        let (Value::Str(k), Value::Variant(v)) = (&**k, &**v) else {
            return Err(invalid());
        };
        if k.len() > 256 || !keys.insert(k) {
            return Err(invalid());
        }
        let value = bytes(v)?;
        if k == "type" {
            family = Some(value);
        }
        // Transport facts may contain secrets. Validate bounded storage, retain none.
    }
    bytes(&fields[11])?;
    Ok(Record {
        key: Key {
            owner: owner.clone(),
            path: path.clone(),
        },
        advertised,
        prefix,
        family: family.ok_or_else(invalid)?,
    })
}
pub fn records(body: &[Value]) -> Result<Vec<Record>, Failure> {
    let [Value::Array { element, items }] = body else {
        return Err(invalid());
    };
    if element != RECORD || items.len() > MAX_DEVICES + MAX_MOUNTS {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    let mut budget = 0;
    items
        .iter()
        .map(|value| {
            let record = record(value)?;
            budget += record.advertised.len()
                + record.prefix.len()
                + record.family.len()
                + record.key.owner.len()
                + record.key.path.len();
            if budget > MAX_PACKET / 4 || !seen.insert(record.key.clone()) {
                return Err(invalid());
            }
            Ok(record)
        })
        .collect()
}
impl Record {
    pub fn selected(&self, advertised: &str, transport: Transport) -> Option<String> {
        let family = match transport {
            Transport::Mtp => "mtp",
            Transport::Gphoto => "gphoto2",
            Transport::Smb => "smb-share",
            Transport::Dav | Transport::Davs => "dav",
            Transport::Nfs => "nfs",
            Transport::SmbServer => "smb-server",
        };
        if self.family != family || self.advertised.is_empty() || !absolute(advertised) {
            return None;
        }
        let suffix = advertised.strip_prefix(&self.advertised)?;
        if !suffix.is_empty() && !suffix.starts_with('/') {
            return None;
        }
        // GVfs advertises a FUSE path after removing MountSpec.mount_prefix;
        // direct Mount endpoint paths use that same backend-relative suffix.
        let path = format!("/{}", suffix.trim_start_matches('/'));
        absolute(&path).then_some(path)
    }
}
