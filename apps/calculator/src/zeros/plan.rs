//! Represents rational expressions in z as a compact unexpanded DAG, separating
//! numerator/denominator so co-located zeros and poles don't cancel, and tracking
//! divisor/negative-power bases as guards so cancelled holes aren't reported as zeros or poles.

use std::collections::{BTreeMap, HashMap};

use crate::complex::Complex;
use crate::eval::{Angle, Point};
use crate::expr::{BinaryOp, Expr, Var};

pub(super) type Handle = u32;

/// The largest whole power worked out by repeated squaring rather than by
/// logarithms, the same as [`Complex::power`]'s.
const MOST_POWER: f64 = 1024.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Node {
    Constant(Complex),
    Z,
    Negate(Handle),
    Add(Handle, Handle),
    Subtract(Handle, Handle),
    Multiply(Handle, Handle),
    Power(Handle, u64),
}

/// The same node as a key that can be hashed: identical operations on
/// identical operands are one node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Constant(u64, u64),
    Z,
    Negate(Handle),
    Add(Handle, Handle),
    Subtract(Handle, Handle),
    Multiply(Handle, Handle),
    Power(Handle, u64),
}

impl Node {
    fn key(self) -> Key {
        match self {
            Self::Constant(value) => Key::Constant(value.re.to_bits(), value.im.to_bits()),
            Self::Z => Key::Z,
            Self::Negate(a) => Key::Negate(a),
            Self::Add(a, b) => Key::Add(a.min(b), a.max(b)),
            Self::Subtract(a, b) => Key::Subtract(a, b),
            Self::Multiply(a, b) => Key::Multiply(a.min(b), a.max(b)),
            Self::Power(a, k) => Key::Power(a, k),
        }
    }
}

