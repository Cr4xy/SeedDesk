//! A collimated source aimed at the midpoint of an isosceles prism's
//! left face. The generation traces light and owns all drawing.

use super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Optics {
    /// Centre of the bounding box in thousandths of the output.
    pub centre: [u16; 2],
    /// Thousandths of the shorter output side.
    pub height: u16,
    /// Apex angle and upward angle of the incident light, in degrees.
    pub apex: u8,
    pub rise: u8,
    /// Refractive index at 700 nm and increase at 400 nm, in thousandths.
    pub red_index: u16,
    pub dispersion: u16,
    pub bounces: u8,
    /// Ground, pool of light, scale, glass and source.
    pub colours: [Color; 5],
}

impl Optics {
    pub(super) fn validate(self) -> Result<(), String> {
        let [x, y] = self.centre;
        if !(220..=520).contains(&x)
            || !(280..=650).contains(&y)
            || !(160..=360).contains(&self.height)
            || !(44..=68).contains(&self.apex)
            || !(15..=35).contains(&self.rise)
        {
            return Err("Choose a prism centre within 220–520 across and 280–650 down, height 160–360, apex 44–68° and beam rise 15–35°.".into());
        }
        if !(1350..=1700).contains(&self.red_index)
            || !(20..=160).contains(&self.dispersion)
            || !(1..=3).contains(&self.bounces)
            || self.colours.iter().any(|c| c.alpha() != 255)
        {
            return Err("Optics needs red index 1350–1700, dispersion 20–160, one to three reflections and five opaque colours.".into());
        }
        Ok(())
    }
}
