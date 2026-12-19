//! A convoy and its destination on the built-in desktop. The generation
//! owns the path, collision checks and drawings. No theme code runs.

use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Car {
    Van,
    Tank,
    Timber,
    Coach,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// Height of both terminals, in percent from the top of the output.
    pub level: u8,
    /// Cruising speed in logical pixels per second.
    pub speed: u8,
    /// Distance between successive centres along the track in logical pixels.
    pub spacing: u8,
    /// Behind the leader, in order.
    pub cars: Vec<Car>,
    /// Ink, sky, horizon, hills, enamel, trim, light and steel.
    pub colours: [Color; 8],
}

impl Route {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(40..=75).contains(&self.level)
            || !(24..=144).contains(&self.speed)
            || !(48..=72).contains(&self.spacing)
            || !(1..=6).contains(&self.cars.len())
            || self.colours.iter().any(|c| c.alpha() != 255)
        {
            return Err("A route needs level 40–75, speed 24–144, spacing 48–72, one to six cars and eight opaque colours.".into());
        }
        Ok(())
    }
}
