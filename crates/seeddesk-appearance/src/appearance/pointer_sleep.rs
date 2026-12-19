//! Idle pointer sleep preferences (`enabled`, `after_minutes`): pointer sags limply with "Zzz"
//! after inactivity and springs awake on first motion or press.
//! Invariant: the pointer hotspot never moves while sagging, so clicks on a sleeping pointer still
//! land at its true position.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointerSleep {
    pub enabled: bool,
    pub after_minutes: u32,
}

impl PointerSleep {
    /// The idle times Settings offers, in minutes.
    pub const AFTER_MINUTES: (u32, u32) = (1, 60);

    pub const STANDARD: Self = Self {
        enabled: false,
        after_minutes: 3,
    };

    #[must_use]
    pub fn is_standard(&self) -> bool {
        *self == Self::STANDARD
    }

    /// The same choices with the idle time brought into the range Settings
    /// offers, so a profile written by hand cannot ask for nonsense.
    #[must_use]
    pub fn bounded(self) -> Self {
        Self {
            enabled: self.enabled,
            after_minutes: self
                .after_minutes
                .clamp(Self::AFTER_MINUTES.0, Self::AFTER_MINUTES.1),
        }
    }
}

impl Default for PointerSleep {
    fn default() -> Self {
        Self::STANDARD
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_round_trip_a_partial_profile_reads_and_wild_values_are_bounded() {
        let sleep = PointerSleep {
            enabled: true,
            after_minutes: 10,
        };
        let text = serde_json::to_string(&sleep).unwrap();
        assert_eq!(serde_json::from_str::<PointerSleep>(&text).unwrap(), sleep);
        let partial: PointerSleep = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(partial.after_minutes, PointerSleep::STANDARD.after_minutes);
        let wild = PointerSleep {
            enabled: true,
            after_minutes: 0,
        };
        assert_eq!(wild.bounded().after_minutes, PointerSleep::AFTER_MINUTES.0);
        let long = PointerSleep {
            enabled: true,
            after_minutes: 9_999,
        };
        assert_eq!(long.bounded().after_minutes, PointerSleep::AFTER_MINUTES.1);
    }
}