const ZERO: Handle = 0;
const ONE: Handle = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refused {
    NotRational,
    Memory,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Population {
    /// A constant that is not nought: it has no zeros.
    Constant,
    /// Nought everywhere: the line is nought wherever it has a value, and
    /// has no zeros to count apart.
    Zero,
    /// `c * basis^order`, whose zeros are the basis's.
    Search {
        basis: Handle,
        order: u64,
        /// The factors of the basis, each a sum, a difference or `z`.
        atoms: Vec<Handle>,
    },
}

#[derive(Debug)]
pub(super) struct Plan {
    nodes: Vec<Node>,
    /// The numerator's zeros, then the denominator's.
    pub populations: [Population; 2],
    /// The factors of every divisor and of the base of every negative
    /// power, each once: where any of them is nought the line has no value.
    pub guards: Vec<Handle>,
    /// The operations each population's basis needs, in the order they are
    /// worked out, and then those both need, each once.
    programs: [Vec<Handle>; 3],
    /// The operations every factor of the bases and the guards needs.
    checked: Vec<Handle>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rectangle {
    pub low: (f64, f64),
    pub high: (f64, f64),
}

impl Rectangle {
    pub fn holds(&self, at: Complex) -> bool {
        (self.low.0..=self.high.0).contains(&at.re) && (self.low.1..=self.high.1).contains(&at.im)
    }
}

/// Read the line `left − right` as a ratio, or say why it is not one.
pub(super) fn plan(left: &Expr, right: Option<&Expr>, angle: Angle) -> Result<Plan, Refused> {
    let mut graph = Graph::new()?;
    let (mut numerator, mut denominator) = graph.lower(left, angle)?;
    if let Some(right) = right {
        let other = graph.lower(right, angle)?;
        (numerator, denominator) = graph.subtract((numerator, denominator), other)?;
    }
    graph.finish(numerator, denominator)
}

struct Graph {
    nodes: Vec<Node>,
    interned: HashMap<Key, Handle>,
    guards: Vec<Handle>,
}

enum Task<'a> {
    Enter(&'a Expr),
    Negate,
    Binary(BinaryOp),
    Power(i64),
}

impl Graph {
    fn new() -> Result<Self, Refused> {
        let mut graph = Self {
            nodes: Vec::new(),
            interned: HashMap::new(),
            guards: Vec::new(),
        };
        graph.node(Node::Constant(Complex::ZERO))?;
        graph.node(Node::Constant(Complex::ONE))?;
        Ok(graph)
    }

    fn node(&mut self, node: Node) -> Result<Handle, Refused> {
        let key = node.key();
        if let Some(handle) = self.interned.get(&key) {
            return Ok(*handle);
        }
        let handle = Handle::try_from(self.nodes.len()).map_err(|_| Refused::Memory)?;
        self.nodes.try_reserve(1).map_err(|_| Refused::Memory)?;
        self.interned.try_reserve(1).map_err(|_| Refused::Memory)?;
        self.nodes.push(node);
        self.interned.insert(key, handle);
        Ok(handle)
    }

    fn constant_of(&self, handle: Handle) -> Option<Complex> {
        match self.nodes[handle as usize] {
            Node::Constant(value) => Some(value),
            _ => None,
        }
    }

    fn constant(&mut self, value: Complex) -> Result<Handle, Refused> {
        if !(value.re.is_finite() && value.im.is_finite()) {
            return Err(Refused::NotRational);
        }
        self.node(Node::Constant(value))
    }

    fn negate(&mut self, a: Handle) -> Result<Handle, Refused> {
        if let Some(value) = self.constant_of(a) {
            return self.constant(value.negated());
        }
        if let Node::Negate(inner) = self.nodes[a as usize] {
            return Ok(inner);
        }
        self.node(Node::Negate(a))
    }

    fn add(&mut self, a: Handle, b: Handle) -> Result<Handle, Refused> {
        if a == ZERO {
            return Ok(b);
        }
        if b == ZERO {
            return Ok(a);
        }
        if let (Some(x), Some(y)) = (self.constant_of(a), self.constant_of(b)) {
            return self.constant(x.plus(y));
        }
        self.node(Node::Add(a, b))
    }

    fn sub(&mut self, a: Handle, b: Handle) -> Result<Handle, Refused> {
        if b == ZERO {
            return Ok(a);
        }
        if a == b {
            return Ok(ZERO);
        }
        if a == ZERO {
            return self.negate(b);
        }
        if let (Some(x), Some(y)) = (self.constant_of(a), self.constant_of(b)) {
            return self.constant(x.minus(y));
        }
        self.node(Node::Subtract(a, b))
    }

    fn mul(&mut self, a: Handle, b: Handle) -> Result<Handle, Refused> {
        if a == ZERO || b == ZERO {
            return Ok(ZERO);
        }
        if a == ONE {
            return Ok(b);
        }
        if b == ONE {
            return Ok(a);
        }
        if let (Some(x), Some(y)) = (self.constant_of(a), self.constant_of(b)) {
            return self.constant(x.times(y));
        }
        self.node(Node::Multiply(a, b))
    }

    fn pow(&mut self, a: Handle, k: u64) -> Result<Handle, Refused> {
        match k {
            0 => return Ok(ONE),
            1 => return Ok(a),
            _ => {}
        }
        if a == ZERO || a == ONE {
            return Ok(a);
        }
        if let Some(value) = self.constant_of(a) {
            return self.constant(power(value, k));
        }
        if let Node::Power(inner, j) = self.nodes[a as usize] {
            if let Some(both) = j.checked_mul(k) {
                return self.node(Node::Power(inner, both));
            }
        }
        self.node(Node::Power(a, k))
    }

    fn subtract(
        &mut self,
        (n1, d1): (Handle, Handle),
        (n2, d2): (Handle, Handle),
    ) -> Result<(Handle, Handle), Refused> {
        if d1 == d2 {
            return Ok((self.sub(n1, n2)?, d1));
        }
        let left = self.mul(n1, d2)?;
        let right = self.mul(n2, d1)?;
        Ok((self.sub(left, right)?, self.mul(d1, d2)?))
    }

    fn sum(
        &mut self,
        (n1, d1): (Handle, Handle),
        (n2, d2): (Handle, Handle),
    ) -> Result<(Handle, Handle), Refused> {
        if d1 == d2 {
            return Ok((self.add(n1, n2)?, d1));
        }
        let left = self.mul(n1, d2)?;
        let right = self.mul(n2, d1)?;
        Ok((self.add(left, right)?, self.mul(d1, d2)?))
    }

    /// A divisor's numerator is a place the line has no value.
    fn guard(&mut self, divisor: Handle) -> Result<(), Refused> {
        if divisor == ZERO {
            // Nought everywhere: the line has no value anywhere.
            return Err(Refused::NotRational);
        }
        if self.constant_of(divisor).is_none() {
            self.guards.try_reserve(1).map_err(|_| Refused::Memory)?;
            self.guards.push(divisor);
        }
        Ok(())
    }

    /// Lower one side of the line, iteratively, so that a long line takes no
    /// deep stack.
    fn lower(&mut self, expr: &Expr, angle: Angle) -> Result<(Handle, Handle), Refused> {
        let mut tasks = vec![Task::Enter(expr)];
        let mut values: Vec<(Handle, Handle)> = Vec::new();
        while let Some(task) = tasks.pop() {
            crate::work::checkpoint();
            match task {
                Task::Enter(expr) => {
                    if is_z(expr) {
                        values.push((self.node(Node::Z)?, ONE));
                        continue;
                    }
                    match expr {
                        Expr::Number(value) | Expr::Decimal { value, .. } => {
                            values.push((self.constant(Complex::real(*value))?, ONE));
                        }
                        Expr::Imaginary => values.push((self.constant(Complex::I)?, ONE)),
                        Expr::Negate(inner) => {
                            tasks.push(Task::Negate);
                            tasks.push(Task::Enter(inner));
                        }
                        Expr::Binary {
                            op:
                                op @ (BinaryOp::Add
                                | BinaryOp::Subtract
                                | BinaryOp::Multiply
                                | BinaryOp::Divide),
                            left,
                            right,
                        } => {
                            tasks.push(Task::Binary(*op));
                            tasks.push(Task::Enter(right));
                            tasks.push(Task::Enter(left));
                        }
                        Expr::Binary {
                            op: BinaryOp::Power,
                            left,
                            right,
                        } => {
                            if depends(right) {
                                return Err(Refused::NotRational);
                            }
                            let exponent = constant(right, angle);
                            match exponent {
                                Ok(exponent)
                                    if exponent.is_real()
                                        && exponent.re.fract() == 0.0
                                        && exponent.re.abs() <= MOST_POWER =>
                                {
                                    #[allow(clippy::cast_possible_truncation)]
                                    let whole = exponent.re as i64;
                                    tasks.push(Task::Power(whole));
                                    tasks.push(Task::Enter(left));
                                }
                                // A power of a constant is a constant, whatever
                                // its exponent; of the point, only a whole one
                                // is a polynomial.
                                _ if !depends(left) => {
                                    values.push((self.constant(constant(expr, angle)?)?, ONE));
                                }
                                _ => return Err(Refused::NotRational),
                            }
                        }
                        other if !depends(other) => {
                            values.push((self.constant(constant(other, angle)?)?, ONE));
                        }
                        _ => return Err(Refused::NotRational),
                    }
                }
                Task::Negate => {
                    let (n, d) = values.pop().expect("an operand");
                    values.push((self.negate(n)?, d));
                }
                Task::Binary(op) => {
                    let right = values.pop().expect("a right operand");
                    let left = values.pop().expect("a left operand");
                    values.push(match op {
                        BinaryOp::Add => self.sum(left, right)?,
                        BinaryOp::Subtract => self.subtract(left, right)?,
                        BinaryOp::Multiply => {
                            (self.mul(left.0, right.0)?, self.mul(left.1, right.1)?)
                        }
                        _ => {
                            self.guard(right.0)?;
                            (self.mul(left.0, right.1)?, self.mul(left.1, right.0)?)
                        }
                    });
                }
                Task::Power(k) => {
                    let (n, d) = values.pop().expect("a base");
                    let count = k.unsigned_abs();
                    values.push(if k < 0 {
                        self.guard(n)?;
                        (self.pow(d, count)?, self.pow(n, count)?)
                    } else {
                        (self.pow(n, count)?, self.pow(d, count)?)
                    });
                }
            }
        }
        Ok(values.pop().expect("the side's value"))
    }

    /// Collects factor multiplicities in one reverse-topological pass over shared DAG nodes
    /// (avoiding exponential path traversal); returns None if an order overflows u64.
    fn factors(&self, handle: Handle) -> Option<(bool, BTreeMap<Handle, u64>)> {
        let mut weights: BTreeMap<Handle, u64> = BTreeMap::new();
        let mut atoms: BTreeMap<Handle, u64> = BTreeMap::new();
        let mut zero = false;
        weights.insert(handle, 1);
        while let Some((node, weight)) = weights.pop_last() {
            crate::work::checkpoint();
            let mut carry = |child: Handle, by: u64| -> Option<()> {
                let entry = weights.entry(child).or_insert(0);
                *entry = entry.checked_add(weight.checked_mul(by)?)?;
                Some(())
            };
            match self.nodes[node as usize] {
                Node::Constant(value) => zero |= value == Complex::ZERO,
                Node::Negate(a) => carry(a, 1)?,
                Node::Multiply(a, b) => {
                    carry(a, 1)?;
                    carry(b, 1)?;
                }
                Node::Power(a, k) => carry(a, k)?,
                Node::Z | Node::Add(..) | Node::Subtract(..) => {
                    let entry = atoms.entry(node).or_insert(0);
                    *entry = entry.checked_add(weight)?;
                }
            }
        }
        Some((zero, atoms))
    }

    fn product(&mut self, atoms: &BTreeMap<Handle, u64>) -> Result<Handle, Refused> {
        let mut product = ONE;
        for (atom, order) in atoms {
            let factor = self.pow(*atom, *order)?;
            product = self.mul(product, factor)?;
        }
        Ok(product)
    }

    fn finish(mut self, numerator: Handle, denominator: Handle) -> Result<Plan, Refused> {
        let mut populations = [Population::Constant, Population::Constant];
        match (self.factors(numerator), self.factors(denominator)) {
            (Some((n_zero, mut n_atoms)), Some((d_zero, mut d_atoms))) => {
                if d_zero {
                    return Err(Refused::NotRational);
                }
                let shared: Vec<Handle> = n_atoms
                    .keys()
                    .filter(|atom| d_atoms.contains_key(atom))
                    .copied()
                    .collect();
                for atom in shared {
                    let least = n_atoms[&atom].min(d_atoms[&atom]);
                    for atoms in [&mut n_atoms, &mut d_atoms] {
                        let order = atoms.get_mut(&atom).expect("shared");
                        *order -= least;
                        if *order == 0 {
                            atoms.remove(&atom);
                        }
                    }
                }
                populations[0] = if n_zero {
                    Population::Zero
                } else {
                    self.population(&n_atoms)?
                };
                populations[1] = self.population(&d_atoms)?;
            }
            // An order too large to count exactly: search the numerator and
            // denominator as they are, uncancelled.
            _ => {
                populations[0] = self.whole(numerator);
                populations[1] = self.whole(denominator);
            }
        }
        let guards = self.guard_factors()?;
        let bases: Vec<Handle> = populations
            .iter()
            .filter_map(|population| match population {
                Population::Search { basis, .. } => Some(*basis),
                _ => None,
            })
            .collect();
        let programs = [0, 1].map(|side| match &populations[side] {
            Population::Search { basis, .. } => self.program(&[*basis]),
            _ => Ok(Vec::new()),
        });
        let [numerator_program, denominator_program] = programs;
        let both = self.program(&bases)?;
        let mut roots: Vec<Handle> = Vec::new();
        for population in &populations {
            if let Population::Search { atoms, .. } = population {
                roots.extend(atoms);
            }
        }
        roots.extend(&guards);
        let checked = self.program(&roots)?;
        Ok(Plan {
            nodes: self.nodes,
            populations,
            guards,
            programs: [numerator_program?, denominator_program?, both],
            checked,
        })
    }

    /// The factors of every guard, each once, found in one pass down the
    /// graph however the guards share their operations: a factor of a
    /// guard's product, power or negation is a factor of the guard.
    fn guard_factors(&self) -> Result<Vec<Handle>, Refused> {
        let mut marked = Vec::new();
        marked
            .try_reserve_exact(self.nodes.len())
            .map_err(|_| Refused::Memory)?;
        marked.resize(self.nodes.len(), false);
        for guard in &self.guards {
            marked[*guard as usize] = true;
        }
        let mut factors = Vec::new();
        for node in (0..self.nodes.len()).rev() {
            crate::work::checkpoint();
            if !marked[node] {
                continue;
            }
            match self.nodes[node] {
                // A nought factor folds the whole product to nought, which
                // is refused as a divisor; any other constant never vanishes.
                Node::Constant(_) => {}
                Node::Negate(a) | Node::Power(a, _) => marked[a as usize] = true,
                Node::Multiply(a, b) => {
                    marked[a as usize] = true;
                    marked[b as usize] = true;
                }
                Node::Z | Node::Add(..) | Node::Subtract(..) => {
                    factors.try_reserve(1).map_err(|_| Refused::Memory)?;
                    factors.push(Handle::try_from(node).map_err(|_| Refused::Memory)?);
                }
            }
        }
        factors.reverse();
        Ok(factors)
    }

    /// A population searched as it stands, with no factors known.
    fn whole(&self, handle: Handle) -> Population {
        match self.constant_of(handle) {
            Some(value) if value == Complex::ZERO => Population::Zero,
            Some(_) => Population::Constant,
            None => Population::Search {
                basis: handle,
                order: 1,
                atoms: vec![handle],
            },
        }
    }

    /// A population of known factors: a whole power of one basis, which is
    /// searched once, its order carried along rather than its zeros sought
    /// that many times over.
    fn population(&mut self, atoms: &BTreeMap<Handle, u64>) -> Result<Population, Refused> {
        if atoms.is_empty() {
            return Ok(Population::Constant);
        }
        let order = atoms.values().copied().fold(0, gcd);
        let reduced: BTreeMap<Handle, u64> = atoms
            .iter()
            .map(|(atom, each)| (*atom, each / order))
            .collect();
        Ok(Population::Search {
            basis: self.product(&reduced)?,
            order,
            atoms: atoms.keys().copied().collect(),
        })
    }

    /// Every operation the `roots` need, operands before what uses them.
    fn program(&self, roots: &[Handle]) -> Result<Vec<Handle>, Refused> {
        let mut needed = vec![false; self.nodes.len()];
        let mut stack: Vec<Handle> = roots.to_vec();
        while let Some(node) = stack.pop() {
            crate::work::checkpoint();
            if std::mem::replace(&mut needed[node as usize], true) {
                continue;
            }
            match self.nodes[node as usize] {
                Node::Constant(_) | Node::Z => {}
                Node::Negate(a) | Node::Power(a, _) => stack.push(a),
                Node::Add(a, b) | Node::Subtract(a, b) | Node::Multiply(a, b) => {
                    stack.push(a);
                    stack.push(b);
                }
            }
        }
        let count = needed.iter().filter(|needed| **needed).count();
        let mut program = Vec::new();
        program.try_reserve(count).map_err(|_| Refused::Memory)?;
        program.extend(
            needed
                .iter()
                .enumerate()
                .filter(|(_, needed)| **needed)
                .map(|(node, _)| node as Handle),
        );
        Ok(program)
    }
}

const fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Whether `expr` is the plane's point `z` exactly as the reader writes it,
/// `x + y·i`.
fn is_z(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Binary { op: BinaryOp::Add, left, right }
            if matches!(**left, Expr::Variable(Var::X))
                && matches!(
                    &**right,
                    Expr::Binary { op: BinaryOp::Multiply, left, right }
                        if matches!(**left, Expr::Variable(Var::Y))
                            && matches!(**right, Expr::Imaginary)
                )
    )
}

fn depends(expr: &Expr) -> bool {
    let variables = expr.variables();
    variables.x || variables.y
}

fn constant(expr: &Expr, angle: Angle) -> Result<Complex, Refused> {
    let value = crate::complex::evaluate(expr, Point::ORIGIN, angle, crate::eval::SAMPLE_TERMS);
    if value.re.is_finite() && value.im.is_finite() {
        Ok(value)
    } else {
        Err(Refused::NotRational)
    }
}

/// A whole power by repeated squaring, as [`Complex::power`] works it out.
fn power(base: Complex, mut count: u64) -> Complex {
    let mut base = base;
    let mut product = Complex::ONE;
    while count > 0 {
        crate::work::checkpoint();
        if count & 1 == 1 {
            product = product.times(base);
        }
        count >>= 1;
        if count > 0 {
            base = base.times(base);
        }
    }
    product
}

/// Room to work a plan out in, kept between points.
#[derive(Debug, Default)]
pub(super) struct Scratch {
    points: Vec<Complex>,
    boxes: Vec<Boxed>,
}

impl Plan {
    pub fn basis(&self, side: usize, z: Complex, scratch: &mut Scratch) -> Complex {
        let Population::Search { basis, .. } = self.populations[side] else {
            return Complex::ONE;
        };
        self.run_points(&self.programs[side], z, scratch);
        scratch.points[basis as usize]
    }

    /// The values of both bases at `z`, each operation they share worked out
    /// once.
    pub fn bases(&self, z: Complex, scratch: &mut Scratch) -> [Option<Complex>; 2] {
        self.run_points(&self.programs[2], z, scratch);
        [0, 1].map(|side| match self.populations[side] {
            Population::Search { basis, .. } => Some(scratch.points[basis as usize]),
            _ => None,
        })
    }

    /// Bounds on both selected bases over the same edge piece, with each
    /// operation they share worked out once. A piece that only one track
    /// still needs uses that track's program instead of the union.
    pub fn bases_over(
        &self,
        need: [bool; 2],
        over: Rectangle,
        scratch: &mut Scratch,
    ) -> [Option<Boxed>; 2] {
        let program = match need {
            [true, true] => &self.programs[2],
            [true, false] => &self.programs[0],
            [false, true] => &self.programs[1],
            [false, false] => return [None; 2],
        };
        self.run_boxes(program, over, scratch);
        [0, 1].map(|side| match self.populations[side] {
            Population::Search { basis, .. } if need[side] => {
                scratch.boxes[basis as usize].finite()
            }
            _ => None,
        })
    }

    fn run_points(&self, program: &[Handle], z: Complex, scratch: &mut Scratch) {
        if scratch.points.len() < self.nodes.len() {
            scratch.points.resize(self.nodes.len(), Complex::ZERO);
        }
        let values = &mut scratch.points;
        for &node in program {
            crate::work::checkpoint();
            let value = match self.nodes[node as usize] {
                Node::Constant(value) => value,
                Node::Z => z,
                Node::Negate(a) => values[a as usize].negated(),
                Node::Add(a, b) => values[a as usize].plus(values[b as usize]),
                Node::Subtract(a, b) => values[a as usize].minus(values[b as usize]),
                Node::Multiply(a, b) => values[a as usize].times(values[b as usize]),
                Node::Power(a, k) => power(values[a as usize], k),
            };
            values[node as usize] = value;
        }
    }

    pub fn basis_over(&self, side: usize, over: Rectangle, scratch: &mut Scratch) -> Option<Boxed> {
        let Population::Search { basis, .. } = self.populations[side] else {
            return Some(Boxed::point(Complex::ONE));
        };
        self.run_boxes(&self.programs[side], over, scratch);
        scratch.boxes[basis as usize].finite()
    }

    /// Bounds on every factor of the bases and the guards over a rectangle,
    /// worked out in one pass; read them with [`Plan::bounds`].
    pub fn check_over(&self, over: Rectangle, scratch: &mut Scratch) {
        self.run_boxes(&self.checked, over, scratch);
    }

    /// The bounds on one factor that [`Plan::check_over`] worked out.
    pub fn bounds(&self, atom: Handle, scratch: &Scratch) -> Option<Boxed> {
        scratch.boxes[atom as usize].finite()
    }

    fn run_boxes(&self, program: &[Handle], over: Rectangle, scratch: &mut Scratch) {
        if scratch.boxes.len() < self.nodes.len() {
            scratch
                .boxes
                .resize(self.nodes.len(), Boxed::point(Complex::ZERO));
        }
        let values = &mut scratch.boxes;
        let z = Boxed {
            re: Span::new(over.low.0, over.high.0),
            im: Span::new(over.low.1, over.high.1),
        };
        for &node in program {
            crate::work::checkpoint();
            let value = match self.nodes[node as usize] {
                Node::Constant(value) => Boxed::point(value),
                Node::Z => z,
                Node::Negate(a) => values[a as usize].negated(),
                Node::Add(a, b) => values[a as usize].plus(values[b as usize]),
                Node::Subtract(a, b) => values[a as usize].minus(values[b as usize]),
                Node::Multiply(a, b) => values[a as usize].times(values[b as usize]),
                Node::Power(a, k) => values[a as usize].power(k),
            };
            values[node as usize] = value;
        }
    }
}

/// Bounds on a real value: every value it might have lies between them. Each
/// bound is rounded outwards, so the bounds hold whatever the rounding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Span {
    pub low: f64,
    pub high: f64,
}

