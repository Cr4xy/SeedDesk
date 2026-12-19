//! Automatic quality ladder and unbreakable accessibility overrides.
//! Derives frame budgets from real display refresh intervals (never hardcoded 60 Hz), stepping down
//! fast and recovering with hysteresis; accessibility overrides always apply.

use std::collections::VecDeque;

use seeddesk_scene::{FrameEvalContext, NodeKind};
use serde::{Deserialize, Serialize};

use crate::wgsl::ShaderQualityClass;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum QualityLevel {
    /// Minimum visual cost: no backdrop blur, no material passes, no shadows.
    Minimal,
    /// Low cost: quarter-resolution blur, low-cost shaders only, no material passes.
    Low,
    /// Balanced cost: half-resolution blur, medium-class shaders allowed.
    Medium,
    /// Full 2D fidelity: native-resolution blur, shadows, and high-class shaders.
    #[default]
    High,
    /// Maximum fidelity: native-resolution effects and all validated shader classes.
    Ultra,
}

impl QualityLevel {
    pub fn step_down(self) -> Option<Self> {
        match self {
            Self::Ultra => Some(Self::High),
            Self::High => Some(Self::Medium),
            Self::Medium => Some(Self::Low),
            Self::Low => Some(Self::Minimal),
            Self::Minimal => None,
        }
    }

    pub fn step_up(self) -> Option<Self> {
        match self {
            Self::Minimal => Some(Self::Low),
            Self::Low => Some(Self::Medium),
            Self::Medium => Some(Self::High),
            Self::High => Some(Self::Ultra),
            Self::Ultra => None,
        }
    }

    pub fn budget(self) -> QualityBudget {
        QualityBudget::for_level(self)
    }
}

/// Concrete per-frame rendering feature budget enforced by every tier backend.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct QualityBudget {
    /// Backdrop blur resolution divisor (`1`, `2`, or `4`).
    pub blur_downsample: u32,
    pub allow_backdrop_blur: bool,
    pub allow_material_passes: bool,
    pub allow_shadows: bool,
    pub max_shader_class: ShaderQualityClass,
    pub tile_cache_enabled: bool,
    /// Whether [`NodeKind::Mesh3D`] lights shade meshes; otherwise a mesh is
    /// drawn flat in its albedo.
    pub allow_mesh_lighting: bool,
    pub allow_ping_pong: bool,
    /// Ping-pong target size as a fraction of the viewport (`0.05..=1`).
    pub ping_pong_scale: f32,
    /// The most lights one mesh is lit by (at most
    /// [`crate::pass3d::MAX_SCENE_LIGHTS`]).
    pub max_lights: usize,
}

impl PartialEq for QualityBudget {
    fn eq(&self, other: &Self) -> bool {
        self.blur_downsample == other.blur_downsample
            && self.allow_backdrop_blur == other.allow_backdrop_blur
            && self.allow_material_passes == other.allow_material_passes
            && self.allow_shadows == other.allow_shadows
            && self.max_shader_class == other.max_shader_class
            && self.tile_cache_enabled == other.tile_cache_enabled
            && self.allow_mesh_lighting == other.allow_mesh_lighting
            && self.allow_ping_pong == other.allow_ping_pong
            && self.ping_pong_scale.to_bits() == other.ping_pong_scale.to_bits()
            && self.max_lights == other.max_lights
    }
}

impl Eq for QualityBudget {}

impl std::hash::Hash for QualityBudget {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.blur_downsample.hash(state);
        self.allow_backdrop_blur.hash(state);
        self.allow_material_passes.hash(state);
        self.allow_shadows.hash(state);
        self.max_shader_class.hash(state);
        self.tile_cache_enabled.hash(state);
        self.allow_mesh_lighting.hash(state);
        self.allow_ping_pong.hash(state);
        self.ping_pong_scale.to_bits().hash(state);
        self.max_lights.hash(state);
    }
}

