//! Pointer comet trail preferences (`enabled`, `length`, `sparks`): fast pointer flicks emit a
//! glowing tail and sparks, while slow or stationary motion emits nothing.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CometLength {
    Short,
    #[default]
    Medium,
    Long,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CometSparks {
    None,
    #[default]
    Few,
    Many,
}

impl CometLength {
    pub const ALL: [Self; 3] = [Self::Short, Self::Medium, Self::Long];

    /// How long, in milliseconds, a point of the tail glows.
    #[must_use]
    pub const fn tail_ms(self) -> u32 {
        match self {
            Self::Short => 140,
            Self::Medium => 220,
            Self::Long => 360,
        }
    }

    /// Its stable name, which Settings uses for its controls.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Medium => "medium",
            Self::Long => "long",
        }
    }
}

impl CometSparks {
    pub const ALL: [Self; 3] = [Self::None, Self::Few, Self::Many];

    /// How many sparks the tail throws every hundred logical pixels of the
    /// fastest motion.
    #[must_use]
    pub const fn per_hundred_pixels(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Few => 4,
            Self::Many => 10,
        }
    }

    /// Its stable name, which Settings uses for its controls.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Few => "few",
            Self::Many => "many",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointerComet {
    pub enabled: bool,
    pub length: CometLength,
    pub sparks: CometSparks,
}

impl PointerComet {
    pub const STANDARD: Self = Self {
        enabled: false,
        length: CometLength::Medium,
        sparks: CometSparks::Few,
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
        let comet = PointerComet {
            enabled: true,
            length: CometLength::Long,
            sparks: CometSparks::None,
        };
        let text = serde_json::to_string(&comet).unwrap();
        assert_eq!(serde_json::from_str::<PointerComet>(&text).unwrap(), comet);
        let partial: PointerComet = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(
            partial,
            PointerComet {
                enabled: true,
                ..PointerComet::STANDARD
            }
        );
        assert_eq!(PointerComet::default(), PointerComet::STANDARD);
        assert!(CometLength::Short.tail_ms() < CometLength::Long.tail_ms());
        assert_eq!(CometSparks::None.per_hundred_pixels(), 0);
    }
}
