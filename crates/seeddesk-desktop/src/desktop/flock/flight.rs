//! Finite flights on the presentation clock. Each bird owns a short spline,
//! its departure velocity and its place in the new formation. No simulation
//! debt accrues between frames and a turn starts at the current pose.
use super::{layout, Flock, Rect};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Point2 {
    pub x: f32,
    pub y: f32,
}
impl std::ops::Add for Point2 {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }
}
impl std::ops::Sub for Point2 {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}
impl std::ops::Mul<f32> for Point2 {
    type Output = Self;
    fn mul(self, s: f32) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
        }
    }
}
impl Point2 {
    fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
    fn mix(self, b: Self, t: f32) -> Self {
        self + (b - self) * t
    }
    fn limited(self, limit: f32) -> Self {
        self * (limit / self.length().max(limit))
    }
    fn inside(self, area: Rect, pad: f32) -> bool {
        self.x >= area.x as f32 + pad
            && self.x <= area.right() as f32 - pad
            && self.y >= area.y as f32 + pad
            && self.y <= area.bottom() as f32 - pad
    }
}

// Segment against the two expanded slabs. Test the control polygon with
// clearance for rounded turns, spacing corrections and a banked wingtip.
fn crosses(a: Point2, b: Point2, r: Rect, pad: f32) -> bool {
    let mut low = 0f32;
    let mut high = 1f32;
    for (p, q, start, end) in [(a.x, b.x, r.x, r.right()), (a.y, b.y, r.y, r.bottom())] {
        let near = start as f32 - pad - p;
        let far = end as f32 + pad - p;
        if q == p {
            if near > 0. || far < 0. {
                return false;
            }
        } else {
            let t = near / (q - p);
            let u = far / (q - p);
            low = low.max(t.min(u));
            high = high.min(t.max(u));
            if low > high {
                return false;
            }
        }
    }
    true
}

#[derive(Clone, Copy, Debug)]
struct Course {
    knots: [Point2; 4],
    breaks: [f32; 2],
    radius: f32,
}

impl Course {
    fn through(knots: [Point2; 4], pad: f32) -> Self {
        let [a, b, c, d] = knots;
        let x = (b - a).length().max(0.01);
        let y = (c - b).length().max(0.01);
        let z = (d - c).length().max(0.01);
        let total = x + y + z;
        let radius = (pad * 0.65).min(x.min(y).min(z) * 0.42) / total;
        Self {
            knots,
            breaks: [x / total, (x + y) / total],
            radius,
        }
    }
    fn sample(self, t: f32) -> Point2 {
        let times = [0., self.breaks[0], self.breaks[1], 1.];
        let leg = |i: usize, u: f32| {
            self.knots[i].mix(
                self.knots[i + 1],
                (u - times[i]) / (times[i + 1] - times[i]),
            )
        };
        for i in 0..2 {
            let corner = times[i + 1];
            if t < corner - self.radius {
                return leg(i, t);
            }
            if t < corner + self.radius {
                let u = (t - corner + self.radius) / (2. * self.radius);
                let a = leg(i, corner - self.radius);
                let b = self.knots[i + 1];
                let c = leg(i + 1, corner + self.radius);
                return a.mix(b, u).mix(b.mix(c, u), u);
            }
        }
        leg(2, t)
    }
}

fn path(area: Rect, walls: &[Rect], a: Point2, b: Point2, pad: f32, seed: f32) -> Course {
    let delta = b - a;
    let direct = [a, a.mix(b, 0.33), a.mix(b, 0.67), b];
    let clear = |knots: &[Point2; 4]| {
        knots[1..3].iter().all(|p| p.inside(area, pad))
            && walls.iter().all(|&r| {
                // A window dragged across a bird can hide it. Let it leave
                // the covering window, without crossing it a second time.
                knots
                    .windows(2)
                    .all(|leg| leg[0].inside(r, -pad) || !crosses(leg[0], leg[1], r, pad))
            })
    };
    let turn = Point2 {
        x: delta.y,
        y: -delta.x,
    }
    .limited(area.height as f32 * 0.44)
        * (0.54 + seed * 0.34);
    for bend in [1., -0.72, 0.] {
        let knots = [
            a,
            direct[1] + turn * bend,
            direct[2] + turn * (bend * 0.83),
            b,
        ];
        if clear(&knots) {
            return Course::through(knots, pad * 3.);
        }
    }
    // At most four channels around the union of the blocking slabs.
    // Remaining walls are still checked along all three legs.
    let mut lo = Point2 {
        x: f32::MAX,
        y: f32::MAX,
    };
    let mut hi = Point2 {
        x: f32::MIN,
        y: f32::MIN,
    };
    for &r in walls {
        if crosses(a, b, r, pad) {
            lo.x = lo.x.min(r.x as f32);
            lo.y = lo.y.min(r.y as f32);
            hi.x = hi.x.max(r.right() as f32);
            hi.y = hi.y.max(r.bottom() as f32);
        }
    }
    let mut shortest = f32::MAX;
    let mut selected = direct;
    if lo.x <= hi.x {
        for extra in [2.2 + seed * 2., 1.18] {
            let gap = pad * extra;
            let x = [lo.x - gap, hi.x + gap];
            let y = [lo.y - gap, hi.y + gap];
            for i in 0..2 {
                for (mut p, mut q) in [
                    (Point2 { x: x[0], y: y[i] }, Point2 { x: x[1], y: y[i] }),
                    (Point2 { x: x[i], y: y[0] }, Point2 { x: x[i], y: y[1] }),
                ] {
                    if (q - a).length() + (p - b).length() < (p - a).length() + (q - b).length() {
                        std::mem::swap(&mut p, &mut q);
                    }
                    let knots = [a, p, q, b];
                    let distance = (p - a).length() + (q - p).length() + (b - q).length();
                    if distance < shortest && clear(&knots) {
                        shortest = distance;
                        selected = knots;
                    }
                }
            }
            if shortest < f32::MAX {
                break;
            }
        }
    }
    // No clear passage: finish behind the ordinary window, with the same
    // duration and endpoints. Never search again just because it is shut.
    Course::through(selected, pad)
}