impl Span {
    const fn new(low: f64, high: f64) -> Self {
        Self { low, high }
    }

    fn plus(self, other: Self) -> Self {
        Self::new(
            (self.low + other.low).next_down(),
            (self.high + other.high).next_up(),
        )
    }

    fn minus(self, other: Self) -> Self {
        Self::new(
            (self.low - other.high).next_down(),
            (self.high - other.low).next_up(),
        )
    }

    fn times(self, other: Self) -> Self {
        let products = [
            self.low * other.low,
            self.low * other.high,
            self.high * other.low,
            self.high * other.high,
        ];
        let low = products.iter().copied().fold(f64::INFINITY, f64::min);
        let high = products.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if products.iter().any(|product| product.is_nan()) {
            return Self::new(f64::NAN, f64::NAN);
        }
        Self::new(low.next_down(), high.next_up())
    }

    const fn negated(self) -> Self {
        Self::new(-self.high, -self.low)
    }

    fn finite(self) -> bool {
        self.low.is_finite() && self.high.is_finite()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Boxed {
    pub re: Span,
    pub im: Span,
}

impl Boxed {
    const fn point(value: Complex) -> Self {
        Self {
            re: Span::new(value.re, value.re),
            im: Span::new(value.im, value.im),
        }
    }

    fn finite(self) -> Option<Self> {
        (self.re.finite() && self.im.finite()).then_some(self)
    }

    /// Whether nought lies outside the bounds: they then lie wholly on one
    /// side of a line through nought, and the value cannot turn round it.
    pub fn excludes_zero(self) -> bool {
        self.re.low > 0.0 || self.re.high < 0.0 || self.im.low > 0.0 || self.im.high < 0.0
    }

    fn plus(self, other: Self) -> Self {
        Self {
            re: self.re.plus(other.re),
            im: self.im.plus(other.im),
        }
    }

    fn minus(self, other: Self) -> Self {
        Self {
            re: self.re.minus(other.re),
            im: self.im.minus(other.im),
        }
    }

    fn times(self, other: Self) -> Self {
        Self {
            re: self.re.times(other.re).minus(self.im.times(other.im)),
            im: self.re.times(other.im).plus(self.im.times(other.re)),
        }
    }

    const fn negated(self) -> Self {
        Self {
            re: self.re.negated(),
            im: self.im.negated(),
        }
    }

    fn power(self, mut count: u64) -> Self {
        let mut base = self;
        let mut product = Self::point(Complex::ONE);
        while count > 0 {
            crate::work::checkpoint();
            if count & 1 == 1 {
                product = product.times(base);
            }
            count >>= 1;
            if count > 0 {
                base = base.times(base);
            }
            if base.finite().is_none() {
                return base;
            }
        }
        product
    }
}

#[cfg(test)]
mod tests {
    use super::{plan, Population, Rectangle, Refused, Scratch};
    use crate::complex::Complex;
    use crate::eval::Angle;

    fn read(input: &str) -> Result<super::Plan, Refused> {
        let statement = crate::expr::parse(input, None).expect("a line");
        plan(&statement.left, statement.right.as_ref(), Angle::Radians)
    }

    fn order(population: &Population) -> Option<u64> {
        match population {
            Population::Search { order, .. } => Some(*order),
            _ => None,
        }
    }

    #[test]
    fn a_ratio_is_read_as_its_numerator_and_denominator() {
        let plan = read("(z^2+1)/(z-1)").unwrap();
        let mut scratch = Scratch::default();
        let at = Complex::new(0.5, 0.25);
        let [numerator, denominator] = plan.bases(at, &mut scratch);
        let expected = at.times(at).plus(Complex::ONE);
        assert!(numerator.unwrap().minus(expected).norm() < 1e-15);
        assert!(denominator.unwrap().minus(at.minus(Complex::ONE)).norm() < 1e-15);
        assert_eq!(plan.guards.len(), 1);
    }

    #[test]
    fn what_is_not_a_ratio_of_polynomials_in_z_is_left_to_the_general_search() {
        for input in ["sin(z)", "z^0.5", "x+z", "conj(z)", "z^2000", "2^z", "1/0"] {
            assert!(read(input).is_err(), "{input}");
        }
        assert!(read("sqrt(2)*z - e^(i*pi/4)").is_ok());
    }

    #[test]
    fn a_shared_factor_cancels_and_a_whole_power_is_searched_once() {
        let plan = read("z*(z-1)/(z-1)").unwrap();
        assert_eq!(order(&plan.populations[0]), Some(1));
        assert_eq!(plan.populations[1], Population::Constant);
        assert_eq!(plan.guards.len(), 1, "the hole at one is kept");
        let plan = read("3*(z-0.5)^2*(z+1)^4/(z+1)^2").unwrap();
        assert_eq!(order(&plan.populations[0]), Some(2));
        assert_eq!(plan.populations[1], Population::Constant);
        let plan = read("((z-2)^3)^2").unwrap();
        assert_eq!(order(&plan.populations[0]), Some(6));
        let plan = read("(z+0.07+0.13i)^6+4.6656e-8").unwrap();
        assert_eq!(order(&plan.populations[0]), Some(1), "not a whole power");
        let plan = read("z-z").unwrap();
        assert_eq!(plan.populations[0], Population::Zero);
    }

    #[test]
    fn nested_divisors_keep_each_of_their_factors_once() {
        // Each level divides by a product holding the level below, so every
        // divisor's factors include most of those under it; they are found
        // once each all the same.
        let mut line = String::from("1/(z-0.001)");
        for level in 2..=60 {
            line = format!("1/((z-{})*({line}))", f64::from(level) * 0.001);
        }
        let plan = read(&line).unwrap();
        assert!(plan.guards.len() <= 60, "{}", plan.guards.len());
        let mut sorted = plan.guards.clone();
        sorted.dedup();
        assert_eq!(sorted.len(), plan.guards.len());
    }

    #[test]
    fn bounds_over_a_rectangle_hold_every_value_in_it() {
        let plan = read("(z-0.3i)^3 - 2z").unwrap();
        let mut scratch = Scratch::default();
        let over = Rectangle {
            low: (0.1, -0.2),
            high: (0.4, 0.3),
        };
        let bounds = plan.basis_over(0, over, &mut scratch).unwrap();
        for i in 0..=10 {
            for j in 0..=10 {
                let at = Complex::new(
                    0.1 + 0.3 * f64::from(i) / 10.0,
                    -0.2 + 0.5 * f64::from(j) / 10.0,
                );
                let value = plan.basis(0, at, &mut scratch);
                assert!(bounds.re.low <= value.re && value.re <= bounds.re.high);
                assert!(bounds.im.low <= value.im && value.im <= bounds.im.high);
            }
        }
    }
}
