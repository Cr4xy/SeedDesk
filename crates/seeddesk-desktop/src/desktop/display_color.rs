//! Generation-owned SDR policy. The broker's civil clock and fresh physical
//! inventory are the only inputs; schedule evaluation performs no I/O.
use super::*;
use anyhow::ensure;
use seeddesk_core::color::{
    temperature_white_point, ColorMatrix, CompiledDisplayProfile, SdrImageDescription,
    SdrPrimaries, SdrTransfer, WorkingToDestination,
};
use seeddesk_core::desktop_protocol::{
    DisplayColorProfileIdentity, OutputColorDeclaration, PhysicalOutputTarget,
};

pub(super) const MAX_DISPLAY_PROFILES: usize = 8;
pub(super) const MIN_NIGHT_KELVIN: u16 = 2000;
pub(super) const MAX_NIGHT_KELVIN: u16 = 6500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum NightLightMode {
    #[default]
    Off,
    Manual,
    Scheduled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct MonitorProfileBinding {
    pub(super) connector: String,
    /// Always known. Unknown EDID bindings live only in SessionProfileBinding.
    pub(super) monitor_fingerprint: String,
    pub(super) profile: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct DisplayColorPreferences {
    pub(super) mode: NightLightMode,
    pub(super) kelvin: u16,
    pub(super) start_minute: u16,
    pub(super) end_minute: u16,
    pub(super) profiles: Vec<MonitorProfileBinding>,
    #[serde(flatten)]
    pub(super) carried: BTreeMap<String, serde_json::Value>,
}
impl Default for DisplayColorPreferences {
    fn default() -> Self {
        Self {
            mode: NightLightMode::Off,
            kelvin: 4000,
            start_minute: 20 * 60,
            end_minute: 7 * 60,
            profiles: Vec::new(),
            carried: BTreeMap::new(),
        }
    }
}
impl DisplayColorPreferences {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            (MIN_NIGHT_KELVIN..=MAX_NIGHT_KELVIN).contains(&self.kelvin),
            "night light temperature is outside its range"
        );
        ensure!(
            self.start_minute < 1440 && self.end_minute < 1440,
            "night light schedule has an invalid local time"
        );
        ensure!(
            self.mode != NightLightMode::Scheduled || self.start_minute != self.end_minute,
            "Choose different start and end times for Night Light."
        );
        ensure!(
            self.profiles.len() <= MAX_DISPLAY_PROFILES,
            "too many display profile bindings"
        );
        let mut seen = BTreeSet::new();
        for binding in &self.profiles {
            ensure!(
                !binding.connector.is_empty()
                    && binding.connector.len() <= 256
                    && !binding.connector.chars().any(char::is_control),
                "invalid display profile connector"
            );
            ensure!(
                valid_color_fingerprint(&binding.monitor_fingerprint)
                    && valid_color_fingerprint(&binding.profile),
                "invalid display profile fingerprint"
            );
            ensure!(
                seen.insert((&binding.connector, &binding.monitor_fingerprint)),
                "duplicate display profile binding"
            );
        }
        Ok(())
    }
    pub(super) fn scheduled_at(&self, time: WallClockTime) -> bool {
        let minute = u16::from(time.hour) * 60 + u16::from(time.minute);
        // Equal endpoints mean an empty interval, never an implicit all-day mode.
        if self.start_minute < self.end_minute {
            minute >= self.start_minute && minute < self.end_minute
        } else if self.start_minute > self.end_minute {
            minute >= self.start_minute || minute < self.end_minute
        } else {
            false
        }
    }
    pub(super) fn effective(
        &self,
        time: Option<WallClockTime>,
        temporary: Option<&NightLightOverride>,
    ) -> bool {
        if let Some(temporary) =
            temporary.filter(|temporary| time.is_some_and(|time| temporary.valid_at(time)))
        {
            return temporary.enabled;
        }
        match self.mode {
            NightLightMode::Off => false,
            NightLightMode::Manual => true,
            NightLightMode::Scheduled => time.is_some_and(|time| self.scheduled_at(time)),
        }
    }
    pub(super) fn profile_for<'a>(&'a self, target: &PhysicalOutputTarget) -> Option<&'a str> {
        let fingerprint = target.monitor_fingerprint.as_ref()?;
        self.profiles
            .iter()
            .find(|binding| {
                binding.connector == target.name && binding.monitor_fingerprint == *fingerprint
            })
            .map(|binding| binding.profile.as_str())
    }
}

pub(super) fn valid_color_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SessionProfileBinding {
    pub(super) target: PhysicalOutputTarget,
    pub(super) profile: String,
}

