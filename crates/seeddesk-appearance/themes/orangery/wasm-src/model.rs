//! An espalier under a canopy of opaque rectangles, in units of a drawing
//! 1,280 wide and 720 high.
//!
//! Two arms are trained along a wire and never change. Every joint on them
//! bears a bud, and from there daylight alone decides: at the end of each
//! joint the buds compete anew for the root's supply, which feeds
//! [`LEADERS`] shoots at a time. A shoot keeps its parent and its direction,
//! never the window it grew around.
//!
//! When the tree has all the wood it can carry and a bud finds light, a shoot
//! that a window has since shaded withers and gives up its place. What stands
//! in the light is never given up, so under one sky the tree always comes to
//! rest.

use seeddesk_theme_kit::math::{length2, lerp2, sin, sin_cos};

pub const MAX_NODES: usize = 40;
const MAX_TIPS: usize = 16;
/// How many shoots grow at once.
const LEADERS: usize = 2;
/// How many joints a shoot grows beyond the arms.
const DEPTH: u8 = 7;
/// After how many joints a shoot forks, and by how many degrees.
const FORK_EVERY: u8 = 2;
const SPREAD: f32 = 42.0;
/// The length of a joint.
const INTERNODE: f32 = 60.0;
/// The microseconds a joint takes to grow, and then to ripen.
pub const STEP: u32 = 1_160_000;
pub const RIPEN: u32 = 2_400_000;
const RIPE: u32 = STEP + RIPEN;
/// How many times faster than it grew a shoot withers.
const WITHERING: u32 = 3;

pub const ROOT: [f32; 2] = [640.0, 581.0];
const CROWN: [f32; 2] = [634.0, 500.0];

/// The sky's cells, and a cell's side.
const COLUMNS: usize = 128;
const ROWS: usize = 72;
const CELL: f32 = 10.0;
/// The light, out of ten, a bud needs.
const ENOUGH: u32 = 4;

type Row = [u64; COLUMNS / 64];

const fn has(row: &Row, column: usize) -> bool {
    row[column / 64] >> (column % 64) & 1 != 0
}

/// What the windows leave of the daylight, which falls straight down.
///
/// The cells they cover are kept apart from the shade below them: a tip in
/// the shade may reach sideways into a gap, but not through a window.
#[derive(Clone)]
pub struct Sky {
    walls: [Row; ROWS],
    /// The walls a cell wider on either side, for the thickness of a stem.
    thick: [Row; ROWS],
    /// The first covered row of every column; [`ROWS`] where all is open.
    roof: [u8; COLUMNS],
    /// Where in a column a window's left or right edge lies, if one does.
    edges: [[f32; COLUMNS]; 2],
}

/// The part of the drawing that lies under one height of roof.
#[derive(Clone, Copy)]
pub struct Shade {
    pub left: f32,
    pub right: f32,
    pub top: f32,
}

impl Sky {
    pub const CLEAR: Self = Self {
        walls: [[0; COLUMNS / 64]; ROWS],
        thick: [[0; COLUMNS / 64]; ROWS],
        roof: [0; COLUMNS],
        edges: [[0.0; COLUMNS]; 2],
    };

    /// The sky over `windows`, each `[left, top, right, bottom]`.
    pub fn over(&mut self, windows: impl Iterator<Item = [f32; 4]>) {
        self.walls = Self::CLEAR.walls;
        self.edges = [[-1.0; COLUMNS]; 2];
        for window in windows {
            self.cover(window);
        }
        self.roof = [ROWS as u8; COLUMNS];
        let mut seen: Row = [0; COLUMNS / 64];
        for (y, (row, thick)) in self.walls.iter().zip(&mut self.thick).enumerate() {
            let [low, high] = *row;
            *thick = [
                low | low << 1 | low >> 1 | high << 63,
                high | high << 1 | high >> 1 | low >> 63,
            ];
            for (word, (cells, seen)) in row.iter().zip(&mut seen).enumerate() {
                let mut fresh = cells & !*seen;
                *seen |= cells;
                while fresh != 0 {
                    self.roof[word * 64 + fresh.trailing_zeros() as usize] = y as u8;
                    fresh &= fresh - 1;
                }
            }
        }
    }

