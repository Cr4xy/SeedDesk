//! Purely decorative theme reactions suppressed under reduced motion, high contrast, or Screen
//! effects off (reaction::plays).
//! Optional for older theme compatibility (unknown acts/personalities draw nothing); multi-pulse
//! reactions give each pulse at least 2 * MIN_FLASH_HALF_MS.

pub mod mechanism;

use super::motion::MIN_FLASH_HALF_MS;
use super::sounds::Sound;
use super::Color;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The longest a reaction may play. Like a transition, anything longer stops
/// reading as the interface answering something and starts to get in the way.
pub const MAX_REACTION_MS: u32 = 2_000;

pub const MAX_PULSES: u32 = 6;

pub const MAX_COLOURS: usize = 4;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reactions {
    /// A train of linked indicators for the bar's window buttons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mechanism: Option<mechanism::Mechanism>,
    /// How a notification arrives, beyond the `notification` transition
    /// that brings it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification: Option<Personality>,
    #[serde(default, skip_serializing_if = "MutatorReactions::is_empty")]
    pub mutator: MutatorReactions,
    #[serde(default, skip_serializing_if = "DesktopReactions::is_empty")]
    pub desktop: DesktopReactions,
}

impl Reactions {
    pub const NONE: Self = Self {
        mechanism: None,
        notification: None,
        mutator: MutatorReactions::NONE,
        desktop: DesktopReactions::NONE,
    };

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mechanism.is_none()
            && self.notification.is_none()
            && self.mutator.is_empty()
            && self.desktop.is_empty()
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(train) = &self.mechanism {
            train.validate()?;
        }
        if let Some(personality) = &self.notification {
            personality
                .validate()
                .map_err(|reason| format!("its notification personality {reason}"))?;
        }
        for (event, reaction) in self.mutator.each() {
            if let Some(reaction) = reaction {
                reaction
                    .validate()
                    .map_err(|reason| format!("its Mutator {} reaction {reason}", event.name()))?;
            }
        }
        for (event, reaction) in self.desktop.each() {
            if let Some(reaction) = reaction {
                reaction
                    .validate()
                    .map_err(|reason| format!("its desktop {} reaction {reason}", event.name()))?;
            }
        }
        Ok(())
    }

    /// Parses each reaction part independently so an unreadable newer field drops only that part
    /// instead of failing the theme; unknown Act or Style names still read and draw nothing.
    #[must_use]
    pub fn readable(written: &Value) -> Self {
        let Value::Object(parts) = written else {
            return Self::NONE;
        };
        let mechanism = parts
            .get("mechanism")
            .and_then(|value| serde_json::from_value::<mechanism::Mechanism>(value.clone()).ok())
            .filter(|train| train.validate().is_ok());
        let notification = parts
            .get("notification")
            .and_then(|personality| serde_json::from_value::<Personality>(personality.clone()).ok())
            .filter(|personality| personality.validate().is_ok());
        let entry = |part: &str, event: &str| {
            parts
                .get(part)
                .and_then(Value::as_object)
                .and_then(|events: &Map<String, Value>| events.get(event))
                .and_then(|reaction| serde_json::from_value::<Reaction>(reaction.clone()).ok())
                .filter(|reaction| reaction.validate().is_ok())
        };
        let mut mutator = MutatorReactions::NONE;
        for event in MutatorEvent::ALL {
            *mutator.slot(event) = entry("mutator", event.name());
        }
        let mut desktop = DesktopReactions::NONE;
        for event in DesktopEvent::ALL {
            *desktop.slot(event) = entry("desktop", event.name());
        }
        Self {
            mechanism,
            notification,
            mutator,
            desktop,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Personality {
    pub style: Style,
    /// Duration in ms that the personality plays after the notification transition finishes
    /// bringing the card on screen.
    pub duration_ms: u32,
    /// The colours it is drawn in, first the main one; the theme's own
    /// roles when none is written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub colours: Vec<Color>,
    /// What an ordinary notification sounds instead of the theme's
    /// `notification` sound, when written. A critical one still sounds
    /// `warning`.
    #[serde(default, skip_serializing_if = "Sound::is_silent")]
    pub sound: Sound,
}

impl Personality {
    fn validate(&self) -> Result<(), String> {
        duration_bounds(self.duration_ms)?;
        colour_bounds(&self.colours)?;
        self.sound
            .validate()
            .map_err(|reason| format!("has an invalid sound: {reason}"))
    }

    #[must_use]
    pub const fn duration_micros(&self) -> u64 {
        self.duration_ms as u64 * 1_000
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    /// Header bar sweeps across and words type in behind a scanning cursor; text is present for
    /// screen readers from the start (only drawing is held back, and never under reduced motion).
    Transmission,
    /// A sticky note slapped onto the screen: a strip of tape holds it, and
    /// a smudge of the slap fades round it.
    StickyNote,
    /// A cushion: the card lands with a warm glow that swells round it and
    /// fades, puffing up a little dust where it lands.
    Cushion,
    /// A leaded stained-glass cartouche: a gilded crown crest sits on the
    /// card, a multi-jewel halo and diamond light motes swell behind it, and
    /// a diagonal cathedral sunbeam flashes across its corners.
    StainedGlass,
    /// A personality this build does not know: the card simply arrives.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reaction {
    pub act: Act,
    pub duration_ms: u32,
    /// How many times the act plays within its duration, each pulse an even
    /// share of it: one unless written.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub pulses: u32,
    /// Colours used (first is primary; empty falls back to the event's semantic colour such as
    /// passing green or failing red).
    /// Reactions are always silent; desktop events play the theme's own sound in sounds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub colours: Vec<Color>,
}

const fn one() -> u32 {
    1
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_one(value: &u32) -> bool {
    *value == 1
}

impl Reaction {
    #[must_use]
    pub const fn duration_micros(&self) -> u64 {
        self.duration_ms as u64 * 1_000
    }

    fn validate(&self) -> Result<(), String> {
        duration_bounds(self.duration_ms)?;
        if !(1..=MAX_PULSES).contains(&self.pulses) {
            return Err(format!("needs 1 to {MAX_PULSES} pulses"));
        }
        // A pulse lights up and goes out again: two halves, like a flash.
        if self.pulses > 1 && self.duration_ms / self.pulses < 2 * MIN_FLASH_HALF_MS {
            return Err(format!(
                "pulses faster than three times a second: give each pulse at least {} \
                 milliseconds",
                2 * MIN_FLASH_HALF_MS
            ));
        }
        colour_bounds(&self.colours)
    }
}

fn duration_bounds(duration_ms: u32) -> Result<(), String> {
    if (1..=MAX_REACTION_MS).contains(&duration_ms) {
        Ok(())
    } else {
        Err(format!(
            "must play for 1 to {MAX_REACTION_MS} milliseconds; leave it out to play none"
        ))
    }
}

fn colour_bounds(colours: &[Color]) -> Result<(), String> {
    if colours.len() <= MAX_COLOURS {
        Ok(())
    } else {
        Err(format!("may name at most {MAX_COLOURS} colours"))
    }
}

/// The acts SeedDesk's library draws a reaction with. Each draws over the
/// box the reaction concerns — a chat's row, a captured region, the volume
/// panel — and only there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Act {
    /// A band of light sweeping across, leaving a glow along the box's
    /// edge behind it: mission accomplished.
    Sweep,
    /// The box's edge glowing and fading, once a pulse: red alert.
    Alert,
    /// An ink stamp slammed onto the box, its word in a ruled frame, a
    /// spatter of ink round it, fading out at the end.
    Stamp,
    /// Seventies stripes of warm colour sliding across the box's foot and
    /// away again, with a bounce.
    Groove,
    /// A shutter's line of light scanning down the box, its corners
    /// bracketed.
    Scan,
    /// A camera's flash fading off the box, photo corners settling on it.
    Flash,
    Ripple,
    /// A faceted stained-glass diamond wave sweeping across the box in
    /// jewel bands with gilded bevel flashes.
    Prism,
    /// An act this build does not know: nothing is drawn.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutatorEvent {
    GatePassed,
    GateFailed,
    Merged,
    Question,
    Flaky,
}

impl MutatorEvent {
    pub const ALL: [Self; 5] = [
        Self::GatePassed,
        Self::GateFailed,
        Self::Merged,
        Self::Question,
        Self::Flaky,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::GatePassed => "gate_passed",
            Self::GateFailed => "gate_failed",
            Self::Merged => "merged",
            Self::Question => "question",
            Self::Flaky => "flaky",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutatorReactions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_passed: Option<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_failed: Option<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged: Option<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flaky: Option<Reaction>,
}

impl MutatorReactions {
    pub const NONE: Self = Self {
        gate_passed: None,
        gate_failed: None,
        merged: None,
        question: None,
        flaky: None,
    };

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.each().iter().all(|(_, reaction)| reaction.is_none())
    }

    #[must_use]
    pub fn get(&self, event: MutatorEvent) -> Option<&Reaction> {
        match event {
            MutatorEvent::GatePassed => self.gate_passed.as_ref(),
            MutatorEvent::GateFailed => self.gate_failed.as_ref(),
            MutatorEvent::Merged => self.merged.as_ref(),
            MutatorEvent::Question => self.question.as_ref(),
            MutatorEvent::Flaky => self.flaky.as_ref(),
        }
    }

    fn slot(&mut self, event: MutatorEvent) -> &mut Option<Reaction> {
        match event {
            MutatorEvent::GatePassed => &mut self.gate_passed,
            MutatorEvent::GateFailed => &mut self.gate_failed,
            MutatorEvent::Merged => &mut self.merged,
            MutatorEvent::Question => &mut self.question,
            MutatorEvent::Flaky => &mut self.flaky,
        }
    }

    fn each(&self) -> [(MutatorEvent, Option<&Reaction>); 5] {
        MutatorEvent::ALL.map(|event| (event, self.get(event)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopEvent {
    /// Removable media or a pointing device arrived.
    DeviceConnected,
    /// Removable media or a pointing device went away.
    DeviceRemoved,
    /// A screenshot was taken: a snip copied, or a picture of the screen
    /// written for a program that asked for one.
    Screenshot,
    /// A volume key changed the volume.
    Volume,
    /// The battery ran low, or critically low.
    BatteryLow,
}

impl DesktopEvent {
    pub const ALL: [Self; 5] = [
        Self::DeviceConnected,
        Self::DeviceRemoved,
        Self::Screenshot,
        Self::Volume,
        Self::BatteryLow,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::DeviceConnected => "device_connected",
            Self::DeviceRemoved => "device_removed",
            Self::Screenshot => "screenshot",
            Self::Volume => "volume",
            Self::BatteryLow => "battery_low",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopReactions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_connected: Option<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_removed: Option<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<Reaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_low: Option<Reaction>,
}

impl DesktopReactions {
    pub const NONE: Self = Self {
        device_connected: None,
        device_removed: None,
        screenshot: None,
        volume: None,
        battery_low: None,
    };

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.each().iter().all(|(_, reaction)| reaction.is_none())
    }

    #[must_use]
    pub fn get(&self, event: DesktopEvent) -> Option<&Reaction> {
        match event {
            DesktopEvent::DeviceConnected => self.device_connected.as_ref(),
            DesktopEvent::DeviceRemoved => self.device_removed.as_ref(),
            DesktopEvent::Screenshot => self.screenshot.as_ref(),
            DesktopEvent::Volume => self.volume.as_ref(),
            DesktopEvent::BatteryLow => self.battery_low.as_ref(),
        }
    }

    fn slot(&mut self, event: DesktopEvent) -> &mut Option<Reaction> {
        match event {
            DesktopEvent::DeviceConnected => &mut self.device_connected,
            DesktopEvent::DeviceRemoved => &mut self.device_removed,
            DesktopEvent::Screenshot => &mut self.screenshot,
            DesktopEvent::Volume => &mut self.volume,
            DesktopEvent::BatteryLow => &mut self.battery_low,
        }
    }

    fn each(&self) -> [(DesktopEvent, Option<&Reaction>); 5] {
        DesktopEvent::ALL.map(|event| (event, self.get(event)))
    }
}
