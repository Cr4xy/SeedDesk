//! One display's loom: the cloth that shows a braid, and how it comes to rest
//! after the braid changed.
//!
//! The cloth keeps in which lane each strand runs at every seam between two
//! crossings. A new braid is a new set of lanes to ease to, so a move that
//! interrupts another starts from what is on the screen.

use seeddesk_theme_kit::math::{clamp, lerp};
use seeddesk_theme_kit::motion::{Spring1D, Spring2D, SpringTuning};

use crate::word::{centre, Extent, Row, Warp, Word, LENGTH, STRANDS};

/// Seams of the cloth: both ends of every crossing's place, and one more place
/// at either side for what winds in or out of sight.
pub const SEAMS: usize = LENGTH + 3;
pub const PLACES: usize = SEAMS - 1;

const WEAVE: SpringTuning = SpringTuning::critical(1.6);
const RISE: SpringTuning = SpringTuning::critical(1.4);
const TRAIL: SpringTuning = SpringTuning::critical(5.0);

/// What counts as at rest: a share of a lane or of the way up, and pixels.
const STILL: f32 = 0.002;
const STILL_PIXELS: f32 = 0.1;

/// The strands' lanes at each seam, how wide each strand is from 0 to 1, and
/// how many lanes the loom holds.
#[derive(Clone, Copy)]
pub struct Cloth {
    pub lanes: [[f32; SEAMS]; STRANDS],
    pub width: [f32; STRANDS],
    pub rows: f32,
}

impl Cloth {
    const BARE: Self = Self {
        lanes: [[0.0; SEAMS]; STRANDS],
        width: [0.0; STRANDS],
        rows: 0.0,
    };

    fn of(word: &Word, count: usize) -> Self {
        let mut cloth = Self::BARE;
        cloth.rows = count as f32;
        for width in &mut cloth.width[..count] {
            *width = 1.0;
        }
        let mut order = word.start;
        for seam in 0..SEAMS {
            if let Some(step) = step_before(word, seam) {
                order.swap(step, step + 1);
            }
            for (lane, &strand) in order.iter().enumerate() {
                cloth.lanes[strand][seam] = lane as f32;
            }
        }
        cloth
    }

    fn between(&self, to: &Self, t: f32) -> Self {
        let mut cloth = *self;
        for (strand, to) in cloth.lanes.iter_mut().zip(&to.lanes) {
            for (lane, to) in strand.iter_mut().zip(to) {
                *lane = lerp(*lane, *to, t);
            }
        }
        for (width, to) in cloth.width.iter_mut().zip(&to.width) {
            *width = clamp(lerp(*width, *to, t), 0.0, 1.0);
        }
        cloth.rows = lerp(cloth.rows, to.rows, t);
        cloth
    }
}

/// The lane that exchanges with the next one in the place that ends at `seam`.
fn step_before(word: &Word, seam: usize) -> Option<usize> {
    let index = seam.checked_sub(2 + word.first())?;
    word.steps().get(index).map(|step| step.lane)
}

/// The strand on top at every place's crossing.
type Tops = [Option<u8>; PLACES];

fn tops(word: &Word) -> Tops {
    let mut tops = [None; PLACES];
    let mut order = word.start;
    for (top, step) in tops[1 + word.first()..].iter_mut().zip(word.steps()) {
        let over = step.lane + usize::from(!step.first_over);
        *top = Some(order[over] as u8);
        order.swap(step.lane, step.lane + 1);
    }
    tops
}

#[derive(Clone, Copy)]
pub struct Loom {
    /// The display it stands on, or none while it stands nowhere.
    pub display: Option<Extent>,
    warp: Option<Warp>,
    /// The braid the cloth eases to.
    word: Word,
    count: usize,
    from: Cloth,
    to: Cloth,
    /// How many places `from` lies to the right of where it goes.
    slide: f32,
    pub tops: Tops,
    weave: Spring1D,
    /// How far the loom has risen into sight, from 0 to 1.
    pub rise: Spring1D,
    /// Where each strand's bobbin hangs, in the session's coordinates.
    pub bobbins: [Spring2D; STRANDS],
    pub settled: bool,
}

impl Loom {
    pub const NOWHERE: Self = Self {
        display: None,
        warp: None,
        word: Word::STRAIGHT,
        count: 0,
        from: Cloth::BARE,
        to: Cloth::BARE,
        slide: 0.0,
        tops: [None; PLACES],
        weave: Spring1D::at(1.0),
        rise: Spring1D::at(0.0),
        bobbins: [Spring2D::at([0.0; 2]); STRANDS],
        settled: true,
    };

    pub fn on(display: Extent) -> Self {
        Self {
            display: Some(display),
            ..Self::NOWHERE
        }
    }

    /// Whether a window belongs to this loom's display.
    fn hosts(&self, extent: Extent) -> bool {
        let Some([x, y, width, height]) = self.display.map(|side| side.map(f64::from)) else {
            return false;
        };
        let [cx, cy] = centre(extent);
        let [_, _, w, h] = extent;
        w > 0.0 && h > 0.0 && cx >= x && cx < x + width && cy >= y && cy < y + height
    }

    /// What was woven no longer follows from what the windows did.
    pub fn lose_thread(&mut self) {
        self.warp = None;
    }

    /// Lets go of a braid the window `id` took part in.
    pub fn replaced(&mut self, id: u64) {
        if self.holds(id) {
            self.warp = None;
        }
    }

