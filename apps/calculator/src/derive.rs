//! Symbolic AST differentiation while reading input: avoids finite-difference precision loss,
//! preserves exact/series/integral forms, and uses simplifying constructors (dropping 0s and 1s) so
//! repeated derivatives don't blow up.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::expr::{BinaryOp, Constant, Expr, Function, Series, Var};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum By {
    Axis(Var),
    /// The counting name of a series, the `t` of a path, or the name a
    /// derivative at a point binds for itself, or a function parameter.
    Index(usize),
}

/// The most parts a derivative may grow to. Each `diff` around another one
/// can multiply the size of the tree, and past this it is no longer a
/// calculation anybody typed.
pub const LARGEST: usize = 20_000;

pub fn derivative(expr: &Expr, by: By) -> Result<Expr, crate::locale::Error> {
    crate::work::grow(|| {
        if expr.has_flow() {
            return Err(crate::locale::error(
                "The derivative of a flow is not one this calculator works out",
                &[],
            ));
        }
        let recipes = Recipes::default();
        let root = recipes.input(expr);
        recipes.mentions(root, by);
        let slope = recipes.derive(root, by)?;
        if recipes.stream(slope).take(LARGEST + 1).count() > LARGEST {
            return Err(crate::locale::error(
                "This derivative grows too large to work out",
                &[],
            ));
        }
        let mut slope = recipes.copy(slope);
        crate::expr::classify_powers(&mut slope);
        Ok(slope)
    })
}

/// The replacement's original scope and the scope it enters. Only the
/// destination loses an explicitly eliminated binding.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Substitution {
    pub source_depth: usize,
    pub destination_depth: usize,
    pub eliminated: Option<usize>,
}

/// Replace a name without capturing the replacement's local binders, with
/// nothing to pay for it: what a bounded substitution is checked against.
#[cfg(test)]
pub fn substitute(expr: &Expr, by: By, with: &Expr, context: Substitution) -> Expr {
    let mut unbounded = usize::MAX;
    substitute_within(expr, by, with, context, &mut unbounded)
        .expect("a tree that fits in memory has fewer parts than usize::MAX")
}

/// Capture-avoiding substitution bounded by allowance: stops copying once parts exceed allowance
/// (never materializing a refused tree), leaving allowance unchanged on refusal.
pub fn substitute_within(
    expr: &Expr,
    by: By,
    with: &Expr,
    context: Substitution,
    allowance: &mut usize,
) -> Option<Expr> {
    crate::work::grow(|| {
        let budget = Budget {
            left: AtomicUsize::new(*allowance),
            spent: AtomicBool::new(false),
            replacement: parts_up_to(with, allowance.saturating_add(1)),
        };
        let substituted = substitute_scoped(expr, Some(by), with, context, &budget);
        if budget.spent.load(Ordering::Relaxed) {
            return None;
        }
        *allowance = budget.left.load(Ordering::Relaxed);
        Some(substituted)
    })
}

/// Atomics because deep trees may continue on another thread's stack.
struct Budget {
    left: AtomicUsize,
    spent: AtomicBool,
    /// How many parts each copy of the replacement adds.
    replacement: usize,
}

impl Budget {
    fn pay(&self, parts: usize) -> bool {
        if self.spent.load(Ordering::Relaxed) {
            return false;
        }
        match self.left.load(Ordering::Relaxed).checked_sub(parts) {
            Some(rest) => {
                self.left.store(rest, Ordering::Relaxed);
                true
            }
            None => {
                self.spent.store(true, Ordering::Relaxed);
                false
            }
        }
    }
}

pub fn parts_up_to(expr: &Expr, most: usize) -> usize {
    fn count(expr: &Expr, most: usize) -> usize {
        crate::work::grow(|| {
            crate::work::checkpoint();
            let mut total = 1_usize;
            let mut add = |part: &Expr| {
                if total < most {
                    total = total.saturating_add(count(part, most - total)).min(most);
                }
            };
            match expr {
                Expr::Number(_)
                | Expr::Decimal { .. }
                | Expr::Constant(_)
                | Expr::Variable(_)
                | Expr::Index(_)
                | Expr::AngleUnit
                | Expr::Imaginary => {}
                Expr::Series { term, from, to, .. } => {
                    add(term);
                    add(from);
                    add(to);
                }
                Expr::Flow(flow) => flow.parts().for_each(&mut add),
                Expr::Negate(inner) | Expr::Factorial(inner) => add(inner),
                Expr::Binary { left, right, .. } => {
                    add(left);
                    add(right);
                }
                Expr::Call { arguments, .. } => arguments.iter().for_each(&mut add),
            }
            total
        })
    }
    count(expr, most.max(1))
}

fn substitute_scoped(
    expr: &Expr,
    by: Option<By>,
    with: &Expr,
    context: Substitution,
    budget: &Budget,
) -> Expr {
    crate::work::grow(|| {
        let again = |part: &Expr| Box::new(substitute_scoped(part, by, with, context, budget));
        let moved = |slot: usize| {
            if context.eliminated.is_some_and(|removed| slot > removed) {
                slot.checked_sub(1).expect("surviving slot")
            } else {
                slot
            }
        };
        let replacement = || {
            // A refused substitution is thrown away whole, so what stands in
            // for an unpaid copy is never seen.
            if !budget.pay(budget.replacement) {
                return Expr::Number(f64::NAN);
            }
            let mut replacement = with.clone();
            let offset = isize::try_from(context.destination_depth).expect("destination depth")
                - isize::try_from(context.source_depth).expect("source depth");
            crate::expr::relocate(&mut replacement, context.source_depth, offset);
            replacement
        };
        let replaced = match expr {
            Expr::Variable(var) => by == Some(By::Axis(*var)),
            Expr::Index(slot) => by == Some(By::Index(*slot)),
            _ => false,
        };
        if !replaced && !budget.pay(1) {
            return Expr::Number(f64::NAN);
        }
        match expr {
            Expr::Variable(var) if by == Some(By::Axis(*var)) => replacement(),
            Expr::Index(slot) if by == Some(By::Index(*slot)) => replacement(),
            Expr::Index(slot) => Expr::Index(moved(*slot)),
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::AngleUnit
            | Expr::Imaginary => expr.clone(),
            Expr::Series {
                kind,
                slot,
                term,
                from,
                to,
            } => {
                let term_by = if by == Some(By::Index(*slot)) {
                    None
                } else {
                    by
                };
                Expr::Series {
                    kind: *kind,
                    slot: moved(*slot),
                    term: Box::new(substitute_scoped(
                        term,
                        term_by,
                        with,
                        Substitution {
                            destination_depth: context.destination_depth + 1,
                            ..context
                        },
                        budget,
                    )),
                    from: again(from),
                    to: again(to),
                }
            }
            Expr::Flow(flow) => {
                // Its own `t` and names hide whatever slots they count in.
                let own = |by: Option<By>| match by {
                    Some(By::Index(slot))
                        if (flow.slot..flow.slot + flow.bound()).contains(&slot) =>
                    {
                        None
                    }
                    by => by,
                };
                let within = |part: &Expr| {
                    substitute_scoped(
                        part,
                        own(by),
                        with,
                        Substitution {
                            destination_depth: context.destination_depth + flow.bound(),
                            ..context
                        },
                        budget,
                    )
                };
                let around = |part: &Expr| substitute_scoped(part, by, with, context, budget);
                Expr::Flow(Box::new(crate::expr::Flow {
                    motion: flow.motion,
                    slot: moved(flow.slot),
                    names: flow.names.clone(),
                    rates: flow.rates.iter().map(within).collect(),
                    start: flow.start.iter().map(around).collect(),
                    from: around(&flow.from),
                    to: around(&flow.to),
                    of: flow.of.iter().map(within).collect(),
                }))
            }
            Expr::Negate(inner) => Expr::Negate(again(inner)),
            Expr::Factorial(inner) => Expr::Factorial(again(inner)),
            Expr::Binary { op, left, right } => Expr::Binary {
                op: *op,
                left: again(left),
                right: again(right),
            },
            Expr::Call {
                function,
                arguments,
            } => Expr::Call {
                function: *function,
                arguments: arguments
                    .iter()
                    .map(|argument| substitute_scoped(argument, by, with, context, budget))
                    .collect(),
            },
        }
    })
}

