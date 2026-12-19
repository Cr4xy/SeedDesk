//! Generic owner-confirmed pointer authority, separate from physical buttons.

use super::*;
pub use seeddesk_ui_contract::pointer::{PointerControl, PointerOperation, PointerTarget};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopPointerAssistance {
    pub position: Point,
    pub context: u64,
    pub motion_serial: u64,
    pub physical_hold: bool,
    pub window: Option<u64>,
    pub observation: u32,
    /// Coordinates are in the canonical desktop's logical space.
    pub target: Option<PointerTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerAssistRequest {
    /// Operation identity; a drop has a newer identity than its drag start.
    pub request: u64,
    /// Identity of the held gesture (the start request), or the click itself.
    pub gesture: u64,
    pub context: u64,
    pub motion_serial: u64,
    pub window: Option<u64>,
    pub observation: u32,
    pub target: Option<PointerTarget>,
    pub operation: PointerOperation,
}
