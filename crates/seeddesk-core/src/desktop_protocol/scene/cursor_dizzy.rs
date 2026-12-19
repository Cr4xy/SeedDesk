use super::*;

pub const MAX_CURSOR_DIZZY_MS: u32 = 10_000;
pub const MAX_CURSOR_DIZZY_STARS: u8 = 8;

/// A dizzy spell: stars circle the pointer's tip for a while. The broker
/// starts the spell's clock when it first adopts a state naming its `id`;
/// a spell already played is not played again for being named again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorDizzy {
    pub id: u64,
    pub duration_ms: u32,
    pub stars: u8,
    /// The stars' colour, straight RGBA.
    pub star_rgba: [u8; 4],
}

impl CursorDizzy {
    pub fn validate(&self) -> Result<()> {
        if self.duration_ms == 0 || self.duration_ms > MAX_CURSOR_DIZZY_MS {
            bail!(
                "a dizzy spell lasts {} ms, outside the 1..={MAX_CURSOR_DIZZY_MS} the broker plays",
                self.duration_ms
            );
        }
        if self.stars == 0 || self.stars > MAX_CURSOR_DIZZY_STARS {
            bail!(
                "{} stars circle a dizzy pointer, outside the 1..={MAX_CURSOR_DIZZY_STARS} the \
                 broker draws",
                self.stars
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dizzy_spell_inside_its_bounds_is_accepted_and_every_excess_refused() {
        let dizzy = CursorDizzy {
            id: 1,
            duration_ms: 2_500,
            stars: 3,
            star_rgba: [255, 210, 60, 255],
        };
        dizzy.validate().unwrap();
        assert!(CursorDizzy { stars: 0, ..dizzy }.validate().is_err());
        assert!(CursorDizzy {
            stars: MAX_CURSOR_DIZZY_STARS + 1,
            ..dizzy
        }
        .validate()
        .is_err());
        assert!(CursorDizzy {
            duration_ms: 60_000,
            ..dizzy
        }
        .validate()
        .is_err());
        let text = serde_json::to_string(&dizzy).unwrap();
        assert_eq!(serde_json::from_str::<CursorDizzy>(&text).unwrap(), dizzy);
    }
}
