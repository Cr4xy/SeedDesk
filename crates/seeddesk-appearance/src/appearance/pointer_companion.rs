//! Keimling pointer companion preferences (`enabled`, `size`): chases, rests on, and tumbles off
//! the pointer.
//! Invariant: the companion never intercepts clicks and is excluded from screenshots, recordings,
//! and screen shares.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointerCompanion {
    pub enabled: bool,
    pub size: CompanionSize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanionSize {
    /// Its designed size, a little taller than the pointer.
    #[default]
    Normal,
    Large,
}

impl CompanionSize {
    pub const ALL: [Self; 2] = [Self::Normal, Self::Large];

    #[must_use]
    pub const fn percent(self) -> u32 {
        match self {
            Self::Normal => 100,
            Self::Large => 150,
        }
    }

    /// The size's stable name, which Settings uses for its controls.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Large => "large",
        }
    }
}

impl PointerCompanion {
    pub const STANDARD: Self = Self {
        enabled: false,
        size: CompanionSize::Normal,
    };

    #[must_use]
    pub fn is_standard(&self) -> bool {
        *self == Self::STANDARD
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_round_trip_and_a_partial_profile_reads() {
        let large = PointerCompanion {
            enabled: true,
            size: CompanionSize::Large,
        };
        let text = serde_json::to_string(&large).unwrap();
        assert_eq!(text, r#"{"enabled":true,"size":"large"}"#);
        assert_eq!(
            serde_json::from_str::<PointerCompanion>(&text).unwrap(),
            large
        );
        let partial: PointerCompanion = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(partial.size, CompanionSize::Normal);
        assert!(PointerCompanion::default().is_standard());
        assert_eq!(CompanionSize::ALL.map(CompanionSize::percent), [100, 150]);
    }
}
