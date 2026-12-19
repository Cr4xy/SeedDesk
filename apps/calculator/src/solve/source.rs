//! Exact polynomial operations above maximal constant AST subtrees frozen left-to-right as finite
//! binary values; floating shadows exist solely for the exponent-admission rule.

use super::integer::{Error, Int, Result};
use super::polynomial::{Dyadic, Polynomial};
use crate::eval::Angle;
use crate::expr::{BinaryOp, Expr, Function, Statement, Var, Variables};

const EXTENT: usize = super::MAX_DEGREE + 1;
type NodeId = usize;
type GuardId = Option<usize>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub ast_nodes: usize,
    pub ast_edges: usize,
    pub mask_visits: usize,
    pub constant_frontier_calls: usize,
    pub provenance_nodes: usize,
}

/// An enclosure from precisely the same frozen-leaf operation DAG as `polynomial`.
#[derive(Clone, Copy, Debug)]
pub(super) struct CoefficientEnclosure {
    pub lower: f64,
    pub upper: f64,
    pub exact_zero: bool,
}

#[derive(Debug)]
pub(super) struct Built {
    pub polynomial: Polynomial,
    /// Original domain exclusions, individually, including the final denominator.
    pub guards: Vec<Polynomial>,
    pub stats: Stats,
    /// These coefficients differ from `polynomial` by one positive binary scale.
    pub enclosures: Option<Vec<CoefficientEnclosure>>,
    pub constant_guards: bool,
    /// True whenever at least one frozen constant frontier subtree could not be
    /// proven equal to its exact binary64 `f64` value (for example `1/3`, `sqrt(2)`, `pi`).
    pub frozen_inexact: bool,
}

fn push<T>(values: &mut Vec<T>, value: T) -> Result<()> {
    values.len().checked_add(1).ok_or(Error::Resource)?;
    values.try_reserve(1).map_err(|_| Error::Resource)?;
    values.push(value);
    Ok(())
}

fn filled<T>(length: usize, mut value: impl FnMut() -> T) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| Error::Resource)?;
    for _ in 0..length {
        crate::work::checkpoint();
        values.push(value());
    }
    Ok(values)
}

struct Indexed<'a> {
    expr: &'a Expr,
    start: usize,
    children: usize,
    mask: Variables,
}

struct View<'a> {
    nodes: Vec<Indexed<'a>>,
    edges: Vec<NodeId>,
    left: NodeId,
    right: Option<NodeId>,
}

struct IndexFrame {
    node: NodeId,
    next: usize,
}

fn child_count(expr: &Expr) -> usize {
    match expr {
        Expr::Negate(_) | Expr::Factorial(_) => 1,
        Expr::Binary { .. } => 2,
        Expr::Series { .. } => 3,
        Expr::Call { arguments, .. } => arguments.len(),
        _ => 0,
    }
}

fn child(expr: &Expr, offset: usize) -> &Expr {
    match expr {
        Expr::Negate(inner) | Expr::Factorial(inner) => inner,
        Expr::Binary { left, right, .. } => {
            if offset == 0 {
                left
            } else {
                right
            }
        }
        Expr::Series { term, from, to, .. } => match offset {
            0 => term,
            1 => from,
            _ => to,
        },
        Expr::Call { arguments, .. } => &arguments[offset],
        _ => unreachable!("a leaf has no child edge"),
    }
}

impl<'a> View<'a> {
    fn insert(&mut self, expr: &'a Expr) -> Result<NodeId> {
        let children = child_count(expr);
        let start = self.edges.len();
        let end = start.checked_add(children).ok_or(Error::Resource)?;
        self.edges
            .try_reserve(children)
            .map_err(|_| Error::Resource)?;
        for _ in start..end {
            crate::work::checkpoint();
            self.edges.push(usize::MAX);
        }
        let id = self.nodes.len();
        push(
            &mut self.nodes,
            Indexed {
                expr,
                start,
                children,
                mask: Variables::NONE,
            },
        )?;
        Ok(id)
    }

    fn index(&mut self, expr: &'a Expr, stats: &mut Stats) -> Result<NodeId> {
        let root = self.insert(expr)?;
        let mut stack = Vec::new();
        push(
            &mut stack,
            IndexFrame {
                node: root,
                next: 0,
            },
        )?;
        while let Some(frame) = stack.last_mut() {
            crate::work::checkpoint();
            let node = &self.nodes[frame.node];
            if frame.next < node.children {
                let edge = node.start.checked_add(frame.next).ok_or(Error::Resource)?;
                let next = child(node.expr, frame.next);
                frame.next += 1;
                let next = self.insert(next)?;
                self.edges[edge] = next;
                push(
                    &mut stack,
                    IndexFrame {
                        node: next,
                        next: 0,
                    },
                )?;
            } else {
                let id = frame.node;
                let node = &self.nodes[id];
                let mut mask = match node.expr {
                    Expr::Variable(var) => Variables::of(*var),
                    _ => Variables::NONE,
                };
                for edge in &self.edges[node.start..node.start + node.children] {
                    crate::work::checkpoint();
                    mask = mask.union(self.nodes[*edge].mask);
                }
                self.nodes[id].mask = mask;
                stats.mask_visits = stats.mask_visits.checked_add(1).ok_or(Error::Resource)?;
                stack.pop();
            }
        }
        Ok(root)
    }