#[cfg(test)]
pub fn size(expr: &Expr) -> usize {
    crate::work::grow(|| {
        1 + match expr {
            Expr::Number(_)
            | Expr::Decimal { .. }
            | Expr::Constant(_)
            | Expr::Variable(_)
            | Expr::Index(_)
            | Expr::AngleUnit
            | Expr::Imaginary => 0,
            Expr::Series { term, from, to, .. } => size(term) + size(from) + size(to),
            Expr::Flow(flow) => flow.parts().map(size).sum(),
            Expr::Negate(inner) | Expr::Factorial(inner) => size(inner),
            Expr::Binary { left, right, .. } => size(left) + size(right),
            Expr::Call { arguments, .. } => arguments.iter().map(size).sum(),
        }
    })
}

// Flat recipe arena index: reusing inputs/slopes never clones expanded subtrees, letting dead
// products simplify after semantic derivative checks without materializing discarded slopes.
type Recipe = usize;

#[derive(Clone, Copy)]
enum Shape {
    Number(f64),
    Decimal(usize),
    Constant(Constant),
    Variable(Var),
    Index(usize),
    AngleUnit,
    Imaginary,
    Negate,
    Factorial,
    Binary(BinaryOp),
    Series(Series, usize),
    Call(Function, usize),
}

