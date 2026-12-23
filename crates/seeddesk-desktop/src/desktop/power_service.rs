//! Settings' **Power & Battery** page asking for, and changing, what the desktop's own Displays &
//! Power panel shows about power, automatic locking and brightness.
//!
//! The service is `power_settings`, version 1, for the Settings application alone:
//!
//! - `{"operation": "query"}` answers the whole [`Snapshot`]. With `"measure": true` the desktop
//!   also reads the known monitors and keyboard lights anew, and says `settling` until it has.
//! - `{"operation": "set", "change": {"setting": …}}` makes one [`Change`] through the functions
//!   the panel itself presses, and answers the snapshot that followed, or `refused` with a reason
//!   in the person's language.
//!
//! A change to hardware is only under way when it is answered. `settling` stands until the desktop
//! heard how it ended, and `problems` then says what went wrong.

use super::*;
use seeddesk_core::desktop_protocol::{
    BrightnessKind, ChargeThresholdControl, CriticalPowerAction, PowerProfile, PowerProfiles,
    SleepMode,
};

pub(super) const SERVICE: &str = "power_settings";
const VERSION: u32 = 1;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Query {
        service: String,
        version: u32,
        #[serde(default)]
        measure: bool,
    },
    Set {
        service: String,
        version: u32,
        change: Change,
    },
}

