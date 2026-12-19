//! Shared data for the pointer-only dwell aid: operates solely on the ordinary pointer stream
//! (makes no claim about head/eye tracking) and requires a supported, confirmed target before
//! acting.

use serde::{Deserialize, Serialize};

pub const DWELL_RESUME_CONTROL_ID: &str = "dwell-resume";
pub const DWELL_CANCEL_CONTROL_ID: &str = "dwell-cancel";

pub const DWELL_DELAYS_MS: [u32; 4] = [600, 1000, 1500, 2000];
pub const DWELL_TOLERANCES_PX: [u32; 3] = [4, 8, 16];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DwellSettings {
    pub on: bool,
    pub delay_ms: u32,
    /// Radius in logical pixels, independent of output scale.
    pub tolerance_px: u32,
}

impl Default for DwellSettings {
    fn default() -> Self {
        Self {
            on: false,
            delay_ms: 1000,
            tolerance_px: 8,
        }
    }
}

impl DwellSettings {
    /// Typed input has the same offered values as direct manipulation.
    pub fn normalized(self) -> Self {
        Self {
            on: self.on,
            delay_ms: *DWELL_DELAYS_MS
                .iter()
                .min_by_key(|delay| delay.abs_diff(self.delay_ms))
                .expect("dwell delays are offered"),
            tolerance_px: *DWELL_TOLERANCES_PX
                .iter()
                .min_by_key(|radius| radius.abs_diff(self.tolerance_px))
                .expect("dwell tolerances are offered"),
        }
    }
}

/// Secondary click and drag are one-shot choices; submitting either returns to primary click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DwellAction {
    #[default]
    PrimaryClick,
    SecondaryClick,
    Drag,
}

/// Session controls. These never write preferences or enable a disabled aid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DwellControl {
    Pause,
    Resume,
    Cancel,
    SelectAction { action: DwellAction },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DwellPhase {
    #[default]
    Off,
    Paused,
    /// The current surface supplies no confirmed hover target, or the local
    /// input context cannot currently authorize assisted pointer input.
    Unavailable,
    MoveToArm,
    Timing,
    AwaitingInput,
    Dragging,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DwellStatus {
    /// Session pause is independent of whether a readable recovery controller
    /// can currently be adopted. Unavailable never implies automatic resume.
    pub paused: bool,
    pub phase: DwellPhase,
    pub next_action: DwellAction,
    /// Computed on a real event or the single dwell deadline. Reading this
    /// field does not subscribe to periodic progress updates.
    pub remaining_ms: u32,
}