impl Shape {
    const fn children(self) -> usize {
        match self {
            Self::Number(_)
            | Self::Decimal(_)
            | Self::Constant(_)
            | Self::Variable(_)
            | Self::Index(_)
            | Self::AngleUnit
            | Self::Imaginary => 0,
            Self::Negate | Self::Factorial => 1,
            Self::Binary(_) => 2,
            Self::Series(_, _) => 3,
            Self::Call(_, count) => count,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum View {
    Substitute {
        by: Option<By>,
        with: Recipe,
        context: Substitution,
    },
    Relocate {
        depth: usize,
        shift: isize,
    },
}

enum Record {
    Node { shape: Shape, children: Vec<Recipe> },
    View { inner: Recipe, view: View },
}

#[derive(Default)]
struct Recipes {
    records: std::sync::Mutex<Vec<Record>>,
    decimals: std::sync::Mutex<Vec<(f64, Box<str>, i32)>>,
    mentioned: std::sync::Mutex<std::collections::HashMap<(Recipe, By), bool>>,
    slopes: std::sync::Mutex<std::collections::HashMap<(Recipe, By), Recipe>>,
    views: std::sync::Mutex<std::collections::HashMap<(Recipe, View), Recipe>>,
}

// Unwind TryReserveError to match worker's calculation-failure route.
fn push<T>(values: &mut Vec<T>, value: T) {
    crate::work::checkpoint();
    values.try_reserve(1).unwrap_or_else(|error| {
        std::panic::resume_unwind(Box::new(error));
    });
    values.push(value);
}

fn remember<K: Eq + std::hash::Hash, V>(
    values: &std::sync::Mutex<std::collections::HashMap<K, V>>,
    key: K,
    value: V,
) {
    crate::work::checkpoint();
    let mut values = values.lock().expect("recipe metadata");
    values.try_reserve(1).unwrap_or_else(|error| {
        std::panic::resume_unwind(Box::new(error));
    });
    values.insert(key, value);
}

impl Recipes {
    fn record(&self, record: Record) -> Recipe {
        let mut records = self.records.lock().expect("recipe metadata");
        let index = records.len();
        push(&mut records, record);
        index
    }

    fn node(&self, shape: Shape, children: &[Recipe]) -> Recipe {
        let mut kept = Vec::new();
        for child in children {
            push(&mut kept, *child);
        }
        self.record(Record::Node {
            shape,
            children: kept,
        })
    }

    fn input(&self, expr: &Expr) -> Recipe {
        crate::work::grow(|| {
            crate::work::checkpoint();
            let mut children = Vec::new();
            let shape = match expr {
                Expr::Number(value) => Shape::Number(*value),
                Expr::Decimal {
                    value,
                    digits,
                    exp10,
                } => {
                    let mut decimals = self.decimals.lock().expect("recipe metadata");
                    let id = decimals.len();
                    push(&mut decimals, (*value, digits.clone(), *exp10));
                    Shape::Decimal(id)
                }
                Expr::Constant(constant) => Shape::Constant(*constant),
                Expr::Variable(var) => Shape::Variable(*var),
                Expr::Index(slot) => Shape::Index(*slot),
                Expr::AngleUnit => Shape::AngleUnit,
                Expr::Imaginary => Shape::Imaginary,
                // [`derivative`] refuses a flow before reading it here.
                Expr::Flow(_) => Shape::Number(f64::NAN),
                Expr::Negate(inner) | Expr::Factorial(inner) => {
                    push(&mut children, self.input(inner));
                    if matches!(expr, Expr::Negate(_)) {
                        Shape::Negate
                    } else {
                        Shape::Factorial
                    }
                }
                Expr::Binary { op, left, right } => {
                    push(&mut children, self.input(left));
                    push(&mut children, self.input(right));
                    Shape::Binary(*op)
                }
                Expr::Series {
                    kind,
                    slot,
                    term,
                    from,
                    to,
                } => {
                    push(&mut children, self.input(term));
                    push(&mut children, self.input(from));
                    push(&mut children, self.input(to));
                    Shape::Series(*kind, *slot)
                }
                Expr::Call {
                    function,
                    arguments,
                } => {
                    for argument in arguments {
                        push(&mut children, self.input(argument));
                    }
                    Shape::Call(*function, arguments.len())
                }
            };
            self.record(Record::Node { shape, children })
        })
    }

    fn view(&self, inner: Recipe, view: View) -> Recipe {
        if matches!(view, View::Relocate { shift: 0, .. }) {
            return inner;
        }
        crate::work::checkpoint();
        if let Some(recipe) = self
            .views
            .lock()
            .expect("recipe metadata")
            .get(&(inner, view))
        {
            return *recipe;
        }
        let recipe = self.record(Record::View { inner, view });
        remember(&self.views, (inner, view), recipe);
        recipe
    }

    fn viewing(&self, recipe: Recipe) -> Option<(Recipe, View)> {
        crate::work::checkpoint();
        match &self.records.lock().expect("recipe metadata")[recipe] {
            Record::View { inner, view } => Some((*inner, *view)),
            Record::Node { .. } => None,
        }
    }

    fn replacement(&self, inner: Recipe, view: View) -> Option<(Recipe, View)> {
        let View::Substitute { by, with, context } = view else {
            return None;
        };
        let matched = match self.shape(inner) {
            Shape::Variable(var) => by == Some(By::Axis(var)),
            Shape::Index(slot) => by == Some(By::Index(slot)),
            _ => false,
        };
        matched.then(|| {
            (
                with,
                View::Relocate {
                    depth: context.source_depth,
                    shift: isize::try_from(context.destination_depth).expect("destination depth")
                        - isize::try_from(context.source_depth).expect("source depth"),
                },
            )
        })
    }

    fn shape(&self, recipe: Recipe) -> Shape {
        crate::work::grow(|| {
            crate::work::checkpoint();
            let Some((inner, view)) = self.viewing(recipe) else {
                return match &self.records.lock().expect("recipe metadata")[recipe] {
                    Record::Node { shape, .. } => *shape,
                    Record::View { .. } => unreachable!(),
                };
            };
            let (inner, view) = self.replacement(inner, view).unwrap_or((inner, view));
            let shape = self.shape(inner);
            let moved = |slot: usize| match view {
                View::Substitute { context, .. }
                    if context.eliminated.is_some_and(|removed| slot > removed) =>
                {
                    slot.checked_sub(1).expect("surviving slot")
                }
                View::Relocate { depth, shift } if slot >= depth => {
                    slot.checked_add_signed(shift).expect("relocated slot")
                }
                _ => slot,
            };
            match shape {
                Shape::Index(slot) => Shape::Index(moved(slot)),
                Shape::Series(kind, slot) => Shape::Series(kind, moved(slot)),
                other => other,
            }
        })
    }

    fn child(&self, recipe: Recipe, index: usize) -> Recipe {
        crate::work::grow(|| {
            crate::work::checkpoint();
            let Some((inner, view)) = self.viewing(recipe) else {
                return match &self.records.lock().expect("recipe metadata")[recipe] {
                    Record::Node { children, .. } => children[index],
                    Record::View { .. } => unreachable!(),
                };
            };
            let (inner, mut view) = self.replacement(inner, view).unwrap_or((inner, view));
            if let (Shape::Series(_, slot), View::Substitute { by, context, .. }) =
                (self.shape(inner), &mut view)
            {
                if index == 0 {
                    if *by == Some(By::Index(slot)) {
                        *by = None;
                    }
                    context.destination_depth = context
                        .destination_depth
                        .checked_add(1)
                        .expect("destination depth");
                }
            }
            self.view(self.child(inner, index), view)
        })
    }

    fn mentions(&self, recipe: Recipe, by: By) -> bool {
        crate::work::grow(|| {
            crate::work::checkpoint();
            if let Some(found) = self
                .mentioned
                .lock()
                .expect("recipe metadata")
                .get(&(recipe, by))
            {
                return *found;
            }
            let shape = self.shape(recipe);
            let mut found = match shape {
                Shape::Variable(var) => by == By::Axis(var),
                Shape::Index(slot) => by == By::Index(slot),
                _ => false,
            };
            // Metadata visits every child, including syntax the semantic rule
            // deliberately never differentiates. It cannot introduce an error.
            for index in 0..shape.children() {
                crate::work::checkpoint();
                found |= self.mentions(self.child(recipe, index), by);
            }
            remember(&self.mentioned, (recipe, by), found);
            found
        })
    }

    fn derive(&self, recipe: Recipe, by: By) -> Result<Recipe, crate::locale::Error> {
        crate::work::grow(|| {
            crate::work::checkpoint();
            if let Some(slope) = self
                .slopes
                .lock()
                .expect("recipe metadata")
                .get(&(recipe, by))
            {
                return Ok(*slope);
            }
            let slope = if !self.mentions(recipe, by) {
                self.number(0.0)
            } else {
                match self.shape(recipe) {
                    Shape::Number(_)
                    | Shape::Decimal(_)
                    | Shape::Constant(_)
                    | Shape::Variable(_)
                    | Shape::Index(_)
                    | Shape::AngleUnit
                    | Shape::Imaginary => self.number(1.0),
                    Shape::Negate => self.negate(self.derive(self.child(recipe, 0), by)?),
                    Shape::Factorial => {
                        return Err(crate::locale::error(
                            "The derivative of a factorial is not one this calculator works out",
                            &[],
                        ))
                    }
                    Shape::Binary(op) => {
                        let (a, b) = (self.child(recipe, 0), self.child(recipe, 1));
                        // Both derivatives are checked before any zero rewrite.
                        let (da, db) = (self.derive(a, by)?, self.derive(b, by)?);
                        match op {
                            BinaryOp::Add => self.add(da, db),
                            BinaryOp::Subtract => self.subtract(da, db),
                            BinaryOp::Multiply => self.add(self.times(da, b), self.times(a, db)),
                            BinaryOp::Divide => self.subtract(
                                self.divide(da, b),
                                self.divide(self.times(a, db), self.power(b, self.number(2.0))),
                            ),
                            BinaryOp::Power | BinaryOp::OddRootPower { .. } => {
                                self.power_slope(a, b, da, db, by)
                            }
                            BinaryOp::Remainder => self.remainder_slope(a, b, da, db),
                        }
                    }
                    Shape::Series(kind, slot) => {
                        let (term, from, to) = (
                            self.child(recipe, 0),
                            self.child(recipe, 1),
                            self.child(recipe, 2),
                        );
                        match kind {
                            Series::Sum => {
                                // Between count changes, every sampled index
                                // moves with the lower bound. Its derivative
                                // enters the term one binding deeper.
                                let mut slope = self.derive(term, by)?;
                                if self.mentions(term, By::Index(slot)) {
                                    let movement = self.derive(from, by)?;
                                    if !self.is(movement, 0.0) {
                                        let index_slope = self.derive(term, By::Index(slot))?;
                                        let movement = self.view(movement, View::Relocate { depth: slot, shift: 1 });
                                        slope = self.add(slope, self.times(index_slope, movement));
                                    }
                                }
                                self.series(Series::Sum, slot, slope, from, to)
                            }
                            Series::Product => return Err(crate::locale::error("The derivative of a product series is not one this calculator works out", &[])),
                            Series::Iterate | Series::Escape | Series::Orbit => return Err(crate::locale::error("The derivative of an iteration is not one this calculator works out", &[])),
                            Series::Family => return Err(crate::locale::error("The derivative of a family is not one this calculator works out", &[])),
                            Series::Integral => {
                                let inside = self.series(Series::Integral, slot, self.derive(term, by)?, from, to);
                                let end = |bound| -> Result<Recipe, crate::locale::Error> {
                                    let moves = self.derive(bound, by)?;
                                    Ok(if self.is(moves, 0.0) { moves } else {
                                        self.times(self.view(term, View::Substitute {
                                            by: Some(By::Index(slot)), with: bound,
                                            context: Substitution { source_depth: slot, destination_depth: slot, eliminated: Some(slot) },
                                        }), moves)
                                    })
                                };
                                self.add(self.subtract(inside, end(from)?), end(to)?)
                            }
                        }
                    }
                    Shape::Call(function, count) => {
                        self.function_slope(function, recipe, count, by)?
                    }
                }
            };
            remember(&self.slopes, (recipe, by), slope);
            Ok(slope)
        })
    }

    fn power_slope(&self, a: Recipe, b: Recipe, da: Recipe, db: Recipe, by: By) -> Recipe {
        if !self.mentions(b, by) {
            return self.times(
                self.times(b, self.power(a, self.subtract(b, self.number(1.0)))),
                da,
            );
        }
        let whole = self.power(a, b);
        if !self.mentions(a, by) {
            return self.times(self.times(whole, self.call(Function::Ln, a)), db);
        }
        self.times(
            whole,
            self.add(
                self.times(db, self.call(Function::Ln, a)),
                self.divide(self.times(b, da), a),
            ),
        )
    }

    fn function_slope(
        &self,
        function: Function,
        recipe: Recipe,
        count: usize,
        by: By,
    ) -> Result<Recipe, crate::locale::Error> {
        crate::work::grow(|| {
            let argument = |index| {
                if index < count {
                    self.child(recipe, index)
                } else {
                    self.number(f64::NAN)
                }
            };
            let g = argument(0);
            let dg = self.derive(g, by)?;
            let angle = || self.node(Shape::AngleUnit, &[]);
            Ok(match function {
                Function::Sin => self.times(self.times(self.call(Function::Cos, g), angle()), dg),
                Function::Cos => {
                    self.negate(self.times(self.times(self.call(Function::Sin, g), angle()), dg))
                }
                Function::Tan => self.times(
                    self.times(
                        self.add(
                            self.number(1.0),
                            self.power(self.call(Function::Tan, g), self.number(2.0)),
                        ),
                        angle(),
                    ),
                    dg,
                ),
                Function::Asin => {
                    self.divide(dg, self.times(self.root_of_one_less_square(g), angle()))
                }
                Function::Acos => self
                    .negate(self.divide(dg, self.times(self.root_of_one_less_square(g), angle()))),
                Function::Atan => self.divide(
                    dg,
                    self.times(
                        self.add(self.number(1.0), self.power(g, self.number(2.0))),
                        angle(),
                    ),
                ),
                Function::Atan2 => {
                    let b = argument(1);
                    let db = self.derive(b, by)?;
                    let determinant = self.subtract(self.times(b, dg), self.times(g, db));
                    if self.is(determinant, 0.0) {
                        self.number(0.0)
                    } else {
                        self.divide(self.calls(Function::QuotientImag, &[b, g, db, dg]), angle())
                    }
                }
                Function::Sinh => self.times(self.call(Function::Cosh, g), dg),
                Function::Cosh => self.times(self.call(Function::Sinh, g), dg),
                Function::Tanh => self.times(
                    self.subtract(
                        self.number(1.0),
                        self.power(self.call(Function::Tanh, g), self.number(2.0)),
                    ),
                    dg,
                ),
                Function::Exp => self.times(self.call(Function::Exp, g), dg),
                Function::Ln => self.divide(dg, g),
                Function::Log if count >= 2 => {
                    // The first argument's derivative was checked above, before
                    // the synthetic quotient checks ln(value), then ln(base).
                    let quotient = self.binary(
                        BinaryOp::Divide,
                        self.call(Function::Ln, argument(1)),
                        self.call(Function::Ln, g),
                    );
                    self.derive(quotient, by)?
                }
                Function::Log => {
                    self.divide(dg, self.times(g, self.number(std::f64::consts::LN_10)))
                }
                Function::Log2 => {
                    self.divide(dg, self.times(g, self.number(std::f64::consts::LN_2)))
                }
                Function::Sqrt => self.divide(
                    dg,
                    self.times(self.number(2.0), self.call(Function::Sqrt, g)),
                ),
                Function::Cbrt => self.divide(
                    dg,
                    self.times(
                        self.number(3.0),
                        self.power(self.call(Function::Cbrt, g), self.number(2.0)),
                    ),
                ),
                Function::Abs => self.abs_slope(g, dg),
                Function::Sign => self.binary(
                    BinaryOp::Divide,
                    self.times(
                        self.call(Function::Sign, self.call(Function::Abs, g)),
                        self.subtract(
                            dg,
                            self.times(self.call(Function::Sign, g), self.abs_slope(g, dg)),
                        ),
                    ),
                    self.call(Function::Abs, g),
                ),
                Function::Re | Function::Im | Function::Conj => self.call(function, dg),
                Function::Arg => self.divide(self.call(Function::Im, self.divide(dg, g)), angle()),
                Function::Floor
                | Function::Ceil
                | Function::Round
                | Function::IsPrime
                | Function::PrimePi
                | Function::Mobius
                | Function::Gcd
                | Function::Lcm => self.number(0.0),
                Function::Min | Function::Max => {
                    let lean = if function == Function::Max { 0.5 } else { -0.5 };
                    let mut kept = g;
                    let mut slope = self.derive(g, by)?;
                    for index in 1..count {
                        crate::work::checkpoint();
                        let other = argument(index);
                        let other_slope = self.derive(other, by)?;
                        let ahead = self.call(Function::Sign, self.subtract(kept, other));
                        slope = self.add(
                            self.midpoint(slope, other_slope),
                            self.times(
                                self.times(self.number(lean), ahead),
                                self.subtract(slope, other_slope),
                            ),
                        );
                        kept = self.calls(function, &[kept, other]);
                    }
                    slope
                }
                Function::Modulo => {
                    let b = argument(1);
                    self.remainder_slope(g, b, dg, self.derive(b, by)?)
                }
                Function::Hypot => {
                    let b = argument(1);
                    let db = self.derive(b, by)?;
                    let numerator = self.add(self.times(g, dg), self.times(b, db));
                    if self.is(numerator, 0.0) {
                        self.number(0.0)
                    } else {
                        self.calls(Function::HypotSlope, &[g, b, dg, db])
                    }
                }
                Function::HypotSlope => {
                    let (b, da, db) = (argument(1), argument(2), argument(3));
                    let quotient = self.divide(
                        self.add(self.times(g, da), self.times(b, db)),
                        self.calls(Function::Hypot, &[g, b]),
                    );
                    self.derive(quotient, by)?
                }
                Function::Midpoint => self.midpoint(dg, self.derive(argument(1), by)?),
                Function::QuotientReal | Function::QuotientImag => {
                    // q = N/D, r = D'/D: q' = N'/D - q*r.
                    // Keep both component operations available to nested diff.
                    let (b, c, d) = (argument(1), argument(2), argument(3));
                    let (db, dc, dd) = (
                        self.derive(b, by)?,
                        self.derive(c, by)?,
                        self.derive(d, by)?,
                    );
                    let component = |kind, nr, ni| self.calls(kind, &[g, b, nr, ni]);
                    let qr = component(Function::QuotientReal, c, d);
                    let qi = component(Function::QuotientImag, c, d);
                    let rr = component(Function::QuotientReal, dg, db);
                    let ri = component(Function::QuotientImag, dg, db);
                    if function == Function::QuotientReal {
                        self.add(
                            self.subtract(component(function, dc, dd), self.times(qr, rr)),
                            self.times(qi, ri),
                        )
                    } else {
                        self.subtract(
                            self.subtract(component(function, dc, dd), self.times(qr, ri)),
                            self.times(qi, rr),
                        )
                    }
                }
                Function::Gamma => {
                    return Err(crate::locale::error(
                        "The derivative of gamma is not one this calculator works out",
                        &[],
                    ))
                }
                Function::Zeta => {
                    return Err(crate::locale::error(
                        "The derivative of zeta is not one this calculator works out",
                        &[],
                    ))
                }
                Function::BesselJ => {
                    if self.mentions(g, by) {
                        return Err(crate::locale::error("The derivative of the order of besselj is not one this calculator works out", &[]));
                    }
                    let x = argument(1);
                    let dx = self.derive(x, by)?;
                    let neighbour =
                        |step| self.calls(Function::BesselJ, &[self.add(g, self.number(step)), x]);
                    self.times(
                        self.divide(
                            self.subtract(neighbour(-1.0), neighbour(1.0)),
                            self.number(2.0),
                        ),
                        dx,
                    )
                }
            })
        })
    }

    fn remainder_slope(&self, a: Recipe, b: Recipe, da: Recipe, db: Recipe) -> Recipe {
        self.subtract(
            da,
            self.times(
                self.times(self.call(Function::Sign, b), db),
                self.call(Function::Floor, self.divide(a, self.call(Function::Abs, b))),
            ),
        )
    }

    fn abs_slope(&self, g: Recipe, dg: Recipe) -> Recipe {
        self.call(
            Function::Re,
            self.times(self.call(Function::Conj, self.call(Function::Sign, g)), dg),
        )
    }

    fn root_of_one_less_square(&self, g: Recipe) -> Recipe {
        self.call(
            Function::Sqrt,
            self.subtract(self.number(1.0), self.power(g, self.number(2.0))),
        )
    }

    fn number(&self, value: f64) -> Recipe {
        self.node(Shape::Number(value), &[])
    }
    fn is(&self, recipe: Recipe, value: f64) -> bool {
        matches!(self.shape(recipe), Shape::Number(found) if found == value)
    }
    fn call(&self, function: Function, argument: Recipe) -> Recipe {
        self.calls(function, &[argument])
    }
    fn calls(&self, function: Function, arguments: &[Recipe]) -> Recipe {
        self.node(Shape::Call(function, arguments.len()), arguments)
    }
    fn binary(&self, op: BinaryOp, left: Recipe, right: Recipe) -> Recipe {
        self.node(Shape::Binary(op), &[left, right])
    }
    fn series(&self, kind: Series, slot: usize, term: Recipe, from: Recipe, to: Recipe) -> Recipe {
        self.node(Shape::Series(kind, slot), &[term, from, to])
    }

    fn add(&self, left: Recipe, right: Recipe) -> Recipe {
        match (self.shape(left), self.shape(right)) {
            (Shape::Number(0.0), _) => right,
            (_, Shape::Number(0.0)) => left,
            (Shape::Number(a), Shape::Number(b)) => self.number(a + b),
            _ => self.binary(BinaryOp::Add, left, right),
        }
    }

    fn subtract(&self, left: Recipe, right: Recipe) -> Recipe {
        match (self.shape(left), self.shape(right)) {
            (_, Shape::Number(0.0)) => left,
            (Shape::Number(0.0), _) => self.negate(right),
            (Shape::Number(a), Shape::Number(b)) => self.number(a - b),
            _ => self.binary(BinaryOp::Subtract, left, right),
        }
    }

    fn times(&self, left: Recipe, right: Recipe) -> Recipe {
        match (self.shape(left), self.shape(right)) {
            (Shape::Number(0.0), _) | (_, Shape::Number(0.0)) => self.number(0.0),
            (Shape::Number(1.0), _) => right,
            (_, Shape::Number(1.0)) => left,
            (Shape::Number(a), Shape::Number(b)) => self.number(a * b),
            _ => self.binary(BinaryOp::Multiply, left, right),
        }
    }

    fn divide(&self, left: Recipe, right: Recipe) -> Recipe {
        if self.is(left, 0.0) {
            self.number(0.0)
        } else if self.is(right, 1.0) {
            left
        } else {
            self.binary(BinaryOp::Divide, left, right)
        }
    }

    fn power(&self, base: Recipe, exponent: Recipe) -> Recipe {
        if self.is(exponent, 1.0) {
            base
        } else if self.is(exponent, 0.0) {
            self.number(1.0)
        } else {
            self.binary(BinaryOp::Power, base, exponent)
        }
    }

    fn negate(&self, inner: Recipe) -> Recipe {
        match self.shape(inner) {
            Shape::Number(value) => self.number(-value),
            Shape::Negate => self.child(inner, 0),
            _ => self.node(Shape::Negate, &[inner]),
        }
    }

    fn midpoint(&self, left: Recipe, right: Recipe) -> Recipe {
        match (self.shape(left), self.shape(right)) {
            (Shape::Number(a), Shape::Number(b)) => {
                self.number(if a.is_finite() && b.is_finite() {
                    a.midpoint(b)
                } else {
                    (a + b) / 2.0
                })
            }
            _ => self.calls(Function::Midpoint, &[left, right]),
        }
    }

    fn stream(&self, root: Recipe) -> Stream<'_> {
        let mut frames = Vec::new();
        push(&mut frames, (root, None));
        Stream {
            recipes: self,
            frames,
        }
    }

    fn copy(&self, recipe: Recipe) -> Expr {
        crate::work::grow(|| {
            crate::work::checkpoint();
            let child = |index| self.copy(self.child(recipe, index));
            let boxed = |index| Box::new(child(index));
            match self.shape(recipe) {
                Shape::Number(value) => Expr::Number(value),
                Shape::Decimal(id) => {
                    let decimals = self.decimals.lock().expect("recipe metadata");
                    let (value, digits, exp10) = &decimals[id];
                    Expr::Decimal {
                        value: *value,
                        digits: digits.clone(),
                        exp10: *exp10,
                    }
                }
                Shape::Constant(constant) => Expr::Constant(constant),
                Shape::Variable(var) => Expr::Variable(var),
                Shape::Index(slot) => Expr::Index(slot),
                Shape::AngleUnit => Expr::AngleUnit,
                Shape::Imaginary => Expr::Imaginary,
                Shape::Negate => Expr::Negate(boxed(0)),
                Shape::Factorial => Expr::Factorial(boxed(0)),
                Shape::Binary(op) => Expr::Binary {
                    op,
                    left: boxed(0),
                    right: boxed(1),
                },
                Shape::Series(kind, slot) => Expr::Series {
                    kind,
                    slot,
                    term: boxed(0),
                    from: boxed(1),
                    to: boxed(2),
                },
                Shape::Call(function, count) => {
                    let mut arguments = Vec::new();
                    for index in 0..count {
                        push(&mut arguments, child(index));
                    }
                    Expr::Call {
                        function,
                        arguments,
                    }
                }
            }
        })
    }
}

// Each frame retains only a handle and the next child, never a copied argument
// list. Shared recipes are visited again on every occurrence in the final tree.
struct Stream<'a> {
    recipes: &'a Recipes,
    frames: Vec<(Recipe, Option<usize>)>,
}

impl Iterator for Stream<'_> {
    type Item = Recipe;

