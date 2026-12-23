//! Which clear distances are dimensioned, and along which line.
//!
//! A bay is the open strip between two facing edges, over just the interval in
//! which each sees the other. Gaps between windows come first; whatever places
//! are left go to the margins between the outermost windows and the sheet's
//! border. Turning the sheet lets the same rules measure rows and columns.
//!
//! A module that runs out of fuel is stopped for good, so the work is counted,
//! and a layout too tangled to solve within bounds keeps the lines found so far.

/// Sheets with more windows than this are not measured.
pub const MAX_WINDOWS: usize = 24;
/// The most dimensions on one sheet.
const MAX_LINES: usize = 5;
/// Kept clear on either side of a dimension, in logical pixels.
const CLEARANCE: i32 = 9;
/// The least room for a dimension's two arms beside its lettering.
const ARMS: i32 = 36;
/// The least reach of a dimension to either side of its line: the extension
/// lines, and a little air.
const LEAST_REACH: i32 = 16;

const MAX_BAYS: usize = 128;
/// Every window's cut and every placed line's.
const MAX_CUTS: usize = MAX_WINDOWS + MAX_LINES;
/// How many pairs, cuts and continuations one sheet may look at.
const MAX_WORK: u32 = 4_000;

/// As many values as fit.
#[derive(Clone, Copy)]
pub struct List<T, const N: usize> {
    items: [T; N],
    len: usize,
}

impl<T: Copy, const N: usize> List<T, N> {
    pub const fn new(blank: T) -> Self {
        Self {
            items: [blank; N],
            len: 0,
        }
    }

    /// Whether there was still room.
    pub fn push(&mut self, value: T) -> bool {
        let Some(slot) = self.items.get_mut(self.len) else {
            return false;
        };
        *slot = value;
        self.len += 1;
        true
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_slice(&self) -> &[T] {
        &self.items[..self.len]
    }

    /// Keeps the list in order of `key`, equal values in the order they came.
    fn insert_by<K: PartialOrd>(&mut self, value: T, key: impl Fn(&T) -> K) {
        if !self.push(value) {
            return;
        }
        let mut at = self.len - 1;
        while at > 0 && key(&self.items[at - 1]) > key(&value) {
            self.items[at] = self.items[at - 1];
            at -= 1;
        }
        self.items[at] = value;
    }
}

/// Edges in device pixels, the far ones just outside.
#[derive(Clone, Copy)]
pub struct Bounds {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Bounds {
    pub const NOWHERE: Self = Self {
        x0: 0,
        y0: 0,
        x1: 0,
        y1: 0,
    };

    pub fn meets(self, other: Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Across,
    Down,
}

impl Axis {
    const BOTH: [Self; 2] = [Self::Across, Self::Down];

    /// Swaps rows and columns to measure downwards; the same again undoes it.
    pub fn turn(self, r: Bounds) -> Bounds {
        match self {
            Self::Across => r,
            Self::Down => Bounds {
                x0: r.y0,
                y0: r.x0,
                x1: r.y1,
                y1: r.x1,
            },
        }
    }
}

/// One dimension: it measures from `start` to `end` along `track`, all three
/// as [`Axis::turn`] turns them.
#[derive(Clone, Copy)]
pub struct Dimension {
    pub axis: Axis,
    pub start: i32,
    pub end: i32,
    pub track: i32,
    /// How far it reaches to either side of its track.
    pub reach: i32,
    /// The distance beside it, past one window, is exactly the same.
    pub equal: bool,
    left: usize,
    right: usize,
}

impl Dimension {
    const NONE: Self = Self {
        axis: Axis::Across,
        start: 0,
        end: 0,
        track: 0,
        reach: 0,
        equal: false,
        left: 0,
        right: 0,
    };

    pub fn length(self) -> i32 {
        self.end - self.start
    }

    /// The strip it needs for itself, as `axis` sees it.
    fn strip(self, axis: Axis) -> Bounds {
        axis.turn(self.axis.turn(Bounds {
            x0: self.start,
            y0: self.track - self.reach,
            x1: self.end,
            y1: self.track + self.reach,
        }))
    }
}

/// A place for a dimension, and the tracks from `low` to `high` it may take.
#[derive(Clone, Copy)]
struct Bay {
    axis: Axis,
    left: usize,
    right: usize,
    start: i32,
    end: i32,
    reach: i32,
    low: i32,
    high: i32,
}

impl Bay {
    const NONE: Self = Self {
        axis: Axis::Across,
        left: 0,
        right: 0,
        start: 0,
        end: 0,
        reach: 0,
        low: 0,
        high: 0,
    };

