//! A biped with one reaching chain and two matching, independently
//! articulated legs. All measurements refer to the same drawing space.

use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bend {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chain {
    pub links: [u8; 2],
    /// Minimum and maximum flexion in degrees, measured from straight.
    pub flexion: [u8; 2],
    /// Side of the directed root-to-tip line in screen coordinates.
    pub bend: Bend,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Puppet {
    pub reach: Chain,
    pub leg: Chain,
    /// Travel per footfall and peak toe clearance in drawing units.
    pub stride: u8,
    pub lift: u8,
    pub step_ms: u16,
    /// Time constant of the reaching chain.
    pub response_ms: u16,
    /// Ink, dusk, amber, sunlight, distant shore, feathers, folds and trim.
    pub colours: [Color; 8],
}

impl Puppet {
    pub(super) fn validate(&self) -> Result<(), String> {
        let [near, far] = self.reach.flexion;
        if !self.reach.links.iter().all(|n| (48..=112).contains(n))
            || !(4..=50).contains(&near)
            || !(90..=155).contains(&far)
        {
            return Err(
                "Use reach links of 48–112 and flexion from 4–50 to 90–155 degrees.".into(),
            );
        }
        // The support and swing must both stay inside the leg's annulus,
        // including the shortest permitted leg at full stride and lift.
        let [near, far] = self.leg.flexion;
        if !self.leg.links.iter().all(|n| (64..=90).contains(n))
            || !(4..=20).contains(&near)
            || !(128..=155).contains(&far)
            || !(40..=76).contains(&self.stride)
            || !(10..=24).contains(&self.lift)
        {
            return Err("Use leg links of 64–90, flexion from 4–20 to 128–155 degrees, a stride of 40–76 and a lift of 10–24.".into());
        }
        if !(300..=900).contains(&self.step_ms)
            || !(60..=300).contains(&self.response_ms)
            || self.colours.iter().any(|c| c.alpha() != 255)
        {
            return Err(
                "Use steps of 300–900 ms, a response of 60–300 ms and eight opaque colours.".into(),
            );
        }
        Ok(())
    }
}
