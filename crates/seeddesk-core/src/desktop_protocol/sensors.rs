//! Optional machine sensors and exact native panel backlights. Observations
//! carry no preference, calibration or durable sensor history.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorClaim {
    #[default]
    Idle,
    Pending,
    Claimed,
    Refused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorServiceStatus {
    #[default]
    Idle,
    Connecting,
    Connected,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmbientLightUnit {
    Lux,
    Vendor,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmbientLightSample {
    pub level: f64,
    pub unit: AmbientLightUnit,
}

impl AmbientLightSample {
    #[must_use]
    pub fn valid(self) -> bool {
        self.level.is_finite()
            && self.level >= 0.0
            && (self.unit != AmbientLightUnit::Vendor || self.level <= 100.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SensorSubscriptions {
    pub target: Option<PhysicalOutputTarget>,
    pub accelerometer: bool,
    pub ambient_light: bool,
}

impl SensorSubscriptions {
    #[must_use]
    pub fn requested(&self) -> bool {
        self.target.is_some() && (self.accelerometer || self.ambient_light)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SensorState {
    pub service: SensorServiceStatus,
    pub has_accelerometer: bool,
    pub has_ambient_light: bool,
    /// Effective subscription, already constrained by live broker custody.
    pub target: Option<PhysicalOutputTarget>,
    /// Changes on provider/target discontinuity, even when readings agree.
    pub epoch: u64,
    /// Only changes for a new valid or invalidated reading, never a timer.
    pub sample_serial: u64,
    pub accelerometer: SensorClaim,
    pub ambient_light: SensorClaim,
    /// Undefined, absent and unsupported orientations remain absent.
    pub orientation: Option<DisplayOrientation>,
    pub light: Option<AmbientLightSample>,
}

/// A native backlight associated with one built-in connector by the kernel's
/// device ancestry, then bound to the broker's exact output incarnation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelBacklight {
    pub id: String,
    /// Existing percentage controls use this same native backlight identity.
    pub legacy_id: String,
    pub target: PhysicalOutputTarget,
    pub level: u32,
    pub maximum: u32,
    pub writable: bool,
    /// Bumped on manual requests (even failed); sensor writes pass observed serial so newer manual
    /// requests win.
    pub manual_serial: u64,
}

/// This recognizes only the broker's connector-derived built-in kinds. It is
/// eligibility, never target identity: callers must also match exact custody.
#[must_use]
pub fn built_in_display_name(name: &str) -> bool {
    let Some((card, connector)) = name.split_once('-') else {
        return false;
    };
    card.strip_prefix("card")
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        && ["eDP-", "LVDS-", "DSI-"].iter().any(|prefix| {
            connector.strip_prefix(prefix).is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            })
        })
}

pub fn validate_sensor_target(target: &PhysicalOutputTarget) -> Result<()> {
    anyhow::ensure!(
        built_in_display_name(&target.name)
            && target.incarnation != 0
            && target.capability_revision != 0
            && target
                .monitor_fingerprint
                .as_ref()
                .is_some_and(|fingerprint| {
                    fingerprint.len() == 64
                        && fingerprint
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                }),
        "automatic display target has no exact supported built-in identity"
    );
    Ok(())
}

pub fn validate_sensor_subscriptions(subscription: &SensorSubscriptions) -> Result<()> {
    if let Some(target) = &subscription.target {
        validate_sensor_target(target)?;
    }
    anyhow::ensure!(
        subscription.target.is_some()
            || (!subscription.accelerometer && !subscription.ambient_light),
        "sensor claims need an exact display target"
    );
    Ok(())
}

pub fn validate_sensor_state(state: &SensorState) -> Result<()> {
    if let Some(target) = &state.target {
        validate_sensor_target(target)?;
    }
    anyhow::ensure!(
        state.light.is_none_or(AmbientLightSample::valid),
        "invalid ambient reading"
    );
    anyhow::ensure!(
        if state.service == SensorServiceStatus::Connected {
            state.epoch != 0
        } else {
            !state.has_accelerometer
                && !state.has_ambient_light
                && state.accelerometer == SensorClaim::Idle
                && state.ambient_light == SensorClaim::Idle
                && state.orientation.is_none()
                && state.light.is_none()
        },
        "sensor facts without a live service"
    );
    anyhow::ensure!(
        state.orientation.is_none()
            || (state.service == SensorServiceStatus::Connected
                && state.has_accelerometer
                && state.accelerometer == SensorClaim::Claimed),
        "orientation without a live accelerometer claim"
    );
    anyhow::ensure!(
        state.light.is_none()
            || (state.service == SensorServiceStatus::Connected
                && state.has_ambient_light
                && state.ambient_light == SensorClaim::Claimed),
        "ambient reading without a live light claim"
    );
    anyhow::ensure!(
        state.target.is_some()
            || (state.accelerometer == SensorClaim::Idle
                && state.ambient_light == SensorClaim::Idle),
        "claim without an effective target"
    );
    Ok(())
}

pub fn validate_panel_backlight(light: &PanelBacklight) -> Result<()> {
    validate_sensor_target(&light.target)?;
    anyhow::ensure!(
        light.id.starts_with("panel:")
            && light.id.len() <= 256
            && light
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
            && !light.legacy_id.is_empty()
            && light.legacy_id.len() <= 256
            && light
                .legacy_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_- .:".contains(&b))
            && light.maximum > 0
            && light.level <= light.maximum,
        "invalid native panel backlight"
    );
    Ok(())
}

#[cfg(test)]
#[path = "sensors_tests.rs"]
mod tests;
