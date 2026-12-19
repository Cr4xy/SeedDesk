//! Shared global-shortcut messages and bounded text.
use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "application_shortcuts";
pub const PORTAL_SERVICE: &str = "global_shortcuts";
pub const MAX_ACTIONS: usize = 32;
pub const MAX_SAVED: usize = 128;
pub const MAX_SESSIONS: usize = 8;
pub const MAX_EVENTS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub id: String,
    pub description: String,
    pub preferred_trigger: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    pub application: String,
    pub id: String,
    pub description: String,
    pub trigger: Option<String>,
    pub enabled: bool,
    /// A tombstone: registering again cannot restore withdrawn permission.
    pub revoked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Call {
    Create,
    Bind {
        request: String,
        actions: Vec<Action>,
    },
    List,
    Configure,
    Cancel {
        request: String,
    },
    Close,
    Events {
        acknowledged: u64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub service: String,
    pub version: u32,
    pub session: String,
    pub call: Call,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Activated { id: String, timestamp: u64 },
    Deactivated { id: String, timestamp: u64 },
    Changed { shortcuts: Vec<Bound> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bound {
    pub id: String,
    pub description: String,
    pub trigger_description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Accepted { shortcuts: Vec<Bound> },
    Events { sequence: u64, events: Vec<Event> },
    Refused { reason: String, cancelled: bool },
}

pub fn bounded_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
