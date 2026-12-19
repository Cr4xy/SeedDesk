//! Default-off window swing and throw settings; strengths are percentages of a designed baseline
//! rather than raw physics units so Settings stays decoupled from compositor simulation units.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WindowFun {
    pub swing: bool,
    /// How far it swings, in percent of the designed swing: more swings
    /// further and slower, less stays stiffer.
    pub swing_strength: u32,
    pub throw: bool,
    pub glide: u32,
}

impl WindowFun {
    pub const STRENGTH: (u32, u32) = (25, 300);

    pub const STANDARD: Self = Self {
        swing: false,
        swing_strength: 100,
        throw: false,
        glide: 100,
    };

    #[must_use]
    pub fn is_standard(&self) -> bool {
        *self == Self::STANDARD
    }

    /// The same choices, each brought into the range Settings offers, so a
    /// profile written by hand cannot ask the physics for nonsense.
    #[must_use]
    pub fn bounded(self) -> Self {
        let strength = |value: u32| value.clamp(Self::STRENGTH.0, Self::STRENGTH.1);
        Self {
            swing: self.swing,
            swing_strength: strength(self.swing_strength),
            throw: self.throw,
            glide: strength(self.glide),
        }
    }
}

impl Default for WindowFun {
    fn default() -> Self {
        Self::STANDARD
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_round_trip_and_a_partial_profile_reads() {
        let fun = WindowFun {
            swing: true,
            glide: 200,
            ..WindowFun::STANDARD
        };
        let text = serde_json::to_string(&fun).unwrap();
        assert_eq!(serde_json::from_str::<WindowFun>(&text).unwrap(), fun);
        let partial: WindowFun = serde_json::from_str(r#"{"throw":true}"#).unwrap();
        assert_eq!(
            partial,
            WindowFun {
                throw: true,
                ..WindowFun::STANDARD
            }
        );
        assert!(!WindowFun::default().swing && !WindowFun::default().throw);
    }

    #[test]
    fn hand_written_strengths_are_bounded() {
        let wild = WindowFun {
            swing_strength: 0,
            glide: 9_999,
            ..WindowFun::STANDARD
        }
        .bounded();
        assert_eq!(wild.swing_strength, WindowFun::STRENGTH.0);
        assert_eq!(wild.glide, WindowFun::STRENGTH.1);
    }
}