    fn cover(&mut self, [left, top, right, bottom]: [f32; 4]) {
        if !(left < right && top < bottom) {
            return;
        }
        // The casts take what lies left of the sky or above it to its edge.
        let up = |cells: f32, most: usize| {
            let cells = cells.min(most as f32);
            let whole = cells as usize;
            whole + usize::from(whole as f32 != cells && cells > 0.0)
        };
        let (x0, x1) = ((left / CELL) as usize, up(right / CELL, COLUMNS));
        let (y0, y1) = ((top / CELL) as usize, up(bottom / CELL, ROWS));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let below = |column: usize| match column {
            0 => 0,
            1..64 => (1 << column) - 1,
            _ => u64::MAX,
        };
        let mask =
            [0, 64].map(|word| below(x1.saturating_sub(word)) & !below(x0.saturating_sub(word)));
        for row in &mut self.walls[y0..y1] {
            row[0] |= mask[0];
            row[1] |= mask[1];
        }
        // Of several edges in one column the outermost counts, whichever
        // window comes first.
        let edge = &mut self.edges[0][x0];
        let left = left.max(0.0);
        *edge = if *edge < 0.0 { left } else { edge.min(left) };
        let edge = &mut self.edges[1][x1 - 1];
        *edge = edge.max(right.min(COLUMNS as f32 * CELL));
    }

    pub fn same_walls(&self, other: &Self) -> bool {
        self.walls == other.walls
    }

    fn light(&self, [x, y]: [f32; 2]) -> u32 {
        [(-40.0, 1), (-20.0, 2), (0.0, 4), (20.0, 2), (40.0, 1)]
            .into_iter()
            .map(|(aside, weight)| {
                let x = x + aside;
                let lit = x >= 0.0
                    && self
                        .roof
                        .get((x / CELL) as usize)
                        .is_some_and(|&roof| y < f32::from(roof) * CELL);
                if lit {
                    weight
                } else {
                    0
                }
            })
            .sum()
    }

    fn clear_path(&self, from: [f32; 2], to: [f32; 2]) -> bool {
        // Less than half a cell from one probe to the next.
        (0..=16).all(|probe| {
            let [x, y] = lerp2(from, to, probe as f32 / 16.0);
            let row = self.thick.get((y / CELL) as usize);
            row.is_some_and(|row| !has(row, ((x / CELL) as usize).min(COLUMNS - 1)))
        })
    }

    /// Whether a shoot ending at `end` still gets the light it grew for.
    fn feeds(&self, end: [f32; 2]) -> bool {
        self.light(end) >= ENOUGH
    }

    /// Hands every shade to `cast`, from the left, at most `most` of them:
    /// under more roofs than that, neighbours share the higher one.
    pub fn shades(&self, most: usize, mut cast: impl FnMut(Shade)) {
        let roof_of = |from: usize, wide: usize| {
            let columns = &self.roof[from..from + wide];
            columns.iter().copied().fold(ROWS as u8, u8::min)
        };
        let mut wide = 1;
        loop {
            let runs = 1
                + (wide..COLUMNS)
                    .step_by(wide)
                    .filter(|&at| roof_of(at, wide) != roof_of(at - wide, wide))
                    .count();
            if runs <= most || wide == COLUMNS / 2 {
                break;
            }
            wide *= 2;
        }
        let mut from = 0;
        let mut left = 0.0;
        while from < COLUMNS {
            let roof = roof_of(from, wide);
            let mut to = from + wide;
            while to < COLUMNS && roof_of(to, wide) == roof {
                to += wide;
            }
            // The edge that makes the difference, where one lies.
            let mut right = to as f32 * CELL;
            if to < COLUMNS && wide == 1 {
                let edge = if roof_of(to, 1) < roof {
                    self.edges[0][to]
                } else {
                    self.edges[1][to - 1]
                };
                if edge >= 0.0 {
                    right = edge;
                }
            }
            if usize::from(roof) < ROWS && right > left {
                cast(Shade {
                    left,
                    right,
                    top: f32::from(roof) * CELL,
                });
            }
            (from, left) = (to, right);
        }
    }
}

/// One joint of wood, from its parent's end to its own.
#[derive(Clone, Copy)]
pub struct Node {
    /// Always an earlier node; the trunk has none.
    pub parent: Option<u8>,
    pub end: [f32; 2],
    /// Joints beyond the arms, which are 0.
    pub depth: u8,
    pub age: u32,
    /// Tells its looks from the others', for as long as it stands.
    pub seed: u8,
    /// Degrees to the right of straight up.
    heading: f32,
    withering: bool,
}

