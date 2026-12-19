//! An ordered bank of tuned strings. The desktop owns contact and sound.

use super::Color;
use serde::{Deserialize, Serialize};

pub const MAX_STRINGS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Material {
    Bronze,
    Gut,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Strings {
    /// Distinct MIDI pitches from left to right. Re-entrant tunings are welcome.
    pub tuning: Vec<u8>,
    pub material: Material,
    /// Exponential decay rate of the fundamental, per second.
    pub damping: u8,
    /// Peak event gain as a percentage of full scale, zero for silence.
    pub gain: u8,
    /// Ebony, walnut, cherry, maple, brass, ivory, enamel and abalone.
    pub colours: [Color; 8],
}

impl Strings {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(3..=MAX_STRINGS).contains(&self.tuning.len())
            || self
                .tuning
                .iter()
                .enumerate()
                .any(|(i, note)| !(40..=76).contains(note) || self.tuning[..i].contains(note))
        {
            return Err("Choose three to eight distinct MIDI pitches from 40 to 76.".into());
        }
        if !(3..=9).contains(&self.damping)
            || self.gain > 16
            || self.colours.iter().any(|c| c.alpha() != 255)
        {
            return Err(
                "Use damping from 3 to 9, gain from 0 to 16 and eight opaque colours.".into(),
            );
        }
        Ok(())
    }
}