    fn next(&mut self) -> Option<Recipe> {
        loop {
            crate::work::checkpoint();
            let (recipe, next) = self.frames.last_mut()?;
            let recipe = *recipe;
            let Some(index) = *next else {
                *next = Some(0);
                return Some(recipe);
            };
            if index < self.recipes.shape(recipe).children() {
                *next = Some(index + 1);
                let child = self.recipes.child(recipe, index);
                push(&mut self.frames, (child, None));
            } else {
                self.frames.pop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{derivative, size, substitute, By, LARGEST};
    use crate::eval::{evaluate, Angle, Point};
    use crate::expr::{Expr, Series, Var};
    use crate::test_support::ast::{add, fact, mul, neg, num, series, var};
    use crate::test_support::{
        assert_cancelled, assert_near, assert_rel_lt, eval_complex, eval_in, eval_rad, exact_rad,
        parse_expr as read,
    };

    fn derive_x(expr: &Expr) -> Result<Expr, crate::locale::Error> {
        derivative(expr, By::Axis(Var::X))
    }

    fn derive_str(input: &str) -> Result<Expr, crate::locale::Error> {
        derive_x(&read(input))
    }

    fn slope(input: &str, x: f64) -> f64 {
        let slope = derive_str(input).expect("a derivative");
        evaluate(&slope, Point::at(x, 0.0), Angle::Radians)
    }

    fn measured(input: &str, x: f64) -> f64 {
        let expr = read(input);
        let step = 1e-5 * x.abs().max(1.0);
        let at = |x: f64| evaluate(&expr, Point::at(x, 0.0), Angle::Radians);
        (at(x + step) - at(x - step)) / (2.0 * step)
    }

    #[test]
    fn a_bounded_substitution_pays_for_exactly_the_parts_it_builds() {
        use super::{parts_up_to, substitute_within, Substitution};
        let context = Substitution {
            source_depth: 0,
            destination_depth: 0,
            eliminated: None,
        };
        let expr = read("x*x + sin(x) - 2");
        let with = read("y + 1");
        let whole = substitute(&expr, By::Axis(Var::X), &with, context);
        let parts = size(&whole);
        assert_eq!(parts, size(&expr) + 3 * (size(&with) - 1));
        assert_eq!(parts_up_to(&whole, usize::MAX), parts);
        assert_eq!(parts_up_to(&whole, 4), 4);

        let mut allowance = parts + 5;
        let within = substitute_within(&expr, By::Axis(Var::X), &with, context, &mut allowance);
        assert_eq!(within.as_ref(), Some(&whole));
        assert_eq!(allowance, 5, "what it built was paid for");

        let mut allowance = parts;
        assert!(
            substitute_within(&expr, By::Axis(Var::X), &with, context, &mut allowance).is_some()
        );
        assert_eq!(allowance, 0);

        let mut allowance = parts - 1;
        assert_eq!(
            substitute_within(&expr, By::Axis(Var::X), &with, context, &mut allowance),
            None
        );
        assert_eq!(allowance, parts - 1, "a refusal takes nothing");
    }

    #[test]
    fn expansion_is_counted_from_shared_recipes_after_dead_products_are_removed() {
        let product = (1..2048).fold(var(Var::X), |acc, _| mul(acc, var(Var::X)));
        let recipes = super::Recipes::default();
        let input = recipes.input(&product);
        let slope = recipes.derive(input, By::Axis(Var::X)).unwrap();
        assert!(recipes.records.lock().unwrap().len() < 8 * size(&product));
        assert_eq!(recipes.stream(slope).take(LARGEST + 1).count(), LARGEST + 1);
        assert_eq!(
            derive_x(&product).unwrap_err(),
            "This derivative grows too large to work out"
        );
        assert_eq!(derive_x(&mul(num(0.0), product)).unwrap(), num(0.0));
        // Zero annihilation must not skip an unsupported semantic derivative.
        assert_eq!(
            derive_x(&mul(num(0.0), fact(var(Var::X)))).unwrap_err(),
            "The derivative of a factorial is not one this calculator works out"
        );
    }

    #[test]
    fn final_expanded_size_accepts_the_boundary_and_rejects_the_next_node() {
        let sum_with_bound = |bound_nodes| {
            let bound = (1..bound_nodes).fold(num(1.0), |inner, _| neg(inner));
            series(Series::Sum, 0, var(Var::X), bound, num(2.0))
        };
        assert_eq!(
            size(&derive_x(&sum_with_bound(LARGEST - 3)).unwrap()),
            LARGEST
        );
        assert_eq!(
            derive_x(&sum_with_bound(LARGEST - 2)).unwrap_err(),
            "This derivative grows too large to work out"
        );
    }

    #[test]
    fn derivative_rules_keep_their_argument_and_error_order() {
        // Metadata can visit all arguments without differentiating unused ones.
        assert_eq!(derive_str("gcd(x,gamma(x))").unwrap(), num(0.0));
        assert!(derive_str("sum(x,k,gamma(x),x!)").is_ok());
        for (input, error) in [
            (
                "log(gamma(x),x!)",
                "The derivative of gamma is not one this calculator works out",
            ),
            (
                "log(x,x!)",
                "The derivative of a factorial is not one this calculator works out",
            ),
            (
                "besselj(x,x!)",
                "The derivative of the order of besselj is not one this calculator works out",
            ),
            (
                "besselj(x!,x)",
                "The derivative of a factorial is not one this calculator works out",
            ),
            (
                "int(gamma(x),k,x!,x)",
                "The derivative of gamma is not one this calculator works out",
            ),
        ] {
            assert_eq!(derive_str(input).unwrap_err(), error, "{input}");
        }
    }

    #[test]
    fn scoped_recipe_views_match_substitution_and_share_their_children() {
        let term = series(
            Series::Sum,
            1,
            add(Expr::Index(0), Expr::Index(1)),
            Expr::Index(0),
            num(3.0),
        );
        let replacement = series(Series::Sum, 0, Expr::Index(0), num(1.0), num(2.0));
        let context = super::Substitution {
            source_depth: 0,
            destination_depth: 0,
            eliminated: Some(0),
        };
        let expected = substitute(&term, By::Index(0), &replacement, context);
        let recipes = super::Recipes::default();
        let (term, with) = (recipes.input(&term), recipes.input(&replacement));
        let view_of = |node| {
            recipes.view(
                node,
                super::View::Substitute {
                    by: Some(By::Index(0)),
                    with,
                    context,
                },
            )
        };
        let view = view_of(term);
        assert_eq!(recipes.child(view, 0), recipes.child(view, 0));
        assert_eq!(recipes.copy(view), expected);
        assert_eq!(recipes.stream(view).count(), size(&expected));
        let records = recipes.records.lock().unwrap().len();
        assert_eq!(recipes.copy(view), expected);
        assert_eq!(
            recipes.records.lock().unwrap().len(),
            records,
            "replaying views reuses their descriptors"
        );
        // Negate inspection through a scoped view must expose the child, just
        // like the old owned constructor, without copying the subtree.
        let negative = view_of(recipes.node(super::Shape::Negate, &[term]));
        assert_eq!(recipes.copy(recipes.negate(negative)), expected);
    }

    #[test]
    fn cancellation_reaches_cached_metadata_slopes_streams_and_copying() {
        let recipes = super::Recipes::default();
        let input = recipes.input(&read("sin(x)*cos(x)"));
        recipes.mentions(input, By::Axis(Var::X));
        let slope = recipes.derive(input, By::Axis(Var::X)).unwrap();
        for operation in 0..4 {
            assert_cancelled(1, || match operation {
                0 => {
                    recipes.mentions(input, By::Axis(Var::X));
                }
                1 => {
                    recipes.derive(input, By::Axis(Var::X)).unwrap();
                }
                2 => {
                    recipes.stream(slope).next();
                }
                _ => {
                    recipes.copy(slope);
                }
            });
        }
    }

    #[test]
    fn norm_derivatives_keep_finite_extreme_slopes_and_analytic_higher_derivatives() {
        for point in [1e308, -1e308, 1e-308, -1e-308] {
            assert_rel_lt(
                slope("hypot(x,x)", point),
                2.0_f64.sqrt().copysign(point),
                1e-14,
            );
        }
        assert_eq!(exact_rad("diff(hypot(3u,4u),u,2)"), 5.0);
        assert_eq!(slope("hypot(0*x,0*x)", 0.0), 0.0);
        assert!(slope("hypot(x,x)", 0.0).is_nan());
        assert_eq!(slope("diff(hypot(x,1),x)", 0.0), 1.0);
        assert_near(
            slope("diff(hypot(x,1),x)", 1.0),
            1.0 / (2.0 * 2.0_f64.sqrt()),
            1e-15,
        );
    }

    #[test]
    fn extrema_means_preserve_large_and_subnormal_shared_slopes() {
        for function in ["min", "max"] {
            for coefficient in [1e308, -1e308, f64::from_bits(1), -f64::from_bits(1)] {
                let input = format!("{function}({coefficient}*x,{coefficient}*x,{coefficient}*x)");
                assert_eq!(slope(&input, 0.5), coefficient, "{input}");
            }
            assert_eq!(slope(&format!("diff({function}(x*x,x*x+1),x)"), 2.0), 2.0);
        }
        let recipes = super::Recipes::default();
        for (a, b, expected) in [
            (1e308, 1e308, 1e308),
            (-1e308, -1e308, -1e308),
            (1e308, -1e308, 0.0),
            (f64::from_bits(1), f64::from_bits(1), f64::from_bits(1)),
            (f64::from_bits(1), f64::from_bits(3), f64::from_bits(2)),
            (f64::INFINITY, 1.0, f64::INFINITY),
        ] {
            assert_eq!(
                recipes.copy(recipes.midpoint(recipes.number(a), recipes.number(b))),
                num(expected)
            );
        }
        let invalid = recipes.midpoint(
            recipes.number(f64::INFINITY),
            recipes.number(f64::NEG_INFINITY),
        );
        assert!(matches!(recipes.copy(invalid), Expr::Number(value) if value.is_nan()));
    }

    #[test]
    fn atan2_uses_scaled_components_at_both_extremes_and_in_both_angle_units() {
        for scale in [1e200, -1e200, 1e-200, -1e-200] {
            for (input, sign) in [
                (format!("diff(atan2(x,{scale}),x,{scale})"), 1.0),
                (format!("diff(atan2({scale},x),x,{scale})"), -1.0),
            ] {
                for angle in [Angle::Radians, Angle::Degrees] {
                    let expected = sign * (0.5 / scale) / angle.radians(1.0);
                    let actual = eval_in(&input, angle);
                    assert_ne!(actual, 0.0);
                    assert_rel_lt(actual, expected, 1e-14);
                }
            }
        }
        assert_eq!(slope("atan2(0*x,0*x)", 0.0), 0.0);
        assert!(slope("atan2(x,y)", 0.0).is_nan());
        assert_eq!(slope("diff(atan2(x,2),x)", 2.0), -0.125);
        let slope = derive_str("atan2(x,2)").unwrap();
        let real = evaluate(&slope, Point::at(3.0, 0.0), Angle::Radians);
        let complex =
            crate::complex::evaluate(&slope, Point::at(3.0, 0.0), Angle::Radians, 1_000_000);
        assert_eq!((complex.re, complex.im), (real, 0.0));
    }

    #[test]
    fn moving_fractional_sums_follow_their_samples_with_one_loop() {
        for (input, expected) in [
            ("diff(sum(k,k,u,u+2),u,0.5)", 3.0),
            ("diff(sum(k*k,k,u,u+2),u,0.5)", 9.0),
            ("diff(diff(sum(k*k,k,x,x+2),x),x,0.5)", 6.0),
            ("diff(sum(k,k,0,u),u,2.5)", 0.0),
            ("diff(sum(k*k,k,u,u-1),u,0.5)", 0.0),
            // An unsupported index derivative is not needed when its chain
            // coefficient is zero or the term does not use that index.
            ("diff(sum(gamma(k),k,x-x,3),x,0.5)", 0.0),
            ("diff(sum(x,k,gamma(x),gamma(x)),x,2)", 1.0),
            // A local binder in the moving lower bound is lifted past k.
            (
                "diff(sum(k*k,k,sum(x*n,n,1,2),sum(x*n,n,1,2)+2),x,0.5)",
                45.0,
            ),
            // The lifted bound still reads the caller's n rather than k.
            ("sum(diff(sum(k*k,k,u*n,u*n+2),u,0.5),n,1,2)", 33.0),
        ] {
            assert_eq!(eval_rad(input), expected, "{input}");
            assert_eq!(eval_complex(input).re, expected, "{input}");
        }
        assert!(matches!(
            read("diff(sum(k*k,k,u,u+2),u,0.5)"),
            Expr::Series {
                kind: Series::Sum,
                ..
            }
        ));
        assert!(derive_str("sum(gamma(k),k,x,x+2)").is_err());
    }

    #[test]
    fn absolute_value_and_direction_share_the_normalized_derivative_rules() {
        let at = |input: &str, x: f64| {
            crate::complex::evaluate(&read(input), Point::at(x, 0.0), Angle::Radians, 1_000_000)
        };
        let abs = at("diff(abs(x+i), x)", 2.0);
        assert_eq!(abs.im, 0.0);
        assert_near(abs.re, 2.0 / 5.0_f64.sqrt(), 1e-15);
        let sign = at("diff(sign(x+i), x)", 2.0);
        assert_near(sign.re, 1.0 / 5.0_f64.powf(1.5), 1e-15);
        assert_near(sign.im, -2.0 / 5.0_f64.powf(1.5), 1e-15);
        let nested = at("diff(diff(abs(x+i), x), x)", 2.0);
        assert_eq!(nested.im, 0.0);
        assert_near(nested.re, 1.0 / 5.0_f64.powf(1.5), 1e-15);
        for (input, x, check_im) in [
            ("diff(abs(x+1e200*i), x)", 1e200, true),
            ("diff(abs(x+1e308*i), x)", 1e308, false),
            ("diff(abs(x+1e-310*i), x)", 1e-310, false),
        ] {
            let value = at(input, x);
            assert_near(value.re, std::f64::consts::FRAC_1_SQRT_2, 1e-15);
            if check_im {
                assert_eq!(value.im, 0.0);
            }
        }
        for x in [-2.0, 2.0] {
            assert_eq!(slope("sign(x)", x), 0.0);
            assert_eq!(slope("abs(x)", x), x.signum());
        }
        assert!(slope("sign(x)", 0.0).is_nan());
        assert!(at("diff(sign(x+i*x), x)", 0.0).is_nan());
        assert_eq!(slope("abs(x)", 0.0), 0.0);
        assert_eq!(at("diff(abs(x+i*x), x)", 0.0).re, 0.0);
    }

    #[test]
    fn every_function_has_the_slope_its_values_have() {
        for input in [
            "x^3 - 3x",
            "sin(x) cos(2x)",
            "tan x",
            "asin(x/3) + acos(x/4)",
            "atan(x^2)",
            "atan2(x, 2) + atan2(1, x)",
            "sinh x + cosh x - tanh x",
            "exp(-x^2)",
            "ln(x^2 + 1)",
            "log(x + 3) + log(2, x + 3) + log(x + 3, 7) + log2(x + 3)",
            "sqrt(x + 4) + cbrt(x + 4)",
            "abs(x - 0.1)",
            "x^x",
            "2^x",
            "x / (1 + x^2)",
            "max(x, x^2, 0.3) + min(sin x, cos x)",
            "hypot(x, 2x + 1)",
            "x % 0.75 + mod(3x, 2)",
            "sum(sin(k x)/k, k, 1, 5)",
            "int(e^(u x), u, 0, 1)",
            "int(u^2, u, x, x^2)",
            "floor(x) + sign(x) + round(x) + ceil(x)",
        ] {
            for x in [0.37, 1.3, 2.1] {
                let (rules, values) = (slope(input, x), measured(input, x));
                assert!(
                    (rules - values).abs() < 1e-6 * values.abs().max(1.0),
                    "{input} at {x}: {rules} by the rules, {values} measured"
                );
            }
        }
    }

    #[test]
    fn remainder_derivatives_follow_euclidean_remainders_for_either_divisor_sign() {
        for (input, expected) in [
            ("diff(5%(-u),u,3)", -1.0),
            ("diff(mod(5,-u),u,3)", -1.0),
            ("diff(5%u,u,3)", -1.0),
            ("diff(mod(5,u),u,3)", -1.0),
            ("diff((-5)%(-u),u,3)", 2.0),
            ("diff(mod(-5,-u),u,3)", 2.0),
            ("diff(u%3,u,5)", 1.0),
            ("diff(u%(-3),u,5)", 1.0),
            ("diff(mod(u,3),u,5)", 1.0),
            ("diff(mod(u,-3),u,5)", 1.0),
        ] {
            assert_eq!(eval_rad(input), expected, "{input}");
            assert_eq!(exact_rad(input), expected, "{input}");
        }
        for input in ["5 % x", "5 % (-x)", "mod(-5, x)", "mod(-5, -x)"] {
            for x in [-3.0, 3.0] {
                assert_near(slope(input, x), measured(input, x), 1e-6);
            }
        }
    }

    #[test]
    fn a_polynomial_stays_a_polynomial_and_small() {
        assert_eq!(
            derive_str("3x^2").expect("a derivative"),
            read("3 (2 x)"),
            "no product rule's worth of zeros"
        );
        assert_eq!(derive_str("y + 7"), Ok(num(0.0)));
    }

    #[test]
    fn a_trigonometric_slope_is_taken_in_the_unit_its_angles_are() {
        let slope = derive_str("sin x").expect("a derivative");
        assert_eq!(evaluate(&slope, Point::ORIGIN, Angle::Radians), 1.0);
        assert_near(
            evaluate(&slope, Point::ORIGIN, Angle::Degrees),
            std::f64::consts::PI / 180.0,
            1e-15,
        );
    }

    #[test]
    fn what_has_no_derivative_here_says_so() {
        for (input, what) in [
            ("gamma(x)", "gamma"),
            ("x!", "a factorial"),
            ("prod(x + n, n, 1, 3)", "a product series"),
        ] {
            assert_eq!(
                derive_str(input),
                Err(
                    format!("The derivative of {what} is not one this calculator works out").into()
                )
            );
        }
        assert_eq!(
            derive_str("gamma(3) + x"),
            Ok(num(1.0)),
            "but a part that does not move needs none"
        );
        let mut tower = read("sin(x) cos(x) e^x");
        let grown = loop {
            match derive_x(&tower) {
                Ok(next) => tower = next,
                Err(message) => break message,
            }
        };
        assert_eq!(grown, "This derivative grows too large to work out");
        assert!(size(&tower) <= LARGEST);
    }

    #[test]
    fn a_name_is_replaced_wherever_it_stands() {
        let replaced = substitute(
            &read("x^2 + sum(x n, n, 1, 3)"),
            By::Axis(Var::X),
            &read("2"),
            super::Substitution {
                source_depth: 0,
                destination_depth: 0,
                eliminated: None,
            },
        );
        assert_eq!(evaluate(&replaced, Point::ORIGIN, Angle::Radians), 16.0);
    }
}