impl Node {
    const NONE: Self = Self {
        parent: None,
        end: [0.0; 2],
        depth: 0,
        age: 0,
        seed: 0,
        heading: 0.0,
        withering: false,
    };

    /// How far it has grown and then ripened, each from 0 to 1.
    pub fn growth(&self) -> (f32, f32) {
        (
            self.age.min(STEP) as f32 / STEP as f32,
            self.age.saturating_sub(STEP) as f32 / RIPEN as f32,
        )
    }

    const fn ripening(&self) -> bool {
        self.age >= STEP && self.age < RIPE && !self.withering
    }
}

/// A bud, and the joint growing out of it once it is supplied.
#[derive(Clone, Copy)]
struct Tip {
    parent: u8,
    heading: f32,
    growing: Option<u8>,
}

#[derive(Clone, Copy)]
struct Claim {
    tip: usize,
    end: [f32; 2],
    heading: f32,
    score: f32,
}

/// A direction a joint may take: degrees, and the way there.
type Way = (f32, [f32; 2]);

#[derive(Clone)]
pub struct Tree {
    nodes: [Node; MAX_NODES],
    count: usize,
    tips: [Tip; MAX_TIPS],
    buds: usize,
    /// The shoots the root feeds until one of them ends its joint.
    leaders: [Option<Claim>; LEADERS],
    decided: bool,
    /// Whether anything moves; time counts only then, so that a bud that
    /// finds light at last does not grow for the time it waited.
    active: bool,
    owed: u32,
    seeds: u8,
}

fn distance2(a: [f32; 2], b: [f32; 2]) -> f32 {
    let [x, y] = [a[0] - b[0], a[1] - b[1]];
    x * x + y * y
}

fn heading(degrees: f32) -> [f32; 2] {
    let (sin, cos) = sin_cos(degrees.to_radians());
    [sin, -cos]
}

impl Tree {
    pub const NONE: Self = Self {
        nodes: [Node::NONE; MAX_NODES],
        count: 0,
        tips: [Tip {
            parent: 0,
            heading: 0.0,
            growing: None,
        }; MAX_TIPS],
        buds: 0,
        leaders: [None; LEADERS],
        decided: false,
        active: false,
        owed: 0,
        seeds: 0,
    };

    /// The trunk with its two arms, grown before anyone looks.
    pub fn train(&mut self) {
        *self = Self::NONE;
        self.push(None, CROWN, 0, 0.0, RIPE);
        for side in [-1.0f32, 1.0] {
            let mut parent = 0;
            for joint in 1..=3 {
                let n = joint as f32;
                let end = [
                    CROWN[0] + side * n * INTERNODE,
                    CROWN[1] - 12.0 * n - 6.0 * sin(n * 1.8 + side),
                ];
                parent = self.push(Some(parent), end, 0, 0.0, RIPE);
                self.bud(parent, side * (8.0 + 6.0 * n));
            }
        }
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes[..self.count]
    }

    pub fn start(&self, node: &Node) -> [f32; 2] {
        node.parent
            .map_or(ROOT, |parent| self.nodes[usize::from(parent)].end)
    }

    /// The daylight changed: the buds compete anew.
    pub fn look_up(&mut self) {
        self.decided = false;
    }

    fn push(&mut self, parent: Option<u8>, end: [f32; 2], depth: u8, heading: f32, age: u32) -> u8 {
        let id = self.count as u8;
        self.nodes[self.count] = Node {
            parent,
            end,
            depth,
            age,
            seed: self.seeds,
            heading,
            withering: false,
        };
        self.seeds = self.seeds.wrapping_add(1);
        self.count += 1;
        id
    }

    fn bud(&mut self, parent: u8, heading: f32) {
        if let Some(free) = self.tips.get_mut(self.buds) {
            *free = Tip {
                parent,
                heading,
                growing: None,
            };
            self.buds += 1;
        }
    }

    fn unbud(&mut self, tip: usize) {
        self.tips.copy_within(tip + 1..self.buds, tip);
        self.buds -= 1;
    }

