//! Finite flights. Each bird follows a short course to its new place, keeps
//! the speed it had when the flock turned, and beats its wings on the way.
//!
//! Where every bird is follows from the time alone, so a display may show any
//! moment of a flight, at any rate, and a turn begins just where they are.

use seeddesk_theme_kit::math::{clamp, clamp01, length2, lerp2, sin};

use seeddesk_theme_sdk::MAX_SANDBOX_WINDOWS;

use crate::layout::{self, Bounds, Point, Walls, BIRDS};

/// How long a flight takes.
pub const FLIGHT_MS: f32 = 2_920.0;
/// How often a turn may look whether something lies in a bird's way. Birds left
/// without fly straight and pass behind the windows, as they do when
/// there is no way around.
const MOST_LOOKS: u32 = 6_000;
/// The most buckets birds look for their neighbours in, across and down, and
/// how many make a row with an empty one at either end.
const NEAR: [usize; 2] = [64, 40];
const ROW: usize = NEAR[0] + 2;
const BUCKETS: usize = ROW * (NEAR[1] + 2);
const NOBODY: u8 = u8::MAX;

fn add([x, y]: Point, [u, v]: Point) -> Point {
    [x + u, y + v]
}

fn less([x, y]: Point, [u, v]: Point) -> Point {
    [x - u, y - v]
}

fn times([x, y]: Point, by: f32) -> Point {
    [x * by, y * by]
}

/// The length of the way from `a` to `b`, near enough to tell ways apart.
fn about(a: Point, b: Point) -> f32 {
    let (x, y) = ((b[0] - a[0]).abs(), (b[1] - a[1]).abs());
    x.max(y) + 0.4 * x.min(y)
}

/// The same way, but no farther than `most`.
fn limited(way: Point, most: f32) -> Point {
    let length = length2(way);
    if length > most {
        times(way, most / length)
    } else {
        way
    }
}

fn inside([x, y]: Point, bounds: Bounds, pad: f32) -> bool {
    x >= bounds[0] + pad && x <= bounds[2] - pad && y >= bounds[1] + pad && y <= bounds[3] - pad
}

/// Whether the way from `a` to `b`, which lies in one box with `wall`, meets it.
fn crosses(a: Point, b: Point, wall: Bounds) -> bool {
    let (mut enter, mut leave) = (0.0f32, 1.0f32);
    for axis in 0..2 {
        let way = b[axis] - a[axis];
        if way != 0.0 {
            let part = way.recip();
            let near = (wall[axis] - a[axis]) * part;
            let far = (wall[axis + 2] - a[axis]) * part;
            enter = enter.max(near.min(far));
            leave = leave.min(near.max(far));
        }
    }
    enter <= leave
}

/// Three legs with rounded turns between them, flown at one speed.
#[derive(Clone, Copy)]
struct Course {
    knots: [Point; 4],
    /// One over the part of the whole each leg takes.
    pace: [f32; 3],
    /// When the two turns are reached, and how long before and after them the
    /// way bends, all as parts of the whole.
    turns: [f32; 2],
    bend: f32,
}

impl Course {
    const NONE: Self = Self {
        knots: [[0.0; 2]; 4],
        pace: [0.0; 3],
        turns: [0.0; 2],
        bend: 0.0,
    };

    fn through(knots: [Point; 4], pad: f32) -> Self {
        let leg = |from: usize| length2(less(knots[from + 1], knots[from])).max(0.01);
        let (a, b, c) = (leg(0), leg(1), leg(2));
        let whole = a + b + c;
        Self {
            knots,
            pace: [whole / a, whole / b, whole / c],
            turns: [a / whole, (a + b) / whole],
            bend: (pad * 0.65).min(a.min(b).min(c) * 0.42) / whole,
        }
    }

    fn at(&self, part: f32) -> Point {
        let speed = |leg: usize| times(less(self.knots[leg + 1], self.knots[leg]), self.pace[leg]);
        for turn in 0..2 {
            let past = part - self.turns[turn];
            if past < self.bend {
                let corner = self.knots[turn + 1];
                if past <= -self.bend {
                    return add(corner, times(speed(turn), past));
                }
                // One speed gives way to the other evenly.
                let (enter, leave) = (self.bend - past, self.bend + past);
                let share = 0.25 / self.bend;
                let before = times(speed(turn), -enter * enter * share);
                let after = times(speed(turn + 1), leave * leave * share);
                return add(corner, add(before, after));
            }
        }
        add(self.knots[3], times(speed(2), part - 1.0))
    }
}

