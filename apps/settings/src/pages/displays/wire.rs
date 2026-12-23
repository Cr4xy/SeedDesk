//! The desktop's `display_settings` service, version 1: what it says and what it can be asked. The
//! desktop's side is `crates/seeddesk-desktop/src/desktop/display_service.rs`.

use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "display_settings";
pub const VERSION: u32 = 1;

#[derive(Serialize)]
pub struct Request<'a> {
    service: &'static str,
    version: u32,
    #[serde(flatten)]
    operation: Operation<'a>,
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum Operation<'a> {
    Query,
    /// Makes one choice in `draft`, or in the arrangement in use where there is none yet.
    StageDisplays {
        draft: Option<&'a serde_json::Value>,
        display: &'a str,
        edit: &'a Edit,
    },
    ApplyDisplays {
        draft: &'a serde_json::Value,
    },
    SetColor {
        mode: NightLight,
        kelvin: u16,
        start_minute: u16,
        end_minute: u16,
        temporary: Temporary,
    },
    ImportIcc {
        display: &'a str,
        /// The path's bytes, which need not be text.
        path: &'a [u8],
    },
    RemoveIcc {
        display: &'a str,
    },
}

impl<'a> Request<'a> {
    pub const fn of(operation: Operation<'a>) -> Self {
        Self {
            service: SERVICE,
            version: VERSION,
            operation,
        }
    }

    pub const fn query() -> Self {
        Self::of(Operation::Query)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "edit", rename_all = "snake_case")]
pub enum Edit {
    Enabled { on: bool },
    Primary,
    Mirror { on: bool },
    Place { side: Side, beside: String },
    Resolution { width: i32, height: i32 },
    RefreshRate { refresh_mhz: i32 },
    Orientation { orientation: Orientation },
    Scale { percent: u32 },
    MenuBar { on: bool },
    MenuBarEdge { edge: Edge },
    AdaptiveSync { on: bool },
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    DisplaySettings {
        version: u32,
        #[serde(flatten)]
        snapshot: Box<Snapshot>,
    },
    Staged {
        version: u32,
        #[serde(flatten)]
        staged: Box<Staged>,
    },
    Refused {
        version: u32,
        reason: String,
    },
}

impl Reply {
    pub const fn version(&self) -> u32 {
        match self {
            Self::DisplaySettings { version, .. }
            | Self::Staged { version, .. }
            | Self::Refused { version, .. } => *version,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Snapshot {
    /// Something is being tried, saved or read.
    pub settling: bool,
    pub outcome: Option<Outcome>,
    /// What is wrong now, in the person's language.
    pub problems: Vec<String>,
    pub displays: Vec<Display>,
    pub color: Color,
}

/// How the last change to the displays ended.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Kept,
    Reverted,
    Recovered,
    ApplyFailed,
    SaveFailed,
    RecoveryFailed,
}

/// An arrangement that is not in use yet.
#[derive(Clone, Debug, Deserialize)]
pub struct Staged {
    /// The desktop's own account of it, sent back with the next request as it came.
    pub draft: serde_json::Value,
    pub displays: Vec<Display>,
    pub changed: bool,
    /// Why it cannot be applied, in the person's language.
    pub obstacle: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Display {
    pub connector: String,
    pub monitor: Option<Monitor>,
    pub enabled: bool,
    pub primary: bool,
    pub mirrored: bool,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub place: Option<Place>,
    pub resolution: Resolution,
    pub resolutions: Vec<Resolution>,
    pub refresh_mhz: i32,
    pub refresh_rates: Vec<i32>,
    pub orientation: Orientation,
    pub orientations: Vec<Orientation>,
    pub scale_percent: u32,
    pub scales: Vec<u32>,
    pub menu_bar: bool,
    pub menu_bar_edge: Edge,
    /// None where it has no menu bar of its own.
    pub menu_bar_edges: Vec<Edge>,
    pub adaptive_sync: bool,
    pub adaptive_sync_available: bool,
    pub adaptive_sync_refused: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Monitor {
    pub manufacturer: String,
    pub product_code: u16,
}

/// The side of `beside` on which a display stands.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Place {
    pub side: Side,
    pub beside: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
    Above,
    Below,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct Resolution {
    pub width: i32,
    pub height: i32,
}

/// How far the picture is turned clockwise: not at all, a quarter, a half and three quarters.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    Landscape,
    Portrait,
    Inverted,
    PortraitLeft,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Bottom,
    Left,
    Top,
    Right,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Color {
    pub mode: NightLight,
    pub kelvin: u16,
    pub lowest_kelvin: u16,
    pub highest_kelvin: u16,
    /// Minutes after midnight.
    pub start_minute: u16,
    pub end_minute: u16,
    pub temporary: Temporary,
    /// The colors are warmer now.
    pub warm: bool,
    /// The display whose new profile is being read.
    pub importing: Option<String>,
    pub profiles: Vec<Profile>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NightLight {
    Off,
    Manual,
    Scheduled,
}

/// A choice that stands until the schedule's next start or end.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Temporary {
    Follow,
    On,
    Off,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Profile {
    pub display: String,
    pub name: Option<String>,
    /// The monitor does not say which one it is, so a profile lasts for this session.
    pub session_only: bool,
    /// What is known about the colors it shows, in the person's language.
    pub status: String,
}
