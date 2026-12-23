//! Where the flock settles: the largest empty part of the sky, and a second
//! one beside it when a window splits the sky in two.
//!
//! The sky is laid out in coarse cells, and those a window touches are taken.
//! [`largest`] finds the biggest empty rectangle of cells, twice. [`assign`]
//! then gives every bird a place not far from where it is.

use seeddesk_theme_sdk::MAX_SANDBOX_WINDOWS;

/// How many birds fly together.
pub const BIRDS: usize = 224;
pub type Point = [f32; 2];
/// Left, top, right and bottom.
pub type Bounds = [f32; 4];

const COLUMNS: usize = 48;
const ROWS: usize = 28;
/// The rows above the water, the only ones the flock settles in.
const SKY_ROWS: usize = ROWS * 7 / 10;
/// A window has to move an edge this far for the flock to notice.
const NUDGE: f32 = 14.0;
/// A window that shows less than this, either way, stands in nobody's way.
const LEAST_WALL: f32 = 1.0;

/// The flock at rest, spread like a pair of wings, in a box of its own.
#[rustfmt::skip]
const FORMATION: [[u16; 2]; BIRDS] = [
    [500, 0], [0, 274], [1000, 274], [552, 378], [810, 66], [192, 66], [432, 198], [638, 160],
    [360, 72], [126, 186], [876, 186], [654, 30], [400, 412], [516, 108], [528, 270], [264, 150],
    [757, 152], [456, 336], [540, 186], [360, 150], [35, 202], [281, 33], [720, 84], [965, 202],
    [120, 114], [882, 114], [450, 60], [606, 90], [438, 126], [551, 47], [186, 144], [264, 90],
    [462, 251], [540, 324], [816, 126], [576, 138], [696, 132], [600, 412], [719, 33], [70, 161],
    [930, 161], [486, 162], [318, 114], [399, 37], [443, 382], [492, 210], [480, 294], [660, 78],
    [342, 30], [216, 108], [390, 108], [768, 102], [828, 168], [546, 228], [504, 66], [38, 244],
    [962, 244], [606, 48], [408, 162], [648, 120], [762, 54], [240, 54], [168, 102], [312, 66],
    [588, 180], [468, 96], [84, 204], [558, 90], [918, 204], [846, 90], [312, 151], [138, 150],
    [528, 144], [870, 150], [408, 72], [474, 30], [498, 330], [516, 30], [224, 154], [276, 120],
    [480, 126], [504, 240], [690, 54], [732, 114], [96, 138], [522, 354], [684, 102], [906, 138],
    [606, 120], [794, 156], [354, 102], [444, 156], [516, 300], [804, 96], [456, 222], [432, 96],
    [471, 362], [168, 168], [468, 186], [558, 162], [558, 348], [672, 152], [576, 66], [276, 60],
    [222, 78], [390, 138], [546, 120], [606, 150], [852, 126], [780, 132], [60, 222], [102, 168],
    [240, 126], [630, 66], [942, 222], [582, 390], [726, 144], [434, 357], [150, 126], [300, 90],
    [492, 264], [504, 186], [780, 78], [563, 204], [60, 186], [900, 168], [312, 36], [528, 84],
    [636, 96], [732, 60], [414, 390], [348, 126], [366, 48], [942, 186], [522, 210], [684, 30],
    [576, 114], [660, 54], [690, 78], [186, 120], [330, 84], [462, 312], [498, 90], [522, 168],
    [750, 78], [834, 144], [168, 78], [192, 90], [210, 132], [336, 54], [384, 84], [426, 48],
    [474, 72], [630, 138], [12, 252], [381, 167], [138, 98], [412, 184], [300, 132], [750, 132],
    [972, 222], [213, 54], [576, 42], [538, 251], [984, 258], [252, 72], [252, 108], [420, 144],
    [468, 144], [486, 48], [498, 144], [504, 282], [540, 66], [792, 114], [828, 108], [858, 168],
    [30, 222], [336, 144], [414, 114], [444, 180], [480, 228], [630, 36], [672, 126], [708, 108],
    [787, 54], [162, 144], [582, 90], [660, 102], [106, 197], [574, 371], [84, 180], [114, 150],
    [144, 174], [234, 96], [258, 42], [372, 120], [384, 60], [432, 72], [450, 84], [450, 108],
    [480, 342], [492, 18], [522, 54], [708, 66], [744, 42], [822, 84], [864, 102], [900, 192],
    [918, 180], [704, 150], [126, 132], [282, 78], [282, 102], [408, 96], [462, 168], [462, 204],
    [474, 276], [486, 108], [486, 312], [504, 126], [534, 288], [540, 102], [552, 138], [564, 180],
];
const _: () = assert!(BIRDS % FILES == 0);
const FORMATION_SIZE: Point = [1000.0, 412.0];

