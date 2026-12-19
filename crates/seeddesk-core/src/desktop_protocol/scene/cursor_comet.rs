use super::*;

/// The longest a comet's tail may glow, and the most sparks it may throw
/// every hundred logical pixels.
pub const MAX_CURSOR_COMET_TAIL_MS: u32 = 1_000;
pub const MAX_CURSOR_COMET_SPARKS: u32 = 40;

/// Pointer motion trail and sparks drawn directly by the broker at each refresh from real pointer
/// velocity, without a generation round trip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorComet {
    pub tail_ms: u32,
    /// How many sparks the tail throws every hundred logical pixels of the
    /// fastest motion.
    pub sparks: u32,
    /// The fire the tail and its sparks burn through from birth to end,
    /// behind motion only just fast enough to leave a tail and behind the
    /// fastest: straight RGBA.
    pub cool_fire: [[u8; 4]; 3],
    pub hot_fire: [[u8; 4]; 3],
}

impl CursorComet {
    pub fn validate(&self) -> Result<()> {
        if self.tail_ms == 0 || self.tail_ms > MAX_CURSOR_COMET_TAIL_MS {
            bail!(
                "a comet's tail glows {} ms, outside the 1..={MAX_CURSOR_COMET_TAIL_MS} the broker \
                 plays",
                self.tail_ms
            );
        }
        if self.sparks > MAX_CURSOR_COMET_SPARKS {
            bail!("a comet throws at most {MAX_CURSOR_COMET_SPARKS} sparks every hundred pixels");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comet_inside_its_bounds_is_accepted_and_every_excess_refused() {
        let comet = CursorComet {
            tail_ms: 220,
            sparks: 6,
            cool_fire: [[255, 214, 140, 255], [255, 132, 40, 230], [196, 48, 12, 0]],
            hot_fire: [[255, 255, 236, 255], [255, 214, 96, 245], [255, 120, 30, 0]],
        };
        comet.validate().unwrap();
        assert!(CursorComet {
            tail_ms: 0,
            ..comet
        }
        .validate()
        .is_err());
        assert!(CursorComet {
            tail_ms: MAX_CURSOR_COMET_TAIL_MS + 1,
            ..comet
        }
        .validate()
        .is_err());
        assert!(CursorComet {
            sparks: MAX_CURSOR_COMET_SPARKS + 1,
            ..comet
        }
        .validate()
        .is_err());
        let text = serde_json::to_string(&comet).unwrap();
        assert_eq!(serde_json::from_str::<CursorComet>(&text).unwrap(), comet);
    }
}
