//! Incremental, frame-resumable complex-plane search executing one small step per call so plotting
//! never stalls; rational functions count numerator/denominator apart and subdivide cells until
//! roots resolve or hit precision limits.

use std::cell::RefCell;
use std::f64::consts::{PI, TAU};

use super::plan::{self, Plan, Population, Rectangle, Refused, Scratch};
use super::{Found, Newton, Polished, HALVINGS, MOST, OFFSET, SHORT_TURN};
use crate::complex::Complex;
use crate::eval::Angle;
use crate::expr::Expr;

/// One location found, with a name that stays its own for as long as the
/// search lasts, wherever later ones are put beside it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Located {
    pub id: u32,
    pub found: Found,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsettled {
    /// Locations too close together to be told apart, or to tell from a
    /// point where the line has no value, at the precision there is.
    Precision,
    /// Parts of the view where the line's value could not be worked out.
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    /// Done. What was found is what the search found, not a promise that
    /// nothing else is there.
    ApproximateDone,
    Limited64,
    Unresolved {
        reason: Unsettled,
        affected: u32,
    },
    /// This computer could not hold the search.
    Unavailable,
}

#[derive(Debug)]
struct Grid {
    low: (f64, f64),
    high: (f64, f64),
    columns: usize,
    rows: usize,
    width: f64,
    height: f64,
    /// How large a cell is: what a location is told apart at a billionth of.
    scale: f64,
}

impl Grid {
    fn node(&self, column: usize, row: usize) -> Complex {
        Complex::new(
            self.low.0 + (column as f64 + OFFSET.0 - 1.0) * self.width,
            self.low.1 + (row as f64 + OFFSET.1 - 1.0) * self.height,
        )
    }

    fn vertices(&self) -> usize {
        (self.columns + 1) * (self.rows + 1)
    }

    fn rightwards(&self) -> usize {
        (self.rows + 1) * self.columns
    }

    fn edges(&self) -> usize {
        self.rightwards() + self.rows * (self.columns + 1)
    }

    fn cells(&self) -> usize {
        self.columns * self.rows
    }

    fn cell(&self, column: usize, row: usize) -> Rectangle {
        let low = self.node(column, row);
        let high = self.node(column + 1, row + 1);
        Rectangle {
            low: (low.re, low.im),
            high: (high.re, high.im),
        }
    }

    fn owner(&self, at: Complex) -> Option<Rectangle> {
        let column = ((at.re - self.low.0) / self.width + 1.0 - OFFSET.0).floor();
        let row = ((at.im - self.low.1) / self.height + 1.0 - OFFSET.1).floor();
        let within = |index: f64, count: usize| (0.0..count as f64).contains(&index);
        if !(within(column, self.columns) && within(row, self.rows)) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let cell = self.cell(column as usize, row as usize);
        cell.holds(at).then_some(cell)
    }

    fn in_view(&self, at: Complex) -> bool {
        (self.low.0..=self.high.0).contains(&at.re) && (self.low.1..=self.high.1).contains(&at.im)
    }
}

#[derive(Debug)]
enum Route {
    Rational {
        /// Single-element Vec for fallible allocation without inflating Route::General.
        plan: Vec<Plan>,
        scratch: RefCell<Scratch>,
    },
    General,
}