impl Default for QualityBudget {
    fn default() -> Self {
        Self::for_level(QualityLevel::High)
    }
}

impl QualityBudget {
    pub fn for_level(level: QualityLevel) -> Self {
        match level {
            QualityLevel::Ultra => Self {
                blur_downsample: 1,
                allow_backdrop_blur: true,
                allow_material_passes: true,
                allow_shadows: true,
                max_shader_class: ShaderQualityClass::Excessive,
                tile_cache_enabled: true,
                allow_mesh_lighting: true,
                allow_ping_pong: true,
                ping_pong_scale: 1.0,
                max_lights: 8,
            },
            QualityLevel::High => Self {
                blur_downsample: 1,
                allow_backdrop_blur: true,
                allow_material_passes: true,
                allow_shadows: true,
                max_shader_class: ShaderQualityClass::High,
                tile_cache_enabled: true,
                allow_mesh_lighting: true,
                allow_ping_pong: true,
                ping_pong_scale: 1.0,
                max_lights: 8,
            },
            QualityLevel::Medium => Self {
                blur_downsample: 2,
                allow_backdrop_blur: true,
                allow_material_passes: true,
                allow_shadows: true,
                max_shader_class: ShaderQualityClass::Medium,
                tile_cache_enabled: true,
                allow_mesh_lighting: true,
                allow_ping_pong: true,
                ping_pong_scale: 0.5,
                max_lights: 4,
            },
            QualityLevel::Low => Self {
                blur_downsample: 4,
                allow_backdrop_blur: true,
                allow_material_passes: false,
                allow_shadows: true,
                max_shader_class: ShaderQualityClass::Low,
                tile_cache_enabled: true,
                allow_mesh_lighting: true,
                allow_ping_pong: false,
                ping_pong_scale: 0.5,
                max_lights: 2,
            },
            QualityLevel::Minimal => Self {
                blur_downsample: 4,
                allow_backdrop_blur: false,
                allow_material_passes: false,
                allow_shadows: false,
                max_shader_class: ShaderQualityClass::Low,
                tile_cache_enabled: true,
                allow_mesh_lighting: false,
                allow_ping_pong: false,
                ping_pong_scale: 0.5,
                max_lights: 0,
            },
        }
    }

    pub fn apply_accessibility(mut self, overrides: AccessibilityOverrides) -> Self {
        if overrides.screen_effects_off {
            self.allow_backdrop_blur = false;
            self.allow_material_passes = false;
            self.allow_shadows = false;
            self.max_shader_class = ShaderQualityClass::Low;
            self.allow_ping_pong = false;
        }
        if overrides.high_contrast {
            // High contrast guarantees readable solid contrast without translucent
            // backdrop blurs or programmable material overlays obscuring legibility.
            self.allow_backdrop_blur = false;
            self.allow_material_passes = false;
            self.allow_ping_pong = false;
        }
        self
    }

    pub fn allows_shader_class(self, class: ShaderQualityClass) -> bool {
        class <= self.max_shader_class
    }
}

/// Unbreakable person-owned accessibility overrides that supersede every theme,
/// material, animation, and quality tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AccessibilityOverrides {
    pub high_contrast: bool,
    pub reduce_motion: bool,
    pub screen_effects_off: bool,
    /// Local renderer state only. The host verified the bottom layer of
    /// this ordinary frame before suppressing effects over a protected panel.
    #[serde(skip)]
    pub protected_wallpaper: bool,
}

impl AccessibilityOverrides {
    pub fn apply_to_eval_context(self, ctx: &FrameEvalContext) -> FrameEvalContext {
        let mut effective = ctx.clone();
        if self.reduce_motion {
            effective.reduce_motion = true;
        }
        effective
    }

