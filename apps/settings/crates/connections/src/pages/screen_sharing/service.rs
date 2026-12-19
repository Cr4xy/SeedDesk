//! The bounded desktop protocol, called only by a Settings worker.

use seeddesk_app_services::desktop_service::{self, NoAnswer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const MAX_REPLY_BYTES: usize = 64 * 1024;
const MAX_PROGRAMS: usize = 16;
const MAX_DISPLAYS: usize = 8;
const MAX_TEXT_BYTES: usize = 256;
const MAX_ERROR_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    /// The installed program file, or a confined application's key, by which
    /// the desktop remembers it and Forget names it.
    pub program: String,
    /// The name of a confined application (a Flatpak or an app SeedDesk runs
    /// sandboxed), shown in place of its key. A program file has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub displays: Vec<String>,
}

impl Program {
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.program)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub version: u32,
    pub remember: bool,
    pub programs: Vec<Program>,
    pub error: Option<String>,
}

fn plain(text: &str, limit: usize) -> bool {
    !text.is_empty() && text.len() <= limit && !text.chars().any(char::is_control)
}

pub(super) fn decode(bytes: &[u8]) -> Result<Snapshot, ()> {
    if bytes.len() > MAX_REPLY_BYTES {
        return Err(());
    }
    let snapshot: Snapshot = serde_json::from_slice(bytes).map_err(|_| ())?;
    let unique = snapshot
        .programs
        .iter()
        .map(|row| &row.program)
        .collect::<BTreeSet<_>>();
    if snapshot.version != 1
        || snapshot.programs.len() > MAX_PROGRAMS
        || unique.len() != snapshot.programs.len()
        || snapshot.programs.iter().any(|row| {
            // A program file is named by its path; a confined application by
            // a key of its own, which comes with a name.
            row.program.starts_with('/') != row.name.is_none()
                || row
                    .name
                    .as_deref()
                    .is_some_and(|name| !plain(name, MAX_TEXT_BYTES))
                || !plain(&row.program, MAX_TEXT_BYTES)
                || row.displays.len() > MAX_DISPLAYS
                || row
                    .displays
                    .iter()
                    .any(|display| !plain(display, MAX_TEXT_BYTES))
        })
        || snapshot
            .error
            .as_deref()
            .is_some_and(|error| error.len() > MAX_ERROR_BYTES)
    {
        return Err(());
    }
    Ok(snapshot)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(super) enum Operation {
    Query,
    SetRemember { remember: bool },
    Forget { program: String },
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
            service: "screen_sharing_preferences",
            version: 1,
            operation,
        }
    }
}

pub(super) type Relay = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, NoAnswer> + Send>;

pub(super) fn relay() -> Relay {
    Box::new(desktop_service::call_for_answer)
}
