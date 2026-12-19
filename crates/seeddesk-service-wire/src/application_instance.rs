//! Exact application-instance data; authority comes from broker authentication.
use serde::{Deserialize, Serialize};

/// Broker-authenticated identity of one exact launch, or one untracked service process when launch
/// ancestry is unrecoverable. Prevents cross-instance authorization when application IDs or private
/// D-Bus unique names repeat across buses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "identity", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopApplicationInstance {
    Launch { serial: u64 },
    Process { pid: u32, start_ticks: u64 },
}
