//! An espalier under a canopy of opaque rectangles. Only the current
//! composition has a light field. Branches retain a parent and a direction,
//! never a source window, its position or a plan for the next joint.

use super::Growth;

pub(super) const MAX_NODES: usize = 40;
pub(super) const MAX_TIPS: usize = 16;
pub(super) const RIPEN: u64 = 2_400_000;
pub(super) const ROOT: V = V(640., 581.);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct V(pub f32, pub f32);

impl V {
    pub fn offset(self, v: V, distance: f32) -> Self {
        Self(self.0 + v.0 * distance, self.1 + v.1 * distance)
    }

    pub fn towards(self, other: V, t: f32) -> Self {
        self.offset(V(other.0 - self.0, other.1 - self.1), t)
    }

    pub fn distance2(self, other: V) -> f32 {
        (self.0 - other.0).powi(2) + (self.1 - other.1).powi(2)
    }

    pub fn normal(self) -> Self {
        Self(-self.1, self.0)
    }

    pub fn heading(degrees: f32) -> Self {
        let (s, c) = degrees.to_radians().sin_cos();
        Self(s, -c)
    }
}

/// Vertical skylight in ten-unit strips. Keep a separate occupancy mask
/// so a tip in shade can reach sideways into a gap, but not through a wall.
pub(super) struct Sky {
    walls: [u128; 72],
    roof: [u8; 128],
}

impl Sky {
    pub fn clear() -> Self {
        Self {
            walls: [0; 72],
            roof: [72; 128],
        }
    }

    pub fn cover(&mut self, lo: V, hi: V) {
        let x0 = ((lo.0 / 10.) as usize).min(128);
        let x1 = ((hi.0 / 10.).ceil() as usize).min(128);
        let y0 = ((lo.1 / 10.) as usize).min(72);
        let y1 = ((hi.1 / 10.).ceil() as usize).min(72);
        if x0 >= x1 || y0 >= y1 || hi.1 <= 0. {
            return;
        }
        let mask = (u128::MAX << x0) & (u128::MAX >> (128 - x1));
        for row in &mut self.walls[y0..y1] {
            *row |= mask;
        }
        for roof in &mut self.roof[x0..x1] {
            *roof = (*roof).min(y0 as u8);
        }
    }

    pub fn signature(&self) -> u64 {
        // Order-independent, content-free continuity test. Even a sleeping
        // tree starts from the first observation of newly available light.
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        self.walls.hash(&mut h);
        h.finish()
    }

    pub fn ceiling(&self, x: f32) -> f32 {
        if !(0. ..1280.).contains(&x) {
            return f32::NEG_INFINITY;
        }
        f32::from(self.roof[(x / 10.) as usize]) * 10.
    }

    fn clear_path(&self, from: V, to: V) -> bool {
        // A joint is at most 72 units long. Probe at less than half a
        // cell, with a margin for the thickness of the growing stem.
        (0..=16).all(|i| {
            let V(x, y) = from.towards(to, i as f32 / 16.);
            self.walls[(y / 10.) as usize] & (7 << ((x / 10.) as usize - 1)) == 0
        })
    }