    /// Where the bud `index` would grow, and how much it is worth.
    fn claim(&self, index: usize, sky: &Sky, ways: &[Way]) -> Option<Claim> {
        let tip = self.tips[index];
        let parent = &self.nodes[usize::from(tip.parent)];
        let origin = parent.end;
        if let Some(growing) = tip.growing {
            // A shoot under way comes before any new one.
            let node = &self.nodes[usize::from(growing)];
            let fed = !node.withering && sky.feeds(node.end) && sky.clear_path(origin, node.end);
            return fed.then_some(Claim {
                tip: index,
                end: node.end,
                heading: tip.heading,
                score: 40.0,
            });
        }
        if parent.withering {
            return None;
        }
        let mut best: Option<Claim> = None;
        for &(degrees, way) in ways {
            let end = [
                origin[0] + way[0] * INTERNODE,
                origin[1] + way[1] * INTERNODE,
            ];
            if !(75.0..1_205.0).contains(&end[0]) || end[1] < 80.0 {
                continue;
            }
            let light = sky.light(end);
            if light < ENOUGH {
                continue;
            }
            // Going on with a shoot is worth more than spending the supply on
            // one bud of the arms after another, and nearby wood takes light.
            let most = light as f32 + f32::from(parent.depth) * 0.7 + 1.0
                - (degrees - tip.heading).abs() * 0.045
                - degrees.abs() * 0.012;
            if best.is_some_and(|best| best.score >= most) {
                continue;
            }
            const FREE: f32 = INTERNODE * INTERNODE;
            const LEAST: f32 = 0.75 * 0.75 * FREE;
            let mut clearance = FREE;
            for node in self.nodes() {
                clearance = clearance.min(distance2(node.end, end));
                if clearance < LEAST {
                    break;
                }
            }
            if clearance < LEAST {
                continue;
            }
            let score = most - 1.0 + clearance / FREE;
            if best.is_none_or(|best| best.score < score) && sky.clear_path(origin, end) {
                best = Some(Claim {
                    tip: index,
                    end,
                    heading: degrees,
                    score,
                });
            }
        }
        best
    }

    /// Shares the root's supply until a joint is complete. Were the contest
    /// open all the time, a runner-up would bid against wood that is not
    /// there yet.
    fn decide(&mut self, sky: &Sky) {
        let ways: [Way; 13] = core::array::from_fn(|index| {
            let degrees = (index as f32 - 6.0) * 12.0;
            (degrees, heading(degrees))
        });
        let mut claims: [Option<Claim>; MAX_TIPS] = [None; MAX_TIPS];
        for (index, claim) in claims.iter_mut().enumerate().take(self.buds) {
            *claim = self.claim(index, sky, &ways);
        }
        self.leaders = [None; LEADERS];
        let mut led = 0;
        let mut room = MAX_NODES - self.count;
        let mut starved = 0;
        while led + starved < LEADERS {
            let mut best: Option<Claim> = None;
            for claim in claims.iter().flatten() {
                if best.is_none_or(|best| best.score < claim.score) {
                    best = Some(*claim);
                }
            }
            let Some(claim) = best else {
                break;
            };
            claims[claim.tip] = None;
            const APART: f32 = (INTERNODE * 1.14) * (INTERNODE * 1.14);
            let mut others = self.leaders.iter().flatten();
            if others.any(|other| distance2(other.end, claim.end) < APART) {
                continue;
            }
            if self.tips[claim.tip].growing.is_none() {
                if room == 0 {
                    starved += 1;
                    continue;
                }
                room -= 1;
            }
            self.leaders[led] = Some(claim);
            led += 1;
        }
        let under_way = self.nodes().iter().filter(|node| node.withering).count();
        for _ in under_way..starved {
            self.give_up_shaded(sky);
        }
        self.decided = true;
    }

    /// Lets the youngest shoot that ends in the shade wither.
    fn give_up_shaded(&mut self, sky: &Sky) {
        let carries = |index: usize| {
            let mut nodes = self.nodes().iter();
            nodes.any(|node| node.parent == Some(index as u8))
        };
        let shaded = (0..self.count).rev().find(|&index| {
            let node = &self.nodes[index];
            node.depth > 0 && !node.withering && !sky.feeds(node.end) && !carries(index)
        });
        if let Some(index) = shaded {
            self.nodes[index].withering = true;
        }
    }

