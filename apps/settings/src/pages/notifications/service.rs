//! The bounded desktop protocol, called only by a Settings worker.

use seeddesk_app_services::desktop_service::{self, NoAnswer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub(super) const PAGE_SIZE: usize = 12;
const MAX_REPLY_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Alert,
    #[serde(rename = "history")]
    HistoryOnly,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Application {
    pub source: String,
    pub label: String,
    pub icon: Option<String>,
    pub mode: Mode,
    /// Metadata availability, not permission to forget a saved choice.
    pub available: bool,
    /// Decoded on the worker with the snapshot, never while painting.
    #[serde(skip)]
    pub thumbnail: Option<Thumbnail>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumbnail {
    /// A 16 by 16 image of premultiplied RGBA pixels from the desktop's
    /// existing application-picture cache.
    pub pixels: Vec<[u8; 4]>,
}

fn thumbnail(icon: &str) -> Result<Option<Thumbnail>, ()> {
    let Some(hex) = icon.strip_prefix("rgba16:") else {
        return Ok(None);
    };
    if hex.len() != 16 * 16 * 4 * 2 {
        return Err(());
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(()),
    };
    let bytes = hex
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| Ok(digit(pair[0])? * 16 + digit(pair[1])?))
        .collect::<Result<Vec<u8>, ()>>()?;
    Ok(Some(Thumbnail {
        pixels: bytes.as_chunks::<4>().0.to_vec(),
    }))
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub version: u32,
    pub rows: Vec<Application>,
    pub offset: usize,
    pub next: Option<usize>,
    pub do_not_disturb: bool,
    pub saving: bool,
    pub unsaved: bool,
    pub error: Option<String>,
    pub unclassified: usize,
}

pub(super) fn valid_source(source: &str) -> bool {
    source.len() <= 256
        && !source.chars().any(char::is_control)
        && source
            .strip_prefix("catalog:")
            .or_else(|| source.strip_prefix("desktop:"))
            .is_some_and(|id| !id.is_empty())
}

pub(super) fn decode(bytes: &[u8]) -> Result<Snapshot, ()> {
    if bytes.len() > MAX_REPLY_BYTES {
        return Err(());
    }
    let mut snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|_| ())?;
    let plain =
        |text: &str, limit: usize| text.len() <= limit && !text.chars().any(char::is_control);
    let unique = snapshot
        .rows
        .iter()
        .map(|row| &row.source)
        .collect::<BTreeSet<_>>();
    if snapshot.version != 1
        || snapshot.rows.len() > PAGE_SIZE
        || unique.len() != snapshot.rows.len()
        || snapshot.rows.iter().any(|row| {
            !valid_source(&row.source)
                || row.label.is_empty()
                || !plain(&row.label, 1024)
                || row.icon.as_deref().is_some_and(|icon| !plain(icon, 4096))
        })
        || snapshot
            .error
            .as_deref()
            .is_some_and(|error| error.len() > 8192)
        || snapshot.next.is_some_and(|next| {
            snapshot.rows.is_empty()
                || snapshot.offset.checked_add(snapshot.rows.len()) != Some(next)
        })
    {
        return Err(());
    }
    for row in &mut snapshot.rows {
        row.thumbnail = row.icon.as_deref().map(thumbnail).transpose()?.flatten();
    }
    Ok(snapshot)
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(super) enum Operation {
    Query,
    Set { source: String, mode: Mode },
    SetDnd { enabled: bool },
    Retry,
}

#[derive(Serialize)]
pub(super) struct Request {
    service: &'static str,
    version: u32,
    pub offset: usize,
    #[serde(flatten)]
    pub operation: Operation,
}

impl Request {
    pub fn new(offset: usize, operation: Operation) -> Self {
        Self {
            service: "notification_preferences",
            version: 1,
            offset,
            operation,
        }
    }
}

pub(super) type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

pub(super) fn relay() -> Relay {
    Box::new(desktop_service::call_for_answer)
}