    fn light(&self, p: V) -> u8 {
        [-40., -20., 0., 20., 40.]
            .into_iter()
            .zip([1, 2, 4, 2, 1])
            .filter_map(|(dx, weight)| (p.1 < self.ceiling(p.0 + dx)).then_some(weight))
            .sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Node {
    pub parent: Option<usize>,
    pub end: V,
    pub depth: u8,
    pub age: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tip {
    parent: usize,
    heading: f32,
    growing: Option<usize>,
}

#[derive(Clone, Copy)]
struct Claim {
    tip: usize,
    end: V,
    heading: f32,
    score: f32,
}

#[derive(Debug, PartialEq)]
pub(super) struct Tree {
    pub nodes: Vec<Node>,
    tips: Vec<Tip>,
    now: u64,
    light: Option<u64>,
    supplied: Option<[bool; MAX_TIPS]>,
}

impl Tree {
    pub fn new(spec: &Growth, now: u64) -> Self {
        // Train two permanent arms along the wire. Every joint on the
        // arms bears a viable bud. From here only exposure decides growth.
        let mut tree = Self {
            nodes: Vec::with_capacity(MAX_NODES),
            tips: Vec::with_capacity(MAX_TIPS),
            now,
            light: None,
            supplied: None,
        };
        let age = period(spec) + RIPEN;
        tree.nodes.push(Node {
            parent: None,
            end: V(634., 500.),
            depth: 0,
            age,
        });
        for side in [-1., 1.] {
            let mut parent = 0;
            for i in 1..=3 {
                let n = i as f32;
                let x = 634. + side * n * f32::from(spec.internode);
                let y = 500. - 12. * n - 6. * (n * 1.8 + side).sin();
                tree.nodes.push(Node {
                    parent: Some(parent),
                    end: V(x, y),
                    depth: 0,
                    age,
                });
                parent = tree.nodes.len() - 1;
                tree.tips.push(Tip {
                    parent,
                    heading: side * (8. + 6. * n),
                    growing: None,
                });
            }
        }
        tree
    }

    pub fn start(&self, node: Node) -> V {
        node.parent.map_or(ROOT, |p| self.nodes[p].end)
    }

    fn claim(&self, index: usize, sky: &Sky, spec: &Growth) -> Option<Claim> {
        let tip = self.tips[index];
        let origin = self.nodes[tip.parent].end;
        if let Some(id) = tip.growing {
            let end = self.nodes[id].end;
            return (sky.light(end) >= 4 && sky.clear_path(origin, end)).then_some(Claim {
                tip: index,
                end,
                heading: tip.heading,
                score: 40.,
            });
        }
        if self.nodes.len() == MAX_NODES {
            return None;
        }
        let length = f32::from(spec.internode);
        let mut best = None;
        for angle in -6..=6 {
            let heading = angle as f32 * 12.;
            let end = origin.offset(V::heading(heading), length);
            if !(75. ..1205.).contains(&end.0) || end.1 < 80. {
                continue;
            }
            let light = sky.light(end);
            if light < 4 || !sky.clear_path(origin, end) {
                continue;
            }
            // Nearby wood takes the light. Favour continuing a shoot over
            // spending the whole root supply on successive basal buds.
            let clearance = self
                .nodes
                .iter()
                .map(|n| n.end.distance2(end))
                .fold(length * length, f32::min);
            if clearance < (length * 0.75).powi(2) {
                continue;
            }
            let parent = self.nodes[tip.parent];
            let score =
                f32::from(light) + f32::from(parent.depth) * 0.7 + clearance / length.powi(2)
                    - (heading - tip.heading).abs() * 0.045
                    - heading.abs() * 0.012;
            if best.is_none_or(|prior: Claim| prior.score < score) {
                best = Some(Claim {
                    tip: index,
                    end,
                    heading,
                    score,
                });
            }
        }
        best
    }

    fn leaders(&self, sky: &Sky, spec: &Growth) -> Vec<Claim> {
        let mut claims: Vec<_> = (0..self.tips.len())
            .filter(|&i| self.supplied.as_ref().is_none_or(|tips| tips[i]))
            .filter_map(|i| self.claim(i, sky, spec))
            .collect();
        claims.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut selected: Vec<Claim> = Vec::with_capacity(usize::from(spec.leaders));
        let mut room = MAX_NODES - self.nodes.len();
        for claim in claims {
            if selected.iter().any(|other| {
                other.end.distance2(claim.end) < (f32::from(spec.internode) * 1.14).powi(2)
            }) {
                continue;
            }
            if self.tips[claim.tip].growing.is_none() {
                if room == 0 {
                    continue;
                }
                room -= 1;
            }
            selected.push(claim);
            if selected.len() == usize::from(spec.leaders) {
                break;
            }
        }
        selected
    }

    fn branch(&mut self, tip: Tip, id: usize, spec: &Growth) {
        let node = self.nodes[id];
        if node.depth == spec.depth || self.nodes.len() == MAX_NODES {
            return;
        }
        let lean = if id.is_multiple_of(2) { -1. } else { 1. };
        let heading = tip.heading * 0.65 + lean * 9.;
        self.tips.push(Tip {
            parent: id,
            heading,
            growing: None,
        });
        if node.depth.is_multiple_of(spec.fork_every) && self.tips.len() < MAX_TIPS {
            let side = if node.end.0 < 640. { -1. } else { 1. };
            let heading = heading + side * f32::from(spec.spread);
            self.tips.push(Tip {
                parent: id,
                heading,
                growing: None,
            });
        }
    }

    /// Advance from one completed joint to the next, never in frame ticks.
    /// Each pass except the last finishes at least one of the bounded nodes.
    pub fn advance(&mut self, now: u64, sky: &Sky, spec: &Growth) -> bool {
        let mut elapsed = now.saturating_sub(self.now);
        self.now = now;
        let signature = sky.signature();
        if self.light.replace(signature) != Some(signature) {
            elapsed = 0;
            self.supplied = None;
        }
        let step = period(spec);
        let ripe = step + RIPEN;
        for _ in 0..=MAX_NODES {
            let mut leaders = self.leaders(sky, spec);
            if elapsed == 0 {
                return !leaders.is_empty()
                    || self.nodes.iter().any(|n| (step..ripe).contains(&n.age));
            }
            // Share the root supply once per decision. Reopening the
            // contest every frame would let a runner-up bid again against
            // new wood before the winning joint has finished extending.
            let mut supplied = [false; MAX_TIPS];
            let mut slice = elapsed;
            for claim in &leaders {
                supplied[claim.tip] = true;
                let tip = &mut self.tips[claim.tip];
                let id = *tip.growing.get_or_insert_with(|| {
                    self.nodes.push(Node {
                        parent: Some(tip.parent),
                        end: claim.end,
                        depth: self.nodes[tip.parent].depth + 1,
                        age: 0,
                    });
                    self.nodes.len() - 1
                });
                tip.heading = claim.heading;
                slice = slice.min(step - self.nodes[id].age);
            }
            self.supplied = Some(supplied);
            for n in &mut self.nodes {
                if n.age >= step {
                    n.age = n.age.saturating_add(slice).min(ripe);
                }
            }
            if leaders.is_empty() {
                return self.nodes.iter().any(|n| (step..ripe).contains(&n.age));
            }
            elapsed -= slice;
            leaders.sort_by_key(|c| std::cmp::Reverse(c.tip));
            for claim in leaders {
                let id = self.tips[claim.tip].growing.unwrap();
                self.nodes[id].age += slice;
                if self.nodes[id].age == step {
                    self.supplied = None;
                    let tip = self.tips.remove(claim.tip);
                    self.branch(tip, id, spec);
                }
            }
        }
        false
    }

    #[cfg(test)]
    pub fn tips(&self) -> usize {
        self.tips.len()
    }
}

pub(super) fn period(spec: &Growth) -> u64 {
    u64::from(spec.step_ms) * 1000
}