    fn new(statement: &'a Statement, stats: &mut Stats) -> Result<Self> {
        let mut view = Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            left: 0,
            right: None,
        };
        view.left = view.index(&statement.left, stats)?;
        if let Some(right) = &statement.right {
            view.right = Some(view.index(right, stats)?);
        }
        stats.ast_nodes = view.nodes.len();
        stats.ast_edges = view.edges.len();
        Ok(view)
    }
}

/// Structural extents are never trimmed, even when arithmetic cancels a term.
#[derive(Clone, Copy)]
struct Rounded {
    coefficients: [f64; EXTENT],
    extent: usize,
}

impl Rounded {
    fn constant(value: f64) -> Self {
        let mut result = Self {
            coefficients: [0.0; EXTENT],
            extent: 1,
        };
        result.coefficients[0] = value;
        result
    }

    fn variable() -> Self {
        let mut result = Self::constant(0.0);
        result.extent = 2;
        result.coefficients[1] = 1.0;
        result
    }

    fn negated(mut self) -> Self {
        for value in &mut self.coefficients[..self.extent] {
            *value *= -1.0;
        }
        self
    }

    fn plus(self, other: Self, subtract: bool) -> Self {
        let mut result = Self::constant(0.0);
        result.extent = self.extent.max(other.extent);
        for index in 0..result.extent {
            crate::work::checkpoint();
            let left = if index < self.extent {
                self.coefficients[index]
            } else {
                0.0
            };
            let right = if index < other.extent {
                other.coefficients[index]
            } else {
                0.0
            };
            result.coefficients[index] = left + if subtract { -right } else { right };
        }
        result
    }

    fn times(self, other: Self) -> Option<Self> {
        let extent = self.extent.checked_add(other.extent)?.checked_sub(1)?;
        if extent > EXTENT {
            return None;
        }
        let mut result = Self::constant(0.0);
        result.extent = extent;
        for index in 0..self.extent {
            crate::work::checkpoint();
            for offset in 0..other.extent {
                crate::work::checkpoint();
                result.coefficients[index + offset] +=
                    self.coefficients[index] * other.coefficients[offset];
            }
        }
        Some(result)
    }
}

#[derive(Clone, Copy)]
struct Fraction {
    top: NodeId,
    bottom: NodeId,
    guards: GuardId,
    rounded_top: Rounded,
    rounded_bottom: Rounded,
}

impl Fraction {
    fn exponent(self) -> Option<i32> {
        // Preserve whole(): both extents must be one, and division is a
        // multiplication by the rounded reciprocal, including its overflow.
        if self.rounded_bottom.extent != 1 || self.rounded_top.extent != 1 {
            return None;
        }
        let divisor = self.rounded_bottom.coefficients[0];
        if divisor == 0.0 {
            return None;
        }
        let exponent = self.rounded_top.coefficients[0] * (1.0 / divisor);
        let whole = exponent.round();
        (exponent == whole && whole.abs() <= super::MAX_DEGREE as f64).then_some(whole as i32)
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Constant(u64),
    Variable,
    Negate(NodeId),
    Add(NodeId, NodeId),
    Subtract(NodeId, NodeId),
    Multiply(NodeId, NodeId),
}

impl Operation {
    fn children(self) -> [Option<NodeId>; 2] {
        match self {
            Self::Constant(_) | Self::Variable => [None, None],
            Self::Negate(inner) => [Some(inner), None],
            Self::Add(left, right) | Self::Subtract(left, right) | Self::Multiply(left, right) => {
                [Some(left), Some(right)]
            }
        }
    }
}

struct Node {
    operation: Operation,
    extent: usize,
}

enum Guard {
    Leaf(NodeId),
    Union(usize, usize),
}

struct Builder<'a> {
    view: View<'a>,
    memo: Vec<Option<u64>>,
    nodes: Vec<Node>,
    guards: Vec<Guard>,
    one: NodeId,
    angle: Angle,
    var: Var,
    stats: Stats,
    frozen_inexact: bool,
}

struct ExtractFrame {
    node: NodeId,
    next: usize,
    base: usize,
}

impl<'a> Builder<'a> {
    fn node(&mut self, operation: Operation, extent: usize) -> Result<NodeId> {
        let id = self.nodes.len();
        push(&mut self.nodes, Node { operation, extent })?;
        Ok(id)
    }

    fn constant(&mut self, value: f64) -> Result<Fraction> {
        let top = self.node(Operation::Constant(value.to_bits()), 1)?;
        Ok(Fraction {
            top,
            bottom: self.one,
            guards: None,
            rounded_top: Rounded::constant(value),
            rounded_bottom: Rounded::constant(1.0),
        })
    }

    fn union(&mut self, left: GuardId, right: GuardId) -> Result<GuardId> {
        match (left, right) {
            (None, guard) | (guard, None) => Ok(guard),
            (Some(left), Some(right)) if left == right => Ok(Some(left)),
            (Some(left), Some(right)) => {
                let id = self.guards.len();
                push(&mut self.guards, Guard::Union(left, right))?;
                Ok(Some(id))
            }
        }
    }

