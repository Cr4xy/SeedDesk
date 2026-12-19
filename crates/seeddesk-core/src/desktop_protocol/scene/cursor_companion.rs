use super::*;

pub const MIN_CURSOR_COMPANION_SIZE_PERCENT: u32 = 50;
pub const MAX_CURSOR_COMPANION_SIZE_PERCENT: u32 = 300;

/// Keimling pointer companion animated by the broker on its own clock from real pointer position
/// without a round trip. Never drawn into captures (screenshots, recordings, or screen shares).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorCompanion {
    pub size_percent: u32,
    /// Where on the cursor's drawing as declared it may sit, in scene units
    /// from the hotspot: the bottom of the creature rests there. None when
    /// the cursor has no shoulder to sit on, such as an I-beam.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat: Option<[i32; 2]>,
}

impl CursorCompanion {
    pub fn validate(&self) -> Result<()> {
        if !(MIN_CURSOR_COMPANION_SIZE_PERCENT..=MAX_CURSOR_COMPANION_SIZE_PERCENT)
            .contains(&self.size_percent)
        {
            bail!(
                "a pointer's companion is {} percent of its size, outside the \
                 {MIN_CURSOR_COMPANION_SIZE_PERCENT}..={MAX_CURSOR_COMPANION_SIZE_PERCENT} the \
                 broker draws",
                self.size_percent
            );
        }
        let extent = MAX_CURSOR_EXTENT * SCENE_UNITS_PER_PIXEL;
        if self
            .seat
            .is_some_and(|seat| seat.iter().any(|value| !(-extent..=extent).contains(value)))
        {
            bail!("a pointer companion's seat must lie within {extent} scene units of the hotspot");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_companion_is_accepted_within_its_bounds_and_refused_outside() {
        let companion = CursorCompanion {
            size_percent: 150,
            seat: Some([12 * SCENE_UNITS_PER_PIXEL, 10 * SCENE_UNITS_PER_PIXEL]),
        };
        companion.validate().unwrap();
        for size_percent in [0, 49, 301] {
            assert!(CursorCompanion {
                size_percent,
                ..companion
            }
            .validate()
            .is_err());
        }
        assert!(CursorCompanion {
            seat: Some([0, (MAX_CURSOR_EXTENT + 1) * SCENE_UNITS_PER_PIXEL]),
            ..companion
        }
        .validate()
        .is_err());
        let text = serde_json::to_string(&companion).unwrap();
        assert_eq!(
            serde_json::from_str::<CursorCompanion>(&text).unwrap(),
            companion
        );
    }
}