    fn length(self) -> i32 {
        self.end - self.start
    }
}

/// Bays in order of axis and left wall, so that those which continue a chain
/// are found without looking at the others.
struct Bays {
    list: List<Bay, MAX_BAYS>,
    /// Where each axis' bays of each left wall begin and end.
    of_left: [[(usize, usize); MAX_WINDOWS + 2]; 2],
}

/// Dimensions in a row, each beginning at the window the last ended at.
#[derive(Clone, Copy)]
struct Chain {
    /// Where each stands in [`Bays::list`].
    bays: List<usize, MAX_LINES>,
    low: i32,
    high: i32,
    /// The track of a line already placed which this one can carry on.
    row: Option<i32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Between {
    Windows,
    WindowsAndSheet,
}

/// What the lettering of a dimension needs, in device pixels.
#[derive(Clone, Copy)]
pub struct Reserved {
    /// Per digit.
    pub digit: i32,
    /// The unit, the space before it and some air around them all.
    pub rest: i32,
    pub height: i32,
}

/// Windows of one axis, a bit for each by its place in [`Side::windows`].
type Windows = u32;

/// The walls of one axis: the windows by their near edge, then the sheet's near
/// and far border. What the windows are to each other is worked out once, for
/// it does not change as lines are placed.
struct Side {
    sheet: Bounds,
    windows: List<Bounds, MAX_WINDOWS>,
    /// For each window, those beyond its far edge which a dimension from it
    /// could end at, were nothing in between.
    facing: [Windows; MAX_WINDOWS],
    /// For each window, those which could stand in between.
    beyond: [Windows; MAX_WINDOWS],
}

impl Side {
    /// Two edges must see each other over at least `room` to be worth a line.
    fn new(sheet: Bounds, windows: List<Bounds, MAX_WINDOWS>, room: i32) -> Self {
        let mut side = Self {
            sheet,
            windows,
            facing: [0; MAX_WINDOWS],
            beyond: [0; MAX_WINDOWS],
        };
        for (left, a) in windows.as_slice().iter().enumerate() {
            if a.y1 - a.y0 < room || a.x1 <= sheet.x0 || a.x1 >= sheet.x1 {
                continue;
            }
            for (right, b) in windows.as_slice().iter().enumerate() {
                if b.y0 >= a.y1 {
                    break;
                }
                if b.y1 <= a.y0 || b.x1 <= a.x1 {
                    continue;
                }
                side.beyond[left] |= 1 << right;
                let shared = a.y1.min(b.y1) - a.y0.max(b.y0);
                if b.x0 > a.x1 && b.x0 < sheet.x1 && shared >= room {
                    side.facing[left] |= 1 << right;
                }
            }
        }
        side
    }

    /// The place of the sheet's near border among the walls; the far one's is
    /// the next.
    fn border(&self) -> usize {
        self.windows.len
    }
}

/// The places of the bits set, from the lowest on.
fn places(mut windows: Windows) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let place = (windows != 0).then(|| windows.trailing_zeros() as usize)?;
        windows &= windows - 1;
        Some(place)
    })
}

pub struct Plan {
    sheet: Bounds,
    reserved: Reserved,
    clearance: i32,
    arms: i32,
    least_reach: i32,
}

impl Plan {
    /// `px` turns logical into device pixels.
    pub fn new(sheet: Bounds, px: impl Fn(i32) -> i32, reserved: Reserved) -> Self {
        Self {
            sheet,
            reserved,
            clearance: px(CLEARANCE),
            arms: px(ARMS),
            least_reach: px(LEAST_REACH),
        }
    }

