use super::*;

pub const MAX_CURSOR_SLEEP_AFTER_MS: u32 = 4 * 60 * 60 * 1000;
pub const MIN_CURSOR_SLEEP_AFTER_MS: u32 = 1_000;
pub const MAX_CURSOR_SLEEP_FALL_MS: u32 = 60_000;
/// The furthest a sleeping pointer may tilt either way, in thousandths of a
/// radian: a half turn.
pub const MAX_CURSOR_SLEEP_TILT_MRAD: i32 = 3_142;
/// Idle sleep animation driven by the broker's clock and woken immediately on pointer input without
/// a round trip. Pivots around the fixed hotspot (or pulls a CursorSwing's first segment via
/// sag_gravity).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorSleep {
    pub after_ms: u32,
    pub fall_ms: u32,
    /// How far the pointer turns once asleep, in thousandths of a radian,
    /// clockwise; none for one that does not tilt.
    pub tilt_mrad: i32,
    /// How strongly a sleeping swinging pointer is pulled into its turn: as
    /// gravity of this many logical pixels per second squared holds a
    /// pendulum hanging.
    pub sag_gravity: u32,
    /// Whether "Zzz" rise from it while it sleeps, and their colour,
    /// straight RGBA.
    pub zzz: bool,
    pub zzz_rgba: [u8; 4],
}

impl CursorSleep {
    pub fn validate(&self) -> Result<()> {
        if !(MIN_CURSOR_SLEEP_AFTER_MS..=MAX_CURSOR_SLEEP_AFTER_MS).contains(&self.after_ms) {
            bail!(
                "a pointer falls asleep after {} ms, outside the \
                 {MIN_CURSOR_SLEEP_AFTER_MS}..={MAX_CURSOR_SLEEP_AFTER_MS} the broker plays",
                self.after_ms
            );
        }
        if self.fall_ms == 0 || self.fall_ms > MAX_CURSOR_SLEEP_FALL_MS {
            bail!(
                "a pointer takes {} ms to fall asleep, outside the 1..={MAX_CURSOR_SLEEP_FALL_MS} \
                 the broker plays",
                self.fall_ms
            );
        }
        if self.tilt_mrad.abs() > MAX_CURSOR_SLEEP_TILT_MRAD {
            bail!("a sleeping pointer may tilt at most half a turn");
        }
        if self.sag_gravity > MAX_CURSOR_SWING_QUANTITY {
            bail!("a sleeping pointer's sag exceeds {MAX_CURSOR_SWING_QUANTITY}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleep() -> CursorSleep {
        CursorSleep {
            after_ms: 180_000,
            fall_ms: 6_000,
            tilt_mrad: 700,
            sag_gravity: 1_500,
            zzz: true,
            zzz_rgba: [120, 150, 255, 255],
        }
    }

    #[test]
    fn a_sleep_inside_its_bounds_is_accepted_and_every_excess_refused() {
        sleep().validate().unwrap();
        for wrong in [
            CursorSleep {
                after_ms: 10,
                ..sleep()
            },
            CursorSleep {
                fall_ms: 0,
                ..sleep()
            },
            CursorSleep {
                tilt_mrad: -4_000,
                ..sleep()
            },
            CursorSleep {
                sag_gravity: u32::MAX,
                ..sleep()
            },
        ] {
            assert!(wrong.validate().is_err(), "{wrong:?}");
        }
        let text = serde_json::to_string(&sleep()).unwrap();
        assert_eq!(serde_json::from_str::<CursorSleep>(&text).unwrap(), sleep());
    }
}