#[derive(Clone, Copy, Debug)]
struct Flight {
    course: Course,
    tangent: Point2,
    initial_beat: f32,
    delay: f32,
}

impl Flight {
    fn position(&self, t: f32) -> Point2 {
        let u = ((t - self.delay) / (1. - self.delay)).clamp(0., 1.);
        let s = u * u * (3. - 2. * u);
        let carry = t * (1. - t * 5.).max(0.).powi(3);
        self.course.sample(s) + self.tangent * carry
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Bird {
    pub p: Point2,
    velocity: Point2,
    pub beat: f32,
}

pub(super) struct Cast {
    pub birds: Vec<Bird>,
    plans: Vec<Flight>,
    since: u64,
    duration: u64,
}

impl Cast {
    pub fn new(targets: Vec<Point2>) -> Self {
        Self {
            birds: targets
                .into_iter()
                .map(|p| Bird {
                    p,
                    ..Bird::default()
                })
                .collect(),
            plans: Vec::new(),
            since: 0,
            duration: 0,
        }
    }
    pub fn active(&self) -> bool {
        !self.plans.is_empty()
    }
    pub fn turn(&mut self, now: u64, spec: &Flock, area: Rect, walls: &[Rect], pad: f32) {
        let mut targets = layout::targets(area, spec, walls, pad);
        if targets.is_empty() {
            self.plans.clear();
            for bird in &mut self.birds {
                bird.velocity = Point2::default();
                bird.beat = 0.;
            }
            return;
        }
        let from = self.birds.iter().map(|bird| bird.p).collect::<Vec<_>>();
        let destination = layout::assign(&from, &mut targets);
        self.plans.clear();
        if destination == from {
            return;
        }
        self.since = now;
        self.duration = u64::from(spec.duration_ms) * 1000;
        for (id, (&bird, b)) in self.birds.iter().zip(destination).enumerate() {
            let seed = ((id * 137) % 223) as f32 / 223.;
            let course = path(area, walls, bird.p, b, pad, seed);
            let tangent = (bird.velocity * self.duration as f32).limited(pad * 28.);
            let delay = if tangent.length() < 0.01 {
                0.18 * seed
            } else {
                0.
            };
            self.plans.push(Flight {
                course,
                tangent,
                initial_beat: bird.beat,
                delay,
            });
        }
    }

    pub fn advance(&mut self, now: u64, area: Rect, pad: f32) {
        if !self.active() {
            return;
        }
        let elapsed = now.saturating_sub(self.since);
        if elapsed >= self.duration {
            for (bird, plan) in self.birds.iter_mut().zip(self.plans.drain(..)) {
                *bird = Bird {
                    p: plan.course.knots[3],
                    ..Bird::default()
                };
            }
            return;
        }
        let t = elapsed as f32 / self.duration as f32;
        let mut buckets = [usize::MAX; 32 * 18];
        let mut next = [usize::MAX; seeddesk_ui::appearance::theme::flock::MAX_BIRDS];
        let mut offsets = [Point2::default(); seeddesk_ui::appearance::theme::flock::MAX_BIRDS];
        // Each cell contributes at most its four newest neighbours.
        for (i, plan) in self.plans.iter().enumerate() {
            let p = plan.position(t);
            let x = ((p.x - area.x as f32) * 32. / area.width as f32).clamp(0., 31.) as usize;
            let y = ((p.y - area.y as f32) * 18. / area.height as f32).clamp(0., 17.) as usize;
            let v = (plan.position(t + 0.0005) - p) * (2000. / self.duration as f32);
            let u = ((t - plan.delay) / (1. - plan.delay)).clamp(0., 1.);
            let air = (u * 7.).min(1.).min((1. - u) * 7.);
            let beat = (elapsed as f32 * 0.000021 + i as f32 * 1.9).sin() * air
                + plan.initial_beat * (1. - t * 7.).max(0.);
            self.birds[i] = Bird {
                p,
                velocity: v,
                beat,
            };
            for row in y.saturating_sub(1)..=(y + 1).min(17) {
                for col in x.saturating_sub(1)..=(x + 1).min(31) {
                    let mut j = buckets[row * 32 + col];
                    for _ in 0..4 {
                        if j == usize::MAX {
                            break;
                        }
                        let d = p - self.birds[j].p;
                        let len = d.length();
                        if len < pad {
                            let push = d * ((pad - len) * 0.44 / len.max(0.1));
                            offsets[i] = offsets[i] + push;
                            offsets[j] = offsets[j] - push;
                        }
                        j = next[j];
                    }
                }
            }
            next[i] = std::mem::replace(&mut buckets[y * 32 + x], i);
        }
        for (bird, push) in self.birds.iter_mut().zip(offsets) {
            bird.p = bird.p + push.limited(pad * 0.42) * (16. * t * t * (1. - t) * (1. - t));
        }
    }
}
