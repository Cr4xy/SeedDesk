//! The desktop's `power_settings` service, version 1: what it says and what it can be asked. The
//! desktop's side is `crates/seeddesk-desktop/src/desktop/power_service.rs`.

use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "power_settings";
pub const VERSION: u32 = 1;

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum Request<'a> {
    Query {
        service: &'static str,
        version: u32,
        /// Read the monitors and keyboard lights anew, which takes a moment.
        measure: bool,
    },
    Set {
        service: &'static str,
        version: u32,
        change: &'a Change,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "setting", rename_all = "snake_case")]
pub enum Change {
    ChargeLimit {
        battery: String,
        on: bool,
    },
    LockAfter {
        seconds: u64,
    },
    PowerProfile {
        profile: Profile,
    },
    Idle {
        supply: Supply,
        step: IdleStep,
        seconds: u64,
    },
    Lid {
        place: LidPlace,
        action: LidAction,
    },
    ManageLid {
        on: bool,
    },
    Backlight {
        device: Option<String>,
    },
    PanelBrightness {
        device: String,
        percent: u8,
    },
    DeviceBrightness {
        device: String,
        level: u32,
    },
    SensorDisplay {
        display: SensorDisplay,
    },
    AutomaticBrightness {
        on: bool,
    },
    ResumeAutomaticBrightness,
    AutomaticRotation {
        on: bool,
    },
    RotationLock {
        on: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Supply {
    Battery,
    Ac,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleStep {
    Blank,
    Off,
    Suspend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LidPlace {
    Battery,
    Ac,
    Docked,
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Reply {
    PowerSettings {
        version: u32,
        #[serde(flatten)]
        snapshot: Box<Snapshot>,
    },
    Refused {
        version: u32,
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize)]
pub struct Snapshot {
    /// Something asked for is still being carried out or saved.
    pub settling: bool,
    /// What went wrong, in the person's language.
    pub problems: Vec<String>,
    pub battery: Battery,
    pub charge: Charge,
    pub lock: Lock,
    pub profiles: Option<Profiles>,
    pub idle: Idle,
    pub lid: Lid,
    pub backlights: Backlights,
    pub lights: Vec<Light>,
    pub sensors: Sensors,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Battery {
    pub status: BatteryStatus,
    pub percent: Option<u8>,
    pub critical_action: CriticalAction,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BatteryStatus {
    Absent,
    Charging,
    Discharging,
    Full,
    Holding,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CriticalAction {
    Unknown,
    PowerOff,
    Suspend,
    Hibernate,
    HybridSleep,
    Ignore,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Charge {
    pub batteries: Vec<ChargeLimit>,
    pub changing: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ChargeLimit {
    pub id: String,
    pub name: String,
    pub supported: bool,
    pub enabled: Option<bool>,
    pub end: Option<u8>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Lock {
    pub after_seconds: u64,
    pub choices: Vec<u64>,
    pub keep_awake: KeepAwake,
}

#[derive(Clone, Debug, Deserialize)]
pub struct KeepAwake {
    pub active: bool,
    pub sources: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    PowerSaver,
    Balanced,
    Performance,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Profiles {
    pub available: Vec<Profile>,
    pub active: Profile,
    pub performance_degraded: Option<String>,
    pub holds: Vec<Hold>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Hold {
    pub profile: Profile,
    pub application: String,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Idle {
    pub choices: Vec<u64>,
    pub can_suspend: bool,
    pub battery: IdleTimes,
    pub ac: IdleTimes,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct IdleTimes {
    pub blank: u64,
    pub off: u64,
    pub suspend: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Lid {
    pub present: bool,
    pub manage: bool,
    pub owner: LidOwner,
    pub choices: Vec<LidAction>,
    pub battery: LidAction,
    pub ac: LidAction,
    pub docked: LidAction,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LidOwner {
    Host,
    ServiceUnavailable,
    NoLid,
    OtherDesktop,
    SeedDesk,
    Waiting,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LidAction {
    Suspend,
    Lock,
    Nothing,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Backlights {
    pub devices: Vec<Panel>,
    /// The device the person chose; none while the desktop chooses.
    pub chosen: Option<String>,
    /// The device in use, which is none while the chosen one is gone.
    pub selected: Option<String>,
    pub writable: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Panel {
    pub id: String,
    pub name: String,
    pub percent: u8,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LightKind {
    Keyboard,
    Monitor,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Light {
    pub id: String,
    pub name: String,
    pub kind: LightKind,
    pub level: u32,
    pub maximum: u32,
    pub writable: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct SensorDisplay {
    pub connector: String,
    pub monitor_fingerprint: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Sensors {
    pub displays: Vec<SensorDisplay>,
    pub chosen: Option<SensorDisplay>,
    pub brightness: bool,
    pub brightness_status: SensorStatus,
    pub brightness_paused: bool,
    pub rotation: bool,
    pub rotation_status: SensorStatus,
    pub rotation_locked: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SensorStatus {
    Off,
    NoTarget,
    TargetUnavailable,
    Paused,
    RotationLocked,
    ManualOverride,
    NoNativeBacklight,
    Connecting,
    ServiceUnavailable,
    SensorMissing,
    ClaimPending,
    ClaimRefused,
    WaitingForReading,
    Applying,
    Active,
    Failed,
}