/// The windows over one display's sky, without those hidden below the largest.
#[derive(Clone, Copy)]
pub struct Walls {
    list: [Bounds; MAX_SANDBOX_WINDOWS],
    count: usize,
}

impl Walls {
    pub const NONE: Self = Self {
        list: [[0.0; 4]; MAX_SANDBOX_WINDOWS],
        count: 0,
    };

    pub fn as_slice(&self) -> &[Bounds] {
        &self.list[..self.count]
    }

    /// Takes the parts of `windows` that lie in `area`, in the same order, but
    /// for those the largest of them hides, as a maximized one does all others.
    pub fn stand(&mut self, area: Bounds, windows: &[Bounds]) {
        self.count = 0;
        let mut largest = (0, 0.0);
        for (slot, wall) in self
            .list
            .iter_mut()
            .zip(windows.iter().filter_map(|window| {
                let wall = [
                    window[0].max(area[0]),
                    window[1].max(area[1]),
                    window[2].min(area[2]),
                    window[3].min(area[3]),
                ];
                let shown = wall[2] - wall[0] >= LEAST_WALL && wall[3] - wall[1] >= LEAST_WALL;
                shown.then_some(wall)
            }))
        {
            let cover = (wall[2] - wall[0]) * (wall[3] - wall[1]);
            if cover > largest.1 {
                largest = (self.count, cover);
            }
            *slot = wall;
            self.count += 1;
        }
        let (largest, over) = (largest.0, self.list[largest.0]);
        let mut kept = 0;
        for index in 0..self.count {
            let wall = self.list[index];
            let hidden = wall[0] >= over[0]
                && wall[1] >= over[1]
                && wall[2] <= over[2]
                && wall[3] <= over[3];
            if index == largest || !hidden {
                self.list[kept] = wall;
                kept += 1;
            }
        }
        self.count = kept;
    }

    /// Whether each of these stands where the same one of `others` does, but
    /// for a nudge.
    pub fn stand_like(&self, others: &Self) -> bool {
        let near = |a: &Bounds, b: &Bounds| (0..4).all(|side| (a[side] - b[side]).abs() < NUDGE);
        let pairs = self.as_slice().iter().zip(others.as_slice());
        self.count == others.count && pairs.into_iter().all(|(a, b)| near(a, b))
    }
}

#[derive(Clone, Copy)]
struct Site {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Site {
    const NONE: Self = Self {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };

