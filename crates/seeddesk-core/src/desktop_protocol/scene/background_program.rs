//! A program the broker draws as the desktop's own background, beneath the
//! desktop's art and every window (desktop API 163).
use super::*;
use anyhow::ensure;

/// The fewest milliseconds between two steps of a moving background: it is
/// drawn at most twenty times a second, however fast the display refreshes.
pub const MIN_BACKGROUND_STEP_MILLIS: u32 = 50;
pub const MAX_BACKGROUND_STEP_MILLIS: u32 = 60_000;

/// The uniform whose name in a background's source makes it move.
pub const BACKGROUND_TIME_UNIFORM: &str = "time_seconds";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundProgram {
    /// GLSL ES 1.00 `vec3 seeddesk_background(vec2 uv)` (top-left to bottom-right); broker provides
    /// `time_seconds`, `output_size`, and `theme_parameters[4]`.
    pub source: String,
    /// Fixed-point values divided by 1024 when uploaded.
    pub parameters: [i32; EFFECT_PARAMETER_COUNT],
    /// Broker holds each step for step_millis and redraws only on step boundaries; sources without
    /// time_seconds redraw only where foreground content changes.
    pub step_millis: u32,
}

impl BackgroundProgram {
    #[must_use]
    pub fn moves(&self) -> bool {
        self.source.contains(BACKGROUND_TIME_UNIFORM)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.source.is_empty()
                && self.source.len() <= MAX_EFFECT_SOURCE_BYTES
                && !self.source.contains('\0'),
            "background program source is empty, oversized, or contains NUL"
        );
        ensure!(
            !self.source.contains("#version") && !self.source.contains("void main"),
            "background program must define seeddesk_background, not a version or main"
        );
        ensure!(
            (MIN_BACKGROUND_STEP_MILLIS..=MAX_BACKGROUND_STEP_MILLIS).contains(&self.step_millis),
            "background program steps outside {MIN_BACKGROUND_STEP_MILLIS} to \
             {MAX_BACKGROUND_STEP_MILLIS} milliseconds"
        );
        Ok(())
    }

    /// The time its uniform shows `elapsed` after the broker's clock began:
    /// the start of the step `elapsed` falls in, or zero for one that does
    /// not move.
    #[must_use]
    pub fn shown_seconds(&self, elapsed: std::time::Duration) -> f32 {
        if !self.moves() {
            return 0.0;
        }
        let step = u128::from(self.step_millis.max(1));
        let index = elapsed.as_millis() / step;
        // Match seeddesk_scene::shader_clock_seconds on the retained path.
        // Keep the damage step monotonic, only wrap the shader's time.
        #[allow(clippy::cast_precision_loss)]
        let seconds = (index * step % 3_600_000) as f64 / 1000.0;
        #[allow(clippy::cast_possible_truncation)]
        let seconds = seconds as f32;
        seconds
    }

    /// Which step `elapsed` falls in: an output owes a frame when this
    /// differs from the step it last drew.
    #[must_use]
    pub fn step_at(&self, elapsed: std::time::Duration) -> u64 {
        if !self.moves() {
            return 0;
        }
        u64::try_from(elapsed.as_millis() / u128::from(self.step_millis.max(1))).unwrap_or(u64::MAX)
    }

    #[must_use]
    pub fn until_next_step(&self, elapsed: std::time::Duration) -> Option<std::time::Duration> {
        if !self.moves() {
            return None;
        }
        let step = u128::from(self.step_millis.max(1));
        let into = elapsed.as_millis() % step;
        Some(std::time::Duration::from_millis(
            u64::try_from(step - into).unwrap_or(u64::from(self.step_millis)),
        ))
    }
}