    fn guard(&mut self, inherited: GuardId, polynomial: NodeId) -> Result<GuardId> {
        let id = self.guards.len();
        push(&mut self.guards, Guard::Leaf(polynomial))?;
        self.union(inherited, Some(id))
    }

    fn multiply(&mut self, left: NodeId, right: NodeId) -> Result<Option<NodeId>> {
        let extent = self.nodes[left]
            .extent
            .checked_add(self.nodes[right].extent)
            .and_then(|sum| sum.checked_sub(1))
            .ok_or(Error::Resource)?;
        if extent > EXTENT {
            return Ok(None);
        }
        self.node(Operation::Multiply(left, right), extent)
            .map(Some)
    }

    fn plus(
        &mut self,
        left: Fraction,
        right: Fraction,
        subtract: bool,
    ) -> Result<Option<Fraction>> {
        let Some(first) = self.multiply(left.top, right.bottom)? else {
            return Ok(None);
        };
        let Some(second) = self.multiply(right.top, left.bottom)? else {
            return Ok(None);
        };
        let extent = self.nodes[first].extent.max(self.nodes[second].extent);
        let operation = if subtract {
            Operation::Subtract(first, second)
        } else {
            Operation::Add(first, second)
        };
        let top = self.node(operation, extent)?;
        let Some(bottom) = self.multiply(left.bottom, right.bottom)? else {
            return Ok(None);
        };
        let guards = self.union(left.guards, right.guards)?;
        let Some(first) = left.rounded_top.times(right.rounded_bottom) else {
            return Ok(None);
        };
        let Some(second) = right.rounded_top.times(left.rounded_bottom) else {
            return Ok(None);
        };
        let Some(rounded_bottom) = left.rounded_bottom.times(right.rounded_bottom) else {
            return Ok(None);
        };
        Ok(Some(Fraction {
            top,
            bottom,
            guards,
            rounded_top: first.plus(second, subtract),
            rounded_bottom,
        }))
    }

    fn times(&mut self, left: Fraction, right: Fraction) -> Result<Option<Fraction>> {
        let Some(top) = self.multiply(left.top, right.top)? else {
            return Ok(None);
        };
        let Some(bottom) = self.multiply(left.bottom, right.bottom)? else {
            return Ok(None);
        };
        let guards = self.union(left.guards, right.guards)?;
        let Some(rounded_top) = left.rounded_top.times(right.rounded_top) else {
            return Ok(None);
        };
        let Some(rounded_bottom) = left.rounded_bottom.times(right.rounded_bottom) else {
            return Ok(None);
        };
        Ok(Some(Fraction {
            top,
            bottom,
            guards,
            rounded_top,
            rounded_bottom,
        }))
    }

    fn divide(&mut self, left: Fraction, mut right: Fraction) -> Result<Option<Fraction>> {
        // Custody is recorded before the swap, even for an identically zero divisor.
        right.guards = self.guard(right.guards, right.top)?;
        std::mem::swap(&mut right.top, &mut right.bottom);
        std::mem::swap(&mut right.rounded_top, &mut right.rounded_bottom);
        self.times(left, right)
    }

    fn raised(&mut self, mut base: Fraction, exponent: Fraction) -> Result<Option<Fraction>> {
        let Some(power) = exponent.exponent() else {
            return Ok(None);
        };
        let mut guards = self.union(base.guards, exponent.guards)?;
        if power < 0 {
            guards = self.guard(guards, base.top)?;
            std::mem::swap(&mut base.top, &mut base.bottom);
            std::mem::swap(&mut base.rounded_top, &mut base.rounded_bottom);
        }
        let mut result = Fraction {
            top: self.one,
            bottom: self.one,
            guards,
            rounded_top: Rounded::constant(1.0),
            rounded_bottom: Rounded::constant(1.0),
        };
        for _ in 0..power.unsigned_abs() {
            crate::work::checkpoint();
            let Some(top) = self.multiply(result.top, base.top)? else {
                return Ok(None);
            };
            let Some(bottom) = self.multiply(result.bottom, base.bottom)? else {
                return Ok(None);
            };
            let Some(rounded_top) = result.rounded_top.times(base.rounded_top) else {
                return Ok(None);
            };
            let Some(rounded_bottom) = result.rounded_bottom.times(base.rounded_bottom) else {
                return Ok(None);
            };
            result = Fraction {
                top,
                bottom,
                guards,
                rounded_top,
                rounded_bottom,
            };
        }
        Ok(Some(result))
    }

    fn generated(&mut self, function: Function, args: &[Fraction]) -> Result<Option<Fraction>> {
        if function == Function::Midpoint {
            let Some(sum) = self.plus(args[0], args[1], false)? else {
                return Ok(None);
            };
            let two = self.constant(2.0)?;
            return self.divide(sum, two);
        }
        let [dr, di, nr, ni] = [args[0], args[1], args[2], args[3]];
        let (first, second, subtract) = if function == Function::QuotientReal {
            (self.times(nr, dr)?, self.times(ni, di)?, false)
        } else {
            (self.times(ni, dr)?, self.times(nr, di)?, true)
        };
        let (Some(first), Some(second)) = (first, second) else {
            return Ok(None);
        };
        let Some(top) = self.plus(first, second, subtract)? else {
            return Ok(None);
        };
        let Some(dr2) = self.times(dr, dr)? else {
            return Ok(None);
        };
        let Some(di2) = self.times(di, di)? else {
            return Ok(None);
        };
        let Some(bottom) = self.plus(dr2, di2, false)? else {
            return Ok(None);
        };
        self.divide(top, bottom)
    }