    /// The dimensions of a sheet with these windows on it, whatever order they
    /// are given in.
    pub fn solve(&self, walls: &List<Bounds, MAX_WINDOWS>) -> List<Dimension, MAX_LINES> {
        let sides = Axis::BOTH.map(|axis| {
            let mut windows = List::new(Bounds::NOWHERE);
            for &wall in walls.as_slice() {
                windows.insert_by(axis.turn(wall), |r| (r.y0, r.x0, r.y1, r.x1));
            }
            Side::new(axis.turn(self.sheet), windows, 2 * self.room(0))
        });

        let mut lines = List::new(Dimension::NONE);
        let mut work = 0;
        for between in [Between::Windows, Between::WindowsAndSheet] {
            while lines.len < MAX_LINES {
                let mut bays = Bays {
                    list: List::new(Bay::NONE),
                    of_left: [[(0, 0); MAX_WINDOWS + 2]; 2],
                };
                for axis in Axis::BOTH {
                    let side = &sides[axis as usize];
                    if !self.find(axis, side, between, lines.as_slice(), &mut bays, &mut work) {
                        return lines;
                    }
                }
                // Margins carry on the rows the gaps have begun; a gap takes the
                // middle of its own bay.
                let begun = match between {
                    Between::Windows => List::new(Dimension::NONE),
                    Between::WindowsAndSheet => lines,
                };
                let most = MAX_LINES - lines.len;
                let best = bays.best_chain(most, begun.as_slice(), &mut work);
                if work > MAX_WORK {
                    return lines;
                }
                let Some(best) = best else { break };
                let mut chain = List::<Bay, MAX_LINES>::new(Bay::NONE);
                for &index in best.bays.as_slice() {
                    chain.push(bays.list.items[index]);
                }
                let chain = chain.as_slice();
                let track = best.row.unwrap_or(best.low + (best.high - best.low) / 2);
                for (i, bay) in chain.iter().enumerate() {
                    // To the pixel: only distances which look the same are
                    // marked so.
                    let same = |other: Option<&Bay>| {
                        other.is_some_and(|other| other.length() == bay.length())
                    };
                    let line = Dimension {
                        axis: bay.axis,
                        start: bay.start,
                        end: bay.end,
                        track,
                        reach: bay.reach,
                        equal: same(chain.get(i + 1))
                            || i.checked_sub(1).is_some_and(|i| same(chain.get(i))),
                        left: bay.left,
                        right: bay.right,
                    };
                    lines.push(line);
                }
            }
        }
        lines
    }

    /// How far a dimension reaches from its track, given what its lettering
    /// takes across it.
    fn reach(&self, across: i32) -> i32 {
        (across / 2 + 3).max(self.least_reach)
    }

    /// What it keeps clear in all, to either side.
    fn room(&self, across: i32) -> i32 {
        self.reach(across) + self.clearance
    }