impl Route {
    fn rational(&self) -> Option<(&Plan, &RefCell<Scratch>)> {
        match self {
            Self::Rational { plan, scratch } => Some((&plan[0], scratch)),
            Self::General => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Vertices(usize),
    Edges(usize),
    Cells(usize),
    Finished,
}

/// A rectangle holding `mass` zeros of one population's basis, counted
/// with their multiplicity.
#[derive(Clone, Copy, Debug)]
struct Cell {
    rect: Rectangle,
    mass: u32,
    side: usize,
    /// Whether this is a cell of the first grid, so a seed may discover a
    /// location owned by a different cell of that grid.
    initial: bool,
    /// How far the basis turns along each of its edges — bottom, right, top
    /// and left, the bottom and top rightwards and the sides upwards — once
    /// they are bounded away from nought: a half reuses its parent's.
    edges: Option<[f64; 4]>,
    phase: Phase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Starts(usize),
    Judge,
    /// At the smallest cell, its middle has been checked as what stands for
    /// what it counts.
    Represented,
    Cuts(usize),
}

#[derive(Clone, Copy, Debug)]
struct Piece {
    from: Complex,
    to: Complex,
    at_from: [Option<f64>; 2],
    at_to: [Option<f64>; 2],
    need: [bool; 2],
    halvings: u32,
}

#[derive(Debug)]
struct Walk {
    pieces: Vec<Piece>,
    totals: [Option<f64>; 2],
}

#[derive(Clone, Copy, Debug)]
struct Guarded {
    from: Complex,
    to: Complex,
    at_from: f64,
    at_to: f64,
    halvings: u32,
}

/// Subdivides the top cell into 7 segments across its longer side (4 split halves of the crossed
/// sides, the cut, and 2 unsplit sides reused when already bounded).
#[derive(Debug)]
struct Trial {
    cut: f64,
    across: bool,
    turns: [Option<f64>; 7],
    index: usize,
    pieces: Vec<Guarded>,
    sum: f64,
}

impl Trial {
    /// The next edge follows from the cell and cut. The cell stays on top
    /// of the stack throughout the trial, so its seven pairs of endpoints
    /// need not be carried between steps as well.
    fn endpoints(&self, rect: Rectangle) -> (Complex, Complex) {
        let (x0, y0, x1, y1) = (rect.low.0, rect.low.1, rect.high.0, rect.high.1);
        let cut = self.cut;
        let (from, to) = match (self.across, self.index) {
            (true, 0) => ((x0, y0), (cut, y0)),
            (true, 1) => ((cut, y0), (x1, y0)),
            (true, 2) => ((x0, y1), (cut, y1)),
            (true, 3) => ((cut, y1), (x1, y1)),
            (true, 4) => ((cut, y0), (cut, y1)),
            (true, 5) => ((x1, y0), (x1, y1)),
            (true, 6) => ((x0, y0), (x0, y1)),
            (false, 0) => ((x0, y0), (x0, cut)),
            (false, 1) => ((x0, cut), (x0, y1)),
            (false, 2) => ((x1, y0), (x1, cut)),
            (false, 3) => ((x1, cut), (x1, y1)),
            (false, 4) => ((x0, cut), (x1, cut)),
            (false, 5) => ((x0, y0), (x1, y0)),
            (false, 6) => ((x0, y1), (x1, y1)),
            _ => unreachable!("a trial has seven edges"),
        };
        (Complex::new(from.0, from.1), Complex::new(to.0, to.1))
    }
}

type Halves = [(Rectangle, u32, [f64; 4]); 2];

/// A location Newton's method settled at, being checked against the line
/// itself.
#[derive(Clone, Copy, Debug)]
struct Check {
    at: Complex,
    owner: Rectangle,
    side: usize,
    reach: f64,
    newton: Newton,
}

#[derive(Debug)]
struct General {
    middle: Complex,
    starts: Vec<Complex>,
    next: usize,
    pole: bool,
}

#[derive(Debug)]
enum Task {
    Edge(Walk),
    /// Newton's method on the top cell's basis, from one of its starts.
    Seed(Newton),
    Check(Check),
    /// Newton's method on the line settled here: the line must still have a
    /// value all round it.
    Confirm(Check, Complex),
    Trial(Trial),
    /// Newton's method on a line searched as a whole, or its reciprocal.
    General(Newton),
}

#[derive(Debug)]
pub struct DomainSearch {
    route: Route,
    grid: Grid,
    stage: Stage,
    task: Option<Task>,
    phases: Vec<[Option<f64>; 2]>,
    turns: Vec<[Option<f64>; 2]>,
    cells: Vec<Cell>,
    general: Option<General>,
    located: Vec<Located>,
    holes: Vec<(Complex, usize)>,
    next_id: u32,
    limited: bool,
    non_isolated: bool,
    unavailable: bool,
    unsettled: Option<Unsettled>,
    affected: u32,
}

impl DomainSearch {
    /// A search of the line `left − right` between `low` and `high`, two
    /// corners of a rectangle, in cells `across` by `up` of them.
    pub fn new(
        statement: Option<(&Expr, Option<&Expr>)>,
        angle: Angle,
        low: (f64, f64),
        high: (f64, f64),
        cells: (usize, usize),
    ) -> Self {
        let (route, room) = match statement.map(|(left, right)| plan::plan(left, right, angle)) {
            Some(Ok(plan)) => {
                let mut owned = Vec::new();
                if owned.try_reserve_exact(1).is_err() {
                    (Route::General, false)
                } else {
                    owned.push(plan);
                    (
                        Route::Rational {
                            plan: owned,
                            scratch: RefCell::default(),
                        },
                        true,
                    )
                }
            }
            Some(Err(Refused::Memory)) => (Route::General, false),
            Some(Err(Refused::NotRational)) | None => (Route::General, true),
        };
        let mut search = Self::with(route, low, high, cells);
        if !room {
            search.give_up();
        }
        search
    }

    /// A search of any function of the plane, by the turning of its value
    /// alone.
    #[cfg(test)]
    pub fn general(low: (f64, f64), high: (f64, f64), cells: (usize, usize)) -> Self {
        Self::with(Route::General, low, high, cells)
    }

    fn with(route: Route, low: (f64, f64), high: (f64, f64), (across, up): (usize, usize)) -> Self {
        let width = (high.0 - low.0) / across as f64;
        let height = (high.1 - low.1) / up as f64;
        let mut search = Self {
            route,
            // One cell more each way than the rectangle has, since the grid
            // is set off by a fraction of one.
            grid: Grid {
                low,
                high,
                columns: across + 1,
                rows: up + 1,
                width,
                height,
                scale: width.max(height),
            },
            stage: Stage::Vertices(0),
            task: None,
            phases: Vec::new(),
            turns: Vec::new(),
            cells: Vec::new(),
            general: None,
            located: Vec::new(),
            holes: Vec::new(),
            next_id: 0,
            limited: false,
            non_isolated: false,
            unavailable: false,
            unsettled: None,
            affected: 0,
        };
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
            search.unsettle(Unsettled::Invalid, 1);
            search.stage = Stage::Finished;
            return search;
        }
        if let Some((plan, _)) = search.route.rational() {
            if plan.populations[0] == Population::Zero {
                search.non_isolated = true;
                search.stage = Stage::Finished;
                return search;
            }
        }
        let vertices = search.grid.vertices();
        let edges = search.grid.edges();
        if search.phases.try_reserve_exact(vertices).is_err()
            || search.turns.try_reserve_exact(edges).is_err()
        {
            search.give_up();
        }
        search
    }

    fn give_up(&mut self) {
        self.unavailable = true;
        self.finish();
    }

    fn finish(&mut self) {
        self.stage = Stage::Finished;
        self.task = None;
        self.general = None;
        // Nothing of the search is needed once it is done.
        self.phases = Vec::new();
        self.turns = Vec::new();
        self.cells = Vec::new();
    }

    /// Advances the search by small O(1) steps while `permit()` holds, always executing at least
    /// one step so every frame slice makes progress; returns true when finished.
    pub fn advance(
        &mut self,
        f: &dyn Fn(Complex) -> Complex,
        permit: &mut dyn FnMut() -> bool,
    ) -> bool {
        loop {
            if self.stage == Stage::Finished {
                return true;
            }
            self.step(f);
            if self.stage == Stage::Finished {
                self.finish();
                return true;
            }
            if !permit() {
                return false;
            }
        }
    }

    /// Everything found in the rectangle so far: left to right, and bottom
    /// to top where two are as far left as each other but for rounding.
    pub fn found(&self) -> Vec<Located> {
        let mut found: Vec<Located> = self
            .located
            .iter()
            .filter(|one| self.grid.in_view(one.found.at))
            .copied()
            .collect();
        let scale = self.grid.scale;
        let column = |one: &Located| (one.found.at.re / (1e-9 * scale)).round();
        found.sort_by(|a, b| {
            column(a)
                .total_cmp(&column(b))
                .then(a.found.at.im.total_cmp(&b.found.at.im))
        });
        found
    }

    pub fn outcome(&self) -> Outcome {
        if self.unavailable {
            Outcome::Unavailable
        } else if self.stage != Stage::Finished {
            Outcome::Pending
        } else if self.limited {
            Outcome::Limited64
        } else if let Some(reason) = self.unsettled {
            Outcome::Unresolved {
                reason,
                affected: self.affected,
            }
        } else {
            Outcome::ApproximateDone
        }
    }

    /// Whether the line is nought wherever it has a value, so that its
    /// zeros are not points at all.
    pub fn non_isolated(&self) -> bool {
        self.non_isolated
    }

    fn unsettle(&mut self, reason: Unsettled, affected: u32) {
        self.unsettled = Some(match (self.unsettled, reason) {
            (Some(Unsettled::Invalid), _) | (_, Unsettled::Invalid) => Unsettled::Invalid,
            _ => Unsettled::Precision,
        });
        self.affected = self.affected.saturating_add(affected.max(1));
    }

    fn step(&mut self, f: &dyn Fn(Complex) -> Complex) {
        if let Some(task) = self.task.take() {
            self.carry_on(task, f);
            return;
        }
        match self.stage {
            Stage::Vertices(index) if index == self.grid.vertices() => {
                self.stage = Stage::Edges(0);
            }
            Stage::Vertices(index) => {
                let columns = self.grid.columns + 1;
                let at = self.grid.node(index % columns, index / columns);
                let phases = self.phases_at(at, f);
                self.phases.push(phases);
                self.stage = Stage::Vertices(index + 1);
            }
            Stage::Edges(index) if index == self.grid.edges() => {
                self.stage = Stage::Cells(0);
            }
            Stage::Edges(index) => {
                let columns = self.grid.columns;
                let (from, to) = if index < self.grid.rightwards() {
                    let (column, row) = (index % columns, index / columns);
                    ((column, row), (column + 1, row))
                } else {
                    let index = index - self.grid.rightwards();
                    let (column, row) = (index % (columns + 1), index / (columns + 1));
                    ((column, row), (column, row + 1))
                };
                let vertex = |(column, row): (usize, usize)| row * (columns + 1) + column;
                let need = self.needed();
                let walk = Walk {
                    pieces: vec![Piece {
                        from: self.grid.node(from.0, from.1),
                        to: self.grid.node(to.0, to.1),
                        at_from: self.phases[vertex(from)],
                        at_to: self.phases[vertex(to)],
                        need,
                        halvings: HALVINGS,
                    }],
                    totals: need.map(|need| need.then_some(0.0)),
                };
                self.carry_on(Task::Edge(walk), f);
            }
            Stage::Cells(index) => {
                if !self.cells.is_empty() {
                    self.work_on(f);
                } else if self.general.is_some() {
                    self.general_next();
                } else if index == self.grid.cells() {
                    self.stage = Stage::Finished;
                } else {
                    self.admit(index);
                    self.stage = Stage::Cells(index + 1);
                }
            }
            Stage::Finished => {}
        }
    }

    fn carry_on(&mut self, task: Task, f: &dyn Fn(Complex) -> Complex) {
        let scale = self.grid.scale;
        match task {
            Task::Edge(mut walk) => {
                self.walk(&mut walk, f);
                if walk.pieces.is_empty() {
                    self.turns.push(walk.totals);
                    if let Stage::Edges(index) = self.stage {
                        self.stage = Stage::Edges(index + 1);
                    }
                } else {
                    self.task = Some(Task::Edge(walk));
                }
            }
            Task::Seed(mut newton) => {
                let polished = {
                    let Some((plan, scratch)) = self.route.rational() else {
                        return;
                    };
                    let Some(side) = self.cells.last().map(|cell| cell.side) else {
                        return;
                    };
                    let basis = |z: Complex| plan.basis(side, z, &mut scratch.borrow_mut());
                    newton.step(&basis, scale)
                };
                match polished {
                    Polished::Going => self.task = Some(Task::Seed(newton)),
                    Polished::Settled(at) => self.seeded(at, f),
                    Polished::Failed => {}
                }
            }
            Task::Check(mut check) => {
                let polished = if check.side == 1 {
                    // A pole is where the line has no value at all: its
                    // reciprocal is taken to be nought only where the line
                    // has no value, the limit its values beside it approach.
                    let towards = |z: Complex| {
                        let value = f(z);
                        if finite(value) {
                            Complex::ONE.divided_by(value)
                        } else {
                            Complex::ZERO
                        }
                    };
                    check.newton.step(&towards, scale)
                } else {
                    check.newton.step(f, scale)
                };
                match polished {
                    Polished::Going => self.task = Some(Task::Check(check)),
                    Polished::Settled(settled) => {
                        self.task = Some(Task::Confirm(check, settled));
                    }
                    Polished::Failed => {}
                }
            }
            Task::Confirm(check, settled) => self.checked(&check, settled, f),
            Task::Trial(mut trial) => match self.try_cut(&mut trial) {
                None => self.task = Some(Task::Trial(trial)),
                Some(halves) => self.cut(halves),
            },
            Task::General(mut newton) => {
                let Some(general) = &self.general else {
                    return;
                };
                let reciprocal = |z: Complex| Complex::ONE.divided_by(f(z));
                let polished = if general.pole {
                    newton.step(&reciprocal, scale)
                } else {
                    newton.step(f, scale)
                };
                match polished {
                    Polished::Going => self.task = Some(Task::General(newton)),
                    Polished::Settled(at) => self.general_found(at),
                    Polished::Failed => {}
                }
            }
        }
    }

    fn needed(&self) -> [bool; 2] {
        match self.route.rational() {
            Some((plan, _)) => {
                [0, 1].map(|side| matches!(plan.populations[side], Population::Search { .. }))
            }
            None => [true, false],
        }
    }

    fn phases_at(&self, at: Complex, f: &dyn Fn(Complex) -> Complex) -> [Option<f64>; 2] {
        match self.route.rational() {
            Some((plan, scratch)) => plan
                .bases(at, &mut scratch.borrow_mut())
                .map(|value| value.and_then(phase)),
            None => [phase(f(at)), None],
        }
    }

    /// Walks one grid-edge piece for needed populations, halving when phase turns exceed SHORT_TURN
    /// or interval bounds allow hidden turns; at HALVINGS limit, initial-grid edges keep sampled
    /// counts while child edges require interval exclusion.
    fn walk(&self, walk: &mut Walk, f: &dyn Fn(Complex) -> Complex) {
        let Some(piece) = walk.pieces.pop() else {
            return;
        };
        let rational = self.route.rational();
        let clear = rational.map(|(plan, scratch)| {
            let over = Rectangle {
                low: (
                    piece.from.re.min(piece.to.re),
                    piece.from.im.min(piece.to.im),
                ),
                high: (
                    piece.from.re.max(piece.to.re),
                    piece.from.im.max(piece.to.im),
                ),
            };
            let need = [0, 1].map(|side| piece.need[side] && walk.totals[side].is_some());
            plan.bases_over(need, over, &mut scratch.borrow_mut())
                .map(|bounds| bounds.is_some_and(|bounds| bounds.excludes_zero()))
        });
        let mut halve = [false, false];
        for side in [0, 1] {
            if !piece.need[side] {
                continue;
            }
            let Some(total) = walk.totals[side] else {
                continue;
            };
            let (Some(a), Some(b)) = (piece.at_from[side], piece.at_to[side]) else {
                walk.totals[side] = None;
                continue;
            };
            let turn = (b - a + PI).rem_euclid(TAU) - PI;
            if turn.abs() <= SHORT_TURN && clear.is_none_or(|clear| clear[side]) {
                walk.totals[side] = Some(total + turn);
            } else if piece.halvings == 0 {
                // Initial edges fall back to sampled turn at max depth; try_cut requires strict
                // interval exclusion.
                walk.totals[side] = (turn.abs() <= 2.0 * SHORT_TURN).then_some(total + turn);
            } else {
                halve[side] = true;
            }
        }
        if halve.iter().any(|halve| *halve) {
            let middle = Complex::new(
                (piece.from.re + piece.to.re) / 2.0,
                (piece.from.im + piece.to.im) / 2.0,
            );
            let at_middle = self.phases_at(middle, f);
            let halves = [
                Piece {
                    from: middle,
                    at_from: at_middle,
                    need: halve,
                    halvings: piece.halvings - 1,
                    ..piece
                },
                Piece {
                    to: middle,
                    at_to: at_middle,
                    need: halve,
                    halvings: piece.halvings - 1,
                    ..piece
                },
            ];
            walk.pieces.extend(halves);
        }
    }

    fn count(&self, column: usize, row: usize, side: usize) -> Option<f64> {
        let columns = self.grid.columns;
        // Round the cell the way angles are measured: along its bottom, up
        // its right side, back along its top and down its left.
        let right = self.grid.rightwards();
        let bottom = self.turns[row * columns + column][side]?;
        let top = self.turns[(row + 1) * columns + column][side]?;
        let rightside = self.turns[right + row * (columns + 1) + column + 1][side]?;
        let left = self.turns[right + row * (columns + 1) + column][side]?;
        Some(bottom + rightside - top - left)
    }

    fn admit(&mut self, index: usize) {
        let (column, row) = (index % self.grid.columns, index / self.grid.columns);
        if matches!(self.route, Route::General) {
            self.general_cell(column, row);
            return;
        }
        let rect = self.grid.cell(column, row);
        for side in [1, 0] {
            if !self.needed()[side] {
                continue;
            }
            crate::work::checkpoint();
            let Some(total) = self.count(column, row, side) else {
                // An edge the value could not be followed along: the line has
                // a zero on it exactly, or no value there to turn.
                self.unsettle(Unsettled::Invalid, 1);
                continue;
            };
            let turns = (total / TAU).round();
            if (total - turns * TAU).abs() > 0.5 || turns < 0.0 {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let affected = turns.abs().min(f64::from(u32::MAX)) as u32;
                self.unsettle(Unsettled::Invalid, affected);
                continue;
            }
            if turns == 0.0 {
                continue;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let mass = turns.min(f64::from(u32::MAX)) as u32;
            self.cells.push(Cell {
                rect,
                mass,
                side,
                initial: true,
                edges: None,
                phase: Phase::Starts(0),
            });
        }
    }

    /// The search a line that is not a ratio of polynomials gets: the
    /// turning of its value alone, zeros less poles, and five starts at most.
    fn general_cell(&mut self, column: usize, row: usize) {
        let Some(total) = self.count(column, row, 0) else {
            return;
        };
        let turns = (total / TAU).round();
        if turns == 0.0 || (total - turns * TAU).abs() > 0.5 {
            return;
        }
        let (width, height) = (self.grid.width, self.grid.height);
        let corner = self.grid.node(column, row);
        let middle = Complex::new(corner.re + width / 2.0, corner.im + height / 2.0);
        self.general = Some(General {
            middle,
            starts: starts(middle, width, height, if turns.abs() > 1.0 { 2 } else { 1 }),
            next: 0,
            pole: turns < 0.0,
        });
    }

    fn general_next(&mut self) {
        let Some(general) = &mut self.general else {
            return;
        };
        if let Some(start) = general.starts.get(general.next) {
            self.task = Some(Task::General(Newton::from(*start)));
            general.next += 1;
        } else {
            self.general = None;
        }
    }

    fn general_found(&mut self, at: Complex) {
        let Some(general) = &self.general else {
            return;
        };
        let (width, height, scale) = (self.grid.width, self.grid.height, self.grid.scale);
        let (middle, pole) = (general.middle, general.pole);
        // Newton's method may run off to one another cell holds, which that
        // cell finds for itself.
        let nearby = (at.re - middle.re).abs() <= width && (at.im - middle.im).abs() <= height;
        let again = self
            .located
            .iter()
            .any(|other| other.found.at.minus(at).norm() <= 1e-9 * scale);
        if nearby && !again {
            self.publish(Found { at, pole });
            if self.located.len() >= MOST {
                self.limited = true;
                self.stage = Stage::Finished;
            }
        }
    }

    fn publish(&mut self, found: Found) {
        self.located.push(Located {
            id: self.next_id,
            found,
        });
        self.next_id = self.next_id.wrapping_add(1);
    }

    fn work_on(&mut self, f: &dyn Fn(Complex) -> Complex) {
        let Some(&cell) = self.cells.last() else {
            return;
        };
        let set = |search: &mut Self, phase: Phase| {
            if let Some(top) = search.cells.last_mut() {
                top.phase = phase;
            }
        };
        match cell.phase {
            Phase::Starts(index) => {
                if index == 0 && self.credit(&cell) >= cell.mass {
                    self.cells.pop();
                    return;
                }
                let (width, height) = dimensions(cell.rect);
                let starts = starts(middle(cell.rect), width, height, cell.mass);
                if let Some(start) = starts.get(index) {
                    self.task = Some(Task::Seed(Newton::from(*start)));
                    set(self, Phase::Starts(index + 1));
                } else {
                    set(self, Phase::Judge);
                }
            }
            Phase::Judge => {
                let credit = self.credit(&cell);
                if credit >= cell.mass {
                    self.cells.pop();
                    return;
                }
                let tolerance = 1e-9 * self.grid.scale;
                if !(tolerance > 0.0 && tolerance.is_finite()) {
                    // Too small or too large a view to tell locations apart
                    // in at all.
                    self.cells.pop();
                    self.unsettle(Unsettled::Precision, cell.mass - credit);
                    return;
                }
                let (width, height) = dimensions(cell.rect);
                if width.hypot(height) > tolerance {
                    set(self, Phase::Cuts(0));
                } else if credit > 0 {
                    // As small as a location is told apart in: one found here
                    // stands for all the cell counts, as one location of
                    // that many-fold.
                    self.cells.pop();
                } else if cell.initial {
                    self.cells.pop();
                    self.unsettle(Unsettled::Precision, cell.mass);
                } else {
                    // Its middle may stand for what it counts, if it holds up
                    // as one.
                    set(self, Phase::Represented);
                    self.begin_check(middle(cell.rect), cell.rect, cell.side, f);
                }
            }
            Phase::Represented => {
                self.cells.pop();
                if self.credit(&cell) == 0 {
                    self.unsettle(Unsettled::Precision, cell.mass);
                }
            }
            Phase::Cuts(index) => {
                let cuts = cuts(cell.rect, cell.mass);
                if let Some(cut) = cuts.get(index) {
                    self.task = Some(Task::Trial(self.trial(&cell, *cut)));
                    set(self, Phase::Cuts(index + 1));
                } else {
                    // No line across the cell's middle could be cut without
                    // passing too near one of what it holds.
                    self.cells.pop();
                    let credit = self.credit(&cell);
                    self.unsettle(Unsettled::Precision, cell.mass - credit.min(cell.mass));
                }
            }
        }
    }

    /// How many of what a cell counts have been settled inside it.
    fn credit(&self, cell: &Cell) -> u32 {
        let pole = cell.side == 1;
        let found = self
            .located
            .iter()
            .filter(|one| one.found.pole == pole && cell.rect.holds(one.found.at))
            .count();
        let holes = self
            .holes
            .iter()
            .filter(|(at, side)| *side == cell.side && cell.rect.holds(*at))
            .count();
        u32::try_from(found + holes).unwrap_or(u32::MAX)
    }

    /// Newton's method on the top cell's basis settled at `at`: check what it
    /// is, in the cell that holds it.
    fn seeded(&mut self, at: Complex, f: &dyn Fn(Complex) -> Complex) {
        let Some(&cell) = self.cells.last() else {
            return;
        };
        let owner = if cell.rect.holds(at) {
            cell.rect
        } else if cell.initial {
            // Settled in another cell of the grid: kept, if it holds up there,
            // though it settles nothing this cell counts.
            match self.grid.owner(at) {
                Some(owner) => owner,
                None => return,
            }
        } else {
            return;
        };
        self.begin_check(at, owner, cell.side, f);
    }

    /// Verifies a basis zero inside `owner`: the opposite population and guards must exclude zero
    /// over `owner` (except guards matching the vanishing factor, which mark a hole for zeros or
    /// the pole itself), `f` must be defined around `at`, and Newton on `f` (or `1/f`) must
    /// converge nearby.
    fn begin_check(
        &mut self,
        at: Complex,
        owner: Rectangle,
        side: usize,
        f: &dyn Fn(Complex) -> Complex,
    ) {
        let Some((plan, scratch)) = self.route.rational() else {
            return;
        };
        let mut hole = false;
        {
            let mut scratch = scratch.borrow_mut();
            plan.check_over(owner, &mut scratch);
            let vanishes = |atom: u32| {
                plan.bounds(atom, &scratch)
                    .is_none_or(|bounds| !bounds.excludes_zero())
            };
            let atoms = |side: usize| match &plan.populations[side] {
                Population::Search { atoms, .. } => atoms.as_slice(),
                _ => &[][..],
            };
            if atoms(1 - side).iter().any(|atom| vanishes(*atom)) {
                return;
            }
            let own: Vec<u32> = atoms(side)
                .iter()
                .copied()
                .filter(|atom| vanishes(*atom))
                .collect();
            let undefined: Vec<u32> = plan
                .guards
                .iter()
                .copied()
                .filter(|atom| vanishes(*atom))
                .collect();
            if !undefined.is_empty() {
                // The line has no value somewhere here: only through the
                // very factor that vanishes here is that a hole for a zero,
                // or the pole itself for a pole.
                let shared = undefined.iter().all(|atom| atoms(side).contains(atom))
                    && own.iter().all(|atom| undefined.contains(atom));
                if !shared {
                    return;
                }
                hole = true;
            }
        }
        if hole && side == 0 {
            let tolerance = 1e-9 * self.grid.scale;
            if !self.holes.iter().any(|(other, other_side)| {
                *other_side == side && other.minus(at).norm() <= tolerance
            }) {
                self.holes.push((at, side));
            }
            return;
        }
        let (width, height) = dimensions(owner);
        let reach = (1e-6 * self.grid.scale).min(width / 2.0).min(height / 2.0);
        if !defined_round(at, reach, side, f) {
            return;
        }
        // A pole is where the line has no value at all, so Newton's method on
        // its reciprocal starts from beside it, not at it.
        let start = if side == 1 {
            Complex::new(at.re + reach, at.im + reach)
        } else {
            at
        };
        self.task = Some(Task::Check(Check {
            at,
            owner,
            side,
            reach,
            newton: Newton::from(start),
        }));
    }

    fn checked(&mut self, check: &Check, settled: Complex, f: &dyn Fn(Complex) -> Complex) {
        let scale = self.grid.scale;
        if settled.minus(check.at).norm() > 1e-6 * scale
            || !check.owner.holds(settled)
            || !defined_round(settled, check.reach, check.side, f)
        {
            return;
        }
        let pole = check.side == 1;
        let tolerance = 1e-9 * scale;
        // Keep check.at rather than settled: the square-free basis converges better than repeated
        // roots or reciprocals.
        let at = check.at;
        let again = self
            .located
            .iter()
            .any(|other| other.found.pole == pole && other.found.at.minus(at).norm() <= tolerance);
        if again {
            return;
        }
        self.publish(Found { at, pole });
        let shown = self
            .located
            .iter()
            .filter(|one| self.grid.in_view(one.found.at))
            .count();
        if shown >= MOST {
            self.limited = true;
            self.stage = Stage::Finished;
        }
    }

    fn trial(&self, cell: &Cell, cut: f64) -> Trial {
        let rect = cell.rect;
        let (width, height) = dimensions(rect);
        let across = width >= height;
        let known = if across {
            cell.edges.map(|[_, right, _, left]| (right, left))
        } else {
            cell.edges.map(|[bottom, _, top, _]| (bottom, top))
        };
        let mut turns = [None; 7];
        if let Some((first, second)) = known {
            turns[5] = Some(first);
            turns[6] = Some(second);
        }
        Trial {
            cut,
            across,
            turns,
            index: 0,
            pieces: Vec::new(),
            sum: 0.0,
        }
    }

    /// Advances one segment of a cut trial: returns `None` while unfinished, `Some(None)` if an
    /// edge fails bounds or counts don't conserve `cell.mass`, or `Some(Some(halves))`.
    fn try_cut(&self, trial: &mut Trial) -> Option<Option<Halves>> {
        let Some((plan, scratch)) = self.route.rational() else {
            return Some(None);
        };
        let Some(cell) = self.cells.last() else {
            return Some(None);
        };
        let side = cell.side;
        let mut scratch = scratch.borrow_mut();
        let phase_at = |at: Complex, scratch: &mut Scratch| phase(plan.basis(side, at, scratch));
        let Some(piece) = trial.pieces.pop() else {
            while trial.index < 7 && trial.turns[trial.index].is_some() {
                trial.index += 1;
            }
            if trial.index == 7 {
                return Some(self.halves(trial, cell));
            }
            let (from, to) = trial.endpoints(cell.rect);
            let (Some(at_from), Some(at_to)) =
                (phase_at(from, &mut scratch), phase_at(to, &mut scratch))
            else {
                return Some(None);
            };
            trial.sum = 0.0;
            trial.pieces.push(Guarded {
                from,
                to,
                at_from,
                at_to,
                halvings: HALVINGS,
            });
            return None;
        };
        // Zero-excluding box confines image to an open half-plane, making the wrapped endpoint
        // delta unique.
        let turn = (piece.at_to - piece.at_from + PI).rem_euclid(TAU) - PI;
        let over = Rectangle {
            low: (
                piece.from.re.min(piece.to.re),
                piece.from.im.min(piece.to.im),
            ),
            high: (
                piece.from.re.max(piece.to.re),
                piece.from.im.max(piece.to.im),
            ),
        };
        let short = if piece.halvings == 0 {
            2.0 * SHORT_TURN
        } else {
            SHORT_TURN
        };
        if turn.abs() <= short
            && plan
                .basis_over(side, over, &mut scratch)
                .is_some_and(|bounds| bounds.excludes_zero())
        {
            trial.sum += turn;
            if trial.pieces.is_empty() {
                trial.turns[trial.index] = Some(trial.sum);
            }
            return None;
        }
        if piece.halvings == 0 {
            return Some(None);
        }
        let middle = Complex::new(
            piece.from.re / 2.0 + piece.to.re / 2.0,
            piece.from.im / 2.0 + piece.to.im / 2.0,
        );
        let Some(at_middle) = phase_at(middle, &mut scratch) else {
            return Some(None);
        };
        trial.pieces.push(Guarded {
            from: middle,
            at_from: at_middle,
            halvings: piece.halvings - 1,
            ..piece
        });
        trial.pieces.push(Guarded {
            to: middle,
            at_to: at_middle,
            halvings: piece.halvings - 1,
            ..piece
        });
        None
    }

    fn halves(&self, trial: &Trial, cell: &Cell) -> Option<Halves> {
        let turns = trial.turns.map(|turn| turn.unwrap_or(f64::NAN));
        let (x0, y0, x1, y1) = (
            cell.rect.low.0,
            cell.rect.low.1,
            cell.rect.high.0,
            cell.rect.high.1,
        );
        let cut = trial.cut;
        // Each half's edges: bottom, right, top and left.
        let ([first, second], [lower, upper]) = if trial.across {
            (
                [
                    [turns[0], turns[4], turns[2], turns[6]],
                    [turns[1], turns[5], turns[3], turns[4]],
                ],
                [
                    Rectangle {
                        low: (x0, y0),
                        high: (cut, y1),
                    },
                    Rectangle {
                        low: (cut, y0),
                        high: (x1, y1),
                    },
                ],
            )
        } else {
            (
                [
                    [turns[5], turns[2], turns[4], turns[0]],
                    [turns[4], turns[3], turns[6], turns[1]],
                ],
                [
                    Rectangle {
                        low: (x0, y0),
                        high: (x1, cut),
                    },
                    Rectangle {
                        low: (x0, cut),
                        high: (x1, y1),
                    },
                ],
            )
        };
        let whole = |[bottom, right, top, left]: [f64; 4]| {
            let total = bottom + right - top - left;
            let turns = (total / TAU).round();
            if !total.is_finite()
                || (total - turns * TAU).abs() > 0.5
                || turns < 0.0
                || turns > f64::from(u32::MAX)
            {
                return None;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let count = turns as u32;
            Some(count)
        };
        let (counted_first, counted_second) = (whole(first)?, whole(second)?);
        (u64::from(counted_first) + u64::from(counted_second) == u64::from(cell.mass)).then_some([
            (lower, counted_first, first),
            (upper, counted_second, second),
        ])
    }

    /// A try at a cut finished: the cell gives way to the halves that hold
    /// any of what it counts, or stays to try its next cut.
    fn cut(&mut self, halves: Option<Halves>) {
        let Some(halves) = halves else {
            return;
        };
        let Some(cell) = self.cells.pop() else {
            return;
        };
        for (rect, mass, edges) in halves.into_iter().rev() {
            if mass > 0 {
                self.cells.push(Cell {
                    rect,
                    mass,
                    side: cell.side,
                    initial: false,
                    edges: Some(edges),
                    phase: Phase::Starts(0),
                });
            }
        }
    }
}

fn finite(value: Complex) -> bool {
    value.re.is_finite() && value.im.is_finite()
}

/// Whether the line has a value at four points round `at`, `reach` away: a
/// value that is a number for a zero, and for a pole both that and a
/// reciprocal that is.
fn defined_round(at: Complex, reach: f64, side: usize, f: &dyn Fn(Complex) -> Complex) -> bool {
    [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)]
        .iter()
        .all(|(right, upper)| {
            let value = f(Complex::new(at.re + right * reach, at.im + upper * reach));
            finite(value) && (side == 0 || finite(Complex::ONE.divided_by(value)))
        })
}

fn phase(value: Complex) -> Option<f64> {
    (finite(value) && (value.re != 0.0 || value.im != 0.0)).then(|| value.arg())
}

fn dimensions(rect: Rectangle) -> (f64, f64) {
    (rect.high.0 - rect.low.0, rect.high.1 - rect.low.1)
}

fn middle(rect: Rectangle) -> Complex {
    Complex::new(
        rect.low.0 / 2.0 + rect.high.0 / 2.0,
        rect.low.1 / 2.0 + rect.high.1 / 2.0,
    )
}

fn starts(middle: Complex, width: f64, height: f64, mass: u32) -> Vec<Complex> {
    let mut starts = vec![middle];
    if mass > 1 {
        for (right, upper) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            starts.push(Complex::new(
                middle.re + right * width / 4.0,
                middle.im + upper * height / 4.0,
            ));
        }
    }
    starts
}

/// Where a cell counting `mass` may be cut across its longer side: up to
/// one more line than it counts, nearest the middle first, each one a
/// distinct number that lies in the middle half of the side.
fn cuts(rect: Rectangle, mass: u32) -> Vec<f64> {
    let (width, height) = dimensions(rect);
    let (low, high) = if width >= height {
        (rect.low.0, rect.high.0)
    } else {
        (rect.low.1, rect.high.1)
    };
    let wanted = usize::try_from(mass)
        .unwrap_or(usize::MAX)
        .saturating_add(1);
    let quarter = low * 0.75 + high * 0.25;
    let three_quarters = low * 0.25 + high * 0.75;
    let step = 0.25 / (f64::from(mass) + 1.0);
    let mut lines: Vec<f64> = Vec::new();
    let mut offset = 0u32;
    while lines.len() < wanted && f64::from(offset) * step <= 0.25 {
        for sign in if offset == 0 {
            &[1.0][..]
        } else {
            &[1.0, -1.0][..]
        } {
            let fraction = 0.5 + sign * f64::from(offset) * step;
            let line = low * (1.0 - fraction) + high * fraction;
            if line > low
                && line < high
                && (quarter..=three_quarters).contains(&line)
                && !lines.contains(&line)
                && lines.len() < wanted
            {
                lines.push(line);
            }
        }
        offset += 1;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::{Cell, DomainSearch, Guarded, Phase, Rectangle, Trial, SHORT_TURN};
    use crate::complex::Complex;
    use crate::eval::Angle;
    use crate::test_support::{c, parse_stmt};

    /// Put one real polynomial edge at the actual child-edge decision.
    fn edge(input: &str, from: Complex, to: Complex, halvings: u32) -> (DomainSearch, Trial) {
        let statement = parse_stmt(input);
        let mut search = DomainSearch::new(
            Some((&statement.left, statement.right.as_ref())),
            Angle::Radians,
            (-2.0, -2.0),
            (2.0, 2.0),
            (1, 1),
        );
        let (plan, scratch) = search.route.rational().expect("a rational plan");
        let at_from =
            super::phase(plan.basis(0, from, &mut scratch.borrow_mut())).unwrap_or(f64::NAN);
        let at_to = super::phase(plan.basis(0, to, &mut scratch.borrow_mut())).unwrap_or(f64::NAN);
        search.cells.push(Cell {
            rect: Rectangle {
                low: (-2.0, -2.0),
                high: (2.0, 2.0),
            },
            mass: 1,
            side: 0,
            initial: false,
            edges: None,
            phase: Phase::Cuts(0),
        });
        let trial = Trial {
            cut: 0.0,
            across: true,
            turns: [None; 7],
            index: 0,
            pieces: vec![Guarded {
                from,
                to,
                at_from,
                at_to,
                halvings,
            }],
            sum: 0.0,
        };
        (search, trial)
    }

    #[test]
    fn a_proved_terminal_child_edge_uses_the_two_thirds_pi_ceiling() {
        // Re = 1 proves the real edge's half-plane. Supply adjacent captured
        // phases at the boundary so libm rounding does not choose the case.
        for direction in [-1.0, 1.0] {
            for (half_turn, accepted) in [
                (SHORT_TURN.next_down(), true),
                (SHORT_TURN, true),
                (SHORT_TURN.next_up(), false),
            ] {
                let height = direction * 3.0_f64.sqrt();
                let (search, mut trial) = edge("z", c(1.0, -height), c(1.0, height), 0);
                trial.pieces[0].at_from = -direction * half_turn;
                trial.pieces[0].at_to = direction * half_turn;
                let verdict = search.try_cut(&mut trial);
                if accepted {
                    assert!(verdict.is_none());
                    assert!(trial.pieces.is_empty(), "a proved edge is complete");
                    assert!(trial.turns[0].expect("the accepted turn").abs() > SHORT_TURN);
                } else {
                    assert!(matches!(verdict, Some(None)));
                    assert!(trial.turns[0].is_none(), "above the ceiling is not counted");
                }
            }
        }
    }

    #[test]
    fn a_proved_child_edge_still_subdivides_above_pi_over_three_before_h6() {
        let (search, mut trial) = edge("z", c(1.0, -1.0), c(1.0, 1.0), 1);
        assert!(search.try_cut(&mut trial).is_none());
        assert!(trial.turns[0].is_none());
        assert_eq!(trial.pieces.len(), 2, "a nonterminal edge is halved");
        assert!(trial.pieces.iter().all(|piece| piece.halvings == 0));
    }

    #[test]
    fn a_terminal_child_edge_still_needs_a_finite_strict_half_plane() {
        for (input, from, to, finite_bounds) in [
            // The exact component box touches nought at its corner.
            ("z", Complex::I, Complex::ONE, true),
            // The outward box contains nought although both endpoint values
            // are positive and their phase difference is zero.
            ("z^2+1", Complex::real(-1.0), Complex::ONE, true),
            // Both endpoint components are finite and their turn is below
            // 2*pi/3, but the interval imaginary component overflows.
            ("z^2+1e308i", Complex::real(1.3e154), c(0.0, 1.3e154), false),
            // This actual failed internal cut has a turn below 2*pi/3;
            // its overlapping image box must still prevent acceptance.
            (
                "z^6-0.2^6",
                c(-0.108_320_399_999_999_9, -0.175_924_190_476_190_4),
                c(-0.098_945_399_999_999_9, -0.175_924_190_476_190_4),
                true,
            ),
        ] {
            let (search, mut trial) = edge(input, from, to, 0);
            assert!(trial.pieces[0].at_from.is_finite(), "{input}");
            assert!(trial.pieces[0].at_to.is_finite(), "{input}");
            let bounds = {
                let (plan, scratch) = search.route.rational().expect("a rational plan");
                plan.basis_over(
                    0,
                    Rectangle {
                        low: (from.re.min(to.re), from.im.min(to.im)),
                        high: (from.re.max(to.re), from.im.max(to.im)),
                    },
                    &mut scratch.borrow_mut(),
                )
            };
            assert_eq!(bounds.is_some(), finite_bounds, "{input}");
            if let Some(bounds) = bounds {
                assert!(!bounds.excludes_zero(), "{input}: {bounds:?}");
            }
            assert!(matches!(search.try_cut(&mut trial), Some(None)), "{input}");
            assert!(trial.turns[0].is_none(), "{input}");
        }
    }

    #[test]
    fn a_nonfinite_child_endpoint_phase_is_never_counted() {
        let (search, mut trial) = edge("z^2+1", Complex::real(1e200), Complex::real(2e200), 0);
        assert!(!trial.pieces[0].at_from.is_finite());
        assert!(!trial.pieces[0].at_to.is_finite());
        assert!(matches!(search.try_cut(&mut trial), Some(None)));
        assert!(trial.turns[0].is_none());
    }
}