/// What the birds of one turn plan their ways by.
struct Planner<'a> {
    area: Bounds,
    /// The windows, larger by `pad` on every side.
    walls: &'a [Bounds],
    pad: f32,
    looks: u32,
}

impl Planner<'_> {
    /// Whether the way from `a` to `b` meets `wall`.
    fn meets(&mut self, a: Point, b: Point, wall: Bounds) -> bool {
        self.looks = self.looks.saturating_sub(1);
        if a[0].max(b[0]) < wall[0]
            || a[0].min(b[0]) > wall[2]
            || a[1].max(b[1]) < wall[1]
            || a[1].min(b[1]) > wall[3]
        {
            return false;
        }
        self.looks = self.looks.saturating_sub(1);
        crosses(a, b, wall)
    }

    fn blocked(&mut self, a: Point, b: Point) -> bool {
        // A window dragged across a bird hides it. It may leave that window,
        // only not pass below it again.
        self.walls
            .iter()
            .any(|&wall| self.meets(a, b, wall) && !inside(a, wall, 0.0))
    }

    fn clear(&mut self, knots: &[Point; 4]) -> bool {
        self.looks = self.looks.saturating_sub(4);
        self.looks > 0
            && inside(knots[1], self.area, self.pad)
            && inside(knots[2], self.area, self.pad)
            && !(0..3).any(|leg| self.blocked(knots[leg], knots[leg + 1]))
    }

    /// The bird's way from `a` to `b`: a wide curve if the sky is free, else
    /// around the windows, else straight on behind them.
    fn course(&mut self, a: Point, b: Point, seed: f32) -> Course {
        let way = less(b, a);
        let straight = [a, lerp2(a, b, 0.33), lerp2(a, b, 0.67), b];
        if self.looks == 0 {
            return Course::through(straight, self.pad);
        }
        let high = self.area[3] - self.area[1];
        let aside = times(limited([way[1], -way[0]], high * 0.44), 0.54 + seed * 0.34);
        for bend in [1.0, -0.72, 0.0] {
            let knots = [
                a,
                add(straight[1], times(aside, bend)),
                add(straight[2], times(aside, bend * 0.83)),
                b,
            ];
            if self.clear(&knots) {
                return Course::through(knots, self.pad * 3.0);
            }
        }
        let around = self.around(a, b, seed);
        Course::through(around.unwrap_or(straight), self.pad)
    }

    /// The shortest way along one side of everything between `a` and `b`.
    fn around(&mut self, a: Point, b: Point, seed: f32) -> Option<[Point; 4]> {
        let mut block: Option<Bounds> = None;
        for &wall in self.walls {
            if self.looks > 0 && self.meets(a, b, wall) {
                block = Some(block.map_or(wall, |all| {
                    [
                        all[0].min(wall[0]),
                        all[1].min(wall[1]),
                        all[2].max(wall[2]),
                        all[3].max(wall[3]),
                    ]
                }));
            }
        }
        let [left, top, right, bottom] = block?;
        for apart in [2.2 + seed * 2.0, 1.18] {
            let gap = self.pad * (apart - 1.0);
            let (x, y) = ([left - gap, right + gap], [top - gap, bottom + gap]);
            let mut best = None;
            let mut shortest = f32::MAX;
            // Along the top and bottom, and down the left and right side, in
            // the direction the bird flies.
            let back = [0, 1].map(|axis| usize::from(b[axis] < a[axis]));
            for side in 0..2 {
                for [p, q] in [
                    [[x[back[0]], y[side]], [x[1 - back[0]], y[side]]],
                    [[x[side], y[back[1]]], [x[side], y[1 - back[1]]]],
                ] {
                    let length = about(a, p) + about(p, q) + about(q, b);
                    let knots = [a, p, q, b];
                    if length < shortest && self.clear(&knots) {
                        shortest = length;
                        best = Some(knots);
                    }
                }
            }
            if best.is_some() {
                return best;
            }
        }
        None
    }
}