    fn extract(&mut self, root: NodeId) -> Result<Option<Fraction>> {
        let mut frames = Vec::new();
        let mut values = Vec::new();
        push(
            &mut frames,
            ExtractFrame {
                node: root,
                next: 0,
                base: 0,
            },
        )?;
        while let Some(frame) = frames.last_mut() {
            crate::work::checkpoint();
            let id = frame.node;
            let indexed = &self.view.nodes[id];
            if indexed.mask.is_empty() {
                let bits = match self.memo[id] {
                    Some(bits) => bits,
                    None => {
                        crate::work::checkpoint();
                        self.stats.constant_frontier_calls = self
                            .stats
                            .constant_frontier_calls
                            .checked_add(1)
                            .ok_or(Error::Resource)?;
                        let (value, exact_binary) =
                            crate::exact::value_with_exactness(indexed.expr, self.angle);
                        if !value.is_finite() {
                            return Ok(None);
                        }
                        if !exact_binary {
                            self.frozen_inexact = true;
                        }
                        let bits = value.to_bits();
                        self.memo[id] = Some(bits);
                        bits
                    }
                };
                let value = self.constant(f64::from_bits(bits))?;
                frames.pop();
                push(&mut values, value)?;
                continue;
            }
            let children = match indexed.expr {
                Expr::Variable(found) if *found == self.var => {
                    let top = self.node(Operation::Variable, 2)?;
                    let value = Fraction {
                        top,
                        bottom: self.one,
                        guards: None,
                        rounded_top: Rounded::variable(),
                        rounded_bottom: Rounded::constant(1.0),
                    };
                    frames.pop();
                    push(&mut values, value)?;
                    continue;
                }
                Expr::Negate(_) => 1,
                Expr::Binary { .. } => 2,
                Expr::Call {
                    function: Function::Midpoint,
                    arguments,
                } if arguments.len() == 2 => 2,
                Expr::Call {
                    function: Function::QuotientReal | Function::QuotientImag,
                    arguments,
                } if arguments.len() == 4 => 4,
                _ => return Ok(None),
            };
            if frame.next < children {
                let edge = indexed
                    .start
                    .checked_add(frame.next)
                    .ok_or(Error::Resource)?;
                let next = self.view.edges[edge];
                frame.next += 1;
                push(
                    &mut frames,
                    ExtractFrame {
                        node: next,
                        next: 0,
                        base: values.len(),
                    },
                )?;
                continue;
            }
            let base = frame.base;
            let expression = indexed.expr;
            let result = match expression {
                Expr::Negate(_) => {
                    let mut inner = values[base];
                    inner.top =
                        self.node(Operation::Negate(inner.top), self.nodes[inner.top].extent)?;
                    inner.rounded_top = inner.rounded_top.negated();
                    Some(inner)
                }
                Expr::Binary { op, .. } => {
                    let (left, right) = (values[base], values[base + 1]);
                    match op {
                        BinaryOp::Add => self.plus(left, right, false)?,
                        BinaryOp::Subtract => self.plus(left, right, true)?,
                        BinaryOp::Multiply => self.times(left, right)?,
                        BinaryOp::Divide => self.divide(left, right)?,
                        BinaryOp::Power | BinaryOp::OddRootPower { .. } => {
                            self.raised(left, right)?
                        }
                        BinaryOp::Remainder => None,
                    }
                }
                Expr::Call { function, .. } => self.generated(*function, &values[base..])?,
                _ => unreachable!("only supported operations enter extraction frames"),
            };
            let Some(result) = result else {
                return Ok(None);
            };
            values.truncate(base);
            frames.pop();
            push(&mut values, result)?;
        }
        Ok(values.pop())
    }

    fn guard_roots(&self, root: GuardId) -> Result<Vec<NodeId>> {
        let mut marked = filled(self.guards.len(), || false)?;
        let mut polynomials = filled(self.nodes.len(), || false)?;
        if let Some(root) = root {
            marked[root] = true;
        }
        // Union edges point backwards, so a reverse pass visits each reachable union once.
        for id in (0..self.guards.len()).rev() {
            crate::work::checkpoint();
            if !marked[id] {
                continue;
            }
            match self.guards[id] {
                Guard::Leaf(polynomial) => polynomials[polynomial] = true,
                Guard::Union(left, right) => {
                    marked[left] = true;
                    marked[right] = true;
                }
            }
        }
        let mut roots = Vec::new();
        for (id, marked) in polynomials.into_iter().enumerate() {
            crate::work::checkpoint();
            if marked {
                push(&mut roots, id)?;
            }
        }
        Ok(roots)
    }
}

struct DyadicPolynomial {
    integer: Polynomial,
    exponent: i32,
}

