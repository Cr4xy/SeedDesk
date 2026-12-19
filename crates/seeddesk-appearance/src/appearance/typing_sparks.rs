//! Preference state for typing cursor sparks and streak combo counter (off by default, toggled on
//! Settings' Fun page). The desktop renders the sparks; this struct holds only the setting.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TypingSparks {
    pub enabled: bool,
    /// Whether a counter beside the text cursor counts the keystrokes of an
    /// unbroken streak of typing, fading once the typing pauses. It shows
    /// only while the sparks fly.
    pub combo: bool,
}

impl TypingSparks {
    pub const STANDARD: Self = Self {
        enabled: false,
        combo: false,
    };

    #[must_use]
    pub fn is_standard(&self) -> bool {
        *self == Self::STANDARD
    }

    #[must_use]
    pub fn sparks(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub fn counts(&self) -> bool {
        self.enabled && self.combo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_round_trip_and_a_partial_profile_reads() {
        let sparks = TypingSparks {
            enabled: true,
            combo: true,
        };
        let text = serde_json::to_string(&sparks).unwrap();
        assert_eq!(serde_json::from_str::<TypingSparks>(&text).unwrap(), sparks);
        let partial: TypingSparks = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(
            partial,
            TypingSparks {
                enabled: true,
                combo: false,
            }
        );
        assert!(TypingSparks::default().is_standard());
    }

    #[test]
    fn the_counter_needs_the_sparks() {
        let counter_alone = TypingSparks {
            enabled: false,
            combo: true,
        };
        assert!(!counter_alone.sparks());
        assert!(!counter_alone.counts());
        assert!(TypingSparks {
            enabled: true,
            combo: true
        }
        .counts());
    }
}
