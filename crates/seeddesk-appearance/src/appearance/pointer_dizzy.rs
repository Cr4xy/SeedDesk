//! Pointer dizzy preference (`enabled`): shows circling stars while a shake-enlarged pointer
//! shrinks back.
//! Only physical mouse shaking triggers dizziness—never the pointer's own programmatic swinging or
//! spinning.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PointerDizzy {
    pub enabled: bool,
}

impl PointerDizzy {
    pub const STANDARD: Self = Self { enabled: false };

    #[must_use]
    pub fn is_standard(&self) -> bool {
        *self == Self::STANDARD
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_round_trips_and_an_empty_profile_reads_as_standard() {
        let dizzy = PointerDizzy { enabled: true };
        let text = serde_json::to_string(&dizzy).unwrap();
        assert_eq!(serde_json::from_str::<PointerDizzy>(&text).unwrap(), dizzy);
        assert_eq!(
            serde_json::from_str::<PointerDizzy>("{}").unwrap(),
            PointerDizzy::STANDARD
        );
    }
}
