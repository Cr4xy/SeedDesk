//! Engine-evaluated animations, exact analytical springs, live bindings, and
//! evaluated scene snapshots.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    nodes::{check_finite, check_non_negative, sdf_box_distance},
    BoxFill, BoxShadow, ClipShape, ColorRgba, ControlAnchor, CornerSpec, LightSource,
    MaterialInput, MaterialRef, NodeId, NodeKind, PositionedGlyph, RectF, SceneError, SceneId,
    ShownTextMeta, TileCacheHint, Transform3D, VectorFill, VectorPathCommand, VectorStroke,
    Vertex3D,
};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum AnimationCurve {
    Linear,
    /// Jumps directly from `0.0` to `1.0` at `t >= 1.0` (CSS `step-end`).
    Step,
    /// CSS `ease-in` (`cubic-bezier(0.42, 0.0, 1.0, 1.0)`).
    EaseIn,
    /// CSS `ease-out` (`cubic-bezier(0.0, 0.0, 0.58, 1.0)`).
    EaseOut,
    /// CSS `ease-in-out` (`cubic-bezier(0.42, 0.0, 0.58, 1.0)`).
    EaseInOut,
    CubicBezier {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
}

impl AnimationCurve {
    pub const EASE: Self = Self::CubicBezier {
        x1: 0.25,
        y1: 0.1,
        x2: 0.25,
        y2: 1.0,
    };

    pub fn sample(self, t: f32) -> f32 {
        let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
        match self {
            Self::Linear => t,
            Self::Step => {
                if t < 1.0 {
                    0.0
                } else {
                    1.0
                }
            }
            Self::EaseIn => sample_cubic_bezier(0.42, 0.0, 1.0, 1.0, t),
            Self::EaseOut => sample_cubic_bezier(0.0, 0.0, 0.58, 1.0, t),
            Self::EaseInOut => sample_cubic_bezier(0.42, 0.0, 0.58, 1.0, t),
            Self::CubicBezier { x1, y1, x2, y2 } => sample_cubic_bezier(x1, y1, x2, y2, t),
        }
    }

    pub(crate) fn validate(self) -> Result<(), SceneError> {
        match self {
            Self::Linear | Self::Step | Self::EaseIn | Self::EaseOut | Self::EaseInOut => Ok(()),
            Self::CubicBezier { x1, y1, x2, y2 } => {
                check_finite(x1, "animation_curve.x1")?;
                check_finite(y1, "animation_curve.y1")?;
                check_finite(x2, "animation_curve.x2")?;
                check_finite(y2, "animation_curve.y2")
            }
        }
    }
}

fn sample_cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    // Find the curve parameter whose x is `t` by bisection: x is monotonic for
    // control points inside 0..=1, and a fixed iteration count keeps the result
    // identical everywhere.
    let (x1, x2) = (x1.clamp(0.0, 1.0), x2.clamp(0.0, 1.0));
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..32 {
        let middle = (low + high) / 2.0;
        if bezier(x1, x2, middle) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    bezier(y1, y2, (low + high) / 2.0)
}

fn bezier(a: f32, b: f32, s: f32) -> f32 {
    let inverse = 1.0 - s;
    3.0 * inverse * inverse * s * a + 3.0 * inverse * s * s * b + s * s * s
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AnimatableProperty {
    Opacity,
    TranslationX,
    TranslationY,
    TranslationZ,
    ScaleX,
    ScaleY,
    ScaleZ,
    RotationX,
    RotationY,
    RotationZ,
    BoundsX,
    BoundsY,
    BoundsWidth,
    BoundsHeight,
    FillColor,
    BorderColor,
    BorderWidth,
    BlurRadius,
    Uniform(u8),
}

impl AnimatableProperty {
    pub fn expects_color(self) -> bool {
        matches!(self, Self::FillColor | Self::BorderColor)
    }

    pub(crate) fn validate(self) -> Result<(), SceneError> {
        if let Self::Uniform(index) = self {
            if index >= 16 {
                return Err(SceneError::InvalidAnimation {
                    reason: "material pass uniform index must be less than 16",
                });
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum AnimationValue {
    Scalar(f32),
    Color(ColorRgba),
}

impl AnimationValue {
    pub fn lerp(self, other: Self, t: f32) -> Self {
        match (self, other) {
            (Self::Scalar(a), Self::Scalar(b)) => Self::Scalar(a + (b - a) * t),
            (Self::Color(a), Self::Color(b)) => Self::Color(a.lerp(b, t)),
            (a, _) => a,
        }
    }

    pub(crate) fn validate(self, property: AnimatableProperty) -> Result<(), SceneError> {
        match (property.expects_color(), self) {
            (false, Self::Scalar(v)) => check_finite(v, "animation_value.scalar"),
            (true, Self::Color(c)) => c.validate("animation_value.color"),
            _ => Err(SceneError::InvalidAnimation {
                reason: "animation value kind does not match the target property",
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LoopMode {
    #[default]
    Once,
    /// Repeats from start to end (`None` = forever, `Some(n)` = `n` cycles).
    Repeat { count: Option<u32> },
    /// Alternates forward and backward (`None` = forever, `Some(n)` = `n` half-cycles).
    PingPong { count: Option<u32> },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    /// Normalized time offset in `0.0..=1.0`, monotonically non-decreasing.
    pub offset: f32,
    pub value: AnimationValue,
    /// Easing curve used from this keyframe to the next keyframe.
    pub curve: AnimationCurve,
}

/// Closed-form damped harmonic oscillator for y(t) = x(t) - to, producing bit-identical, drift-free
/// positions at any display refresh rate.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpringSpec {
    pub from: f32,
    pub to: f32,
    pub initial_velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
    pub settle_epsilon: f32,
}

impl SpringSpec {
    pub fn validate(&self) -> Result<(), SceneError> {
        check_finite(self.from, "spring.from")?;
        check_finite(self.to, "spring.to")?;
        check_finite(self.initial_velocity, "spring.initial_velocity")?;
        check_finite(self.stiffness, "spring.stiffness")?;
        check_non_negative(self.damping, "spring.damping")?;
        check_finite(self.mass, "spring.mass")?;
        check_finite(self.settle_epsilon, "spring.settle_epsilon")?;
        if self.stiffness <= 0.0 {
            return Err(SceneError::InvalidAnimation {
                reason: "spring stiffness must be positive",
            });
        }
        if self.mass <= 0.0 {
            return Err(SceneError::InvalidAnimation {
                reason: "spring mass must be positive",
            });
        }
        if self.settle_epsilon <= 0.0 {
            return Err(SceneError::InvalidAnimation {
                reason: "spring settle_epsilon must be positive",
            });
        }
        Ok(())
    }

    pub fn sample_state(&self, elapsed_s: f64) -> (f64, f64) {
        if elapsed_s <= 0.0 {
            return (f64::from(self.from), f64::from(self.initial_velocity));
        }
        let y0 = f64::from(self.from) - f64::from(self.to);
        let v0 = f64::from(self.initial_velocity);
        let k = f64::from(self.stiffness);
        let c = f64::from(self.damping);
        let m = f64::from(self.mass);
        let w0 = (k / m).sqrt();
        let gamma = c / (2.0 * m);
        let zeta = gamma / w0;
        let (y, dy) = sample_displacement(y0, v0, w0, gamma, zeta, elapsed_s);
        (f64::from(self.to) + y, dy)
    }

    pub fn sample(&self, elapsed_s: f64) -> f32 {
        if self.is_settled(elapsed_s) {
            return self.to;
        }
        self.sample_state(elapsed_s).0 as f32
    }

    /// Whether the spring has permanently settled within `settle_epsilon` of
    /// `self.to` for `elapsed_s` and all future times `t >= elapsed_s`.
    pub fn is_settled(&self, elapsed_s: f64) -> bool {
        if elapsed_s < 0.0 {
            return false;
        }
        let eps = f64::from(self.settle_epsilon);
        let y0 = f64::from(self.from) - f64::from(self.to);
        let v0 = f64::from(self.initial_velocity);
        let k = f64::from(self.stiffness);
        let c = f64::from(self.damping);
        let m = f64::from(self.mass);
        let w0 = (k / m).sqrt();
        let gamma = c / (2.0 * m);
        let zeta = gamma / w0;
        let v_eps = eps * w0.max(1.0);

        if y0.abs() <= eps && v0.abs() <= v_eps {
            return true;
        }

        if (zeta - 1.0).abs() <= CRITICAL_ZETA_EPS {
            // Critically damped: y(t) = exp(-w0*t) * (A + B*t).
            if w0 * elapsed_s > DECAY_CUTOFF {
                return true;
            }
            let (y, dy) = sample_displacement(y0, v0, w0, gamma, zeta, elapsed_s);
            if y.abs() > eps || dy.abs() > v_eps {
                return false;
            }
            // Check future extremum (at most one, where dy == 0).
            let b = v0 + w0 * y0;
            if b.abs() > 0.0 {
                let t_peak = (1.0 / w0) - (y0 / b);
                if t_peak > elapsed_s {
                    let (y_peak, _) = sample_displacement(y0, v0, w0, gamma, zeta, t_peak);
                    if y_peak.abs() > eps {
                        return false;
                    }
                }
            }
            true
        } else if zeta < 1.0 {
            // Under-damped: exact upper amplitude envelope R(t) = exp(-gamma*t) * hypot(A, B).
            if gamma == 0.0 {
                return false;
            }
            if gamma * elapsed_s > DECAY_CUTOFF {
                return true;
            }
            let wd = w0 * (1.0 - zeta * zeta).sqrt();
            let a = y0;
            let b = (v0 + gamma * y0) / wd;
            let envelope = (-gamma * elapsed_s).exp() * a.hypot(b);
            if envelope > eps {
                return false;
            }
            let (y, dy) = sample_displacement(y0, v0, w0, gamma, zeta, elapsed_s);
            y.abs() <= eps && dy.abs() <= v_eps
        } else {
            // Over-damped: y(t) = C1 * exp(r1*t) + C2 * exp(r2*t), r2 < r1 < 0.
            let wh = w0 * (zeta * zeta - 1.0).sqrt();
            let r1 = -gamma + wh;
            let r2 = -gamma - wh;
            if -r1 * elapsed_s > DECAY_CUTOFF {
                return true;
            }
            let (y, dy) = sample_displacement(y0, v0, w0, gamma, zeta, elapsed_s);
            if y.abs() > eps || dy.abs() > v_eps {
                return false;
            }
            // Check future extremum where C1*r1*exp(r1*t) + C2*r2*exp(r2*t) == 0.
            let c1 = (v0 - r2 * y0) / (2.0 * wh);
            let c2 = y0 - c1;
            let ratio = -(c2 * r2) / (c1 * r1);
            if ratio.is_finite() && ratio > 0.0 {
                let t_peak = ratio.ln() / (r1 - r2);
                if t_peak > elapsed_s {
                    let (y_peak, _) = sample_displacement(y0, v0, w0, gamma, zeta, t_peak);
                    if y_peak.abs() > eps {
                        return false;
                    }
                }
            }
            true
        }
    }
}

const CRITICAL_ZETA_EPS: f64 = 1e-6;
const DECAY_CUTOFF: f64 = 700.0;

fn sample_displacement(y0: f64, v0: f64, w0: f64, gamma: f64, zeta: f64, t: f64) -> (f64, f64) {
    if (zeta - 1.0).abs() <= CRITICAL_ZETA_EPS {
        if w0 * t > DECAY_CUTOFF {
            return (0.0, 0.0);
        }
        let decay = (-w0 * t).exp();
        let a = y0;
        let b = v0 + w0 * y0;
        let y = decay * (a + b * t);
        let dy = decay * (v0 - w0 * b * t);
        (y, dy)
    } else if zeta < 1.0 {
        if gamma * t > DECAY_CUTOFF {
            return (0.0, 0.0);
        }
        let wd = w0 * (1.0 - zeta * zeta).sqrt();
        let decay = (-gamma * t).exp();
        let a = y0;
        let b = (v0 + gamma * y0) / wd;
        let (sin_wt, cos_wt) = (wd * t).sin_cos();
        let y = decay * (a * cos_wt + b * sin_wt);
        let dy = decay * ((wd * b - gamma * a) * cos_wt - (wd * a + gamma * b) * sin_wt);
        (y, dy)
    } else {
        let wh = w0 * (zeta * zeta - 1.0).sqrt();
        let r1 = -gamma + wh;
        let r2 = -gamma - wh;
        if -r1 * t > DECAY_CUTOFF {
            return (0.0, 0.0);
        }
        let c1 = (v0 - r2 * y0) / (2.0 * wh);
        let c2 = y0 - c1;
        let e1 = (r1 * t).exp();
        let e2 = if -r2 * t > DECAY_CUTOFF {
            0.0
        } else {
            (r2 * t).exp()
        };
        let y = c1 * e1 + c2 * e2;
        let dy = c1 * r1 * e1 + c2 * r2 * e2;
        (y, dy)
    }
}

/// Wrap at 1h so f32 shader seconds keep <=0.25ms precision without jumping on whole/2-decimal Hz
/// rates.
pub const SHADER_CLOCK_PERIOD_NS: u64 = 3_600 * 1_000_000_000;

/// Wraps present_time_ns at SHADER_CLOCK_PERIOD_NS in integer ns before f32 conversion, keeping
/// <=0.25 ms shader clock precision at any uptime.
pub fn shader_clock_seconds(present_time_ns: u64) -> f32 {
    ((present_time_ns % SHADER_CLOCK_PERIOD_NS) as f64 / 1e9) as f32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LiveSource {
    /// Seconds on the shader clock ([`shader_clock_seconds`]). Under Reduce
    /// motion a binding to it does not apply: the property keeps its own
    /// value, and the binding keeps no frames coming.
    TimeSeconds,
    PointerX,
    PointerY,
    PointerVelocityX,
    PointerVelocityY,
    PointerDistanceToNodeCenter,
    WindowX(u64),
    WindowY(u64),
    WindowWidth(u64),
    WindowHeight(u64),
    TransitionProgress(u64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AnimationTrack {
    Keyframes {
        start_time_ns: u64,
        duration_ns: u64,
        loop_mode: LoopMode,
        keyframes: Vec<Keyframe>,
        reduce_motion_snap: bool,
    },
    Spring {
        start_time_ns: u64,
        spec: SpringSpec,
        reduce_motion_snap: bool,
    },
    Live {
        source: LiveSource,
        scale: f32,
        bias: f32,
        min: Option<f32>,
        max: Option<f32>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimationBinding {
    pub property: AnimatableProperty,
    pub track: AnimationTrack,
}

impl AnimationBinding {
    pub fn validate(&self) -> Result<(), SceneError> {
        self.property.validate()?;
        match &self.track {
            AnimationTrack::Keyframes { keyframes, .. } => {
                if keyframes.is_empty() {
                    return Err(SceneError::InvalidAnimation {
                        reason: "keyframe track must contain at least one keyframe",
                    });
                }
                let mut prev_offset = 0.0_f32;
                for (index, kf) in keyframes.iter().enumerate() {
                    check_finite(kf.offset, "keyframe.offset")?;
                    if !(0.0..=1.0).contains(&kf.offset) {
                        return Err(SceneError::InvalidAnimation {
                            reason: "keyframe offset must lie within 0.0..=1.0",
                        });
                    }
                    if index > 0 && kf.offset < prev_offset {
                        return Err(SceneError::InvalidAnimation {
                            reason: "keyframe offsets must be monotonically non-decreasing",
                        });
                    }
                    prev_offset = kf.offset;
                    kf.value.validate(self.property)?;
                    kf.curve.validate()?;
                }
                Ok(())
            }
            AnimationTrack::Spring { spec, .. } => {
                if self.property.expects_color() {
                    return Err(SceneError::InvalidAnimation {
                        reason: "spring tracks apply only to scalar properties",
                    });
                }
                spec.validate()
            }
            AnimationTrack::Live {
                source: _,
                scale,
                bias,
                min,
                max,
            } => {
                if self.property.expects_color() {
                    return Err(SceneError::InvalidAnimation {
                        reason: "live bindings apply only to scalar properties",
                    });
                }
                check_finite(*scale, "live.scale")?;
                check_finite(*bias, "live.bias")?;
                if let Some(lo) = *min {
                    check_finite(lo, "live.min")?;
                }
                if let Some(hi) = *max {
                    check_finite(hi, "live.max")?;
                }
                if let (Some(lo), Some(hi)) = (*min, *max) {
                    if lo > hi {
                        return Err(SceneError::InvalidAnimation {
                            reason: "live binding min must not exceed max",
                        });
                    }
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameEvalContext {
    pub present_time_ns: u64,
    pub pointer_pos: [f32; 2],
    pub pointer_vel: [f32; 2],
    pub reduce_motion: bool,
    pub window_rects: BTreeMap<u64, RectF>,
    pub transition_progress: BTreeMap<u64, f32>,
}

pub(crate) struct TrackEval {
    /// The property's value this frame, or `None` when the binding does not
    /// apply and the property keeps its own value.
    pub value: Option<AnimationValue>,
    pub active: bool,
}

pub(crate) fn evaluate_track(
    track: &AnimationTrack,
    ctx: &FrameEvalContext,
    node_world_center: [f32; 2],
) -> TrackEval {
    evaluate_track_at(track, ctx, node_world_center, ctx.pointer_pos)
}

/// Like evaluate_track, but PointerX/PointerY read pointer (in the node's translation space)
/// instead of ctx.pointer_pos (scene space).
pub(crate) fn evaluate_track_at(
    track: &AnimationTrack,
    ctx: &FrameEvalContext,
    node_world_center: [f32; 2],
    pointer: [f32; 2],
) -> TrackEval {
    match track {
        AnimationTrack::Keyframes {
            start_time_ns,
            duration_ns,
            loop_mode,
            keyframes,
            reduce_motion_snap: _,
        } => {
            if keyframes.is_empty() {
                return TrackEval {
                    value: Some(AnimationValue::Scalar(0.0)),
                    active: false,
                };
            }
            // Reduce motion holds for every sender, whatever the track's
            // `reduce_motion_snap` says: the track shows where it settles.
            if ctx.reduce_motion {
                return TrackEval {
                    value: Some(settled_keyframe_value(*loop_mode, keyframes)),
                    active: false,
                };
            }
            if *duration_ns == 0 {
                let value = if ctx.present_time_ns < *start_time_ns {
                    keyframes[0].value
                } else {
                    settled_keyframe_value(*loop_mode, keyframes)
                };
                return TrackEval {
                    value: Some(value),
                    active: ctx.present_time_ns < *start_time_ns,
                };
            }
            if ctx.present_time_ns < *start_time_ns {
                return TrackEval {
                    value: Some(keyframes[0].value),
                    active: true,
                };
            }
            let elapsed_ns = ctx.present_time_ns - *start_time_ns;
            let (progress, active) = match *loop_mode {
                LoopMode::Once => {
                    if elapsed_ns >= *duration_ns {
                        (1.0_f32, false)
                    } else {
                        ((elapsed_ns as f64 / *duration_ns as f64) as f32, true)
                    }
                }
                LoopMode::Repeat { count: None } => {
                    let rem = elapsed_ns % *duration_ns;
                    ((rem as f64 / *duration_ns as f64) as f32, true)
                }
                LoopMode::Repeat { count: Some(0) } => (1.0_f32, false),
                LoopMode::Repeat { count: Some(n) } => {
                    let total = duration_ns.saturating_mul(u64::from(n));
                    if elapsed_ns >= total {
                        (1.0_f32, false)
                    } else {
                        let rem = elapsed_ns % *duration_ns;
                        ((rem as f64 / *duration_ns as f64) as f32, true)
                    }
                }
                LoopMode::PingPong { count: None } => {
                    let cycle = elapsed_ns / *duration_ns;
                    let rem = (elapsed_ns % *duration_ns) as f64 / *duration_ns as f64;
                    let u = if cycle.is_multiple_of(2) {
                        rem
                    } else {
                        1.0 - rem
                    };
                    (u as f32, true)
                }
                LoopMode::PingPong { count: Some(0) } => (1.0_f32, false),
                LoopMode::PingPong { count: Some(n) } => {
                    let total = duration_ns.saturating_mul(u64::from(n));
                    if elapsed_ns >= total {
                        let end_u = if n.is_multiple_of(2) {
                            0.0_f32
                        } else {
                            1.0_f32
                        };
                        (end_u, false)
                    } else {
                        let cycle = elapsed_ns / *duration_ns;
                        let rem = (elapsed_ns % *duration_ns) as f64 / *duration_ns as f64;
                        let u = if cycle.is_multiple_of(2) {
                            rem
                        } else {
                            1.0 - rem
                        };
                        (u as f32, true)
                    }
                }
            };
            TrackEval {
                value: Some(sample_keyframes(keyframes, progress)),
                active,
            }
        }
        AnimationTrack::Spring {
            start_time_ns,
            spec,
            reduce_motion_snap: _,
        } => {
            if ctx.reduce_motion {
                return TrackEval {
                    value: Some(AnimationValue::Scalar(spec.to)),
                    active: false,
                };
            }
            if ctx.present_time_ns < *start_time_ns {
                return TrackEval {
                    value: Some(AnimationValue::Scalar(spec.from)),
                    active: true,
                };
            }
            let elapsed_s = (ctx.present_time_ns - *start_time_ns) as f64 / 1_000_000_000.0;
            if spec.is_settled(elapsed_s) {
                TrackEval {
                    value: Some(AnimationValue::Scalar(spec.to)),
                    active: false,
                }
            } else {
                TrackEval {
                    value: Some(AnimationValue::Scalar(spec.sample(elapsed_s))),
                    active: true,
                }
            }
        }
        AnimationTrack::Live {
            source,
            scale,
            bias,
            min,
            max,
        } => {
            if ctx.reduce_motion && matches!(source, LiveSource::TimeSeconds) {
                return TrackEval {
                    value: None,
                    active: false,
                };
            }
            let raw = match *source {
                LiveSource::TimeSeconds => shader_clock_seconds(ctx.present_time_ns),
                LiveSource::PointerX => pointer[0],
                LiveSource::PointerY => pointer[1],
                LiveSource::PointerVelocityX => ctx.pointer_vel[0],
                LiveSource::PointerVelocityY => ctx.pointer_vel[1],
                LiveSource::PointerDistanceToNodeCenter => (ctx.pointer_pos[0]
                    - node_world_center[0])
                    .hypot(ctx.pointer_pos[1] - node_world_center[1]),
                LiveSource::WindowX(id) => ctx.window_rects.get(&id).map_or(0.0, |r| r.x),
                LiveSource::WindowY(id) => ctx.window_rects.get(&id).map_or(0.0, |r| r.y),
                LiveSource::WindowWidth(id) => ctx.window_rects.get(&id).map_or(0.0, |r| r.width),
                LiveSource::WindowHeight(id) => ctx.window_rects.get(&id).map_or(0.0, |r| r.height),
                LiveSource::TransitionProgress(id) => {
                    ctx.transition_progress.get(&id).copied().unwrap_or(0.0)
                }
            };
            let mut value = raw * *scale + *bias;
            if !value.is_finite() {
                value = 0.0;
            }
            if let Some(lo) = *min {
                value = value.max(lo);
            }
            if let Some(hi) = *max {
                value = value.min(hi);
            }
            let active = matches!(source, LiveSource::TimeSeconds);
            TrackEval {
                value: Some(AnimationValue::Scalar(value)),
                active,
            }
        }
    }
}

fn settled_keyframe_value(loop_mode: LoopMode, keyframes: &[Keyframe]) -> AnimationValue {
    match loop_mode {
        LoopMode::PingPong { count: Some(n) } if n > 0 && n.is_multiple_of(2) => keyframes[0].value,
        _ => keyframes
            .last()
            .map_or(AnimationValue::Scalar(0.0), |kf| kf.value),
    }
}

fn sample_keyframes(keyframes: &[Keyframe], u: f32) -> AnimationValue {
    let u = u.clamp(0.0, 1.0);
    if keyframes.len() == 1 || u <= keyframes[0].offset {
        return keyframes[0].value;
    }
    let last = keyframes.len() - 1;
    if u >= keyframes[last].offset {
        return keyframes[last].value;
    }
    for pair in keyframes.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if u >= a.offset && u <= b.offset {
            let span = b.offset - a.offset;
            if span <= 0.0 {
                return b.value;
            }
            let local_t = (u - a.offset) / span;
            let eased = a.curve.sample(local_t);
            return a.value.lerp(b.value, eased);
        }
    }
    keyframes[last].value
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedNode {
    pub id: NodeId,
    pub generation: u64,
    pub world_transform: Transform3D,
    pub world_bounds: RectF,
    pub clip: Option<RectF>,
    pub effective_opacity: f32,
    pub tile_cache: TileCacheHint,
    pub kind: NodeKind,
    pub content_fingerprint: u64,
    pub shown_text: Option<ShownTextMeta>,
    pub control_anchor: Option<ControlAnchor>,
}

/// A group's own opacity at or above this is drawn as fully opaque.
pub const OPAQUE_GROUP_OPACITY: f32 = 1.0 - 1e-6;

/// A visible group whose own opacity is below one, and the leaves it holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedGroup {
    pub id: NodeId,
    /// The group's leaves are `nodes[first..end]` of its [`EvaluatedScene`].
    pub first: usize,
    pub end: usize,
    /// The group's own opacity this frame, its animation included.
    pub opacity: f32,
    /// `opacity` times every enclosing group's opacity: what every leaf's
    /// `effective_opacity` folds in from this group and those around it.
    pub effective_opacity: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvaluatedScene {
    pub scene_id: SceneId,
    pub revision: u64,
    pub present_time_ns: u64,
    /// Flattened visible leaf nodes in back-to-front painter's z-order.
    pub nodes: Vec<EvaluatedNode>,
    /// Visible translucent groups in pre-order (parent before children) for isolated layer
    /// rendering.
    #[serde(default)]
    pub groups: Vec<EvaluatedGroup>,
    /// `true` when at least one time-driven animation requires another refresh;
    /// strictly `false` when the scene is idle.
    pub has_active_animations: bool,
}

impl EvaluatedScene {
    pub fn find_node(&self, id: NodeId) -> Option<&EvaluatedNode> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// Hit-tests the evaluated frame in reverse painter's order (topmost first),
    /// respecting evaluated world transforms, clips, and SDF box corners.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<NodeId> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        for node in self.nodes.iter().rev() {
            if let Some(clip) = node.clip {
                if !clip.contains(x, y) {
                    continue;
                }
            }
            let Some([lx, ly]) = node.world_transform.unproject_xy_to_local_plane(x, y) else {
                continue;
            };
            let hit = match &node.kind {
                NodeKind::SdfBox {
                    bounds, corners, ..
                }
                | NodeKind::BackdropBlur {
                    bounds, corners, ..
                } => {
                    bounds.contains(lx, ly) && sdf_box_distance(*bounds, *corners, [lx, ly]) <= 0.0
                }
                other => other
                    .local_bounds()
                    .is_some_and(|bounds| bounds.contains(lx, ly)),
            };
            if hit {
                return Some(node.id);
            }
        }
        None
    }

    pub fn collect_shown_text(&self) -> Vec<ShownTextMeta> {
        let mut out = Vec::new();
        for node in &self.nodes {
            if let Some(meta) = &node.shown_text {
                out.push(meta.clone());
            } else if let NodeKind::GlyphRun {
                shown_line: Some(line),
                ..
            } = &node.kind
            {
                out.push(ShownTextMeta {
                    node: node.id,
                    text: line.text.clone(),
                    language: line.language.clone(),
                });
            }
        }
        out
    }

    pub fn collect_control_anchors(&self) -> Vec<ControlAnchor> {
        let mut out = Vec::new();
        for node in &self.nodes {
            if let Some(anchor) = &node.control_anchor {
                let mut resolved = anchor.clone();
                resolved.bounds = node.world_transform.transform_rect_aabb(anchor.bounds);
                out.push(resolved);
            } else if let NodeKind::ControlAnchorNode {
                role, name, bounds, ..
            } = &node.kind
            {
                out.push(ControlAnchor {
                    node: node.id,
                    role: role.clone(),
                    name: name.clone(),
                    bounds: node.world_transform.transform_rect_aabb(*bounds),
                });
            }
        }
        out
    }
}

/// Deterministic FNV-1a 64-bit hasher for evaluated visual fingerprints.
pub(crate) struct FingerprintHasher {
    state: u64,
}

impl FingerprintHasher {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    pub(crate) fn new() -> Self {
        Self {
            state: Self::OFFSET_BASIS,
        }
    }

    pub(crate) fn finish(self) -> u64 {
        self.state
    }

    pub(crate) fn write_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state ^= u64::from(byte);
            self.state = self.state.wrapping_mul(Self::PRIME);
        }
    }

    pub(crate) fn write_u8(&mut self, value: u8) {
        self.write_bytes(&[value]);
    }

    pub(crate) fn write_u16(&mut self, value: u16) {
        self.write_bytes(&value.to_le_bytes());
    }

    pub(crate) fn write_u32(&mut self, value: u32) {
        self.write_bytes(&value.to_le_bytes());
    }

    pub(crate) fn write_u64(&mut self, value: u64) {
        self.write_bytes(&value.to_le_bytes());
    }

    pub(crate) fn write_f32(&mut self, value: f32) {
        // Canonicalize -0.0 to +0.0 so algebraically identical values match.
        let bits = if value == 0.0 {
            0.0_f32.to_bits()
        } else {
            value.to_bits()
        };
        self.write_bytes(&bits.to_le_bytes());
    }

    pub(crate) fn write_str(&mut self, s: &str) {
        self.write_u64(s.len() as u64);
        self.write_bytes(s.as_bytes());
    }

    pub(crate) fn write_color(&mut self, color: ColorRgba) {
        for c in color.0 {
            self.write_f32(c);
        }
    }

    pub(crate) fn write_rect(&mut self, rect: RectF) {
        self.write_f32(rect.x);
        self.write_f32(rect.y);
        self.write_f32(rect.width);
        self.write_f32(rect.height);
    }

    pub(crate) fn write_transform(&mut self, transform: Transform3D) {
        for value in transform.to_cols_array() {
            self.write_f32(value);
        }
    }

    pub(crate) fn write_corners(&mut self, corners: [CornerSpec; 4]) {
        for corner in corners {
            match corner {
                CornerSpec::Square => self.write_u8(0),
                CornerSpec::Radius(r) => {
                    self.write_u8(1);
                    self.write_f32(r);
                }
                CornerSpec::Cut(c) => {
                    self.write_u8(2);
                    self.write_f32(c);
                }
                CornerSpec::Scoop(s) => {
                    self.write_u8(3);
                    self.write_f32(s);
                }
            }
        }
    }

    pub(crate) fn write_box_fill(&mut self, fill: BoxFill) {
        match fill {
            BoxFill::Solid(c) => {
                self.write_u8(0);
                self.write_color(c);
            }
            BoxFill::LinearGradient {
                start,
                end,
                from,
                to,
            } => {
                self.write_u8(1);
                self.write_f32(start[0]);
                self.write_f32(start[1]);
                self.write_f32(end[0]);
                self.write_f32(end[1]);
                self.write_color(from);
                self.write_color(to);
            }
            BoxFill::RadialGradient {
                center,
                radius,
                from,
                to,
            } => {
                self.write_u8(2);
                self.write_f32(center[0]);
                self.write_f32(center[1]);
                self.write_f32(radius);
                self.write_color(from);
                self.write_color(to);
            }
        }
    }

    pub(crate) fn write_box_shadow(&mut self, shadow: Option<BoxShadow>) {
        match shadow {
            None => self.write_u8(0),
            Some(s) => {
                self.write_u8(1);
                self.write_f32(s.offset[0]);
                self.write_f32(s.offset[1]);
                self.write_f32(s.blur_radius);
                self.write_f32(s.spread);
                self.write_color(s.color);
            }
        }
    }

    pub(crate) fn write_vector_fill(&mut self, fill: Option<VectorFill>) {
        match fill {
            None => self.write_u8(0),
            Some(VectorFill::Solid(c)) => {
                self.write_u8(1);
                self.write_color(c);
            }
            Some(VectorFill::LinearGradient {
                start,
                end,
                from,
                to,
            }) => {
                self.write_u8(2);
                self.write_f32(start[0]);
                self.write_f32(start[1]);
                self.write_f32(end[0]);
                self.write_f32(end[1]);
                self.write_color(from);
                self.write_color(to);
            }
            Some(VectorFill::RadialGradient {
                center,
                radius,
                from,
                to,
            }) => {
                self.write_u8(3);
                self.write_f32(center[0]);
                self.write_f32(center[1]);
                self.write_f32(radius);
                self.write_color(from);
                self.write_color(to);
            }
        }
    }

    pub(crate) fn write_vector_stroke(&mut self, stroke: Option<VectorStroke>) {
        match stroke {
            None => self.write_u8(0),
            Some(s) => {
                self.write_u8(1);
                self.write_color(s.color);
                self.write_f32(s.width);
                self.write_u8(s.cap as u8);
                self.write_u8(s.join as u8);
                self.write_f32(s.miter_limit);
            }
        }
    }

    pub(crate) fn write_glyph(&mut self, g: PositionedGlyph) {
        self.write_u32(g.glyph_id);
        self.write_f32(g.x);
        self.write_f32(g.y);
        self.write_f32(g.advance);
    }

    pub(crate) fn write_vector_command(&mut self, cmd: VectorPathCommand) {
        match cmd {
            VectorPathCommand::MoveTo { x, y } => {
                self.write_u8(0);
                self.write_f32(x);
                self.write_f32(y);
            }
            VectorPathCommand::LineTo { x, y } => {
                self.write_u8(1);
                self.write_f32(x);
                self.write_f32(y);
            }
            VectorPathCommand::QuadTo { x1, y1, x, y } => {
                self.write_u8(2);
                self.write_f32(x1);
                self.write_f32(y1);
                self.write_f32(x);
                self.write_f32(y);
            }
            VectorPathCommand::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                self.write_u8(3);
                self.write_f32(x1);
                self.write_f32(y1);
                self.write_f32(x2);
                self.write_f32(y2);
                self.write_f32(x);
                self.write_f32(y);
            }
            VectorPathCommand::Close => self.write_u8(4),
        }
    }

    pub(crate) fn write_vertex3d(&mut self, v: Vertex3D) {
        for x in v.pos {
            self.write_f32(x);
        }
        for n in v.normal {
            self.write_f32(n);
        }
        for u in v.uv {
            self.write_f32(u);
        }
    }

    pub(crate) fn write_material_ref(&mut self, m: MaterialRef) {
        match m.shader_id {
            None => self.write_u8(0),
            Some(id) => {
                self.write_u8(1);
                self.write_u64(id.0);
            }
        }
        self.write_color(m.base_color);
        self.write_f32(m.roughness);
        self.write_f32(m.metallic);
        match m.albedo_texture {
            None => self.write_u8(0),
            Some(id) => {
                self.write_u8(1);
                self.write_u64(id.0);
            }
        }
        match m.normal_texture {
            None => self.write_u8(0),
            Some(id) => {
                self.write_u8(1);
                self.write_u64(id.0);
            }
        }
    }

    pub(crate) fn write_light_source(&mut self, l: LightSource) {
        match l {
            LightSource::Directional {
                direction,
                color,
                intensity,
            } => {
                self.write_u8(0);
                for d in direction {
                    self.write_f32(d);
                }
                self.write_color(color);
                self.write_f32(intensity);
            }
            LightSource::Point {
                position,
                color,
                intensity,
                radius,
            } => {
                self.write_u8(1);
                for p in position {
                    self.write_f32(p);
                }
                self.write_color(color);
                self.write_f32(intensity);
                self.write_f32(radius);
            }
            LightSource::PointerBound {
                z_height,
                color,
                intensity,
                radius,
            } => {
                self.write_u8(2);
                self.write_f32(z_height);
                self.write_color(color);
                self.write_f32(intensity);
                self.write_f32(radius);
            }
        }
    }

    pub(crate) fn write_material_input(&mut self, input: MaterialInput) {
        match input {
            MaterialInput::Resource(id) => {
                self.write_u8(0);
                self.write_u64(id.0);
            }
            MaterialInput::Surface(id) => {
                self.write_u8(1);
                self.write_u64(id.0);
            }
            MaterialInput::Backdrop => self.write_u8(2),
            MaterialInput::PingPong(id) => {
                self.write_u8(3);
                self.write_u64(id);
            }
        }
    }

    pub(crate) fn write_node_kind(&mut self, kind: &NodeKind) {
        match kind {
            NodeKind::Group {
                transform,
                clip,
                opacity,
                tile_cache,
                children,
            } => {
                self.write_u8(0);
                self.write_transform(*transform);
                match clip {
                    None => self.write_u8(0),
                    Some(ClipShape::Rect(r)) => {
                        self.write_u8(1);
                        self.write_rect(*r);
                    }
                    Some(ClipShape::RoundedRect { rect, corners }) => {
                        self.write_u8(2);
                        self.write_rect(*rect);
                        self.write_corners(*corners);
                    }
                }
                self.write_f32(*opacity);
                self.write_u8(*tile_cache as u8);
                self.write_u64(children.len() as u64);
                for child in children {
                    self.write_u64(child.0);
                }
            }
            NodeKind::SdfBox {
                bounds,
                corners,
                fill,
                border_width,
                border_color,
                shadow,
            } => {
                self.write_u8(1);
                self.write_rect(*bounds);
                self.write_corners(*corners);
                self.write_box_fill(*fill);
                self.write_f32(*border_width);
                self.write_color(*border_color);
                self.write_box_shadow(*shadow);
            }
            NodeKind::GlyphRun {
                bounds,
                origin,
                color,
                font_id,
                font_size_px,
                glyphs,
                shown_line: _,
            } => {
                self.write_u8(2);
                self.write_rect(*bounds);
                self.write_f32(origin[0]);
                self.write_f32(origin[1]);
                self.write_color(*color);
                self.write_u32(*font_id);
                self.write_f32(*font_size_px);
                self.write_u64(glyphs.len() as u64);
                for &g in glyphs {
                    self.write_glyph(g);
                }
            }
            NodeKind::VectorPath {
                bounds,
                commands,
                fill,
                stroke,
                fill_rule,
            } => {
                self.write_u8(3);
                self.write_rect(*bounds);
                self.write_u64(commands.len() as u64);
                for &cmd in commands {
                    self.write_vector_command(cmd);
                }
                self.write_vector_fill(*fill);
                self.write_vector_stroke(*stroke);
                self.write_u8(*fill_rule as u8);
            }
            NodeKind::Image {
                bounds,
                source_rect,
                resource_id,
                tint,
                sampling,
            } => {
                self.write_u8(4);
                self.write_rect(*bounds);
                self.write_rect(*source_rect);
                self.write_u64(resource_id.0);
                self.write_color(*tint);
                self.write_u8(*sampling as u8);
            }
            NodeKind::ExternalSurface {
                bounds,
                surface_id,
                buffer_id,
                source_rect,
                opacity,
                color_description_id,
            } => {
                self.write_u8(5);
                self.write_rect(*bounds);
                self.write_u64(surface_id.0);
                self.write_u64(*buffer_id);
                self.write_rect(*source_rect);
                self.write_f32(*opacity);
                match color_description_id {
                    None => self.write_u8(0),
                    Some(id) => {
                        self.write_u8(1);
                        self.write_u64(*id);
                    }
                }
            }
            NodeKind::Mesh3D {
                bounds,
                vertices,
                indices,
                material,
                lights,
            } => {
                self.write_u8(6);
                self.write_rect(*bounds);
                self.write_u64(vertices.len() as u64);
                for &v in vertices {
                    self.write_vertex3d(v);
                }
                self.write_u64(indices.len() as u64);
                for &idx in indices {
                    self.write_u32(idx);
                }
                self.write_material_ref(*material);
                self.write_u64(lights.len() as u64);
                for &light in lights {
                    self.write_light_source(light);
                }
            }
            NodeKind::MaterialPass {
                bounds,
                shader_id,
                uniforms,
                inputs,
                ping_pong_id,
                quality_cost,
            } => {
                self.write_u8(7);
                self.write_rect(*bounds);
                self.write_u64(shader_id.0);
                for &u in uniforms {
                    self.write_f32(u);
                }
                self.write_u64(inputs.len() as u64);
                for &input in inputs {
                    self.write_material_input(input);
                }
                match ping_pong_id {
                    None => self.write_u8(0),
                    Some(id) => {
                        self.write_u8(1);
                        self.write_u64(*id);
                    }
                }
                self.write_u16(*quality_cost);
            }
            NodeKind::BackdropBlur {
                bounds,
                corners,
                blur_radius,
                tint,
            } => {
                self.write_u8(8);
                self.write_rect(*bounds);
                self.write_corners(*corners);
                self.write_f32(*blur_radius);
                self.write_color(*tint);
            }
            NodeKind::ControlAnchorNode {
                control_id,
                role,
                name,
                bounds,
                source,
            } => {
                self.write_u8(9);
                self.write_str(control_id);
                self.write_str(role);
                self.write_str(name);
                self.write_rect(*bounds);
                match source {
                    None => self.write_u8(0),
                    Some(src) => {
                        self.write_u8(1);
                        self.write_str(&src.file);
                        self.write_u32(src.line);
                        self.write_u32(src.col);
                    }
                }
            }
            NodeKind::SolidRuns { bounds, runs } => {
                self.write_u8(10);
                self.write_rect(*bounds);
                self.write_u32(runs.len() as u32);
                for run in runs {
                    self.write_rect(run.rect);
                    self.write_bytes(&run.rgba);
                }
            }
            NodeKind::WaveField {
                bounds,
                base,
                crest,
                swell,
                trough,
                speed,
                damping,
                displacement,
                walls,
            } => {
                self.write_u8(11);
                self.write_rect(*bounds);
                self.write_color(*base);
                self.write_color(*crest);
                self.write_color(*swell);
                self.write_color(*trough);
                self.write_f32(*speed);
                self.write_f32(*damping);
                self.write_f32(*displacement);
                self.write_u32(walls.len() as u32);
                for wall in walls {
                    self.write_rect(*wall);
                }
            }
            NodeKind::Optics {
                bounds,
                centre,
                height,
                apex,
                rise,
                red_index,
                dispersion,
                bounces,
                warm,
                walls,
            } => {
                self.write_u8(12);
                self.write_rect(*bounds);
                self.write_u32(u32::from(centre[0]));
                self.write_u32(u32::from(centre[1]));
                self.write_u32(u32::from(*height));
                self.write_u8(*apex);
                self.write_u8(*rise);
                self.write_u32(u32::from(*red_index));
                self.write_u32(u32::from(*dispersion));
                self.write_u8(*bounces);
                self.write_color(*warm);
                self.write_u32(walls.len() as u32);
                for wall in walls {
                    self.write_rect(*wall);
                }
            }
            NodeKind::ContourChart {
                bounds,
                reach,
                roughness,
                deep,
                ink,
                coast,
                bands,
                walls,
            } => {
                self.write_u8(13);
                self.write_rect(*bounds);
                self.write_f32(*reach);
                self.write_f32(*roughness);
                self.write_color(*deep);
                self.write_color(*ink);
                self.write_color(*coast);
                self.write_u32(bands.len() as u32);
                for band in bands {
                    self.write_f32(band.level);
                    self.write_color(band.fill);
                }
                self.write_u32(walls.len() as u32);
                for wall in walls {
                    self.write_rect(*wall);
                }
            }
            NodeKind::MagneticField {
                bounds,
                pitch,
                core,
                strength,
                step,
                glass,
                iron,
                filament,
                dipoles,
            } => {
                self.write_u8(14);
                self.write_rect(*bounds);
                self.write_f32(*pitch);
                self.write_f32(*core);
                self.write_f32(*strength);
                self.write_f32(*step);
                self.write_color(*glass);
                self.write_color(*iron);
                self.write_color(*filament);
                self.write_u32(dipoles.len() as u32);
                for dipole in dipoles {
                    self.write_f32(dipole.north[0]);
                    self.write_f32(dipole.north[1]);
                    self.write_f32(dipole.south[0]);
                    self.write_f32(dipole.south[1]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn extended_animation_curves_satisfy_expected_shapes() {
        assert_eq!(AnimationCurve::Step.sample(0.0), 0.0);
        assert_eq!(AnimationCurve::Step.sample(0.999), 0.0);
        assert_eq!(AnimationCurve::Step.sample(1.0), 1.0);

        assert!(AnimationCurve::EaseIn.sample(0.0).abs() < 1e-6);
        assert!((AnimationCurve::EaseIn.sample(1.0) - 1.0).abs() < 1e-6);
        assert!(AnimationCurve::EaseIn.sample(0.5) < 0.4);

        assert!(AnimationCurve::EaseOut.sample(0.0).abs() < 1e-6);
        assert!((AnimationCurve::EaseOut.sample(1.0) - 1.0).abs() < 1e-6);
        assert!(AnimationCurve::EaseOut.sample(0.5) > 0.6);

        assert!(AnimationCurve::EaseInOut.sample(0.0).abs() < 1e-6);
        assert!((AnimationCurve::EaseInOut.sample(1.0) - 1.0).abs() < 1e-6);
        assert!((AnimationCurve::EaseInOut.sample(0.5) - 0.5).abs() < 1e-3);
    }

    #[test]
    fn analytical_spring_handles_under_critical_and_over_damped_regimes() {
        // Under-damped (zeta = 0.25): overshoots target then settles.
        let under = SpringSpec {
            from: 0.0,
            to: 100.0,
            initial_velocity: 0.0,
            stiffness: 100.0,
            damping: 5.0,
            mass: 1.0,
            settle_epsilon: 0.01,
        };
        assert_eq!(under.sample(0.0), 0.0);
        assert!(!under.is_settled(0.1));
        let mut saw_overshoot = false;
        for step in 1..200 {
            let t = f64::from(step) * 0.01;
            if under.sample(t) > 100.0 {
                saw_overshoot = true;
            }
        }
        assert!(saw_overshoot, "under-damped spring should overshoot target");
        assert!(under.is_settled(10.0));
        assert_eq!(under.sample(10.0), 100.0);

        // Critically damped (zeta = 1.0: c = 2*sqrt(k*m) = 20): monotonic approach without overshoot.
        let critical = SpringSpec {
            from: 0.0,
            to: 100.0,
            initial_velocity: 0.0,
            stiffness: 100.0,
            damping: 20.0,
            mass: 1.0,
            settle_epsilon: 0.01,
        };
        let mut prev = 0.0_f32;
        for step in 1..200 {
            let t = f64::from(step) * 0.01;
            let val = critical.sample(t);
            assert!(
                val >= prev - 1e-5 && val <= 100.0 + 1e-4,
                "critical spring should be monotonic: prev={prev} val={val}"
            );
            prev = val;
        }
        assert!(critical.is_settled(3.0));
        assert_eq!(critical.sample(3.0), 100.0);

        // Over-damped (zeta = 2.0: c = 40): slower monotonic approach without overshoot.
        let over = SpringSpec {
            from: 0.0,
            to: 100.0,
            initial_velocity: 0.0,
            stiffness: 100.0,
            damping: 40.0,
            mass: 1.0,
            settle_epsilon: 0.01,
        };
        assert!(over.sample(0.2) < critical.sample(0.2));
        let mut prev = 0.0_f32;
        for step in 1..500 {
            let t = f64::from(step) * 0.01;
            let val = over.sample(t);
            assert!(val >= prev - 1e-5 && val <= 100.0 + 1e-4);
            prev = val;
        }
        assert!(over.is_settled(10.0));
        assert_eq!(over.sample(10.0), 100.0);
    }

    /// The presentation time of frame `frame` on a display refreshing at
    /// `refresh_mhz`, from `start_ns`, in whole nanoseconds as a display's
    /// vblank clock counts them.
    fn frame_time_ns(start_ns: u64, frame: u64, refresh_mhz: u64) -> u64 {
        start_ns + frame * 1_000_000_000_000 / refresh_mhz
    }

    #[test]
    fn analytical_spring_is_bit_exact_between_60hz_and_144hz_sampling() {
        // 60 Hz and 144 Hz displays share an instant every 1/12 s; analytical sampling must stay
        // bit-exact across them despite differing intermediate frame counts.
        let start_ns = 5_000_000_000;
        let spec = SpringSpec {
            from: 10.0,
            to: 250.0,
            initial_velocity: 40.0,
            stiffness: 320.0,
            damping: 24.0,
            mass: 1.0,
            settle_epsilon: 0.001,
        };
        let track = AnimationTrack::Spring {
            start_time_ns: start_ns,
            spec,
            reduce_motion_snap: true,
        };
        let sample = |time_ns: u64| {
            let ctx = FrameEvalContext {
                present_time_ns: time_ns,
                ..FrameEvalContext::default()
            };
            let eval = evaluate_track(&track, &ctx, [0.0, 0.0]);
            match eval.value {
                Some(AnimationValue::Scalar(v)) => (v, eval.active),
                other => panic!("a spring evaluates to a scalar, not {other:?}"),
            }
        };
        let run = |refresh_mhz: u64, frames: u64| -> BTreeMap<u64, (f32, bool)> {
            (0..=frames)
                .map(|frame| {
                    let time_ns = frame_time_ns(start_ns, frame, refresh_mhz);
                    (time_ns, sample(time_ns))
                })
                .collect()
        };
        let at_60 = run(60_000, 60);
        let at_144 = run(144_000, 144);
        let shared: Vec<u64> = at_60
            .keys()
            .filter(|time_ns| at_144.contains_key(time_ns))
            .copied()
            .collect();
        assert_eq!(shared.len(), 13, "0 s to 1 s in twelfths: {shared:?}");
        let mut moving = 0;
        for time_ns in &shared {
            let (v60, active60) = at_60[time_ns];
            let (v144, active144) = at_144[time_ns];
            assert_eq!(
                v60.to_bits(),
                v144.to_bits(),
                "at {time_ns} ns: {v60} at 60 Hz, {v144} at 144 Hz"
            );
            assert_eq!(active60, active144);
            if active60 && v60 != spec.to {
                moving += 1;
            }
        }
        // The comparison happens while the spring is still in motion, not
        // only once it settled on its target.
        assert!(moving >= 3, "{moving} shared instants in motion");
        let distinct: BTreeSet<u32> = shared.iter().map(|t| at_60[t].0.to_bits()).collect();
        assert!(distinct.len() >= 4, "the spring moves between them");
        // Huge timestamps never overflow or produce NaN.
        assert_eq!(spec.sample(1e12), 250.0);
        assert!(spec.is_settled(1e12));
    }

    #[test]
    fn reduce_motion_snaps_keyframes_and_springs_to_settled_endpoints() {
        let spring_track = AnimationTrack::Spring {
            start_time_ns: 1_000,
            spec: SpringSpec {
                from: 0.0,
                to: 1.0,
                initial_velocity: 0.0,
                stiffness: 180.0,
                damping: 12.0,
                mass: 1.0,
                settle_epsilon: 0.001,
            },
            reduce_motion_snap: true,
        };
        let ctx_normal = FrameEvalContext {
            present_time_ns: 1_000,
            reduce_motion: false,
            ..FrameEvalContext::default()
        };
        let eval_normal = evaluate_track(&spring_track, &ctx_normal, [0.0, 0.0]);
        assert!(eval_normal.active);
        assert_eq!(eval_normal.value, Some(AnimationValue::Scalar(0.0)));

        let ctx_reduced = FrameEvalContext {
            present_time_ns: 1_000,
            reduce_motion: true,
            ..FrameEvalContext::default()
        };
        let eval_reduced = evaluate_track(&spring_track, &ctx_reduced, [0.0, 0.0]);
        assert!(!eval_reduced.active);
        assert_eq!(eval_reduced.value, Some(AnimationValue::Scalar(1.0)));

        let kf_track = AnimationTrack::Keyframes {
            start_time_ns: 0,
            duration_ns: 1_000_000_000,
            loop_mode: LoopMode::Repeat { count: None },
            keyframes: vec![
                Keyframe {
                    offset: 0.0,
                    value: AnimationValue::Scalar(0.0),
                    curve: AnimationCurve::Linear,
                },
                Keyframe {
                    offset: 1.0,
                    value: AnimationValue::Scalar(42.0),
                    curve: AnimationCurve::Linear,
                },
            ],
            reduce_motion_snap: true,
        };
        let kf_reduced = evaluate_track(&kf_track, &ctx_reduced, [0.0, 0.0]);
        assert!(!kf_reduced.active);
        assert_eq!(kf_reduced.value, Some(AnimationValue::Scalar(42.0)));
    }

    #[test]
    fn live_bindings_evaluate_all_sources_with_scale_bias_and_clamp() {
        let mut window_rects = BTreeMap::new();
        window_rects.insert(
            7,
            RectF {
                x: 100.0,
                y: 200.0,
                width: 800.0,
                height: 600.0,
            },
        );
        let mut transition_progress = BTreeMap::new();
        transition_progress.insert(3, 0.75);
        let ctx = FrameEvalContext {
            present_time_ns: 2_500_000_000,
            pointer_pos: [13.0, 14.0],
            pointer_vel: [-5.0, 12.0],
            reduce_motion: false,
            window_rects,
            transition_progress,
        };
        let dist_track = AnimationTrack::Live {
            source: LiveSource::PointerDistanceToNodeCenter,
            scale: 2.0,
            bias: 1.0,
            min: Some(0.0),
            max: Some(15.0),
        };
        // Distance from (13, 14) to (10, 10) is 5.0; 5*2 + 1 = 11.0.
        let eval = evaluate_track(&dist_track, &ctx, [10.0, 10.0]);
        assert!(!eval.active);
        assert_eq!(eval.value, Some(AnimationValue::Scalar(11.0)));

        let time_track = AnimationTrack::Live {
            source: LiveSource::TimeSeconds,
            scale: 1.0,
            bias: 0.0,
            min: None,
            max: None,
        };
        let time_eval = evaluate_track(&time_track, &ctx, [0.0, 0.0]);
        assert!(time_eval.active);
        assert_eq!(time_eval.value, Some(AnimationValue::Scalar(2.5)));

        let win_w = evaluate_track(
            &AnimationTrack::Live {
                source: LiveSource::WindowWidth(7),
                scale: 0.5,
                bias: 0.0,
                min: None,
                max: None,
            },
            &ctx,
            [0.0, 0.0],
        );
        assert!(!win_w.active);
        assert_eq!(win_w.value, Some(AnimationValue::Scalar(400.0)));

        let trans = evaluate_track(
            &AnimationTrack::Live {
                source: LiveSource::TransitionProgress(3),
                scale: 1.0,
                bias: 0.0,
                min: None,
                max: None,
            },
            &ctx,
            [0.0, 0.0],
        );
        assert_eq!(trans.value, Some(AnimationValue::Scalar(0.75)));
    }

    #[test]
    fn reduce_motion_settles_every_track_whatever_its_sender_asked() {
        // A sender that asks not to snap (as the Mutator's hopping dot
        // does) still gets the settled pose under Reduce motion.
        let hop = AnimationTrack::Keyframes {
            start_time_ns: 0,
            duration_ns: 900_000_000,
            loop_mode: LoopMode::Repeat { count: Some(3) },
            keyframes: vec![
                Keyframe {
                    offset: 0.0,
                    value: AnimationValue::Scalar(0.0),
                    curve: AnimationCurve::EaseInOut,
                },
                Keyframe {
                    offset: 1.0,
                    value: AnimationValue::Scalar(-6.0),
                    curve: AnimationCurve::Linear,
                },
            ],
            reduce_motion_snap: false,
        };
        let spring = AnimationTrack::Spring {
            start_time_ns: 0,
            spec: SpringSpec {
                from: 0.0,
                to: 1.0,
                initial_velocity: 0.0,
                stiffness: 180.0,
                damping: 12.0,
                mass: 1.0,
                settle_epsilon: 0.001,
            },
            reduce_motion_snap: false,
        };
        for present_time_ns in [0, 100_000_000, 450_000_000, 800_000_000] {
            let moving = FrameEvalContext {
                present_time_ns,
                ..FrameEvalContext::default()
            };
            let reduced = FrameEvalContext {
                reduce_motion: true,
                ..moving.clone()
            };
            let eval = evaluate_track(&hop, &reduced, [0.0, 0.0]);
            assert!(!eval.active, "at {present_time_ns} ns");
            assert_eq!(eval.value, Some(AnimationValue::Scalar(-6.0)));
            let eval = evaluate_track(&spring, &reduced, [0.0, 0.0]);
            assert!(!eval.active);
            assert_eq!(eval.value, Some(AnimationValue::Scalar(1.0)));
            assert!(evaluate_track(&hop, &moving, [0.0, 0.0]).active);
            assert!(evaluate_track(&spring, &moving, [0.0, 0.0]).active);
        }
    }

    #[test]
    fn under_reduce_motion_a_clock_binding_leaves_its_property_still() {
        let clock = AnimationTrack::Live {
            source: LiveSource::TimeSeconds,
            scale: 90.0,
            bias: 3.0,
            min: None,
            max: None,
        };
        let pointer = AnimationTrack::Live {
            source: LiveSource::PointerX,
            scale: 1.0,
            bias: 0.0,
            min: None,
            max: None,
        };
        let ctx = FrameEvalContext {
            present_time_ns: 7_250_000_000,
            pointer_pos: [12.0, 0.0],
            reduce_motion: true,
            ..FrameEvalContext::default()
        };
        let eval = evaluate_track(&clock, &ctx, [0.0, 0.0]);
        assert!(!eval.active, "a still clock asks for no frames");
        assert_eq!(eval.value, None, "the property keeps its own value");
        // Where the person moves the pointer, what follows it still follows.
        assert_eq!(
            evaluate_track(&pointer, &ctx, [0.0, 0.0]).value,
            Some(AnimationValue::Scalar(12.0))
        );

        // Through the tree: the bound uniform keeps the value its node sent.
        let mut node = crate::SceneNode::new(
            NodeId(1),
            NodeKind::MaterialPass {
                bounds: RectF::new(0.0, 0.0, 8.0, 8.0),
                shader_id: crate::ShaderId(7),
                uniforms: [0.25; 16],
                inputs: Vec::new(),
                ping_pong_id: None,
                quality_cost: 1,
            },
        );
        node.animations.push(AnimationBinding {
            property: AnimatableProperty::Uniform(15),
            track: clock,
        });
        let mut tree = crate::SceneTree::new(crate::SceneId(1));
        tree.apply_batch(crate::SceneDeltaBatch {
            scene_id: crate::SceneId(1),
            sequence: 1,
            deltas: vec![
                crate::SceneDelta::UpsertNode(node),
                crate::SceneDelta::SetRoot(Some(NodeId(1))),
            ],
        })
        .unwrap();
        let uniform_15 = |reduce_motion: bool| {
            let evaluated = tree.evaluate(&FrameEvalContext {
                reduce_motion,
                ..ctx.clone()
            });
            assert_eq!(evaluated.has_active_animations, !reduce_motion);
            match &evaluated.nodes[0].kind {
                NodeKind::MaterialPass { uniforms, .. } => uniforms[15],
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(uniform_15(true), 0.25);
        assert_eq!(uniform_15(false), 7.25 * 90.0 + 3.0);
    }

    #[test]
    fn the_shader_clock_stays_precise_after_days_of_uptime() {
        let day_ns = 86_400 * 1_000_000_000u64;
        let hour_ns = SHADER_CLOCK_PERIOD_NS;
        for uptime_ns in [
            0,
            day_ns,
            6 * day_ns + hour_ns - 1_000_000_000,
            400 * day_ns + 3_000 * 1_000_000_000,
        ] {
            // At 144 Hz, wrapping keeps f32 clock steps <=0.25 ms (one step just under an hour), vs
            // 7.8 ms after 1 day and 62.5 ms after 6 days for absolute seconds.
            let interval_ns = 1_000_000_000_000 / 144_000;
            for frame in 0..288u64 {
                let at = uptime_ns + frame * interval_ns;
                let step = f64::from(shader_clock_seconds(at + interval_ns))
                    - f64::from(shader_clock_seconds(at));
                let wrapped = (at + interval_ns) % SHADER_CLOCK_PERIOD_NS < interval_ns;
                if !wrapped {
                    assert!(
                        (step - interval_ns as f64 / 1e9).abs() <= 2.5e-4,
                        "after {uptime_ns} ns, frame {frame} steps {step} s"
                    );
                }
            }
            assert!(shader_clock_seconds(uptime_ns) < 3_600.0);
        }
        // An hour is a whole number of turns of a whole-rate pattern, so
        // that pattern runs across the wrap without a jump.
        let before = SHADER_CLOCK_PERIOD_NS - 1_000_000;
        let after = SHADER_CLOCK_PERIOD_NS + 1_000_000;
        let turn = |ns: u64| (f64::from(shader_clock_seconds(ns)) * 2.0).rem_euclid(1.0);
        let gap = (turn(after) - turn(before)).rem_euclid(1.0);
        assert!((gap - 0.004).abs() < 1e-3, "{gap}");

        let ctx = FrameEvalContext {
            present_time_ns: 6 * day_ns + 1_234_567_890,
            ..FrameEvalContext::default()
        };
        let time = AnimationTrack::Live {
            source: LiveSource::TimeSeconds,
            scale: 1.0,
            bias: 0.0,
            min: None,
            max: None,
        };
        assert_eq!(
            evaluate_track(&time, &ctx, [0.0, 0.0]).value,
            Some(AnimationValue::Scalar(shader_clock_seconds(
                ctx.present_time_ns
            )))
        );
    }
}
