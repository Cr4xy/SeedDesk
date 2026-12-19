//! A trained tree. Dimensions use the desktop illustration's 1280 × 720 frame.

use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Growth {
    /// Length between successive buds.
    pub internode: u8,
    /// Divergence of a lateral bud from its parent, in degrees.
    pub spread: u8,
    /// Produce a lateral bud every N joints.
    pub fork_every: u8,
    /// Maximum number of shoots sharing the root supply at once.
    pub leaders: u8,
    /// Maximum number of joints beyond the trained wood.
    pub depth: u8,
    /// Time to extend one internode.
    pub step_ms: u16,
    /// Bark, cambium, foliage, young leaf, blossom, fruit, glass and sunlight.
    pub colours: [Color; 8],
}

impl Growth {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(40..=72).contains(&self.internode)
            || !(15..=65).contains(&self.spread)
            || !(2..=5).contains(&self.fork_every)
            || !(1..=3).contains(&self.leaders)
            || !(4..=10).contains(&self.depth)
            || !(760..=2200).contains(&self.step_ms)
            || self.colours.iter().any(|c| c.alpha() != 255)
        {
            return Err("Use an internode of 40–72, a spread of 15–65 degrees, a fork every 2–5 joints, 1–3 leaders, a depth of 4–10, 760–2200 ms per step and eight opaque colours.".into());
        }
        Ok(())
    }
}