/// One bird's flight.
#[derive(Clone, Copy)]
struct Flight {
    course: Course,
    /// The speed it sets off with, per flight, and where its wings were.
    speed: Point,
    beat: f32,
    /// The part of the flight it waits before it sets off.
    wait: f32,
}

impl Flight {
    const NONE: Self = Self {
        course: Course::NONE,
        speed: [0.0; 2],
        beat: 0.0,
        wait: 0.0,
    };

    fn part(&self, time: f32) -> f32 {
        clamp01((time - self.wait) / (1.0 - self.wait))
    }

    fn at(&self, time: f32) -> Point {
        let part = self.part(time);
        let place = self.course.at(part * part * (3.0 - 2.0 * part));
        let left = 1.0 - time * 5.0;
        if left <= 0.0 {
            return place;
        }
        add(place, times(self.speed, time * left * left * left))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Bird {
    pub place: Point,
    /// From wings up at -1 to wings down at 1.
    pub beat: f32,
}

impl Bird {
    pub const NONE: Self = Self {
        place: [0.0; 2],
        beat: 0.0,
    };
}

/// Room for one flock's birds, shared by all of them.
pub struct Scratch {
    pub birds: [Bird; BIRDS],
    places: [Point; BIRDS],
    /// Where their courses have them, before they make room for each other.
    courses: [Point; BIRDS],
    pushes: [Point; BIRDS],
    newest: [u8; BUCKETS],
    older: [u8; BIRDS],
    buckets: [u16; BIRDS],
    walls: [Bounds; MAX_SANDBOX_WINDOWS],
}

impl Scratch {
    pub const NONE: Self = Self {
        birds: [Bird::NONE; BIRDS],
        places: [[0.0; 2]; BIRDS],
        courses: [[0.0; 2]; BIRDS],
        pushes: [[0.0; 2]; BIRDS],
        newest: [0; BUCKETS],
        older: [0; BIRDS],
        buckets: [0; BIRDS],
        walls: [[0.0; 4]; MAX_SANDBOX_WINDOWS],
    };
}

/// The flock of one display, at rest or on its way.
pub struct Flock {
    flights: [Flight; BIRDS],
    /// Milliseconds since the flock turned, while it flies.
    pub elapsed: f32,
    pub flying: bool,
}

impl Flock {
    pub const NONE: Self = Self {
        flights: [Flight::NONE; BIRDS],
        elapsed: 0.0,
        flying: false,
    };

    fn rest(&mut self, bird: usize, place: Point) {
        self.flights[bird].course.knots[3] = place;
    }

    /// Puts the flock in the sky, at rest. Where the windows leave no room it
    /// waits behind them.
    pub fn alight(&mut self, area: Bounds, walls: &Walls, pad: f32, room: &mut Scratch) {
        if !layout::settle(area, walls.as_slice(), pad, &mut room.places) {
            layout::settle(area, &[], pad, &mut room.places);
        }
        self.flying = false;
        for (bird, &place) in room.places.iter().enumerate() {
            self.rest(bird, place);
        }
    }

    pub fn advance(&mut self, elapsed_ms: f32) {
        if self.flying {
            self.elapsed += elapsed_ms;
            self.flying = self.elapsed < FLIGHT_MS;
        }
    }

    /// Finds the flock new places between `walls`, into `room`, and answers
    /// whether it has to [set off](Self::set_off) for them.
    pub fn choose(&mut self, area: Bounds, walls: &Walls, pad: f32, room: &mut Scratch) -> bool {
        self.pose(area, pad, room);
        let from: [Point; BIRDS] = core::array::from_fn(|bird| room.birds[bird].place);
        if !layout::settle(area, walls.as_slice(), pad, &mut room.places) {
            // No room in the sky: everybody stays where the windows hide them.
            self.flying = false;
            for (bird, &place) in from.iter().enumerate() {
                self.rest(bird, place);
            }
            return false;
        }
        layout::assign(area, &from, &mut room.places);
        // Those still in the air have to come down in the new ones.
        self.flying || room.places != from
    }

    /// Sends the flock from wherever it is by now to the places it chose.
    pub fn set_off(&mut self, area: Bounds, walls: &Walls, pad: f32, room: &mut Scratch) {
        self.pose(area, pad, room);
        let walls = walls.as_slice();
        for (wide, wall) in room.walls.iter_mut().zip(walls) {
            *wide = [wall[0] - pad, wall[1] - pad, wall[2] + pad, wall[3] + pad];
        }
        let mut planner = Planner {
            area,
            walls: &room.walls[..walls.len()],
            pad,
            looks: MOST_LOOKS,
        };
        let time = self.elapsed / FLIGHT_MS;
        for (bird, flight) in self.flights.iter_mut().enumerate() {
            let Bird { place, beat } = room.birds[bird];
            let seed = ((bird * 137) % 223) as f32 / 223.0;
            let speed = if self.flying {
                const MOMENT: f32 = 0.0005;
                let way = less(flight.at(time + MOMENT), room.courses[bird]);
                limited(times(way, MOMENT.recip()), pad * 28.0)
            } else {
                [0.0; 2]
            };
            let still = speed[0].abs() + speed[1].abs() < 0.01;
            *flight = Flight {
                course: planner.course(place, room.places[bird], seed),
                speed,
                beat,
                wait: if still { 0.18 * seed } else { 0.0 },
            };
        }
        self.elapsed = 0.0;
        self.flying = true;
    }

    /// Works out where every bird is now, into `room.birds`.
    pub fn pose(&self, area: Bounds, pad: f32, room: &mut Scratch) {
        if !self.flying {
            for (bird, flight) in room.birds.iter_mut().zip(&self.flights) {
                *bird = Bird {
                    place: flight.course.knots[3],
                    beat: 0.0,
                };
            }
            return;
        }
        let time = self.elapsed / FLIGHT_MS;
        // Birds make room for each other on their way, but not at its ends.
        let left = time * (1.0 - time);
        let give = 16.0 * left * left;
        // Buckets no smaller than birds keep apart, so that only those next to
        // each other matter.
        let size = [0, 1].map(|axis| {
            let least = (area[axis + 2] - area[axis]) / NEAR[axis] as f32;
            least.max(pad).recip()
        });
        room.newest.fill(NOBODY);
        room.pushes.fill([0.0; 2]);
        for (index, flight) in self.flights.iter().enumerate() {
            let place = flight.at(time);
            room.courses[index] = place;
            let part = flight.part(time);
            let air = (part * 7.0).min(1.0).min((1.0 - part) * 7.0);
            let settling = (1.0 - time * 7.0).max(0.0);
            room.birds[index] = Bird {
                place,
                beat: clamp(
                    sin(self.elapsed * 0.021 + index as f32 * 1.9) * air + flight.beat * settling,
                    -1.0,
                    1.0,
                ),
            };
            let [column, row] = [0, 1].map(|axis| {
                let at = (place[axis] - area[axis]) * size[axis];
                (at.max(0.0) as usize).min(NEAR[axis] - 1)
            });
            let bucket = (row + 1) * ROW + column + 1;
            room.older[index] = room.newest[bucket];
            room.newest[bucket] = index as u8;
            room.buckets[index] = bucket as u16;
        }
        for index in 0..BIRDS {
            let place = room.birds[index].place;
            let bucket = usize::from(room.buckets[index]);
            // The rest of its own bucket, and half of those around it: the
            // birds of the other half find this one.
            for mut next in [
                room.older[index],
                room.newest[bucket + 1],
                room.newest[bucket + ROW - 1],
                room.newest[bucket + ROW],
                room.newest[bucket + ROW + 1],
            ] {
                // Only the four newest of a bucket count.
                for _ in 0..4 {
                    if next == NOBODY {
                        break;
                    }
                    let other = usize::from(next);
                    let apart = less(place, room.birds[other].place);
                    let square = apart[0] * apart[0] + apart[1] * apart[1];
                    if square < pad * pad {
                        let length = length2(apart);
                        let push = times(apart, (pad - length) * 0.44 / length.max(0.1));
                        room.pushes[index] = add(room.pushes[index], push);
                        room.pushes[other] = less(room.pushes[other], push);
                    }
                    next = room.older[other];
                }
            }
        }
        for (bird, &push) in room.birds.iter_mut().zip(&room.pushes) {
            if push != [0.0; 2] {
                bird.place = add(bird.place, times(limited(push, pad * 0.42), give));
            }
        }
    }
}