    const fn cells(self) -> usize {
        self.width * self.height
    }
}

/// The longest run of set bits: where it begins, and how long it is.
fn longest_run(bits: u64) -> (usize, usize) {
    if bits == 0 {
        return (0, 0);
    }
    // A bit stays set while a run of `length` begins there.
    let (mut starts, mut length) = (bits, 1);
    while starts & (starts >> length) != 0 {
        starts &= starts >> length;
        length *= 2;
    }
    let mut more = length / 2;
    while more > 0 {
        if starts & (starts >> more) != 0 {
            starts &= starts >> more;
            length += more;
        }
        more /= 2;
    }
    (starts.trailing_zeros() as usize, length)
}

/// The largest rectangle of cells without a set bit.
fn largest(rows: &[u64; SKY_ROWS]) -> Site {
    let mut best = Site::NONE;
    for top in 0..SKY_ROWS {
        let mut free = columns(0, COLUMNS);
        for (below, taken) in rows[top..].iter().enumerate() {
            free &= !taken;
            // What is no larger even without a gap needs no closer look.
            let height = below + 1;
            if free == 0 {
                break;
            }
            if free.count_ones() as usize * height <= best.cells() {
                continue;
            }
            let (x, width) = longest_run(free);
            if width * height > best.cells() {
                best = Site {
                    x,
                    y: top,
                    width,
                    height,
                };
            }
        }
    }
    best
}

const fn columns(first: usize, end: usize) -> u64 {
    (1 << end) - (1 << first)
}

/// The cells of `area` that `walls` touch.
fn taken(area: Bounds, walls: &[Bounds]) -> [u64; SKY_ROWS] {
    let mut rows = [0; SKY_ROWS];
    let across = COLUMNS as f32 / (area[2] - area[0]);
    let down = ROWS as f32 / (area[3] - area[1]);
    let after = |place: f32, most: usize| {
        let whole = place as usize;
        (whole + usize::from(whole as f32 != place)).min(most)
    };
    for wall in walls {
        let left = (((wall[0] - area[0]) * across) as usize).min(COLUMNS);
        let right = after((wall[2] - area[0]) * across, COLUMNS).max(left);
        let top = (((wall[1] - area[1]) * down) as usize).min(SKY_ROWS);
        let bottom = after((wall[3] - area[1]) * down, SKY_ROWS).max(top);
        for row in &mut rows[top..bottom] {
            *row |= columns(left, right);
        }
    }
    rows
}

/// Places the whole flock in the sky between `walls`, at least `margin` from
/// them, or answers that there is no room for it.
pub fn settle(area: Bounds, walls: &[Bounds], margin: f32, to: &mut [Point; BIRDS]) -> bool {
    let mut rows = taken(area, walls);
    let first = largest(&rows);
    if first.width < 4 || first.height < 3 {
        return false;
    }
    for row in &mut rows[first.y..first.y + first.height] {
        *row |= columns(first.x, first.x + first.width);
    }
    let second = largest(&rows);
    let shared = second.width >= 6 && second.height >= 4 && second.cells() * 4 >= first.cells();
    let apart = if shared {
        BIRDS * second.cells() / (first.cells() + second.cells())
    } else {
        0
    };
    let cell = [
        (area[2] - area[0]) / COLUMNS as f32,
        (area[3] - area[1]) / ROWS as f32,
    ];
    let mut to = to.iter_mut();
    for (site, count) in [(first, BIRDS - apart), (second, apart)] {
        let size = [site.width as f32 * cell[0], site.height as f32 * cell[1]];
        let middle = [
            area[0] + site.x as f32 * cell[0] + size[0] * 0.5,
            area[1] + site.y as f32 * cell[1] + size[1] * 0.5,
        ];
        let scale = ((size[0] - 2.0 * margin) / FORMATION_SIZE[0])
            .min((size[1] - 2.0 * margin) / FORMATION_SIZE[1])
            * 0.89;
        if count > 0 && scale <= 0.0 {
            return false;
        }
        for (place, bird) in to.by_ref().take(count).zip(&FORMATION) {
            *place = [0, 1].map(|axis| {
                middle[axis] + (f32::from(bird[axis]) - FORMATION_SIZE[axis] * 0.5) * scale
            });
        }
    }
    true
}

/// How many columns the flock is sorted into to pair birds with places.
const FILES: usize = 16;

/// Who is where from left to right in [`FILES`] equal columns, and in each of
/// them from the top.
fn ranks(area: Bounds, places: &[Point; BIRDS]) -> [u64; BIRDS] {
    // Quarters of a pixel above, the bird's number in the lowest byte.
    let by = |axis: usize, bird: usize| {
        let steps = ((places[bird][axis] - area[axis]) * 4.0) as u32;
        u64::from(steps) << 8 | bird as u64
    };
    let mut order: [u64; BIRDS] = core::array::from_fn(|bird| by(0, bird));
    order.sort_unstable();
    for file in order.chunks_exact_mut(BIRDS / FILES) {
        for entry in file.iter_mut() {
            *entry = by(1, usize::from(*entry as u8));
        }
        file.sort_unstable();
    }
    order
}

fn between(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}

fn travel(from: &[Point; BIRDS], to: &[Point; BIRDS]) -> f32 {
    let ways = from.iter().zip(to).map(|(&a, &b)| {
        let [x, y] = between(a, b);
        x * x + y * y
    });
    ways.sum()
}

/// Reorders the places in `to` so that every bird has a short way to its own.
pub fn assign(area: Bounds, from: &[Point; BIRDS], to: &mut [Point; BIRDS]) {
    let birds = ranks(area, from).map(|entry| entry as u8);
    let places = ranks(area, to);
    let mut paired = *from;
    for (&bird, place) in birds.iter().zip(places) {
        paired[usize::from(bird)] = to[usize::from(place as u8)];
    }
    // After a small move everybody's old place in the flock may be nearer.
    if travel(from, &paired) <= travel(from, to) {
        *to = paired;
    }
    // Two that would cross swap places.
    for (index, &one) in birds.iter().enumerate() {
        let one = usize::from(one);
        for &other in birds[index + 1..].iter().take(5) {
            let other = usize::from(other);
            let apart = between(from[one], from[other]);
            let then = between(to[one], to[other]);
            if apart[0] * then[0] + apart[1] * then[1] < 0.0 {
                to.swap(one, other);
            }
        }
    }
}
