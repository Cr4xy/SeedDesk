//! The bounded desktop protocol for kept own-files permissions (`own_files`
//! v1), called only by the Settings form actor thread.

use seeddesk_app_services::desktop_service::{self, NoAnswer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const SERVICE: &str = "own_files";
const VERSION: u32 = 1;
const MAX_REPLY_BYTES: usize = 64 * 1024;
const MAX_ENTRIES: usize = 64;
const MAX_LABEL_BYTES: usize = 256;
const MAX_PLACE_BYTES: usize = 512;
const MAX_CODE_BYTES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub key: String,
    pub app_label: String,
    pub shown_place: String,
    pub write: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    OwnFiles { entries: Vec<Entry> },
    Unavailable { code: String },
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum WireReply {
    OwnFiles { version: u32, entries: Vec<Entry> },
    Unavailable { version: u32, code: String },
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn plain(text: &str, limit: usize) -> bool {
    !text.is_empty() && text.len() <= limit && !text.chars().any(char::is_control)
}

pub(super) fn decode(bytes: &[u8]) -> Result<Reply, ()> {
    if bytes.len() > MAX_REPLY_BYTES {
        return Err(());
    }
    match serde_json::from_slice::<WireReply>(bytes).map_err(|_| ())? {
        WireReply::OwnFiles { version, entries } => {
            if version != VERSION || entries.len() > MAX_ENTRIES {
                return Err(());
            }
            let unique = entries
                .iter()
                .map(|entry| entry.key.as_str())
                .collect::<BTreeSet<_>>();
            if unique.len() != entries.len()
                || entries.iter().any(|entry| {
                    !valid_key(&entry.key)
                        || !plain(&entry.app_label, MAX_LABEL_BYTES)
                        || !plain(&entry.shown_place, MAX_PLACE_BYTES)
                })
            {
                return Err(());
            }
            Ok(Reply::OwnFiles { entries })
        }
        WireReply::Unavailable { version, code } => {
            if version != VERSION || !plain(&code, MAX_CODE_BYTES) {
                return Err(());
            }
            Ok(Reply::Unavailable { code })
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(super) enum Operation {
    List,
    Forget { key: String },
}

#[derive(Serialize)]
pub(super) struct Request {
    service: &'static str,
    version: u32,
    #[serde(flatten)]
    pub operation: Operation,
}

impl Request {
    pub fn new(operation: Operation) -> Self {
        Self {
            service: SERVICE,
            version: VERSION,
            operation,
        }
    }
}

pub(super) type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

pub(super) fn relay() -> Relay {
    Box::new(desktop_service::call_for_answer)
}