impl DyadicPolynomial {
    fn constant(bits: u64) -> Result<Self> {
        let mut value = Dyadic::from_f64(f64::from_bits(bits))?;
        // Removing binary factors while retaining the exponent preserves the
        // scalar exactly. In particular the ubiquitous leaf one stays one.
        let mantissa = if bits & (0x7ff_u64 << 52) == 0 {
            bits & ((1_u64 << 52) - 1)
        } else {
            (bits & ((1_u64 << 52) - 1)) | (1_u64 << 52)
        };
        if mantissa != 0 {
            let shift = mantissa.trailing_zeros();
            value.numerator = value.numerator.shr(shift as usize)?;
            value.exponent = value
                .exponent
                .checked_add(shift as i32)
                .ok_or(Error::Arithmetic)?;
        }
        Ok(Self {
            integer: Polynomial::constant(value.numerator)?,
            exponent: value.exponent,
        })
    }

    fn shifted_integer(&self, exponent: i32) -> Result<Polynomial> {
        let shift = usize::try_from(i64::from(self.exponent) - i64::from(exponent))
            .map_err(|_| Error::Resource)?;
        let mut coefficients = Vec::new();
        coefficients
            .try_reserve_exact(self.integer.coeffs().len())
            .map_err(|_| Error::Resource)?;
        for coefficient in self.integer.coeffs() {
            crate::work::checkpoint();
            coefficients.push(coefficient.shl(shift)?);
        }
        Ok(Polynomial::new(coefficients))
    }

    fn plus(&self, other: &Self, subtract: bool) -> Result<Self> {
        if self.integer.is_zero() {
            let integer = if subtract {
                other.integer.negated()?
            } else {
                other.integer.try_clone()?
            };
            return Ok(Self {
                integer,
                exponent: other.exponent,
            });
        }
        if other.integer.is_zero() {
            return Ok(Self {
                integer: self.integer.try_clone()?,
                exponent: self.exponent,
            });
        }
        let exponent = self.exponent.min(other.exponent);
        let left = self.shifted_integer(exponent)?;
        let right = other.shifted_integer(exponent)?;
        let integer = if subtract {
            left.sub(&right)?
        } else {
            left.add(&right)?
        };
        Ok(Self { integer, exponent })
    }

    fn times(&self, other: &Self) -> Result<Self> {
        if self.integer.is_zero() || other.integer.is_zero() {
            return Ok(Self {
                integer: Polynomial::zero(),
                exponent: 0,
            });
        }
        let exponent = self
            .exponent
            .checked_add(other.exponent)
            .ok_or(Error::Arithmetic)?;
        Ok(Self {
            integer: self.integer.mul(&other.integer)?,
            exponent,
        })
    }
}

impl CoefficientEnclosure {
    const ZERO: Self = Self {
        lower: 0.0,
        upper: 0.0,
        exact_zero: true,
    };
    const UNKNOWN: Self = Self {
        lower: f64::NEG_INFINITY,
        upper: f64::INFINITY,
        exact_zero: false,
    };

    fn constant(value: f64) -> Self {
        Self {
            lower: value,
            upper: value,
            exact_zero: value == 0.0,
        }
    }

    fn outward(lower: f64, upper: f64) -> Self {
        if !lower.is_finite() || !upper.is_finite() {
            return Self::UNKNOWN;
        }
        Self {
            lower: next_down(lower),
            upper: next_up(upper),
            exact_zero: false,
        }
    }

    fn negated(self) -> Self {
        Self {
            lower: -self.upper,
            upper: -self.lower,
            exact_zero: self.exact_zero,
        }
    }

    fn plus(self, other: Self) -> Self {
        if self.exact_zero {
            return other;
        }
        if other.exact_zero {
            return self;
        }
        Self::outward(self.lower + other.lower, self.upper + other.upper)
    }

    fn times(self, other: Self) -> Self {
        if self.exact_zero || other.exact_zero {
            return Self::ZERO;
        }
        let products = [
            self.lower * other.lower,
            self.lower * other.upper,
            self.upper * other.lower,
            self.upper * other.upper,
        ];
        if products.iter().any(|value| !value.is_finite()) {
            return Self::UNKNOWN;
        }
        let lower = products.iter().copied().fold(f64::INFINITY, f64::min);
        let upper = products.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        Self::outward(lower, upper)
    }
}

fn next_up(value: f64) -> f64 {
    if value == 0.0 {
        return f64::from_bits(1);
    }
    f64::from_bits(if value > 0.0 {
        value.to_bits() + 1
    } else {
        value.to_bits() - 1
    })
}

fn next_down(value: f64) -> f64 {
    -next_up(-value)
}

struct Materialized {
    exact: DyadicPolynomial,
    enclosures: [CoefficientEnclosure; EXTENT],
}

