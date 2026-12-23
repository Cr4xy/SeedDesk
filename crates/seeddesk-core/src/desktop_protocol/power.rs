use super::*;

/// Hardware/service observations, never generation policy. Missing readings are
/// unknown, not a fabricated mains supply or empty battery.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerState {
    pub connected: bool,
    pub suspend_available: bool,
    #[serde(default)]
    pub hibernate_available: bool,
    #[serde(default)]
    pub suspend_then_hibernate_available: bool,
    pub sleep_delay: bool,
    /// Requested logind inhibitors whose descriptors are currently missing,
    /// including while acquisition is pending or its user helper is unavailable.
    pub missing_inhibitors: Vec<PowerInhibitor>,
    pub sleep_epoch: u64,
    pub preparing: bool,
    pub resume_serial: u64,
    pub lock_required: bool,
    /// Set when the display manager or `loginctl unlock-session` requests unlock while locked;
    /// cleared by the broker once the generation lowers the lock screen.
    pub unlock_requested: bool,
    /// The display manager that opened this login can show its greeter, so
    /// another account can log in beside this one. What offers that, and
    /// where, is generation policy; [`DesktopAction::SwitchUser`] asks.
    pub switch_user_available: bool,
    pub session_active: bool,
    pub lid_closed: Option<bool>,
    pub docked: Option<bool>,
    pub on_battery: Option<bool>,
    pub lid_owned: bool,
    pub other_lid_owner: bool,
    /// The active login holds logind's ordinary power-key inhibitor. Only
    /// then may generation policy answer a physical power key.
    #[serde(default)]
    pub power_key_owned: bool,
    #[serde(default)]
    pub other_power_key_owner: bool,
    pub sleep_inhibited: bool,
    pub idle_inhibited: bool,
    pub battery_percent: Option<u8>,
    pub charging: bool,
    pub battery_warning: u32,
    pub critical_action: CriticalPowerAction,
    pub backlights: Vec<Backlight>,
    #[serde(default)]
    pub brightness_controls: Vec<BrightnessControl>,
    #[serde(default)]
    pub panel_backlights: Vec<PanelBacklight>,
    #[serde(default)]
    pub sensors: SensorState,
    #[serde(default)]
    pub power_profiles: Option<PowerProfiles>,
    /// Individual UPower batteries, never the composite display device.
    #[serde(default)]
    pub charge_thresholds: Vec<ChargeThresholdControl>,
    pub display_power: DisplayPower,
    pub last_result: Option<PowerResult>,
}

