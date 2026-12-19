//! A mass at each lattice point, in coordinates moving with the window.
//! Units are logical pixels and seconds. The third coordinate is relief,
//! used for grazing light. No pixels or window identifiers enter here.

use super::{Lattice, MAX_SIDE};
use crate::appearance::theme::motion::Fabric;

const N: usize = MAX_SIDE as usize;
const POINTS: usize = N * N;
type Vector = [f32; 3];
type Grid = [Vector; POINTS];
const REST: Grid = [[0.0; 3]; POINTS];

/// Four pins keep the *interpolated* grab still, even between nodes. Straight
/// interpolation bounds the Jacobian throughout a cell by its edge slopes.
#[derive(Clone, Debug)]
pub struct Sheet {
    fabric: Fabric,
    cell: [f32; 2],
    grip: Option<[usize; 4]>,
    offset: Grid,
    velocity: Grid,
    remainder: u64,
}

impl Sheet {
    /// Take hold of the sheet at a local logical-pixel position.
    #[must_use]
    pub fn new(fabric: Fabric, size: [i32; 2], grip: [f32; 2]) -> Option<Self> {
        if fabric.validate().is_err()
            || size.iter().any(|&side| side < 32)
            || !grip.iter().all(|value| value.is_finite())
        {
            return None;
        }
        let cell = size.map(|side| side as f32 / (N - 1) as f32);
        let index = |i: usize| ((grip[i] / cell[i]) as usize).min(N - 2);
        let top = index(1) * N + index(0);
        Some(Self {
            fabric,
            cell,
            grip: Some([top, top + 1, top + N, top + N + 1]),
            offset: REST,
            velocity: REST,
            remainder: 0,
        })
    }

    pub fn release(&mut self) {
        self.grip = None;
    }

    /// Move the reference frame. Unheld masses keep their world positions
    /// until the pull reaches them or the travel limit takes them along.
    pub fn pull(&mut self, delta: [i32; 2]) {
        let Some(grip) = self.grip else { return };
        for (i, point) in self.offset.iter_mut().enumerate() {
            if grip.contains(&i) {
                continue;
            }
            point[0] -= delta[0] as f32;
            point[1] -= delta[1] as f32;
            limit(point, self.fabric.reach);
        }
    }

    /// Fixed physics steps, independent of display rate or event batching.
    /// An interruption longer than the visible decay leaves no work owed.
    pub fn advance(&mut self, micros: u64) {
        const STEP: u64 = 4_000;
        if micros >= 2_000_000 {
            self.offset = REST;
            self.velocity = REST;
            self.remainder = 0;
            return;
        }
        self.remainder += micros;
        while self.remainder >= STEP {
            self.step(STEP as f32 * 1e-6);
            self.remainder -= STEP;
        }
    }

    fn step(&mut self, dt: f32) {
        let mut force = REST;
        let [w, h] = self.cell;
        let diagonal = w.hypot(h);
        let (dx, dy) = (w / diagonal, h / diagonal);
        let f = self.fabric;
        for i in 0..POINTS {
            let x = i % N;
            let y = i / N;
            // Project relative displacements onto warp-over-weft yarns with opposing slopes so
            // stretch lifts and compression folds; equal reaction force acts back.
            let mut link = |j: usize, axis: Vector, stiffness: f32, tension: f32| {
                let delta = difference(self.offset[j], self.offset[i]);
                let stretch = dot(delta, axis) * stiffness;
                for k in 0..3 {
                    let pull = axis[k] * stretch + tension * delta[k];
                    force[i][k] += pull;
                    force[j][k] -= pull;
                }
            };
            if x + 1 < N {
                link(i + 1, [1.0, 0.0, 0.36], 8400.0 * f.weft, 1650.0);
            }
            if y + 1 < N {
                link(i + N, [0.0, 1.0, -0.36], 8400.0 * f.warp, 1650.0);
                if x + 1 < N {
                    link(i + N + 1, [dx, dy, 0.0], 3800.0 * f.shear, 0.0);
                }
                if x > 0 {
                    link(i + N - 1, [-dx, dy, 0.0], 3800.0 * f.shear, 0.0);
                }
            }
            // Gradient of squared curvature across each free triple.
            for (at, stride) in [(x, 1), (y, N)] {
                if at == 0 || at + 1 == N {
                    continue;
                }
                for k in 0..3 {
                    let bend = (self.offset[i - stride][k] - 2.0 * self.offset[i][k]
                        + self.offset[i + stride][k])
                        * (650.0 * f.bending);
                    force[i - stride][k] -= bend;
                    force[i][k] += 2.0 * bend;
                    force[i + stride][k] -= bend;
                }
            }
        }

        // Semi-implicit Euler stability: at max params, dt^2 * stiffness bound < 2.5; weak return
        // fixes free-sheet rigid translation.
        let decay = 1.0 / (1.0 + dt * (11.0 + 15.0 * f.damping));
        for (i, acceleration) in force.iter().enumerate() {
            if self.grip.is_some_and(|pins| pins.contains(&i)) {
                continue;
            }
            let point = &mut self.offset[i];
            let velocity = &mut self.velocity[i];
            for k in 0..3 {
                velocity[k] = decay * (velocity[k] + dt * (acceleration[k] - 395.0 * point[k]));
                point[k] += dt * velocity[k];
            }
            if limit(point, f.reach) {
                // Discard only velocity pushing through the travel stop.
                let outward = dot(*point, *velocity).max(0.0) / (f.reach * f.reach);
                for k in 0..3 {
                    velocity[k] -= outward * point[k];
                }
            }
        }
    }