    pub fn holds(&self, id: u64) -> bool {
        self.warp.is_some_and(|warp| warp.holds(id))
    }

    /// The windows in `moves` moved at one moment, while the others stood
    /// still.
    pub fn moved(&mut self, moves: &[Row]) {
        let Some(mut warp) = self.warp else {
            return;
        };
        let mut rows = [Row::default(); STRANDS];
        let count = warp.rows().len();
        rows[..count].copy_from_slice(warp.rows());
        let rows = &mut rows[..count];
        for row in rows.iter_mut() {
            if let Some(moved) = moves.iter().find(|moved| moved.id == row.id) {
                *row = *moved;
            }
        }
        let stay = rows.iter().all(|row| self.hosts(row.extent));
        self.warp = (stay && warp.follow(rows).is_some()).then_some(warp);
    }

    /// Takes in where every window is by now.
    pub fn observe(&mut self, windows: &[Row]) {
        if self.display.is_none() {
            return;
        }
        // One more than fits tells that there are too many.
        let mut rows = [Row::default(); STRANDS + 1];
        let mut count = 0;
        let hosted = windows.iter().filter(|row| self.hosts(row.extent));
        for (slot, row) in rows.iter_mut().zip(hosted) {
            *slot = *row;
            count += 1;
        }
        let rows = &rows[..count];
        let followed = self
            .warp
            .as_mut()
            .is_some_and(|warp| warp.follow(rows).is_some());
        if !followed {
            self.warp = Warp::thread(rows);
        }
        self.aim(followed);
    }

    /// Sets the cloth and the bobbins off to where the braid has them.
    fn aim(&mut self, followed: bool) {
        let Some(warp) = self.warp else {
            self.rise.target = 0.0;
            self.settled &= self.rise.value == 0.0;
            return;
        };
        self.rise.target = 1.0;
        let hidden = self.rise.value == 0.0;
        let word = warp.word;
        let count = warp.rows().len();
        if hidden {
            self.word = word;
            self.count = count;
            self.to = Cloth::of(&word, count);
            self.rest();
        } else if word != self.word || count != self.count {
            self.reweave(word, count, followed);
        }
        for (&strand, row) in word.end.iter().zip(warp.rows()) {
            let [x, y, width, height] = row.extent;
            let hangs = [x + width * 0.5, y + height];
            let bobbin = &mut self.bobbins[strand];
            if hidden || self.from.width[strand] == 0.0 {
                *bobbin = Spring2D::at(hangs);
            } else {
                bobbin.set_target(hangs);
            }
        }
        self.settled = false;
    }

    fn reweave(&mut self, word: Word, count: usize, followed: bool) {
        // The crossings lie in the loom's middle, so another one moves those
        // before it by a place. They glide there as they are.
        let shift = if followed {
            let wound = word.wound.wrapping_sub(self.word.wound) as i32;
            word.first() as i32 - self.word.first() as i32 - wound
        } else {
            0
        };
        let now = self.cloth();
        let slide = self.slide() - shift as f32;
        let (mut from, mut old) = (now, self.tops);
        for (strand, now) in from.lanes.iter_mut().zip(&now.lanes) {
            for (seam, lane) in strand.iter_mut().enumerate() {
                let at = (seam as i32 - shift).clamp(0, SEAMS as i32 - 1);
                *lane = now[at as usize];
            }
        }
        for (place, top) in old.iter_mut().enumerate() {
            *top = usize::try_from(place as i32 - shift)
                .ok()
                .and_then(|at| self.tops.get(at).copied().flatten());
        }
        self.word = word;
        self.count = count;
        self.to = Cloth::of(&word, count);
        // What winds out on the left stays crossed until it is gone.
        for (to, from) in self.to.lanes.iter_mut().zip(&from.lanes) {
            if shift < 0 {
                to[0] = from[0];
            }
        }
        self.tops = tops(&word);
        for (top, old) in self.tops.iter_mut().zip(old) {
            *top = top.or(old);
        }
        self.from = from;
        self.slide = clamp(slide, -1.0, 1.0);
        self.weave = Spring1D {
            value: 0.0,
            velocity: 0.0,
            target: 1.0,
        };
    }

    fn rest(&mut self) {
        // What wound out is gone.
        for strand in &mut self.to.lanes {
            strand[0] = strand[1];
        }
        self.from = self.to;
        self.slide = 0.0;
        self.tops = tops(&self.word);
        self.weave = Spring1D::at(1.0);
    }

    /// The cloth as it is right now.
    pub fn cloth(&self) -> Cloth {
        self.from.between(&self.to, self.weave.value)
    }

    /// How many places to the right the cloth still lies.
    pub fn slide(&self) -> f32 {
        self.slide * (1.0 - self.weave.value)
    }

    /// Moves on by `dt` milliseconds; once nothing moves, `settled` says so.
    pub fn ease(&mut self, dt: f32) {
        if self.settled {
            return;
        }
        self.weave.step(WEAVE, dt);
        self.rise.step(RISE, dt);
        let mut settled = self.rise.settle(STILL);
        if self.weave.settle(STILL) {
            self.rest();
        } else {
            settled = false;
        }
        for bobbin in &mut self.bobbins {
            bobbin.step(TRAIL, dt);
            settled &= bobbin.settle(STILL_PIXELS);
        }
        self.settled = settled;
    }
}