fn materialize_node(node: &Node, values: &[Option<Materialized>]) -> Result<Materialized> {
    let mut enclosures = [CoefficientEnclosure::ZERO; EXTENT];
    let exact = match node.operation {
        Operation::Constant(bits) => {
            enclosures[0] = CoefficientEnclosure::constant(f64::from_bits(bits));
            DyadicPolynomial::constant(bits)?
        }
        Operation::Variable => {
            enclosures[1] = CoefficientEnclosure::constant(1.0);
            let mut coefficients = Vec::new();
            coefficients
                .try_reserve_exact(2)
                .map_err(|_| Error::Resource)?;
            coefficients.push(Int::zero());
            coefficients.push(Int::from_i64(1)?);
            DyadicPolynomial {
                integer: Polynomial::new(coefficients),
                exponent: 0,
            }
        }
        Operation::Negate(inner) => {
            let inner = values[inner].as_ref().expect("a live source dependency");
            for (result, value) in enclosures.iter_mut().zip(inner.enclosures) {
                crate::work::checkpoint();
                *result = value.negated();
            }
            DyadicPolynomial {
                integer: inner.exact.integer.negated()?,
                exponent: inner.exact.exponent,
            }
        }
        Operation::Add(left, right) | Operation::Subtract(left, right) => {
            let subtract = matches!(node.operation, Operation::Subtract(..));
            let left = values[left]
                .as_ref()
                .expect("a live left source dependency");
            let right = values[right]
                .as_ref()
                .expect("a live right source dependency");
            for (index, result) in enclosures.iter_mut().enumerate().take(node.extent) {
                crate::work::checkpoint();
                let other = if subtract {
                    right.enclosures[index].negated()
                } else {
                    right.enclosures[index]
                };
                *result = left.enclosures[index].plus(other);
            }
            left.exact.plus(&right.exact, subtract)?
        }
        Operation::Multiply(left, right) => {
            let left = values[left]
                .as_ref()
                .expect("a live left source dependency");
            let right = values[right]
                .as_ref()
                .expect("a live right source dependency");
            for (index, result) in enclosures.iter_mut().enumerate().take(node.extent) {
                crate::work::checkpoint();
                for offset in 0..=index {
                    crate::work::checkpoint();
                    *result = result
                        .plus(left.enclosures[offset].times(right.enclosures[index - offset]));
                }
            }
            left.exact.times(&right.exact)?
        }
    };
    // Exact materialization is a separate zero witness. In particular a
    // rounded zero, subnormal or interval containing zero never supplies one.
    for (index, value) in enclosures.iter_mut().enumerate().take(node.extent) {
        crate::work::checkpoint();
        if exact.integer.coeffs().get(index).is_none_or(Int::is_zero) {
            *value = CoefficientEnclosure::ZERO;
        }
    }
    Ok(Materialized { exact, enclosures })
}

fn materialize(
    nodes: &[Node],
    polynomial: NodeId,
    guards: &[NodeId],
) -> Result<(Polynomial, Vec<Polynomial>, Vec<CoefficientEnclosure>, bool)> {
    let mut demand = filled(nodes.len(), || 0_usize)?;
    demand[polynomial] = 1;
    for guard in guards {
        demand[*guard] = demand[*guard].checked_add(1).ok_or(Error::Resource)?;
    }
    for id in (0..nodes.len()).rev() {
        crate::work::checkpoint();
        if demand[id] == 0 {
            continue;
        }
        for child in nodes[id].operation.children().into_iter().flatten() {
            demand[child] = demand[child].checked_add(1).ok_or(Error::Resource)?;
        }
    }
    let mut values = filled(nodes.len(), || None)?;
    for (id, node) in nodes.iter().enumerate() {
        crate::work::checkpoint();
        if demand[id] == 0 {
            continue;
        }
        let value = materialize_node(node, &values)?;
        for child in node.operation.children().into_iter().flatten() {
            demand[child] -= 1;
            if demand[child] == 0 {
                values[child] = None;
            }
        }
        values[id] = Some(value);
    }
    // Root uses keep each original guard alive through materialization. Its
    // integer polynomial is handed to the certificate for final pole checks.
    let root = values[polynomial]
        .as_ref()
        .expect("a retained equation root");
    let mut enclosures = Vec::new();
    let extent = root.exact.integer.coeffs().len();
    enclosures
        .try_reserve_exact(extent)
        .map_err(|_| Error::Resource)?;
    enclosures.extend_from_slice(&root.enclosures[..extent]);
    let mut result_guards = Vec::new();
    result_guards
        .try_reserve_exact(guards.len())
        .map_err(|_| Error::Resource)?;
    let mut constant_guards = true;
    for guard in guards {
        crate::work::checkpoint();
        let value = values[*guard].as_ref().expect("a retained original guard");
        constant_guards &= value.exact.integer.degree() == Some(0);
        result_guards.push(value.exact.integer.try_clone()?);
    }
    let root = values[polynomial].take().expect("a retained equation root");
    Ok((
        root.exact.integer,
        result_guards,
        enclosures,
        constant_guards,
    ))
}

/// Whether `expr` contains any [`Expr::Decimal`] literal, in which case
/// `source::build` declines so exact decimal literals are never frozen to `f64`.
fn contains_decimal(expr: &Expr) -> bool {
    crate::work::grow(|| {
        crate::work::checkpoint();
        match expr {
            Expr::Decimal { .. } => true,
            Expr::Negate(inner) | Expr::Factorial(inner) => contains_decimal(inner),
            Expr::Binary { left, right, .. } => contains_decimal(left) || contains_decimal(right),
            Expr::Call { arguments, .. } => arguments.iter().any(contains_decimal),
            Expr::Series { term, from, to, .. } => {
                contains_decimal(term) || contains_decimal(from) || contains_decimal(to)
            }
            Expr::Flow(flow) => flow.parts().any(contains_decimal),
            Expr::Number(_)
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => false,
        }
    })
}