    /// Whether a track may end with a completely flat lattice.
    #[must_use]
    pub fn still(&self) -> bool {
        self.offset.iter().flatten().all(|v| v.abs() < 0.16)
            && self.velocity.iter().flatten().all(|v| v.abs() < 3.0)
    }

    /// Spacing of samples interpolated by the broker at display refresh.
    pub const SAMPLE_MICROS: u32 = 12_000;

    /// Limit held forecast to 48 ms (superseded on next event) vs 192 ms coasting after release.
    #[must_use]
    pub fn forecast(&self) -> Vec<Lattice> {
        let mut ahead = self.clone();
        let count = if self.grip.is_some() { 5 } else { 17 };
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            if ahead.still() {
                ahead.offset = REST;
                frames.push(ahead.lattice());
                break;
            }
            frames.push(ahead.lattice());
            if frames.len() < count {
                ahead.advance(u64::from(Self::SAMPLE_MICROS));
            }
        }
        frames
    }

    /// Uniformly scale offsets so displacement gradient columns <= 0.56 (operator norm < 1,
    /// preventing edge crossing).
    #[must_use]
    pub fn lattice(&self) -> Lattice {
        let mut slope2 = 0.0_f32;
        for (i, &p) in self.offset.iter().enumerate() {
            for (j, step) in [(i + 1, self.cell[0]), (i + N, self.cell[1])] {
                if j >= POINTS || (j == i + 1 && j % N == 0) {
                    continue;
                }
                let [x, y, _] = difference(self.offset[j], p);
                slope2 = slope2.max((x * x + y * y) / (step * step));
            }
        }
        let scale = 0.56 / slope2.sqrt().max(0.56);
        let mut offsets = Vec::with_capacity(POINTS);
        let mut shade = Vec::with_capacity(POINTS);
        for (i, &[x, y, _]) in self.offset.iter().enumerate() {
            offsets.push([x * scale, y * scale]);
            // Central differences in the interior, one sided at a hem.
            // A low light from the upper left picks out the actual folds
            // and the change in weave density under tension.
            let slope = |at: usize, stride: usize, step: f32| {
                let a = if at == 0 { i } else { i - stride };
                let b = if at == N - 1 { i } else { i + stride };
                let distance = ((b - a) / stride) as f32 * step;
                difference(self.offset[b], self.offset[a]).map(|d| d * scale / distance)
            };
            let across = slope(i % N, 1, self.cell[0]);
            let down = slope(i / N, N, self.cell[1]);
            // Grazing light amplifies small slopes; in-plane strain trace measures area change,
            // while symmetric shear isolates diagonal compression and cancels rigid yarn rotation.
            let grazing = 14.0 * across[2] + 10.0 * down[2];
            let strain = across[0] + down[1];
            let shear = across[1] + down[0];
            let shadow = grazing - 2.5 * strain + 1.6 * shear.abs();
            shade.push(self.fabric.shade * shadow.clamp(-0.55, 1.0));
        }
        Lattice {
            columns: MAX_SIDE,
            rows: MAX_SIDE,
            smooth: false,
            offsets,
            shade,
        }
    }
}

fn difference(a: Vector, b: Vector) -> Vector {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: Vector, b: Vector) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn limit(point: &mut Vector, reach: f32) -> bool {
    let squared = dot(*point, *point);
    if squared <= reach * reach {
        return false;
    }
    let scale = reach / squared.sqrt();
    *point = point.map(|v| v * scale);
    true
}