#[derive(Deserialize)]
#[serde(tag = "setting", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    ChargeLimit {
        battery: String,
        on: bool,
    },
    LockAfter {
        seconds: u64,
    },
    PowerProfile {
        profile: PowerProfile,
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
    /// The built-in backlight the brightness keys move; none lets the desktop choose.
    Backlight {
        device: Option<String>,
    },
    PanelBrightness {
        device: String,
        percent: u8,
    },
    /// A monitor's or a keyboard light's own level.
    DeviceBrightness {
        device: String,
        level: u32,
    },
    /// The display whose sensors automatic brightness and rotation follow.
    SensorDisplay {
        display: AutomaticDisplayTarget,
    },
    AutomaticBrightness {
        on: bool,
    },
    ResumeAutomaticBrightness {},
    AutomaticRotation {
        on: bool,
    },
    RotationLock {
        on: bool,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Supply {
    Battery,
    Ac,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum IdleStep {
    Blank,
    Off,
    Suspend,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LidPlace {
    Battery,
    Ac,
    Docked,
}

#[derive(Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Reply {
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

#[derive(Serialize)]
struct Snapshot {
    /// Something asked for is still being carried out or saved: ask again soon.
    settling: bool,
    /// What went wrong, in the person's language.
    problems: Vec<String>,
    battery: Battery,
    charge: Charge,
    lock: Lock,
    /// `null` without a power-profile service.
    profiles: Option<PowerProfiles>,
    idle: Idle,
    lid: Lid,
    backlights: Backlights,
    /// Monitors and keyboard lights by their own levels.
    lights: Vec<Light>,
    sensors: Sensors,
}

#[derive(Serialize)]
struct Battery {
    status: BatteryStatus,
    percent: Option<u8>,
    /// Whether the computer is plugged in, where anything says so.
    plugged_in: Option<bool>,
    critical_action: CriticalPowerAction,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum BatteryStatus {
    /// The computer runs plugged in and reports no battery.
    Absent,
    Charging,
    Discharging,
    Full,
    /// Plugged in, neither full nor charging, as a charge limit leaves it.
    Holding,
    Unknown,
}

#[derive(Serialize)]
struct Charge {
    batteries: Vec<ChargeThresholdControl>,
    /// The battery whose limit is being changed.
    changing: Option<String>,
}

#[derive(Serialize)]
struct Lock {
    after_seconds: u64,
    choices: &'static [u64],
    keep_awake: KeepAwake,
}

#[derive(Serialize)]
struct KeepAwake {
    active: bool,
    /// Who asks for it, where that is known.
    sources: Vec<String>,
}

#[derive(Serialize)]
struct Idle {
    choices: &'static [u64],
    can_suspend: bool,
    battery: IdleTimes,
    ac: IdleTimes,
}

#[derive(Serialize)]
struct IdleTimes {
    blank: u64,
    off: u64,
    suspend: u64,
}

#[derive(Serialize)]
struct Lid {
    present: bool,
    manage: bool,
    owner: LidOwner,
    choices: [LidAction; 3],
    battery: LidAction,
    ac: LidAction,
    docked: LidAction,
}

#[derive(Serialize)]
struct Backlights {
    devices: Vec<Panel>,
    /// The device the person chose; none while the desktop chooses.
    chosen: Option<String>,
    /// The device in use, which is none while the chosen one is gone.
    selected: Option<String>,
    writable: bool,
}

#[derive(Serialize)]
struct Panel {
    id: String,
    name: String,
    percent: u8,
}

#[derive(Serialize)]
struct Light {
    id: String,
    name: String,
    kind: BrightnessKind,
    level: u32,
    maximum: u32,
    writable: bool,
}

#[derive(Serialize)]
struct Sensors {
    displays: Vec<AutomaticDisplayTarget>,
    chosen: Option<AutomaticDisplayTarget>,
    brightness: bool,
    brightness_status: AutomaticFeatureStatus,
    /// A brightness set by hand holds automatic brightness back.
    brightness_paused: bool,
    rotation: bool,
    rotation_status: AutomaticFeatureStatus,
    rotation_locked: bool,
}

fn refused(request: u64, reason: impl Into<String>) -> DesktopAction {
    json_service_reply(
        request,
        Reply::Refused {
            version: VERSION,
            reason: reason.into(),
        },
    )
}

pub(super) fn refuse(request: u64) -> DesktopAction {
    refused(request, ui_static("Only Settings can change these."))
}

/// Answered only for the Settings application, which the broker names.
pub(super) fn handle(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let call = decode_service_call::<Request>(body, descriptor, |call| {
        let (Request::Query {
            service, version, ..
        }
        | Request::Set {
            service, version, ..
        }) = call;
        service == SERVICE && *version == VERSION
    });
    let effect =
        match call {
            None => return refused(
                request,
                ui_static(
                    "Settings and the desktop need matching versions. Close and reopen Settings.",
                ),
            ),
            Some(Request::Query { measure, .. }) => {
                if measure {
                    measure_lights(state)
                } else {
                    DesktopAction::None
                }
            }
            Some(Request::Set { .. }) if blocked(state) => {
                return refused(
                    request,
                    ui_static("The desktop is locked or waiting for an answer."),
                );
            }
            Some(Request::Set { change, .. }) => match set(state, change) {
                Ok(effect) => effect,
                Err(reason) => return refused(request, reason),
            },
        };
    let reply = Reply::PowerSettings {
        version: VERSION,
        snapshot: Box::new(snapshot(state)),
    };
    desktop_actions([json_service_reply(request, reply), effect])
}

/// Reads the levels of the devices the page shows; a computer without one is asked nothing.
fn measure_lights(state: &mut DesktopState) -> DesktopAction {
    let known = [BrightnessKind::Monitor, BrightnessKind::Keyboard].map(|kind| {
        let controls = &state.power.brightness_controls;
        (controls.iter().any(|control| control.kind == kind)).then_some(kind)
    });
    let mut actions = Vec::new();
    for kind in known.into_iter().flatten() {
        actions.push(refresh_power_brightness(state, kind));
    }
    desktop_actions(actions)
}

/// The choices this page changes, as the settings file keeps them.
fn choices(
    persistent: &PersistentState,
) -> (
    &PowerPreferences,
    &LockAfterSeconds,
    &AutomaticDisplayPreferences,
) {
    (
        &persistent.power,
        &persistent.lock_after_seconds,
        &persistent.automatic_display,
    )
}

fn set(state: &mut DesktopState, change: Change) -> Result<DesktopAction, String> {
    let gone = || ui_text("That device or display is no longer connected.");
    let before = persistent_state(state);
    // The panel's own notice band says what an earlier press came to. This one is answered here.
    update_generation_state(state, |generation| {
        generation.power.notice = None;
        generation.power.charge.refusal = None;
    });
    let mut preferences = before.power.clone();
    let effect = match change {
        Change::ChargeLimit { battery, on } => {
            if generation_state(state).power.charge.pending.is_some() {
                return Err(ui_text(
                    "The last charge limit change is still waiting to be confirmed.",
                ));
            }
            request_charge_threshold(state, &battery, on)
        }
        Change::LockAfter { seconds } => {
            offered(seconds, before.lock_after_seconds.0)?;
            choose_lock_after(state, seconds);
            DesktopAction::None
        }
        Change::PowerProfile { profile } => request_power_profile(state, profile),
        Change::Idle {
            supply,
            step,
            seconds,
        } => {
            let kept = match (supply, step) {
                (Supply::Battery, IdleStep::Blank) => &mut preferences.blank_battery_seconds,
                (Supply::Battery, IdleStep::Off) => &mut preferences.off_battery_seconds,
                (Supply::Battery, IdleStep::Suspend) => &mut preferences.suspend_battery_seconds,
                (Supply::Ac, IdleStep::Blank) => &mut preferences.blank_ac_seconds,
                (Supply::Ac, IdleStep::Off) => &mut preferences.off_ac_seconds,
                (Supply::Ac, IdleStep::Suspend) => &mut preferences.suspend_ac_seconds,
            };
            offered(seconds, *kept)?;
            *kept = seconds;
            change_power_preferences(state, preferences)
        }
        Change::Lid { place, action } => {
            match place {
                LidPlace::Battery => preferences.lid_battery = action,
                LidPlace::Ac => preferences.lid_ac = action,
                LidPlace::Docked => preferences.lid_docked = action,
            }
            change_power_preferences(state, preferences)
        }
        Change::ManageLid { on } => {
            preferences.manage_lid = on;
            change_power_preferences(state, preferences)
        }
        Change::Backlight { device } => {
            if let Some(device) = &device {
                if !state.power.backlights.iter().any(|b| b.id == *device) {
                    return Err(gone());
                }
            }
            preferences.backlight = device;
            change_power_preferences(state, preferences)
        }
        Change::PanelBrightness { device, percent } => {
            if selected_backlight(state).is_none_or(|light| light.id != device) {
                return Err(gone());
            }
            request_panel_brightness(state, |_| percent.clamp(1, 100))
        }
        Change::DeviceBrightness { device, level } => {
            request_device_brightness(state, &device, level)
        }
        Change::SensorDisplay { display } => {
            let target = automatic_display_view(state)
                .candidates
                .into_iter()
                .find(|candidate| display.matches(candidate))
                .ok_or_else(gone)?;
            automatic_display_command(state, AutomaticDisplayCommand::Select(target))
        }
        Change::AutomaticBrightness { on } => {
            automatic_display_command(state, AutomaticDisplayCommand::Ambient(on))
        }
        Change::ResumeAutomaticBrightness {} => {
            automatic_display_command(state, AutomaticDisplayCommand::ResumeAmbient)
        }
        Change::AutomaticRotation { on } => {
            automatic_display_command(state, AutomaticDisplayCommand::Rotation(on))
        }
        Change::RotationLock { on } => {
            automatic_display_command(state, AutomaticDisplayCommand::RotationLock(on))
        }
    };
    let power = &generation_state(state).power;
    let refusal = power
        .notice
        .map(|notice| power_notice_text(notice).to_owned())
        .or_else(|| power.charge.refusal.and(charge_notice(&power.charge)));
    if let Some(reason) = refusal {
        // Settings says it, so the panel's notice band need not say it again.
        update_generation_state(state, |generation| {
            generation.power.notice = None;
            generation.power.charge.refusal = None;
        });
        return Err(reason);
    }
    if choices(&persistent_state(state)) != choices(&before) {
        update_generation_state(state, |generation| {
            generation.power.save_pending = true;
            generation.power.save_failed = false;
        });
    }
    Ok(effect)
}

/// Only a time the panel offers is taken, or the one already kept.
fn offered(seconds: u64, kept: u64) -> Result<(), String> {
    if seconds == kept || LOCK_AFTER_CHOICES_SECONDS.contains(&seconds) {
        Ok(())
    } else {
        Err(ui_text("Choose one of the times offered."))
    }
}

/// The settings file was written, or could not be. A receipt for choices since replaced by newer
/// ones says nothing about those.
pub(super) fn preferences_saved(
    state: &mut DesktopState,
    saved: &serde_json::Value,
    error: Option<&str>,
) {
    let policy = &generation_state(state).power;
    if !policy.save_pending && policy.save_failed == error.is_some() {
        return;
    }
    let Ok(saved) = serde_json::from_value::<PersistentState>(saved.clone()) else {
        return;
    };
    if choices(&saved) != choices(&persistent_state(state)) {
        return;
    }
    update_generation_state(state, |generation| {
        generation.power.save_pending = false;
        generation.power.save_failed = error.is_some();
    });
}

fn settling(state: &DesktopState) -> bool {
    let policy = &generation_state(state).power;
    policy.save_pending
        || policy.pending_purpose == Some(PendingPowerPurpose::PanelBrightness)
        || policy.profile_pending.is_some()
        || !policy.refresh_pending.is_empty()
        || !policy.device_pending.is_empty()
        || policy
            .charge
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.unconfirmed())
}

fn problems(state: &DesktopState) -> Vec<String> {
    let generation = generation_state(state);
    let policy = &generation.power;
    let unsaved = if generation.preferences_read_error.is_some() {
        Some("Your saved desktop settings could not be read, so changes made here may not be kept. Open Warnings in the bar to try again.")
    } else {
        policy
            .save_failed
            .then_some("These settings are in use, but could not be saved.")
    };
    // What became of an attempt to sleep is not this page's to say.
    let operation = policy.notice.filter(|notice| {
        matches!(
            notice,
            PowerNotice::DeviceChanged
                | PowerNotice::BrightnessFailed
                | PowerNotice::ProfileFailed
                | PowerNotice::RefreshFailed
                | PowerNotice::TimedOut
        )
    });
    unsaved
        .map(ui_text)
        .into_iter()
        .chain(operation.map(|notice| power_notice_text(notice).to_owned()))
        .chain(charge_notice(&policy.charge))
        .collect()
}

fn battery(state: &DesktopState) -> Battery {
    let power = &state.power;
    let plugged_in = power.on_battery.map(|on_battery| !on_battery);
    let status = match (power.battery_percent, plugged_in) {
        (None, Some(true)) => BatteryStatus::Absent,
        (None, _) => BatteryStatus::Unknown,
        (Some(_), _) if power.charging => BatteryStatus::Charging,
        (Some(_), Some(false)) => BatteryStatus::Discharging,
        (Some(100), Some(true)) => BatteryStatus::Full,
        (Some(_), Some(true)) => BatteryStatus::Holding,
        (Some(_), None) => BatteryStatus::Unknown,
    };
    Battery {
        status,
        percent: power.battery_percent,
        plugged_in,
        critical_action: power.critical_action,
    }
}

fn snapshot(state: &DesktopState) -> Snapshot {
    let persistent = persistent_state(state);
    let preferences = &persistent.power;
    let power = &state.power;
    let usable = power.session_active && !power.preparing;
    let automatic = automatic_display_view(state);
    Snapshot {
        settling: settling(state),
        problems: problems(state),
        battery: battery(state),
        charge: Charge {
            batteries: charge_controls(state).to_vec(),
            changing: generation_state(state)
                .power
                .charge
                .pending
                .as_ref()
                .map(|pending| pending.battery.id.clone()),
        },
        lock: Lock {
            after_seconds: persistent.lock_after_seconds.0,
            choices: LOCK_AFTER_CHOICES_SECONDS,
            keep_awake: KeepAwake {
                active: automatic_idle_inhibited(state),
                sources: idle_inhibitor_sources(state),
            },
        },
        profiles: power.power_profiles.clone(),
        idle: Idle {
            choices: LOCK_AFTER_CHOICES_SECONDS,
            can_suspend: power.can_sleep(SleepMode::Suspend),
            battery: IdleTimes {
                blank: preferences.blank_battery_seconds,
                off: preferences.off_battery_seconds,
                suspend: preferences.suspend_battery_seconds,
            },
            ac: IdleTimes {
                blank: preferences.blank_ac_seconds,
                off: preferences.off_ac_seconds,
                suspend: preferences.suspend_ac_seconds,
            },
        },
        lid: Lid {
            present: power.lid_closed.is_some(),
            manage: preferences.manage_lid,
            owner: lid_owner(state),
            choices: [LidAction::Suspend, LidAction::Lock, LidAction::Nothing],
            battery: preferences.lid_battery,
            ac: preferences.lid_ac,
            docked: preferences.lid_docked,
        },
        backlights: Backlights {
            devices: power
                .backlights
                .iter()
                .map(|light| Panel {
                    id: light.id.clone(),
                    name: light.name.clone(),
                    percent: panel_brightness_target(state, light),
                })
                .collect(),
            chosen: preferences.backlight.clone(),
            selected: selected_backlight(state).map(|light| light.id.clone()),
            writable: usable && power.connected,
        },
        lights: power
            .brightness_controls
            .iter()
            .map(|light| Light {
                id: light.id.clone(),
                name: light.name.clone(),
                kind: light.kind,
                level: device_brightness_target(state, light),
                maximum: light.maximum,
                writable: usable && light.writable,
            })
            .collect(),
        sensors: Sensors {
            displays: automatic
                .candidates
                .iter()
                .filter_map(AutomaticDisplayTarget::of)
                .collect(),
            chosen: automatic.preferences.target.clone(),
            brightness: automatic.preferences.ambient_enabled,
            brightness_status: automatic.ambient,
            brightness_paused: automatic.preferences.manual_override,
            rotation: automatic.preferences.rotation_enabled,
            rotation_status: automatic.rotation,
            rotation_locked: automatic.preferences.rotation_locked,
        },
    }
}