    /// Returns true if active overrides strip kind outright; built-in window effects/bends follow
    /// crate::effects::gate and are never stripped because they draw the window itself, yielding to
    /// the plain window instead.
    pub fn strips_node(self, kind: &NodeKind) -> bool {
        if let Some((effect, _)) = crate::effects::builtin_of(kind) {
            return crate::effects::gate(effect, self) == crate::effects::Gate::Skip;
        }
        match kind {
            NodeKind::BackdropBlur { .. } => self.screen_effects_off || self.high_contrast,
            NodeKind::MaterialPass { .. } => self.screen_effects_off || self.high_contrast,
            NodeKind::WaveField { .. } => !crate::wave_field::wave_field_allowed(self),
            NodeKind::Optics { .. } => !crate::optics::optics_allowed(self),
            NodeKind::ContourChart { .. } => !crate::contour_chart::contour_chart_allowed(self),
            NodeKind::MagneticField { .. } => !crate::magnetic_field::magnetic_field_allowed(self),
            _ => false,
        }
    }

    pub fn effective_budget(self, base: QualityBudget) -> QualityBudget {
        base.apply_accessibility(self)
    }
}

/// Holds level when frame budget is None rather than assuming a 60 Hz fallback.
#[derive(Clone, Debug)]
pub struct QualityLadder {
    level: QualityLevel,
    target_frame_budget_us: Option<u64>,
    window_capacity: usize,
    recent_durations_us: VecDeque<u64>,
    overrun_streak: u32,
    headroom_streak: u32,
    cooldown_frames: u32,
    step_down_frames: u32,
    step_up_frames: u32,
    cooldown_after_step_down: u32,
    /// Frames left in which the level just stepped up to may still fail.
    probation_frames: u32,
    /// How many times the headroom a step-up waits for is doubled.
    backoff_shift: u32,
}

impl QualityLadder {
    pub const DEFAULT_WINDOW: usize = 16;
    /// Consecutive over-budget frames required to trigger fast step-down.
    pub const DEFAULT_STEP_DOWN_FRAMES: u32 = 3;
    /// Consecutive comfortable frames required to trigger conservative step-up.
    pub const DEFAULT_STEP_UP_FRAMES: u32 = 30;
    /// Minimum frames after a step-down before any step-up is considered.
    pub const DEFAULT_COOLDOWN_FRAMES: u32 = 20;
    /// Frames after a step-up in which one overrun steps back down.
    pub const DEFAULT_PROBATION_FRAMES: u32 = 60;
    /// The most times a failed step-up doubles the headroom the next one
    /// waits for: at most `30 << 5 = 960` comfortable frames.
    pub const MAX_BACKOFF_SHIFT: u32 = 5;

    pub fn new(target_frame_budget_us: u64) -> Self {
        Self::with_level(QualityLevel::High, target_frame_budget_us)
    }

    pub fn with_level(level: QualityLevel, target_frame_budget_us: u64) -> Self {
        Self::with_budget(level, Some(target_frame_budget_us))
    }

    /// Creates a quality ladder starting at `level` for a display whose
    /// frame budget is `target_frame_budget_us`, or that holds its level
    /// while that is unknown (`None`).
    pub fn with_budget(level: QualityLevel, target_frame_budget_us: Option<u64>) -> Self {
        Self {
            level,
            target_frame_budget_us: target_frame_budget_us.map(|us| us.max(1)),
            window_capacity: Self::DEFAULT_WINDOW,
            recent_durations_us: VecDeque::with_capacity(Self::DEFAULT_WINDOW),
            overrun_streak: 0,
            headroom_streak: 0,
            cooldown_frames: 0,
            step_down_frames: Self::DEFAULT_STEP_DOWN_FRAMES,
            step_up_frames: Self::DEFAULT_STEP_UP_FRAMES,
            cooldown_after_step_down: Self::DEFAULT_COOLDOWN_FRAMES,
            probation_frames: 0,
            backoff_shift: 0,
        }
    }

    pub fn level(&self) -> QualityLevel {
        self.level
    }

