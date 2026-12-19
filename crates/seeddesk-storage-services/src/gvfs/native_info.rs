//! Decode only the existing read-only file facts, preserving terminal evidence.
use super::native::Native;
use super::*;
use crate::dbus::{MessageKind, Value};
use seeddesk_core::clock::Until;
use tracker_protocol::{byte_string, bytes, invalid};
pub const ATTRIBUTES: &str = "standard::name,standard::display-name,standard::type,standard::size";
pub fn entry(value: &Value) -> Result<Entry, Failure> {
    info(value, true)
}
fn info(value: &Value, component: bool) -> Result<Entry, Failure> {
    let Value::Array { element, items } = value else {
        return Err(invalid());
    };
    if element != "(suv)" || items.len() > 64 {
        return Err(invalid());
    }
    let mut name = None;
    let mut display = None;
    let mut kind = ObjectKind::Other;
    let mut size = None;
    let mut seen = std::collections::BTreeSet::new();
    for attribute in items {
        let Value::Struct(fields) = attribute else {
            return Err(invalid());
        };
        let [Value::Str(key), Value::Uint32(status), Value::Variant(value)] = fields.as_slice()
        else {
            return Err(invalid());
        };
        if key.len() > MAX_TEXT || *status > 1 || !seen.insert(key) {
            return Err(invalid());
        }
        match (key.as_str(), &**value) {
            ("standard::name", v) => name = Some(bytes(v)?),
            ("standard::display-name", Value::Str(s)) if s.len() <= MAX_TEXT => {
                display = Some(s.clone())
            }
            ("standard::type", Value::Uint32(t)) => {
                kind = match t {
                    1 => ObjectKind::File,
                    2 => ObjectKind::Directory,
                    _ => ObjectKind::Other,
                }
            }
            ("standard::size", Value::Uint64(n)) => size = Some(*n),
            ("standard::display-name" | "standard::type" | "standard::size", _) => {
                return Err(invalid())
            }
            _ => {}
        }
    }
    let name = if component {
        name.ok_or_else(invalid)?
    } else {
        name.unwrap_or_default()
    };
    if name.len() > MAX_TEXT
        || component
            && (name.is_empty() || name.contains('/') || matches!(name.as_str(), "." | ".."))
    {
        return Err(invalid());
    }
    Ok(Entry {
        name: name.clone(),
        display_name: display.unwrap_or(name),
        kind,
        size,
    })
}
pub fn query(
    native: &Native,
    lease: lease_registry::Lease,
    bound: Arc<Until>,
) -> Result<Entry, Failure> {
    let response = native.endpoint.call(
        lease.clone(),
        "QueryInfo",
        vec![
            byte_string(&lease.base),
            Value::Str(ATTRIBUTES.into()),
            Value::Uint32(1),
            Value::Str(String::new()),
        ],
        endpoint::Kind::Simple,
        None,
        bound,
    )?;
    native.api.check_reply(&response.message)?;
    let [value] = response.message.body.as_slice() else {
        return Err(invalid());
    };
    info(value, false)
}
pub fn collect(
    native: &Native,
    lease: lease_registry::Lease,
    bound: Arc<Until>,
) -> (Vec<Entry>, Completeness) {
    let response = native.endpoint.call(
        lease.clone(),
        "Enumerate",
        vec![
            byte_string(&lease.base),
            Value::Str(String::new()),
            Value::Str(ATTRIBUTES.into()),
            Value::Uint32(1),
            Value::Str(String::new()),
        ],
        endpoint::Kind::Enumeration,
        None,
        bound,
    );
    match response {
        Ok(response) => {
            let failure = if response.message.kind == MessageKind::Error {
                native.api.check_reply(&response.message).err()
            } else {
                response.local_failure
            };
            let complete = match failure {
                None => Completeness::Complete,
                Some(failure) if response.entries.is_empty() => Completeness::Failed { failure },
                Some(failure) => Completeness::Partial {
                    failure: Some(failure),
                },
            };
            (response.entries, complete)
        }
        Err(failure) => (Vec::new(), Completeness::Failed { failure }),
    }
}
pub fn enumerate(native: &Native, object: ObjectRef) -> Enumeration {
    let (entries, completeness) = match native.file(&object) {
        Ok(lease) => collect(native, lease, endpoint::bound("gvfs.enumerate", 60)),
        Err(failure) => (Vec::new(), Completeness::Failed { failure }),
    };
    Enumeration {
        object,
        entries,
        cursor: None,
        completeness,
    }
}
pub fn capabilities(
    native: &Native,
    root: lease_registry::Lease,
    transport: Transport,
) -> Capabilities {
    capabilities_with(transport, || {
        let bound = endpoint::bound("gvfs.stream_probe", 60);
        let mut folders = std::collections::VecDeque::from([(root, 0)]);
        let mut visited = 0;
        let mut supported = None;
        'scan: while let Some((folder, depth)) = folders.pop_front() {
            visited += 1;
            if visited > 32 {
                break;
            }
            let (entries, complete) = collect(native, folder.clone(), Arc::clone(&bound));
            if !matches!(complete, Completeness::Complete) {
                break;
            }
            for entry in entries.into_iter().take(128) {
                let mut child = folder.clone();
                child.base = format!("{}/{}", folder.base.trim_end_matches('/'), entry.name);
                match entry.kind {
                    ObjectKind::File => {
                        supported = stream_probe::probe(native, child, Arc::clone(&bound));
                        break 'scan;
                    }
                    ObjectKind::Directory if depth < 4 && folders.len() < 32 => {
                        folders.push_back((child, depth + 1))
                    }
                    _ => {}
                }
            }
        }
        supported
    })
}
pub fn capabilities_with(transport: Transport, mtp: impl FnOnce() -> Option<bool>) -> Capabilities {
    let stream_read = match transport {
        Transport::Gphoto | Transport::SmbServer => Some(false),
        Transport::Mtp => mtp(),
        _ => Some(true),
    };
    Capabilities {
        native_list: true,
        // A share list names shares; it has no files to import.
        native_pull: transport != Transport::SmbServer,
        stream_read,
        read_only_projection: stream_read == Some(true),
    }
}