    /// Adds every bay along `axis`; false once there are too many to weigh.
    fn find(
        &self,
        axis: Axis,
        side: &Side,
        between: Between,
        lines: &[Dimension],
        bays: &mut Bays,
        work: &mut u32,
    ) -> bool {
        let sheet = side.sheet;
        let border = side.border();
        let everything: Windows = (1 << border) - 1;
        let ends_at = |wall: usize| lines.iter().any(|l| l.axis == axis && l.right == wall);
        for left in 0..=border {
            *work += 1;
            let begin = bays.list.len;
            bays.of_left[axis as usize][left] = (begin, begin);
            let from_window = left < border;
            // Edges a dimension may run to, and what may be in its way.
            let (a, facing, beyond) = match between {
                Between::Windows if !from_window => continue,
                _ if !from_window => {
                    let near = Bounds {
                        x1: sheet.x0,
                        ..sheet
                    };
                    (near, everything, everything)
                }
                Between::Windows => {
                    let facing = side.facing[left];
                    (side.windows.items[left], facing, side.beyond[left])
                }
                Between::WindowsAndSheet => {
                    let a = side.windows.items[left];
                    if a.x1 <= sheet.x0 || a.x1 >= sheet.x1 {
                        continue;
                    }
                    (a, 1 << (border + 1), side.beyond[left])
                }
            };
            let left_taken = lines.iter().any(|l| l.axis == axis && l.left == left);
            if facing == 0 || (left_taken && between == Between::WindowsAndSheet) {
                continue;
            }
            // By their near edge, with the lines already placed among them:
            // those keep everything out of their strip too.
            let mut cuts = List::<Bounds, MAX_CUTS>::new(Bounds::NOWHERE);
            for place in places(beyond) {
                *work += 1;
                cuts.push(side.windows.items[place]);
            }
            for line in lines {
                cuts.insert_by(line.strip(axis), |r| r.y0);
            }
            for right in places(facing) {
                *work += 1;
                // A second reading over the top of a row already dimensioned
                // between these edges says nothing new, though either edge
                // alone can begin the other leg of an L. A margin belongs to
                // an edge no dimension reaches yet, one to each border.
                if ends_at(right) && (left_taken || between == Between::WindowsAndSheet) {
                    continue;
                }
                let b = if right < border {
                    side.windows.items[right]
                } else {
                    Bounds {
                        x0: sheet.x1,
                        ..sheet
                    }
                };
                let (start, end) = (a.x1, b.x0);
                let mut from = sheet.y0.max(a.y0).max(b.y0);
                let to = sheet.y1.min(a.y1).min(b.y1);
                if end <= start {
                    continue;
                }
                let lettering = self.reserved.digit * digits(end - start) + self.reserved.rest;
                let (along, across) = match axis {
                    Axis::Across => (lettering, self.reserved.height),
                    Axis::Down => (self.reserved.height, lettering),
                };
                let (reach, room) = (self.reach(across), self.room(across));
                if end - start < along + self.arms || to - from < 2 * room {
                    continue;
                }
                let mut offer = |from: i32, to: i32| {
                    let (low, high) = (from + room, to - room);
                    low > high
                        || bays.list.push(Bay {
                            axis,
                            left,
                            right,
                            start,
                            end,
                            reach,
                            low,
                            high,
                        })
                };
                // What stands between the edges cuts the bay into the
                // intervals left over.
                for cut in cuts.as_slice() {
                    if cut.y0 >= to || from >= to {
                        break;
                    }
                    *work += 1;
                    if cut.x0 < end && cut.x1 > start {
                        if !offer(from, cut.y0) {
                            return false;
                        }
                        from = from.max(cut.y1);
                    }
                }
                if !offer(from, to) || *work > MAX_WORK {
                    return false;
                }
            }
            bays.of_left[axis as usize][left].1 = bays.list.len;
        }
        true
    }
}

impl Bays {
    /// One that carries on a row already begun comes first, so that both read as
    /// one. Then a row of dimensions says more than a single one, and a wide
    /// choice of tracks leaves the most air. Every link passes a window, so no chain
    /// comes back to where it began. Stops early once the work is too much.
    fn best_chain(&self, most: usize, begun: &[Dimension], work: &mut u32) -> Option<Chain> {
        let mut best: Option<Chain> = None;
        let bays = self.list.as_slice();
        for (index, first) in bays.iter().enumerate() {
            *work += 1;
            if *work > MAX_WORK {
                break;
            }
            let mut chain = Chain {
                bays: List::new(0),
                low: first.low,
                high: first.high,
                row: None,
            };
            chain.bays.push(index);
            let mut last = first;
            while chain.bays.len < most {
                let (begin, end) = self.of_left[last.axis as usize][last.right];
                let mut next = None;
                let mut widest = 0;
                for (index, bay) in bays.iter().enumerate().take(end).skip(begin) {
                    *work += 1;
                    let shared = chain.high.min(bay.high) - chain.low.max(bay.low);
                    if shared >= widest {
                        widest = shared;
                        next = Some((index, bay));
                    }
                }
                let Some((index, next)) = next else { break };
                chain.low = chain.low.max(next.low);
                chain.high = chain.high.min(next.high);
                chain.bays.push(index);
                last = next;
            }
            for line in begun {
                *work += 1;
                if line.axis == first.axis
                    && (line.left == last.right || line.right == first.left)
                    && (chain.low..=chain.high).contains(&line.track)
                {
                    chain.row = Some(line.track);
                }
            }
            let score = |chain: &Chain| {
                let width = chain.high - chain.low;
                (chain.row.is_some(), chain.bays.len, width)
            };
            if best.as_ref().is_none_or(|best| score(&chain) > score(best)) {
                best = Some(chain);
            }
        }
        best
    }
}

fn digits(mut value: i32) -> i32 {
    let mut count = 1;
    while value >= 10 {
        value /= 10;
        count += 1;
    }
    count
}