    /// Sets the quality level explicitly and clears rolling hysteresis
    /// streaks, probation and backoff.
    pub fn set_level(&mut self, level: QualityLevel) {
        self.level = level;
        self.overrun_streak = 0;
        self.headroom_streak = 0;
        self.cooldown_frames = 0;
        self.probation_frames = 0;
        self.backoff_shift = 0;
    }

    /// Target per-frame budget in microseconds derived from the active
    /// display refresh rate, or `None` while the refresh is unknown.
    pub fn target_frame_budget_us(&self) -> Option<u64> {
        self.target_frame_budget_us
    }

    /// Updates target frame budget (e.g. on modeset/refresh change); None holds the level. Changing
    /// the budget resets streaks and the rolling window because frames judged against the old
    /// deadline say nothing about the new one.
    pub fn set_target_frame_budget_us(&mut self, budget_us: Option<u64>) {
        let budget_us = budget_us.map(|us| us.max(1));
        if budget_us != self.target_frame_budget_us {
            self.target_frame_budget_us = budget_us;
            self.recent_durations_us.clear();
            self.overrun_streak = 0;
            self.headroom_streak = 0;
            self.probation_frames = 0;
        }
    }

    pub fn step_up_after_frames(&self) -> u32 {
        self.step_up_frames << self.backoff_shift
    }

    pub fn budget(&self) -> QualityBudget {
        self.level.budget()
    }

    pub fn effective_budget(&self, overrides: AccessibilityOverrides) -> QualityBudget {
        overrides.effective_budget(self.budget())
    }

    pub fn rolling_average_us(&self) -> u64 {
        if self.recent_durations_us.is_empty() {
            return 0;
        }
        let sum: u128 = self
            .recent_durations_us
            .iter()
            .map(|&d| u128::from(d))
            .sum();
        (sum / self.recent_durations_us.len() as u128) as u64
    }