/// Expires at the next local schedule boundary. A backward civil jump also
/// ends the override; forward jumps past the boundary cannot extend it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct NightLightOverride {
    pub(super) enabled: bool,
    pub(super) created_civil_second: i64,
    pub(super) expires_civil_second: i64,
}
impl NightLightOverride {
    pub(super) fn until_boundary(
        preferences: &DisplayColorPreferences,
        time: WallClockTime,
        enabled: bool,
    ) -> Self {
        let now = civil_second(time);
        let day = now.div_euclid(86400) * 86400;
        let expires = [preferences.start_minute, preferences.end_minute]
            .into_iter()
            .map(|minute| {
                let boundary = day + i64::from(minute) * 60;
                if boundary <= now {
                    boundary + 86400
                } else {
                    boundary
                }
            })
            .min()
            .expect("two boundaries");
        Self {
            enabled,
            created_civil_second: now,
            expires_civil_second: expires,
        }
    }
    pub(super) fn valid_at(&self, time: WallClockTime) -> bool {
        let now = civil_second(time);
        now >= self.created_civil_second && now < self.expires_civil_second
    }
}

// A civil ordinal, not elapsed time or a timezone lookup. Dates arrive from
// the broker. This only orders them across midnight, leap days and clock jumps.
fn civil_second(time: WallClockTime) -> i64 {
    let year = i64::from(time.year) - i64::from(time.month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(time.month) + if time.month > 2 { -3 } else { 9 };
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100
        + (153 * month + 2) / 5
        + i64::from(time.day)
        - 1;
    days * 86400
        + i64::from(time.hour) * 3600
        + i64::from(time.minute) * 60
        + i64::from(time.second.min(59))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct DisplayColorState {
    pub(super) settings_page: bool,
    pub(super) draft: Option<DisplayColorPreferences>,
    pub(super) session_profiles: Vec<SessionProfileBinding>,
    pub(super) draft_session_profiles: Option<Vec<SessionProfileBinding>>,
    pub(super) temporary: Option<NightLightOverride>,
    pub(super) import_target: Option<PhysicalOutputTarget>,
    pub(super) import_token: u64,
    pub(super) import_busy: bool,
    /// Settings asked for this import, so the profile is tried as soon as it was read.
    pub(super) import_for_settings: bool,
    /// What Settings' import came to, until the next wake tries it.
    pub(super) imported: Option<ColorProposal>,
    pub(super) notice: Option<String>,
    pub(super) draft_override: Option<TemporaryColorChoice>,
    pub(super) trial: Option<ColorTrial>,
    pub(super) save_failed_id: u64,
}

impl DisplayColorState {
    /// The panel holds choices that are not applied.
    pub(super) fn staged(&self) -> bool {
        self.draft.is_some()
            || self.draft_session_profiles.is_some()
            || self.draft_override.is_some()
    }
}

/// Scale by peak instead of neutral-compressing so Bradford adaptation >1.0 keeps warm white
/// chromaticity.
pub(super) fn night_light_adjustment(kelvin: u16) -> Result<ColorMatrix> {
    let matrix = temperature_white_point(f64::from(kelvin))?;
    let peak = matrix
        .iter()
        .map(|row| row.iter().sum::<f64>())
        .fold(1.0, f64::max);
    Ok(ColorMatrix::from_linear(
        matrix.map(|row| row.map(|value| value / peak)),
    )?)
}

/// Builds bounded resources only when the caller's effective key changes.
/// Calibration stays external and is applied after profile encoding once.
pub(super) fn color_declarations(
    preferences: &DisplayColorPreferences,
    session: &[SessionProfileBinding],
    displays: &[DesktopDisplay],
    active: bool,
    profiles: &BTreeMap<String, CompiledDisplayProfile>,
) -> Result<Vec<OutputColorDeclaration>> {
    preferences.validate()?;
    let linear_adjustment = if active {
        night_light_adjustment(preferences.kelvin)?
    } else {
        ColorMatrix::identity()
    };
    let mut declarations = Vec::new();
    for display in displays {
        let Some(target) = display.physical_target() else {
            continue;
        };
        let reference = preferences.profile_for(&target).or_else(|| {
            session
                .iter()
                .find(|binding| binding.target == target && target.monitor_fingerprint.is_none())
                .map(|binding| binding.profile.as_str())
        });
        let profile = reference.map(|reference| profiles.get(reference).ok_or_else(|| anyhow::anyhow!("The assigned profile is not ready. Import it again or remove its assignment."))).transpose()?;
        if !active && profile.is_none() {
            continue;
        }
        let encoding = profile.map_or_else(
            || SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24),
            |profile| profile.image_description().clone(),
        );
        WorkingToDestination::combined_matrix(&encoding, linear_adjustment)?;
        declarations.push(OutputColorDeclaration {
            target,
            encoding,
            linear_adjustment,
            calibration: profile
                .and_then(CompiledDisplayProfile::calibration)
                .cloned(),
            profile: profile.map(|profile| DisplayColorProfileIdentity {
                fingerprint: profile.fingerprint().to_owned(),
                description: bounded_profile_description(profile.description()),
            }),
        });
    }
    Ok(declarations)
}

pub(super) fn bounded_profile_description(description: &str) -> String {
    let mut description: String = description
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let mut end = description.len().min(256);
    while !description.is_char_boundary(end) {
        end -= 1;
    }
    description.truncate(end);
    description
}
