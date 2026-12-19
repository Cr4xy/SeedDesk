//! A pair of softened magnetic poles per frame. Point differences, source
//! separations and integration steps all live in output-local logical pixels.
use super::{Magnetism, Rect};
use seeddesk_ui::appearance::theme::magnetism::Axis;
use std::ops::{Add, Mul, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct V(pub f32, pub f32);

impl Add for V {
    type Output = Self;
    fn add(self, b: Self) -> Self {
        Self(self.0 + b.0, self.1 + b.1)
    }
}
impl Sub for V {
    type Output = Self;
    fn sub(self, b: Self) -> Self {
        Self(self.0 - b.0, self.1 - b.1)
    }
}
impl Mul<f32> for V {
    type Output = Self;
    fn mul(self, t: f32) -> Self {
        Self(self.0 * t, self.1 * t)
    }
}

impl V {
    pub fn dot(self, b: Self) -> f32 {
        self.0 * b.0 + self.1 * b.1
    }
    pub fn length(self) -> f32 {
        self.dot(self).sqrt()
    }
    pub fn across(self) -> Self {
        Self(-self.1, self.0)
    }
    // At a null the direction has no meaning. Never normalize a zero, or
    // amplify subtraction noise into an arbitrary orientation.
    pub fn direction(self) -> Option<Self> {
        let length = self.length();
        (length > 0.0001).then(|| self * length.recip())
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Pole {
    pub centre: V,
    pub outward: V,
    pub sign: f32,
}

pub(super) struct Field {
    pub poles: Vec<Pole>,
    softening: f32,
    gain: f32,
}

impl Field {
    pub fn new(spec: &Magnetism, frames: &[Rect]) -> Self {
        let mut poles = Vec::with_capacity(2 * frames.len());
        for r in frames {
            let half = V(r.width as f32, r.height as f32) * 0.5;
            let centre = V(r.x as f32, r.y as f32) + half;
            let (axis, extent) = match spec.axis {
                Axis::South => (V(0., 1.), half.1),
                Axis::Aspect if r.height > r.width => (V(-1., 0.), half.0),
                Axis::Aspect | Axis::East => (V(1., 0.), half.0),
            };
            for sign in [1., -1.] {
                let outward = axis * sign;
                poles.push(Pole {
                    centre: centre + outward * (extent + 16.),
                    outward,
                    sign,
                });
            }
        }
        Self {
            poles,
            softening: f32::from(spec.core).powi(2),
            gain: f32::from(spec.strength) * 225.,
        }
    }

    // Subtract each bar's north/south poles before summing so coincident opposing dipoles cancel
    // exactly.
    pub fn at(&self, p: V) -> V {
        let contribution = |pole: &Pole| {
            let r = p - pole.centre;
            let s = r.dot(r) + self.softening;
            r * (s * s.sqrt()).recip()
        };
        let mut sum = V::default();
        for pair in self.poles.as_chunks::<2>().0 {
            sum = sum + (contribution(&pair[0]) - contribution(&pair[1]));
        }
        sum * self.gain
    }

    /// Trace away from either pole by midpoint integration. Restrict the
    /// change of tangent on each step. Reject a step across a null or into
    /// a pole instead of drawing a segment bouncing back through it.
    pub fn trace(
        &self,
        pole: Pole,
        angle: f32,
        step: f32,
        limit: usize,
        mut emit: impl FnMut(V, V, f32) -> bool,
    ) {
        let (s, c) = angle.sin_cos();
        let mut p = pole.centre + (pole.outward * c + pole.outward.across() * s) * 18.;
        let mut v = self.at(p) * pole.sign;
        for _ in 0..limit {
            let Some(t) = v.direction() else { break };
            let mid = self.at(p + t * (step * 0.5)) * pole.sign;
            let Some(u) = mid.direction() else { break };
            let q = p + u * step;
            let next = self.at(q) * pole.sign;
            if mid.dot(t) < 0.10
                || next.dot(t) < 0.08
                || t.dot(u) < 0.86
                || !emit(p, q, mid.length())
            {
                break;
            }
            p = q;
            v = next;
        }
    }
}