impl PowerState {
    pub fn can_sleep(&self, mode: SleepMode) -> bool {
        match mode {
            SleepMode::Suspend => self.suspend_available,
            SleepMode::Hibernate => self.hibernate_available,
            SleepMode::SuspendThenHibernate => self.suspend_then_hibernate_available,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepMode {
    #[default]
    Suspend,
    Hibernate,
    SuspendThenHibernate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerProfile {
    PowerSaver,
    Balanced,
    Performance,
}

impl PowerProfile {
    pub fn service_name(self) -> &'static str {
        match self {
            Self::PowerSaver => "power-saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    pub fn from_service_name(name: &str) -> Option<Self> {
        match name {
            "power-saver" => Some(Self::PowerSaver),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerProfiles {
    pub available: Vec<PowerProfile>,
    pub active: PowerProfile,
    pub performance_degraded: Option<String>,
    pub holds: Vec<PowerProfileHold>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerProfileHold {
    pub profile: PowerProfile,
    pub application: String,
    pub reason: String,
}

/// Provider-reported charging limits. Missing numeric thresholds mean that
/// firmware chooses them or the provider does not report them. The only
/// supported operation toggles that provider's configured limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChargeThresholdControl {
    pub id: String,
    pub name: String,
    pub supported: bool,
    pub enabled: Option<bool>,
    pub start: Option<u8>,
    pub end: Option<u8>,
}

/// Monitor `id` includes its live incarnation, not just connector; keyboard LEDs may have only a
/// few steps and must permit Off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrightnessControl {
    pub id: String,
    pub name: String,
    pub kind: BrightnessKind,
    pub level: u32,
    pub maximum: u32,
    pub writable: bool,
    pub output: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrightnessKind {
    Keyboard,
    Monitor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerInhibitor {
    SleepDelay,
    Lid,
    Sleep,
    Idle,
    PowerKey,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriticalPowerAction {
    #[default]
    Unknown,
    PowerOff,
    Suspend,
    Hibernate,
    HybridSleep,
    Ignore,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backlight {
    pub id: String,
    pub name: String,
    pub kind: BacklightKind,
    pub percent: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BacklightKind {
    Firmware,
    Platform,
    Raw,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayPower {
    #[default]
    On,
    Blank,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerResult {
    pub request: u64,
    pub outcome: PowerOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerOutcome {
    Accepted,
    Unavailable,
    Inhibited,
    Failed,
    Busy,
    DeviceChanged,
}

/// Closed hardware operations. No arbitrary service, path, command, flags or
/// device-control opcode crosses this boundary. Policy and operation identities belong to the
/// replaceable generation; admission and live handles belong to the broker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum PowerOperation {
    Suspend {
        request: u64,
    },
    Sleep {
        request: u64,
        mode: SleepMode,
    },
    Display {
        request: u64,
        power: DisplayPower,
    },
    Brightness {
        request: u64,
        device: String,
        percent: u8,
    },
    DeviceBrightness {
        request: u64,
        device: String,
        level: u32,
    },
    /// Exact native panel write, conditional on no later manual request.
    PanelBrightness {
        request: u64,
        target: PhysicalOutputTarget,
        device: String,
        level: u32,
        manual_serial: u64,
    },
    /// Standing optional claims. The broker constrains them to its live,
    /// active/on display and releases them on every resource discontinuity.
    Sensors {
        subscription: SensorSubscriptions,
    },
    RefreshBrightness {
        request: u64,
        kind: BrightnessKind,
    },
    Profile {
        request: u64,
        profile: PowerProfile,
    },
    ChargeThreshold {
        request: u64,
        device: String,
        enabled: bool,
    },
    ClaimLid {
        enabled: bool,
    },
    /// The desktop began showing its sleep actions: ask the host afresh which it offers. The
    /// answer arrives as an ordinary power observation.
    AskSleepModes,
}

impl PowerOperation {
    pub fn request(&self) -> Option<u64> {
        match self {
            Self::Suspend { request }
            | Self::Sleep { request, .. }
            | Self::Display { request, .. }
            | Self::Brightness { request, .. }
            | Self::DeviceBrightness { request, .. }
            | Self::PanelBrightness { request, .. }
            | Self::RefreshBrightness { request, .. }
            | Self::Profile { request, .. }
            | Self::ChargeThreshold { request, .. } => Some(*request),
            Self::ClaimLid { .. } | Self::Sensors { .. } | Self::AskSleepModes => None,
        }
    }

    pub fn sleep_mode(&self) -> Option<SleepMode> {
        match self {
            Self::Suspend { .. } => Some(SleepMode::Suspend),
            Self::Sleep { mode, .. } => Some(*mode),
            _ => None,
        }
    }
}

fn valid_control_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_- .:".contains(&b))
}

fn valid_service_text(value: &str) -> bool {
    value.len() <= 256 && !value.chars().any(char::is_control)
}

pub fn validate_power_state(state: &PowerState) -> Result<()> {
    validate_sensor_state(&state.sensors)?;
    let mut panels = BTreeSet::new();
    for light in &state.panel_backlights {
        validate_panel_backlight(light)?;
        anyhow::ensure!(panels.insert(&light.id), "duplicate native panel backlight");
    }
    if state.missing_inhibitors.len() > 5
        || state
            .missing_inhibitors
            .iter()
            .enumerate()
            .any(|(index, kind)| state.missing_inhibitors[..index].contains(kind))
        || state.battery_percent.is_some_and(|p| p > 100)
        || state.battery_warning > 5
        || state.backlights.len() > 16
        || state.brightness_controls.len() > 64
        || state.charge_thresholds.len() > 64
        || state.last_result.is_some_and(|r| r.request == 0)
    {
        bail!("invalid power observation");
    }
    let mut ids = BTreeSet::new();
    for light in &state.backlights {
        if light.percent > 100
            || light.name.is_empty()
            || light.name.len() > 128
            || !light
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_- .".contains(&b))
            || light.id.is_empty()
            || light.id.len() > 256
            || !light
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_- .:".contains(&b))
            || !ids.insert(&light.id)
        {
            bail!("invalid backlight observation");
        }
    }
    for light in &state.brightness_controls {
        if !valid_control_id(&light.id)
            || !valid_service_text(&light.name)
            || light.name.is_empty()
            || light.maximum == 0
            || light.level > light.maximum
            || !ids.insert(&light.id)
            || match (&light.kind, &light.output) {
                (BrightnessKind::Keyboard, None) => false,
                (BrightnessKind::Monitor, Some(output)) => !valid_control_id(output),
                _ => true,
            }
        {
            bail!("invalid brightness control observation");
        }
    }
    for battery in &state.charge_thresholds {
        if !valid_control_id(&battery.id)
            || battery.name.is_empty()
            || !valid_service_text(&battery.name)
            || battery.start.is_some_and(|value| value > 100)
            || battery.end.is_some_and(|value| value > 100)
            || !ids.insert(&battery.id)
        {
            bail!("invalid charge-threshold observation");
        }
    }
    if let Some(profiles) = &state.power_profiles {
        let available: BTreeSet<_> = profiles.available.iter().copied().collect();
        if available.is_empty()
            || available.len() != profiles.available.len()
            || !available.contains(&profiles.active)
            || profiles
                .performance_degraded
                .as_deref()
                .is_some_and(|value| !valid_service_text(value))
            || profiles.holds.len() > 64
            || profiles.holds.iter().any(|hold| {
                !available.contains(&hold.profile)
                    || !valid_service_text(&hold.application)
                    || !valid_service_text(&hold.reason)
            })
        {
            bail!("invalid power profile observation");
        }
    }
    Ok(())
}

pub fn validate_power_operation(operation: &PowerOperation) -> Result<()> {
    match operation {
        PowerOperation::Sensors { subscription } => validate_sensor_subscriptions(subscription),
        PowerOperation::PanelBrightness {
            request,
            target,
            device,
            level,
            ..
        } => {
            validate_sensor_target(target)?;
            anyhow::ensure!(
                *request != 0
                    && valid_control_id(device)
                    && device.starts_with("panel:")
                    && *level != 0,
                "invalid exact panel brightness operation"
            );
            Ok(())
        }
        PowerOperation::ClaimLid { .. } | PowerOperation::AskSleepModes => Ok(()),
        PowerOperation::Suspend { request }
        | PowerOperation::Sleep { request, .. }
        | PowerOperation::Display { request, .. }
        | PowerOperation::RefreshBrightness { request, .. }
        | PowerOperation::Profile { request, .. }
            if *request != 0 =>
        {
            Ok(())
        }
        PowerOperation::DeviceBrightness {
            request, device, ..
        }
        | PowerOperation::ChargeThreshold {
            request, device, ..
        } if *request != 0 && valid_control_id(device) => Ok(()),
        PowerOperation::Brightness {
            request,
            device,
            percent,
        } if *request != 0
            && (1..=100).contains(percent)
            && !device.is_empty()
            && device.len() <= 256
            && device
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_- .:".contains(&b)) =>
        {
            Ok(())
        }
        _ => bail!("invalid power operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_operations_state_observations_inhibitors_and_lock_plane() {
        for mode in [
            SleepMode::Suspend,
            SleepMode::Hibernate,
            SleepMode::SuspendThenHibernate,
        ] {
            let op = PowerOperation::Sleep { request: 7, mode };
            validate_power_operation(&op).unwrap();
            assert_eq!((op.request(), op.sleep_mode()), (Some(7), Some(mode)));
            assert_eq!(
                serde_json::from_str::<PowerOperation>(&serde_json::to_string(&op).unwrap())
                    .unwrap(),
                op
            );
        }
        for body in [
            r#"{"operation":"sleep","request":7,"mode":"hybrid_sleep"}"#,
            r#"{"operation":"sleep","request":7,"mode":"hibernate","flags":16}"#,
            r#"{"operation":"profile","request":7,"profile":"custom"}"#,
            r#"{"operation":"hibernate","request":1}"#,
            r#"{"operation":"suspend","request":1,"ignore_inhibitors":true}"#,
        ] {
            assert!(serde_json::from_str::<PowerOperation>(body).is_err());
        }
        validate_power_operation(&PowerOperation::DeviceBrightness {
            request: 8,
            device: "kbd:1:2".into(),
            level: 0,
        })
        .unwrap();
        for bad in [
            PowerOperation::DeviceBrightness {
                request: 8,
                device: "../device".into(),
                level: 0,
            },
            PowerOperation::Profile {
                request: 0,
                profile: PowerProfile::Balanced,
            },
            PowerOperation::Suspend { request: 0 },
            PowerOperation::Brightness {
                request: 1,
                device: "../panel".into(),
                percent: 50,
            },
            PowerOperation::Brightness {
                request: 1,
                device: String::new(),
                percent: 50,
            },
            PowerOperation::Brightness {
                request: 1,
                device: "a".repeat(257),
                percent: 50,
            },
            PowerOperation::Brightness {
                request: 1,
                device: "panel:1".into(),
                percent: 0,
            },
            PowerOperation::Brightness {
                request: 1,
                device: "panel:1".into(),
                percent: 101,
            },
            PowerOperation::Brightness {
                request: 1,
                device: "panel:1".into(),
                percent: 255,
            },
        ] {
            assert!(validate_power_operation(&bad).is_err());
        }

        let keyboard = BrightnessControl {
            id: "kbd:1:2".into(),
            name: "Keyboard".into(),
            kind: BrightnessKind::Keyboard,
            level: 0,
            maximum: 2,
            writable: true,
            output: None,
        };
        let mut st = PowerState {
            brightness_controls: vec![keyboard.clone()],
            power_profiles: Some(PowerProfiles {
                available: vec![PowerProfile::PowerSaver, PowerProfile::Balanced],
                active: PowerProfile::Balanced,
                performance_degraded: None,
                holds: Vec::new(),
            }),
            missing_inhibitors: vec![
                PowerInhibitor::SleepDelay,
                PowerInhibitor::Lid,
                PowerInhibitor::Sleep,
                PowerInhibitor::Idle,
                PowerInhibitor::PowerKey,
            ],
            ..Default::default()
        };
        validate_power_state(&st).unwrap();
        assert_eq!(
            serde_json::from_str::<PowerState>(&serde_json::to_string(&st).unwrap())
                .unwrap()
                .missing_inhibitors,
            st.missing_inhibitors
        );
        assert_eq!(
            (
                PowerProfile::from_service_name("power-saver"),
                PowerProfile::from_service_name("custom")
            ),
            (Some(PowerProfile::PowerSaver), None)
        );

        for mutate in [
            (|s: &mut PowerState| s.brightness_controls[0].level = 3) as fn(&mut PowerState),
            |s| s.brightness_controls.push(s.brightness_controls[0].clone()),
            |s| s.brightness_controls[0].kind = BrightnessKind::Monitor,
            |s| s.power_profiles.as_mut().unwrap().active = PowerProfile::Performance,
            |s| {
                s.power_profiles.as_mut().unwrap().performance_degraded = Some("bad\nreason".into())
            },
            |s| s.missing_inhibitors[3] = PowerInhibitor::Sleep,
            |s| s.battery_percent = Some(101),
            |s| {
                let l = Backlight {
                    id: "panel:1".into(),
                    name: "panel".into(),
                    kind: BacklightKind::Raw,
                    percent: 10,
                };
                s.backlights = vec![l.clone(), l];
            },
        ] {
            let mut bad = st.clone();
            mutate(&mut bad);
            assert!(validate_power_state(&bad).is_err());
        }
        st.brightness_controls = vec![BrightnessControl {
            kind: BrightnessKind::Monitor,
            output: Some("card0-DP-1".into()),
            ..keyboard
        }];
        validate_power_state(&st).unwrap();

        let before = crate::desktop_protocol::state::state();
        let mut after = before.clone();
        after.appearance.lock_screen = true;
        after.appearance.scene_plane = ScenePlane::Chrome;
        assert!(validate_migration(&before, &after).is_err());
        after.appearance.scene_plane = ScenePlane::Exclusive;
        validate_migration(&before, &after).unwrap();
        for mutate in [
            (|s: &mut DesktopState| s.power.unlock_requested = true) as fn(&mut DesktopState),
            |s| s.power.switch_user_available = true,
        ] {
            let mut bad = after.clone();
            mutate(&mut bad);
            assert!(validate_migration(&before, &bad).is_err());
        }
    }
}