    /// The joint `id` that grew from `tip` is complete.
    fn branch(&mut self, tip: usize, id: u8) {
        let bent = self.tips[tip].heading;
        self.unbud(tip);
        let node = self.nodes[usize::from(id)];
        if node.depth == DEPTH {
            return;
        }
        let lean = if node.seed.is_multiple_of(2) {
            -9.0
        } else {
            9.0
        };
        let heading = bent * 0.65 + lean;
        self.bud(id, heading);
        if node.depth.is_multiple_of(FORK_EVERY) {
            let side = if node.end[0] < ROOT[0] {
                -SPREAD
            } else {
                SPREAD
            };
            self.bud(id, heading + side);
        }
    }

    /// Takes away a withered shoot and leaves the bud it came from.
    fn remove(&mut self, index: usize) {
        let node = self.nodes[index];
        self.nodes.copy_within(index + 1..self.count, index);
        self.count -= 1;
        let gone = index as u8;
        let mut returned = false;
        for tip in (0..self.buds).rev() {
            if self.tips[tip].growing == Some(gone) {
                self.tips[tip].growing = None;
                returned = true;
            }
            if self.tips[tip].parent == gone {
                self.unbud(tip);
            }
        }
        if let (false, Some(parent)) = (returned, node.parent) {
            self.bud(parent, node.heading);
        }
        let follow = |id: &mut u8| *id -= u8::from(*id > gone);
        for node in &mut self.nodes[..self.count] {
            node.parent.iter_mut().for_each(follow);
        }
        for tip in &mut self.tips[..self.buds] {
            follow(&mut tip.parent);
            tip.growing.iter_mut().for_each(follow);
        }
    }

    /// Goes on by `elapsed` microseconds, from one completed joint to the
    /// next, so that it grows alike at any frame rate. Every contest costs
    /// one of `contests`; what has to wait for one catches up next time.
    /// Answers whether the tree still moves.
    pub fn advance(&mut self, elapsed: u32, sky: &Sky, contests: &mut u32) -> bool {
        if self.active {
            self.owed += elapsed;
        }
        loop {
            if !self.decided {
                if *contests == 0 {
                    self.active = true;
                    return true;
                }
                *contests -= 1;
                self.decide(sky);
            }
            self.active = self.leaders[0].is_some()
                || self
                    .nodes()
                    .iter()
                    .any(|node| node.ripening() || node.withering);
            if !self.active {
                self.owed = 0;
            }
            if self.owed == 0 {
                return self.active;
            }
            self.grow();
        }
    }

    /// Spends what is owed, or what completes the next joint.
    fn grow(&mut self) {
        let mut slice = self.owed;
        let mut growing = [None; LEADERS];
        for (growing, claim) in growing.iter_mut().zip(self.leaders) {
            let Some(claim) = claim else { continue };
            let tip = self.tips[claim.tip];
            let id = tip.growing.unwrap_or_else(|| {
                let depth = self.nodes[usize::from(tip.parent)].depth + 1;
                self.push(Some(tip.parent), claim.end, depth, claim.heading, 0)
            });
            self.tips[claim.tip].growing = Some(id);
            self.tips[claim.tip].heading = claim.heading;
            slice = slice.min(STEP - self.nodes[usize::from(id)].age);
            *growing = Some((claim.tip, id));
        }
        for node in self.nodes().iter().filter(|node| node.withering) {
            slice = slice.min(node.age.div_ceil(WITHERING));
        }
        for node in &mut self.nodes[..self.count] {
            if node.withering {
                node.age = node.age.saturating_sub(slice * WITHERING);
            } else if node.ripening() {
                node.age = (node.age + slice).min(RIPE);
            }
        }
        self.owed -= slice;
        // The later bud first: taking one out moves those behind it.
        growing.sort_unstable_by_key(|growing| core::cmp::Reverse(growing.map(|(tip, _)| tip)));
        for (tip, id) in growing.into_iter().flatten() {
            let node = &mut self.nodes[usize::from(id)];
            node.age += slice;
            if node.age == STEP {
                self.decided = false;
                self.branch(tip, id);
            }
        }
        for index in (0..self.count).rev() {
            if self.nodes[index].withering && self.nodes[index].age == 0 {
                self.decided = false;
                self.remove(index);
            }
        }
    }
}

/// The length of a joint and the way it takes.
pub fn axis(start: [f32; 2], end: [f32; 2]) -> (f32, [f32; 2]) {
    let way = [end[0] - start[0], end[1] - start[1]];
    let length = length2(way).max(0.01);
    (length, way.map(|part| part / length))
}
