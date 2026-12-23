//! Decode only the existing read-only file facts, preserving terminal evidence.
use super::native::Native;
use super::*;
use crate::dbus::{MessageKind, Value};
use seeddesk_core::clock::Until;
use tracker_protocol::{byte_string, bytes, invalid};
/// What the entries of one frame may take up written out, which leaves the rest
/// of a packet to the snapshot and the object named beside them.
pub const PART_BYTES: usize = MAX_PACKET / 4;
pub const ATTRIBUTES: &str =
    "standard::name,standard::display-name,standard::type,standard::size,time::modified";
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
    let mut modified = None;
    let mut seen = std::collections::BTreeSet::new();
    for attribute in items {
        let Value::Struct(fields) = attribute else {
            return Err(invalid());
        };
        let [Value::Str(key), Value::Uint32(status), Value::Variant(value)] = fields.as_slice()
        else {
            return Err(invalid());
        };
        if key.len() > MAX_TEXT || !seen.insert(key) {
            return Err(invalid());
        }
        // A date only informs, so one the backend could not read leaves the
        // entry without a date rather than out of the listing.
        if key == "time::modified" {
            modified = (*status <= 1).then(|| seconds(value)).flatten();
            continue;
        }
        if *status > 1 {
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
        modified,
    })
}
/// The date a backend states, or nothing. GIO's attribute status says only
/// how *setting* an attribute went and is "unset" on every attribute that was
/// merely read, so an absent date shows in the value's type. Backends write
/// zero for a date their server or device left out.
fn seconds(value: &Value) -> Option<i64> {
    let Value::Uint64(seconds) = value else {
        return None;
    };
    i64::try_from(*seconds).ok().filter(|seconds| *seconds != 0)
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
/// The entries a listing has ready to hand on, in pieces one frame can carry.
#[derive(Default)]
pub struct Parts {
    entries: Vec<Entry>,
    bytes: usize,
    found: bool,
}
impl Parts {
    /// Takes `entries` in, handing on every piece that became full.
    pub fn add(&mut self, entries: Vec<Entry>, part: &mut impl FnMut(Vec<Entry>)) {
        for entry in entries {
            let bytes = entry_bytes(&entry);
            if self.entries.len() == PAGE_SIZE
                || !self.entries.is_empty() && self.bytes + bytes > PART_BYTES
            {
                self.flush(part);
            }
            self.found = true;
            self.bytes += bytes;
            self.entries.push(entry);
        }
    }
    pub fn flush(&mut self, part: &mut impl FnMut(Vec<Entry>)) {
        self.bytes = 0;
        if !self.entries.is_empty() {
            part(std::mem::take(&mut self.entries));
        }
    }
}
/// How long entries already read wait for more to share a piece with. Well
/// within what a caller waits for its next page, so a slow device's listing
/// goes on arriving.
const HOLD_SECONDS: u64 = 2;

/// What one entry takes up in a frame.
pub fn entry_bytes(entry: &Entry) -> usize {
    serde_json::to_vec(entry).map_or(PART_BYTES, |body| body.len() + 1)
}
fn completeness(failure: Option<Failure>, found: bool) -> Completeness {
    match failure {
        None => Completeness::Complete,
        Some(failure) if !found => Completeness::Failed { failure },
        Some(failure) => Completeness::Partial {
            failure: Some(failure),
        },
    }
}
fn request(lease: &lease_registry::Lease) -> Vec<Value> {
    vec![
        byte_string(&lease.base),
        Value::Str(String::new()),
        Value::Str(ATTRIBUTES.into()),
        Value::Uint32(1),
        Value::Str(String::new()),
    ]
}
fn ending(native: &Native, response: &endpoint::Response) -> Option<Failure> {
    if response.message.kind == MessageKind::Error {
        native.api.check_reply(&response.message).err()
    } else {
        response.local_failure.clone()
    }
}
/// One whole listing within `bound`, for the probe of a newly opened phone.
pub fn collect(
    native: &Native,
    lease: lease_registry::Lease,
    bound: Arc<Until>,
) -> (Vec<Entry>, Completeness) {
    let response = native.endpoint.call(
        lease.clone(),
        "Enumerate",
        request(&lease),
        endpoint::Kind::Enumeration,
        None,
        bound,
    );
    match response {
        Ok(response) => {
            let complete = completeness(ending(native, &response), !response.entries.is_empty());
            (response.entries, complete)
        }
        Err(failure) => (Vec::new(), Completeness::Failed { failure }),
    }
}
/// Lists `object`, handing on through `part` everything that fills a piece
/// and answering with the rest and how the listing ended.
pub fn enumerate(
    native: &Native,
    object: ObjectRef,
    mut part: impl FnMut(Vec<Entry>),
) -> Enumeration {
    let mut parts = Parts::default();
    let response = native.file(&object).and_then(|lease| {
        let body = request(&lease);
        native.endpoint.stream(
            lease,
            "Enumerate",
            body,
            std::time::Duration::from_secs(HOLD_SECONDS),
            |entries| match entries {
                Some(entries) => parts.add(entries, &mut part),
                None => parts.flush(&mut part),
            },
        )
    });
    let failure = match response {
        Ok(mut response) => {
            parts.add(std::mem::take(&mut response.entries), &mut part);
            ending(native, &response)
        }
        Err(failure) => Some(failure),
    };
    let completeness = completeness(failure, parts.found);
    Enumeration {
        object,
        entries: parts.entries,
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