/// `None` means unsupported syntax or structural extent, never proof failure.
/// Allocation and representation failures retain their typed result.
pub(super) fn build(statement: &Statement, var: Var, angle: Angle) -> Result<Option<Built>> {
    crate::work::checkpoint();
    if contains_decimal(&statement.left) || statement.right.as_ref().is_some_and(contains_decimal) {
        return Ok(None);
    }
    let mut stats = Stats::default();
    let view = View::new(statement, &mut stats)?;
    let memo = filled(view.nodes.len(), || None)?;
    let mut builder = Builder {
        view,
        memo,
        nodes: Vec::new(),
        guards: Vec::new(),
        one: 0,
        angle,
        var,
        stats,
        frozen_inexact: false,
    };
    builder.one = builder.node(Operation::Constant(1.0_f64.to_bits()), 1)?;
    let Some(left) = builder.extract(builder.view.left)? else {
        return Ok(None);
    };
    let right = if let Some(right) = builder.view.right {
        let Some(right) = builder.extract(right)? else {
            return Ok(None);
        };
        right
    } else {
        builder.constant(0.0)?
    };
    let Some(difference) = builder.plus(left, right, true)? else {
        return Ok(None);
    };
    let guards = builder.guard(difference.guards, difference.bottom)?;
    let guard_roots = builder.guard_roots(guards)?;
    let (polynomial, guards, enclosures, constant_guards) =
        materialize(&builder.nodes, difference.top, &guard_roots)?;
    builder.stats.provenance_nodes = builder.nodes.len();
    Ok(Some(Built {
        polynomial,
        guards,
        stats: builder.stats,
        enclosures: Some(enclosures),
        constant_guards,
        frozen_inexact: builder.frozen_inexact,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::tests::dyadic as at;
    use super::*;
    use crate::test_support::ast::{call as ast_call, mul, neg, num, var};
    use crate::test_support::{assert_cancelled, parse_stmt};

    fn try_build(input: &str) -> Option<Built> {
        build(&parse_stmt(input), Var::X, Angle::Radians).unwrap()
    }

    fn built(input: &str) -> Built {
        try_build(input).expect("rational admission")
    }

    fn build_stmt(statement: &Statement) -> Option<Built> {
        build(statement, Var::X, Angle::Radians).unwrap()
    }

    fn has_hole_at(built: &Built, value: f64) -> bool {
        built
            .guards
            .iter()
            .any(|guard| guard.sign_at(&at(value)).unwrap() == 0)
    }

    #[test]
    fn one_frontier_freeze_preserves_whole_constant_cancellation_and_angle() {
        let cancellation = built("((1e16+1)-1e16)*x=1");
        assert_eq!(cancellation.polynomial.sign_at(&at(1.0)).unwrap(), 0);
        assert_eq!(cancellation.polynomial.degree(), Some(1));
        assert_eq!(cancellation.stats.constant_frontier_calls, 2);
        assert_eq!(cancellation.stats.mask_visits, cancellation.stats.ast_nodes);
        assert!(cancellation.stats.ast_nodes > cancellation.stats.constant_frontier_calls);

        let statement = parse_stmt("sin(30)*x=1");
        let Expr::Binary { left, .. } = &statement.left else {
            panic!("a product");
        };
        let mut canonical = Vec::new();
        for angle in [Angle::Radians, Angle::Degrees] {
            let frozen = crate::exact::value(left, angle);
            let replacement = Statement {
                left: mul(num(frozen), var(Var::X)),
                right: Some(num(1.0)),
            };
            let original = build(&statement, Var::X, angle).unwrap().unwrap();
            let replacement = build(&replacement, Var::X, angle).unwrap().unwrap();
            assert_eq!(
                original.polynomial.canonical().unwrap(),
                replacement.polynomial.canonical().unwrap()
            );
            assert_eq!(original.stats.constant_frontier_calls, 2);
            canonical.push(original.polynomial.canonical().unwrap());
        }
        assert_ne!(canonical[0], canonical[1]);
    }

    #[test]
    fn exact_binary_leaves_and_tiny_coefficients_survive_source_operations() {
        let binary = built("(x-0.1)^2=0");
        let decimal_ratio = built("(10*x-1)^2=0");
        assert_eq!(binary.polynomial.sign_at(&at(0.1)).unwrap(), 0);
        assert_eq!(decimal_ratio.polynomial.sign_at(&at(0.1)).unwrap(), 1);
        assert_ne!(
            binary.polynomial.canonical().unwrap(),
            decimal_ratio.polynomial.canonical().unwrap()
        );

        let tiny = Statement {
            left: mul(num(f64::from_bits(1)), var(Var::X)),
            right: Some(num(1.0)),
        };
        let tiny = build_stmt(&tiny).unwrap();
        assert_eq!(tiny.polynomial.degree(), Some(1));
        assert_eq!(tiny.polynomial.coeffs()[1].sign(), 1);
        assert_eq!(tiny.polynomial.sign_at(&at(f64::MAX)).unwrap(), -1);

        // An exactly cancelled coefficient is witnessed separately from an
        // interval that merely touches zero after subnormal multiplication.
        let enclosure = tiny.enclosures.as_ref().unwrap()[1];
        assert!(enclosure.lower <= f64::from_bits(1));
        assert!(enclosure.upper >= f64::from_bits(1));
        assert!(!enclosure.exact_zero);
    }

    #[test]
    fn inherited_holes_survive_zero_products_zero_powers_and_exponent_guards() {
        for input in ["(1/x)^0=1", "0*(1/x)=0", "(1/x)/(1/x)=1"] {
            let result = built(input);
            assert!(result.polynomial.is_zero(), "{input}");
            assert!(has_hole_at(&result, 0.0), "{input}");
            assert!(!result.constant_guards);
        }
        let exponent = built("x^((1/x)^0)=0");
        assert_eq!(exponent.polynomial.degree(), Some(1));
        assert!(has_hole_at(&exponent, 0.0));
        for input in ["(1/(x-x))^0=1", "(x-x)^-1=0", "x/(x-x)=0"] {
            let result = built(input);
            assert!(result.guards.iter().any(Polynomial::is_zero), "{input}");
        }
    }

    #[test]
    fn structural_extents_do_not_shrink_after_exact_cancellation() {
        // A structural coefficient extent of two cannot become a whole
        // exponent merely because its x coefficients cancel exactly.
        for input in ["(x^12-x^12)*x=0", "x^13=0", "x^(x-x+1)=0"] {
            assert!(try_build(input).is_none(), "{input}");
        }
        assert_eq!(built("(x^12-x^12)+x=0").polynomial.degree(), Some(1));
        // The existing rounded admission boundary still rounds this whole
        // variable-bearing exponent to one, while keeping its domain hole.
        let rounded = built("x^((1/x)^0+1e-20)=0");
        assert_eq!(rounded.polynomial.degree(), Some(1));
        assert!(has_hole_at(&rounded, 0.0));
    }

    #[test]
    fn mask_indexing_matches_existing_variables_and_never_evaluates_constants() {
        let statement = parse_stmt("sin(x)+sum(k+y,k,1,3)");
        let mut stats = Stats::default();
        let view = View::new(&statement, &mut stats).unwrap();
        for node in &view.nodes {
            assert_eq!(node.mask, node.expr.variables());
        }
        assert_eq!(stats.mask_visits, stats.ast_nodes);
        assert_eq!(stats.constant_frontier_calls, 0);

        let statement = parse_stmt("sin(x)+sqrt(-1)");
        let mut stats = Stats::default();
        let view = View::new(&statement, &mut stats).unwrap();
        let memo = filled(view.nodes.len(), || None).unwrap();
        let mut builder = Builder {
            view,
            memo,
            nodes: Vec::new(),
            guards: Vec::new(),
            one: 0,
            angle: Angle::Radians,
            var: Var::X,
            stats,
            frozen_inexact: false,
        };
        builder.one = builder
            .node(Operation::Constant(1.0_f64.to_bits()), 1)
            .unwrap();
        assert!(builder.extract(builder.view.left).unwrap().is_none());
        assert_eq!(builder.stats.constant_frontier_calls, 0);
        assert!(builder.memo.iter().all(Option::is_none));
    }

    #[test]
    fn index_and_exact_materialization_observe_request_cancellation() {
        let statement = parse_stmt("(x+1)^12+(x-1)^12=0");
        assert_cancelled(8, || build(&statement, Var::X, Angle::Radians));

        let nodes = [
            Node {
                operation: Operation::Constant(0.1_f64.to_bits()),
                extent: 1,
            },
            Node {
                operation: Operation::Multiply(0, 0),
                extent: 1,
            },
        ];
        assert_cancelled(8, || materialize(&nodes, 1, &[]));
    }

    fn call(function: Function, arguments: Vec<Expr>) -> Statement {
        Statement {
            left: ast_call(function, arguments),
            right: Some(num(0.0)),
        }
    }

    #[test]
    fn generated_midpoints_and_complex_quotients_keep_exact_algebra_and_domain() {
        let midpoint = build_stmt(&call(
            Function::Midpoint,
            vec![var(Var::X), neg(var(Var::X))],
        ))
        .unwrap();
        assert!(midpoint.polynomial.is_zero() && midpoint.constant_guards);

        for (function, zero_at_origin) in [
            (Function::QuotientReal, true),
            (Function::QuotientImag, false),
        ] {
            let quotient = build_stmt(&call(
                function,
                vec![var(Var::X), num(1.0), num(1.0), num(0.0)],
            ))
            .unwrap();
            assert_eq!(
                quotient.polynomial.sign_at(&at(0.0)).unwrap() == 0,
                zero_at_origin
            );
            assert!(!has_hole_at(&quotient, 0.0) && !quotient.constant_guards);
        }
        let pole = call(
            Function::QuotientReal,
            vec![var(Var::X), num(0.0), num(1.0), num(0.0)],
        );
        assert!(has_hole_at(&build_stmt(&pole).unwrap(), 0.0));
        let unsupported = call(
            Function::HypotSlope,
            vec![var(Var::X), num(1.0), num(1.0), num(0.0)],
        );
        assert!(build_stmt(&unsupported).is_none());
    }
}
