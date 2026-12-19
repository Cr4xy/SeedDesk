//! Content-free owner contract for assisted pointer input.
//!
//! A provider opts in only to operations it can validate and cancel. A target
//! is a control incarnation in its current interaction map, never keyboard
//! focus, a label, or a guessed window centre.

use serde::{Deserialize, Serialize};

pub const POINTER_PRIMARY_CLICK: u32 = 1;
pub const POINTER_SECONDARY_CLICK: u32 = 2;
pub const POINTER_DRAG: u32 = 4;
pub const POINTER_OPERATIONS: u32 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerRectangle {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PointerRectangle {
    pub fn contains(self, x: f64, y: f64) -> bool {
        x.is_finite()
            && y.is_finite()
            && self.width > 0
            && self.height > 0
            && x >= f64::from(self.x)
            && y >= f64::from(self.y)
            && x < f64::from(self.x) + f64::from(self.width)
            && y < f64::from(self.y) + f64::from(self.height)
    }
}

/// The meaning a participating aid controller explicitly assigns a control.
/// The generation authenticates the controller and decides paused policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum PointerControl {
    #[default]
    Ordinary = 0,
    Resume = 1,
    Cancel = 2,
}
impl PointerControl {
    pub fn from_wire(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Ordinary),
            1 => Some(Self::Resume),
            2 => Some(Self::Cancel),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerTarget {
    /// Must change (or bump revision) when reusing a slot or changing an action's recipient.
    pub identity: String,
    /// Nonzero monotonic revision; must bump on layout, action, enablement, or
    /// removal/reappearance.
    pub revision: u64,
    pub rectangle: PointerRectangle,
    pub operations: u32,
    #[serde(default)]
    pub control: PointerControl,
}

impl PointerTarget {
    pub fn supports(&self, operation: PointerOperation) -> bool {
        !self.identity.is_empty()
            && self.revision != 0
            && self.operations & !POINTER_OPERATIONS == 0
            && self.operations & operation.capability() != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum PointerOperation {
    PrimaryClick = 0,
    SecondaryClick = 1,
    BeginDrag = 2,
    Drop = 3,
    Cancel = 4,
    Motion = 5,
}

impl PointerOperation {
    pub fn from_wire(operation: u32) -> Option<Self> {
        Some(match operation {
            0 => Self::PrimaryClick,
            1 => Self::SecondaryClick,
            2 => Self::BeginDrag,
            3 => Self::Drop,
            4 => Self::Cancel,
            5 => Self::Motion,
            _ => return None,
        })
    }

    pub fn capability(self) -> u32 {
        match self {
            Self::PrimaryClick => POINTER_PRIMARY_CLICK,
            Self::SecondaryClick => POINTER_SECONDARY_CLICK,
            Self::BeginDrag | Self::Drop | Self::Cancel | Self::Motion => POINTER_DRAG,
        }
    }
}