    /// Records one completed frame duration (microseconds) and returns the
    /// resulting [`QualityLevel`] after applying hysteresis. Without a frame
    /// budget the level holds and nothing is recorded.
    pub fn record_frame_us(&mut self, duration_us: u64) -> QualityLevel {
        let Some(budget) = self.target_frame_budget_us else {
            return self.level;
        };
        if self.recent_durations_us.len() == self.window_capacity {
            self.recent_durations_us.pop_front();
        }
        self.recent_durations_us.push_back(duration_us);

        let is_overrun = duration_us > budget;
        // Headroom threshold: <= 65% of frame budget (35% safety margin before stepping up).
        let headroom_limit = budget.saturating_mul(65) / 100;
        let is_headroom = duration_us <= headroom_limit;

        let on_probation = self.probation_frames > 0;
        if on_probation {
            self.probation_frames -= 1;
        }
        if is_overrun {
            self.overrun_streak = self.overrun_streak.saturating_add(1);
            self.headroom_streak = 0;
        } else {
            self.overrun_streak = 0;
            if self.cooldown_frames > 0 {
                self.cooldown_frames -= 1;
                self.headroom_streak = 0;
            } else if is_headroom {
                self.headroom_streak = self.headroom_streak.saturating_add(1);
            } else {
                // Deadband between 65% and 100% prevents oscillation.
                self.headroom_streak = 0;
            }
            if on_probation && self.probation_frames == 0 {
                // The level stepped up to held for its whole probation.
                self.backoff_shift = 0;
            }
        }

        // Fast step-down on sustained deadline overruns, and at the first
        // overrun of a step-up still on probation, which failed.
        let failed_step_up = on_probation && is_overrun;
        if failed_step_up || self.overrun_streak >= self.step_down_frames {
            if let Some(lower) = self.level.step_down() {
                self.level = lower;
                self.overrun_streak = 0;
                self.headroom_streak = 0;
                self.cooldown_frames = self.cooldown_after_step_down;
                self.probation_frames = 0;
                if failed_step_up {
                    self.backoff_shift = (self.backoff_shift + 1).min(Self::MAX_BACKOFF_SHIFT);
                }
            }
            return self.level;
        }

        if self.headroom_streak >= self.step_up_after_frames()
            && self.rolling_average_us() <= headroom_limit
        {
            if let Some(higher) = self.level.step_up() {
                self.level = higher;
                self.headroom_streak = 0;
                self.probation_frames = Self::DEFAULT_PROBATION_FRAMES;
            }
        }

        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_ladder_steps_down_fast_and_recovers_conservatively_with_hysteresis() {
        // 144 Hz display frame budget (~6944 us).
        let mut ladder = QualityLadder::with_level(QualityLevel::Ultra, 6_944);
        assert_eq!(ladder.budget().blur_downsample, 1);

        // Single spike does not cause oscillation.
        assert_eq!(ladder.record_frame_us(10_000), QualityLevel::Ultra);
        assert_eq!(ladder.record_frame_us(4_000), QualityLevel::Ultra);

        assert_eq!(ladder.record_frame_us(9_000), QualityLevel::Ultra);
        assert_eq!(ladder.record_frame_us(9_500), QualityLevel::Ultra);
        assert_eq!(ladder.record_frame_us(9_200), QualityLevel::High);

        for _ in 0..3 {
            ladder.record_frame_us(12_000);
        }
        assert_eq!(ladder.level(), QualityLevel::Medium);
        assert_eq!(ladder.budget().blur_downsample, 2);

        // Frames in the deadband (80% of budget) do not trigger premature step-up.
        for _ in 0..60 {
            ladder.record_frame_us(5_500);
        }
        assert_eq!(ladder.level(), QualityLevel::Medium);

        // Sustained comfortable frames (< 65% of budget) recover conservatively one tier at a time.
        for _ in 0..10 {
            assert_eq!(ladder.record_frame_us(2_000), QualityLevel::Medium);
        }
        for _ in 0..20 {
            ladder.record_frame_us(2_000);
        }
        assert_eq!(ladder.level(), QualityLevel::High);
        for _ in 0..30 {
            ladder.record_frame_us(2_000);
        }
        assert_eq!(ladder.level(), QualityLevel::Ultra);
    }

    /// The frame time of a display that holds Medium comfortably and
    /// overruns at every level above it.
    fn medium_bound(level: QualityLevel) -> u64 {
        if level > QualityLevel::Medium {
            9_000
        } else {
            2_000
        }
    }

    #[test]
    fn a_level_the_display_cannot_hold_is_tried_ever_more_rarely() {
        let mut ladder = QualityLadder::with_level(QualityLevel::Medium, 6_944);
        let mut overruns = 0;
        let mut step_ups = Vec::new();
        for frame in 0..20_000u32 {
            let before = ladder.level();
            let duration = medium_bound(before);
            if duration > 6_944 {
                overruns += 1;
            }
            if ladder.record_frame_us(duration) > before {
                step_ups.push(frame);
            }
        }
        // Every failed step-up costs exactly one overrun, and comes back down.
        assert_eq!(overruns, step_ups.len());
        assert_eq!(ladder.level(), QualityLevel::Medium);
        // Each failure doubles the wait for the next step-up, up to the cap.
        let gaps: Vec<u32> = step_ups.windows(2).map(|w| w[1] - w[0]).collect();
        let capped = QualityLadder::DEFAULT_STEP_UP_FRAMES << QualityLadder::MAX_BACKOFF_SHIFT;
        for pair in gaps.windows(2) {
            assert!(pair[1] >= pair[0], "the waits never shrink: {gaps:?}");
        }
        assert!(
            gaps.iter().rev().take(3).all(|&gap| gap > capped),
            "{gaps:?}"
        );
        // Without the backoff, 30 comfortable frames, 3 overruns and a 20
        // frame cooldown would repeat about 377 times in 20_000 frames.
        assert!(overruns <= 30, "{overruns} overruns in 20_000 frames");

        // Once the display holds High after all, a step-up passes its
        // probation and the backoff is gone.
        let mut frames = 0;
        while ladder.level() < QualityLevel::High {
            ladder.record_frame_us(2_000);
            frames += 1;
            assert!(
                frames <= QualityLadder::DEFAULT_COOLDOWN_FRAMES + capped,
                "steps up within one cooldown and one capped wait"
            );
        }
        for _ in 0..QualityLadder::DEFAULT_PROBATION_FRAMES {
            ladder.record_frame_us(2_000);
        }
        assert_eq!(
            ladder.step_up_after_frames(),
            QualityLadder::DEFAULT_STEP_UP_FRAMES
        );
    }

    #[test]
    fn a_step_up_that_holds_through_probation_steps_down_only_on_sustained_overruns() {
        let mut ladder = QualityLadder::with_level(QualityLevel::Medium, 6_944);
        for _ in 0..QualityLadder::DEFAULT_STEP_UP_FRAMES {
            ladder.record_frame_us(2_000);
        }
        assert_eq!(ladder.level(), QualityLevel::High);
        // The probation frames lie in the deadband: no further step-up.
        for _ in 0..QualityLadder::DEFAULT_PROBATION_FRAMES {
            assert_eq!(ladder.record_frame_us(5_500), QualityLevel::High);
        }
        // Past probation one spike does nothing; three in a row step down,
        // and that step-down sets no backoff.
        assert_eq!(ladder.record_frame_us(9_000), QualityLevel::High);
        assert_eq!(ladder.record_frame_us(5_500), QualityLevel::High);
        for _ in 0..2 {
            assert_eq!(ladder.record_frame_us(9_000), QualityLevel::High);
        }
        assert_eq!(ladder.record_frame_us(9_000), QualityLevel::Medium);
        assert_eq!(
            ladder.step_up_after_frames(),
            QualityLadder::DEFAULT_STEP_UP_FRAMES
        );
    }

    #[test]
    fn a_ladder_without_a_frame_budget_holds_its_level() {
        let mut ladder = QualityLadder::with_budget(QualityLevel::High, None);
        for _ in 0..100 {
            assert_eq!(ladder.record_frame_us(1_000_000), QualityLevel::High);
        }
        assert_eq!(ladder.rolling_average_us(), 0);
        for _ in 0..100 {
            assert_eq!(ladder.record_frame_us(0), QualityLevel::High);
        }
        // Learning the refresh starts judging frames against it.
        ladder.set_target_frame_budget_us(Some(6_944));
        for _ in 0..3 {
            ladder.record_frame_us(9_000);
        }
        assert_eq!(ladder.level(), QualityLevel::Medium);
    }

    #[test]
    fn accessibility_overrides_strip_effects_and_motion_regardless_of_quality() {
        let ultra = QualityLevel::Ultra.budget();
        let overrides = AccessibilityOverrides {
            high_contrast: false,
            reduce_motion: true,
            screen_effects_off: true,
            protected_wallpaper: false,
        };
        let eff = overrides.effective_budget(ultra);
        assert!(!eff.allow_backdrop_blur);
        assert!(!eff.allow_material_passes);
        assert!(!eff.allow_shadows);
        assert_eq!(eff.max_shader_class, ShaderQualityClass::Low);

        let ctx = FrameEvalContext {
            reduce_motion: false,
            ..FrameEvalContext::default()
        };
        assert!(overrides.apply_to_eval_context(&ctx).reduce_motion);

        let hc = AccessibilityOverrides {
            high_contrast: true,
            reduce_motion: false,
            screen_effects_off: false,
            protected_wallpaper: false,
        };
        let eff_hc = hc.effective_budget(ultra);
        assert!(!eff_hc.allow_backdrop_blur);
        assert!(!eff_hc.allow_material_passes);
    }
}
