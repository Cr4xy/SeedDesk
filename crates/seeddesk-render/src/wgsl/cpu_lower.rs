//! Lowers one entry point of a `naga::Module` to the register program
//! [`super::cpu_eval`] runs: scalar operations over a span of lanes, each computed once and
//! as early as its operands allow.
//!
//! Variables never indexed dynamically are tracked by value. Where control flow meets (after a
//! branch that may be jumped over, around a loop) their values go through a home register.
//! The others live in memory. A branch is a mask over the lanes that take it.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use naga::{
    AddressSpace, BinaryOperator, Binding, BuiltIn, Expression, Function, Handle, ImageClass,
    ImageDimension, ImageQuery, Interpolation, Literal, MathFunction, RelationalFunction, Sampling,
    ScalarKind, ShaderStage, Statement, SwitchValue, TypeInner, UnaryOperator,
};

use super::cpu_eval::{
    evaluate, mask, Bin, Code, CpuShader, Inst, Op, Refused, Reg, ThemeWgslProfile, Tri, Un,
    NO_REG, ON, PER_PASS, PER_ROW, PER_SPAN,
};

/// The trip count proven for each loop, by the address of its body in the module checked.
pub(super) type LoopBounds = HashMap<*const naga::Block, u32>;

const ONE: u32 = 1.0f32.to_bits();
/// How many registers hold an entry point's inputs.
const INPUTS: usize = 4;
/// Instructions lowered before unused ones are dropped may pass the profile's limit this far.
const MAX_LOWERED: usize = 2 * ThemeWgslProfile::MAX_INSTRUCTIONS;
/// The most scalars one value or variable holds.
const MAX_COMPONENTS: u32 = 4096;
/// How deep arrays and structs may nest, so that walking a type never exhausts the stack.
const MAX_TYPE_DEPTH: u32 = 64;
const MAX_CALL_DEPTH: usize = 32;
/// The most calls written out: calls that compute nothing add no instructions to be counted.
const MAX_CALLS: usize = 4096;
/// A branch at least this much work is jumped over when no lane takes it; a cheaper one is
/// always computed.
const WORTH_SKIPPING: u32 = 24;
/// A loop whose trips are counted by constants is written out trip by trip, so that what it
/// does with the count is known beforehand: when it ends within this many trips and
/// instructions, and until a shader has had this many trips written out in all.
const MAX_UNROLLED_TRIPS: usize = 64;
const MAX_UNROLLED_INSTRUCTIONS: usize = 2048;
const MAX_UNROLLED_IN_ALL: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Float,
    Sint,
    Uint,
    Bool,
}

/// What indexing needs to know of a type.
enum Shape<'a> {
    Scalar,
    Vector(u32),
    Matrix { columns: u32, rows: u32 },
    Array { len: u32, base: &'a TypeInner },
    Struct(&'a [naga::StructMember]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Root {
    Uniform,
    Var(usize),
}

/// Where a pointer points: a component of a variable, plus an offset known only per lane.
#[derive(Clone, Copy, Debug)]
struct Place {
    root: Root,
    at: u32,
    offset: Option<Reg>,
}

impl Place {
    fn start(root: Root) -> Value {
        Value::Place(Self {
            root,
            at: 0,
            offset: None,
        })
    }
}

#[derive(Clone, Debug)]
enum Value {
    Parts(Rc<Vec<Reg>>),
    Place(Place),
    Image(u8),
}

/// Where the newest value of a variable's component is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Now {
    Unset,
    /// In its home register, which other paths may write.
    Home,
    In(Reg),
}

#[derive(Clone, Debug)]
enum Storage {
    /// Never indexed dynamically: its components are registers.
    Registers {
        home: Vec<Reg>,
        now: Vec<Now>,
    },
    Memory {
        base: u16,
        len: u16,
    },
}

#[derive(Clone, Debug)]
struct Var {
    /// The call it belongs to.
    owner: usize,
    storage: Storage,
}

#[derive(Clone, Copy, Debug, Default)]
struct Escapes {
    returns: bool,
    breaks: bool,
    continues: bool,
}

impl Escapes {
    fn or(self, other: Self) -> Self {
        Self {
            returns: self.returns | other.returns,
            breaks: self.breaks | other.breaks,
            continues: self.continues | other.continues,
        }
    }

    fn any(self) -> bool {
        self.returns || self.breaks || self.continues
    }
}

/// How lanes may leave `block` other than by its end.
fn escapes(block: &[Statement]) -> Escapes {
    let none = Escapes::default();
    block.iter().fold(none, |all, statement| {
        all.or(match statement {
            Statement::Return { .. } | Statement::Kill => Escapes {
                returns: true,
                ..none
            },
            Statement::Break => Escapes {
                breaks: true,
                ..none
            },
            Statement::Continue => Escapes {
                continues: true,
                ..none
            },
            Statement::Block(inner) => escapes(inner),
            Statement::If { accept, reject, .. } => escapes(accept).or(escapes(reject)),
            Statement::Switch { cases, .. } => Escapes {
                breaks: false,
                ..cases
                    .iter()
                    .fold(none, |all, case| all.or(escapes(&case.body)))
            },
            Statement::Loop {
                body, continuing, ..
            } => Escapes {
                returns: escapes(body).or(escapes(continuing)).returns,
                ..none
            },
            _ => none,
        })
    })
}

/// Whether `found` holds of any statement in `block`, however deep.
fn any_statement(block: &[Statement], found: &dyn Fn(&Statement) -> bool) -> bool {
    block.iter().any(|statement| {
        found(statement)
            || match statement {
                Statement::Block(inner) => any_statement(inner, found),
                Statement::If { accept, reject, .. } => {
                    any_statement(accept, found) || any_statement(reject, found)
                }
                Statement::Switch { cases, .. } => {
                    cases.iter().any(|case| any_statement(&case.body, found))
                }
                Statement::Loop {
                    body, continuing, ..
                } => any_statement(body, found) || any_statement(continuing, found),
                _ => false,
            }
    })
}

fn has_kill(block: &[Statement]) -> bool {
    any_statement(block, &|statement| matches!(statement, Statement::Kill))
}

/// The expression a chain of indexing starts from.
fn root_of(function: &Function, mut pointer: Handle<Expression>) -> &Expression {
    while let Expression::Access { base, .. } | Expression::AccessIndex { base, .. } =
        function.expressions[pointer]
    {
        pointer = base;
    }
    &function.expressions[pointer]
}

/// Whether a variable `function` names with `names_it` is indexed dynamically there, or handed
/// to a call that might.
fn needs_memory(function: &Function, names_it: &dyn Fn(&Expression) -> bool) -> bool {
    let rooted = |pointer| names_it(root_of(function, pointer));
    let indexed = function.expressions.iter().any(
        |(_, expression)| matches!(expression, Expression::Access { base, .. } if rooted(*base)),
    );
    indexed
        || any_statement(&function.body, &|statement| {
            matches!(statement, Statement::Call { arguments, .. }
                if arguments.iter().any(|argument| rooted(*argument)))
        })
}

/// The loop or switch a `break` leaves, and the loop a `continue` goes on with.
#[derive(Clone, Copy, Debug)]
struct Target {
    broke: usize,
    continued: Option<usize>,
}

/// One inlined call.
#[derive(Clone)]
struct Frame<'a> {
    id: usize,
    depth: usize,
    function: &'a Function,
    info: &'a naga::valid::FunctionInfo,
    values: HashMap<Handle<Expression>, Value>,
    arguments: Vec<Value>,
    locals: HashMap<Handle<naga::LocalVariable>, usize>,
    /// The lanes that made the call, and those of them still running; `None` is all of them.
    entered: Option<Reg>,
    running: Option<Reg>,
    returned: usize,
    result: usize,
    targets: Vec<Target>,
}

impl Frame<'_> {
    fn broke(&self) -> Option<usize> {
        self.targets.last().map(|target| target.broke)
    }

    fn continued(&self) -> Option<usize> {
        self.targets.iter().rev().find_map(|t| t.continued)
    }
}

#[derive(Clone, Copy, Debug)]
struct RegInfo {
    level: usize,
    constant: Option<u32>,
    op: Option<Op>,
    home: bool,
}

#[derive(Clone)]
struct Lowering<'a> {
    module: &'a naga::Module,
    /// How many scalars each type holds and how deep it nests, by its place in the module.
    types: Rc<Vec<TypeSize>>,
    info: &'a naga::valid::ModuleInfo,
    bounds: &'a LoopBounds,
    code: [Vec<Inst>; 3],
    registers: Vec<RegInfo>,
    constants: HashMap<u32, Reg>,
    /// Values computed per pass or per row, held for the rest of the program.
    hoisted: HashMap<Op, Reg>,
    /// Values computed per span and still held, newest last in `held_order`.
    held: HashMap<Op, Reg>,
    held_order: Vec<Op>,
    vars: Vec<Var>,
    globals: HashMap<Handle<naga::GlobalVariable>, usize>,
    uniform: Vec<(Reg, u32)>,
    memory: usize,
    /// Values computed per pass or per row that were put in memory to be indexed, and where.
    arrays: HashMap<Vec<Reg>, u16>,
    killed: Option<usize>,
    calls: usize,
    unrolled: usize,
    call_costs: HashMap<Handle<Function>, u32>,
}

#[derive(Clone, Copy, Debug)]
struct TypeSize {
    scalars: u32,
    depth: u32,
}

impl TypeSize {
    /// Of a type that is no value, such as a texture.
    const NONE: Self = Self {
        scalars: u32::MAX,
        depth: 0,
    };

    fn of(inner: &TypeInner, types: &[Self]) -> Self {
        let at = |ty: Handle<naga::Type>| types.get(ty.index()).copied().unwrap_or(Self::NONE);
        let flat = |scalars| Self { scalars, depth: 1 };
        match *inner {
            TypeInner::Scalar(_) | TypeInner::ValuePointer { size: None, .. } => flat(1),
            TypeInner::Vector { size, .. }
            | TypeInner::ValuePointer {
                size: Some(size), ..
            } => flat(size as u32),
            TypeInner::Matrix { columns, rows, .. } => flat(columns as u32 * rows as u32),
            TypeInner::Array {
                base,
                size: naga::ArraySize::Constant(len),
                ..
            } => Self {
                scalars: at(base).scalars.saturating_mul(len.get()),
                depth: at(base).depth.saturating_add(1),
            },
            TypeInner::Struct { ref members, .. } => {
                let empty = Self {
                    scalars: 0,
                    depth: 1,
                };
                members.iter().fold(empty, |all, member| {
                    let member = at(member.ty);
                    Self {
                        scalars: all.scalars.saturating_add(member.scalars),
                        depth: all.depth.max(member.depth.saturating_add(1)),
                    }
                })
            }
            TypeInner::Pointer { base, .. } => at(base),
            _ => Self::NONE,
        }
    }
}

/// Measures every type from those before it, which are all it can name: without recursion, and
/// once each however often they name one another.
fn measure_types(module: &naga::Module) -> Vec<TypeSize> {
    let mut sizes = Vec::with_capacity(module.types.len());
    for (_, ty) in module.types.iter() {
        let size = TypeSize::of(&ty.inner, &sizes);
        sizes.push(size);
    }
    sizes
}

/// Lowers entry point `index` of `module`, which `info` validates. `bounds` holds the trip
/// counts proven for its loops, where they are known.
pub(super) fn lower_entry_point(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
    index: usize,
    bounds: &LoopBounds,
) -> Refused<CpuShader> {
    Lowering {
        module,
        types: Rc::new(measure_types(module)),
        info,
        bounds,
        code: Default::default(),
        registers: Vec::new(),
        constants: HashMap::new(),
        hoisted: HashMap::new(),
        held: HashMap::new(),
        held_order: Vec::new(),
        vars: Vec::new(),
        globals: HashMap::new(),
        uniform: Vec::new(),
        memory: 0,
        arrays: HashMap::new(),
        killed: None,
        calls: 0,
        unrolled: 0,
        call_costs: HashMap::new(),
    }
    .entry_point(index)
}

impl<'a> Lowering<'a> {
    fn entry_point(mut self, index: usize) -> Refused<CpuShader> {
        let entry = &self.module.entry_points[index];
        let fragment = entry.stage == ShaderStage::Fragment;
        // The first four registers, whatever else the program needs.
        let mut inputs = [NO_REG; INPUTS];
        for (input, level) in inputs
            .iter_mut()
            .zip([PER_SPAN, PER_ROW, PER_SPAN, PER_ROW])
        {
            *input = self.register(level)?;
        }
        self.declare_globals()?;

        const UNBOUND: &str = "an entry point input has no binding";
        let mut arguments = Vec::new();
        for argument in &entry.function.arguments {
            let mut parts = Vec::new();
            match (&argument.binding, &self.module.types[argument.ty].inner) {
                (Some(binding), inner) => {
                    parts.extend(self.stage_input(fragment, binding, inner, inputs)?);
                }
                (None, TypeInner::Struct { members, .. }) => {
                    for member in members {
                        let binding = member.binding.as_ref().ok_or(UNBOUND)?;
                        let inner = &self.module.types[member.ty].inner;
                        parts.extend(self.stage_input(fragment, binding, inner, inputs)?);
                    }
                }
                _ => return Err(UNBOUND.to_owned()),
            }
            arguments.push(Value::Parts(Rc::new(parts)));
        }
        let info = self.info.get_entry_point(index);
        let result = self.function(&entry.function, info, arguments, None, 0)?;
        let mut outputs = self.stage_outputs(&entry.function, fragment, &result)?;
        if let Some(killed) = self.killed {
            // A discarded fragment leaves the target as the pass cleared it.
            let killed = self.load_var(killed, 0)?;
            let zero = self.constant(0)?;
            for output in &mut outputs {
                *output = self.select(killed, zero, *output)?;
            }
        }
        self.finish(inputs, outputs)
    }

    fn stage_input(
        &mut self,
        fragment: bool,
        binding: &Binding,
        inner: &'a TypeInner,
        [x, y, u, v]: [Reg; 4],
    ) -> Refused<Vec<Reg>> {
        let is_uv = matches!(self.shape(inner), Ok(Shape::Vector(2)))
            && self.kind(inner) == Ok(Kind::Float);
        match binding {
            Binding::BuiltIn(BuiltIn::Position { .. }) if fragment => {
                Ok(vec![x, y, self.constant(0)?, self.constant(ONE)?])
            }
            Binding::BuiltIn(BuiltIn::VertexIndex) if !fragment => Ok(vec![x]),
            Binding::Location {
                location: 0,
                interpolation: None | Some(Interpolation::Perspective | Interpolation::Linear),
                sampling: None | Some(Sampling::Center),
                blend_src: None,
                per_primitive: false,
            } if fragment && is_uv => Ok(vec![u, v]),
            other => Err(format!(
                "its entry point reads {other:?}, and a material is given only the fragment \
                 position and the pass's `uv` at location 0"
            )),
        }
    }

    /// A fragment's colour, or a vertex's position and `uv`, out of an entry point's result.
    fn stage_outputs(
        &self,
        function: &Function,
        fragment: bool,
        result: &[Reg],
    ) -> Refused<Vec<Reg>> {
        let Some(returned) = &function.result else {
            return Err("its entry point returns nothing".to_owned());
        };
        let mut outputs: Vec<(Option<&Binding>, &TypeInner, &[Reg])> = Vec::new();
        let inner = &self.module.types[returned.ty].inner;
        match (&returned.binding, inner) {
            (None, TypeInner::Struct { members, .. }) => {
                let mut rest = result;
                for member in members {
                    let inner = &self.module.types[member.ty].inner;
                    let (parts, after) = rest.split_at(self.components(inner)? as usize);
                    outputs.push((member.binding.as_ref(), inner, parts));
                    rest = after;
                }
            }
            (binding, inner) => outputs.push((binding.as_ref(), inner, result)),
        }
        let (mut position, mut location) = (None, None);
        for (binding, inner, parts) in outputs {
            match binding {
                Some(Binding::BuiltIn(BuiltIn::Position { .. })) if !fragment => {
                    position = Some(parts);
                }
                Some(Binding::Location {
                    location: 0,
                    blend_src: None,
                    ..
                }) if self.kind(inner) == Ok(Kind::Float)
                    && parts.len() == if fragment { 4 } else { 2 } =>
                {
                    location = Some(parts);
                }
                // What else a vertex stage hands on, no fragment stage in the profile reads.
                _ if !fragment => {}
                other => {
                    return Err(format!(
                        "its entry point writes {other:?}, and a material writes one \
                         `vec4<f32>` colour at location 0"
                    ))
                }
            }
        }
        match (fragment, position, location) {
            (true, _, Some(colour)) => Ok(colour.to_vec()),
            // Its `uv` is left out where no fragment reads it.
            (false, Some(position), uv) => Ok([position, uv.unwrap_or_default()].concat()),
            _ => Err("its entry point does not write what a material pass reads".to_owned()),
        }
    }

    // --- Types -------------------------------------------------------------------------------

    fn shape(&self, inner: &'a TypeInner) -> Refused<Shape<'a>> {
        Ok(match *inner {
            TypeInner::Scalar(_) | TypeInner::ValuePointer { size: None, .. } => Shape::Scalar,
            TypeInner::Vector { size, .. }
            | TypeInner::ValuePointer {
                size: Some(size), ..
            } => Shape::Vector(size as u32),
            TypeInner::Matrix { columns, rows, .. } => Shape::Matrix {
                columns: columns as u32,
                rows: rows as u32,
            },
            TypeInner::Array {
                base,
                size: naga::ArraySize::Constant(len),
                ..
            } => Shape::Array {
                len: len.get(),
                base: &self.module.types[base].inner,
            },
            TypeInner::Struct { ref members, .. } => Shape::Struct(members),
            TypeInner::Pointer { base, .. } => self.shape(&self.module.types[base].inner)?,
            ref other => return Err(format!("it uses a value of type {other:?}")),
        })
    }

    /// How many scalars a value of type `inner` holds.
    fn components(&self, inner: &'a TypeInner) -> Refused<u32> {
        self.shape(inner)?;
        let TypeSize { scalars, depth } = TypeSize::of(inner, &self.types);
        if scalars > MAX_COMPONENTS || depth > MAX_TYPE_DEPTH {
            return Err(format!(
                "one value holds more than {MAX_COMPONENTS} scalars, or nests deeper than \
                 {MAX_TYPE_DEPTH}"
            ));
        }
        Ok(scalars)
    }

    fn kind(&self, inner: &TypeInner) -> Refused<Kind> {
        let scalar = match *inner {
            TypeInner::Scalar(scalar)
            | TypeInner::Vector { scalar, .. }
            | TypeInner::Matrix { scalar, .. } => scalar,
            ref other => return Err(format!("it computes with a value of type {other:?}")),
        };
        match (scalar.kind, scalar.width) {
            (ScalarKind::Float, 4) => Ok(Kind::Float),
            (ScalarKind::Sint, 4) => Ok(Kind::Sint),
            (ScalarKind::Uint, 4) => Ok(Kind::Uint),
            (ScalarKind::Bool, _) => Ok(Kind::Bool),
            _ => Err(format!("it uses the scalar type {scalar:?}")),
        }
    }

    /// The first component of member, column or element `index` of `inner`, and how many it has.
    fn member(&self, inner: &'a TypeInner, index: u32) -> Refused<(u32, u32)> {
        Ok(match self.shape(inner)? {
            Shape::Vector(len) if index < len => (index, 1),
            Shape::Matrix { columns, rows } if index < columns => (index * rows, rows),
            Shape::Array { len, base } if index < len => {
                let size = self.components(base)?;
                (index * size, size)
            }
            Shape::Struct(members) if (index as usize) < members.len() => {
                let size = |member: &naga::StructMember| {
                    self.components(&self.module.types[member.ty].inner)
                };
                let mut at = 0;
                for member in &members[..index as usize] {
                    at += size(member)?;
                }
                (at, size(&members[index as usize])?)
            }
            _ => return Err("it indexes outside a value".to_owned()),
        })
    }

    /// How many elements a dynamic index chooses among, and the components of each.
    fn elements(&self, inner: &'a TypeInner) -> Refused<(u32, u32)> {
        match self.shape(inner)? {
            Shape::Vector(len) => Ok((len, 1)),
            Shape::Matrix { columns, rows } => Ok((columns, rows)),
            Shape::Array { len, base } => Ok((len, self.components(base)?)),
            Shape::Scalar | Shape::Struct(_) => {
                Err("it indexes a value that has no elements".to_owned())
            }
        }
    }

    fn type_of(&self, frame: &Frame<'a>, expression: Handle<Expression>) -> &'a TypeInner {
        frame.info[expression].ty.inner_with(&self.module.types)
    }

    // --- Instructions ------------------------------------------------------------------------

    fn register(&mut self, level: usize) -> Refused<Reg> {
        let reg = Reg::try_from(self.registers.len())
            .ok()
            .filter(|reg| *reg != NO_REG)
            .ok_or("it is too large")?;
        self.registers.push(RegInfo {
            level,
            constant: None,
            op: None,
            home: false,
        });
        Ok(reg)
    }

    fn push(&mut self, level: usize, inst: Inst) -> Refused<()> {
        if self.code.iter().map(Vec::len).sum::<usize>() >= MAX_LOWERED {
            return Err(format!(
                "it lowers to more than {} instructions",
                ThemeWgslProfile::MAX_INSTRUCTIONS
            ));
        }
        self.code[level].push(inst);
        Ok(())
    }

    fn constant(&mut self, value: u32) -> Refused<Reg> {
        if let Some(&reg) = self.constants.get(&value) {
            return Ok(reg);
        }
        let reg = self.register(PER_PASS)?;
        self.registers[reg as usize].constant = Some(value);
        self.constants.insert(value, reg);
        Ok(reg)
    }

    fn zeros(&mut self, inner: &'a TypeInner) -> Refused<Vec<Reg>> {
        let count = self.components(inner)?;
        Ok(vec![self.constant(0)?; count as usize])
    }

    fn known(&self, reg: Reg) -> Option<u32> {
        self.registers[reg as usize].constant
    }

    /// The latest level any of `regs` is computed at.
    fn level_of(&self, regs: &[Reg]) -> usize {
        regs.iter()
            .filter(|reg| **reg != NO_REG)
            .map(|reg| self.registers[*reg as usize].level)
            .max()
            .unwrap_or(PER_PASS)
    }

    /// The value of `op`, computed as early as its operands allow and only once.
    fn op(&mut self, op: Op) -> Refused<Reg> {
        let op = match op {
            Op::Bin(
                f @ (Bin::FAdd
                | Bin::FMul
                | Bin::IAdd
                | Bin::IMul
                | Bin::And
                | Bin::Or
                | Bin::Xor
                | Bin::IEq
                | Bin::INe),
                a,
                b,
            ) if a > b => Op::Bin(f, b, a),
            op => op,
        };
        if let Op::Un(..) | Op::Bin(..) | Op::Tri(..) = op {
            let known = op.operands().map(|reg| match reg {
                NO_REG => Some(0),
                reg => self.known(reg),
            });
            if let [Some(a), Some(b), Some(c)] = known {
                return self.constant(evaluate(op, [a, b, c]));
            }
        }
        self.op_at(self.level_of(&op.operands()), op)
    }

    fn op_at(&mut self, level: usize, op: Op) -> Refused<Reg> {
        let known = if level == PER_SPAN {
            &self.held
        } else {
            &self.hoisted
        };
        if let Some(&reg) = known.get(&op) {
            return Ok(reg);
        }
        let d = self.register(level)?;
        self.registers[d as usize].op = Some(op);
        self.push(level, Inst::Op { op, d })?;
        if level == PER_SPAN {
            self.held.insert(op, d);
            self.held_order.push(op);
        } else {
            self.hoisted.insert(op, d);
        }
        Ok(d)
    }

    fn un(&mut self, f: Un, a: Reg) -> Refused<Reg> {
        self.op(Op::Un(f, a))
    }

    fn bin(&mut self, f: Bin, a: Reg, b: Reg) -> Refused<Reg> {
        self.op(Op::Bin(f, a, b))
    }

    fn tri(&mut self, f: Tri, a: Reg, b: Reg, c: Reg) -> Refused<Reg> {
        self.op(Op::Tri(f, a, b, c))
    }

    fn and(&mut self, a: Reg, b: Reg) -> Refused<Reg> {
        match (self.known(a), self.known(b)) {
            (Some(ON), _) | (_, Some(0)) => Ok(b),
            (_, Some(ON)) | (Some(0), _) => Ok(a),
            _ if a == b => Ok(a),
            _ => self.bin(Bin::And, a, b),
        }
    }

    fn not(&mut self, a: Reg) -> Refused<Reg> {
        if let Some(value) = self.known(a) {
            return self.constant(!value);
        }
        if let Some(Op::Un(Un::Not, inner)) = self.registers[a as usize].op {
            return Ok(inner);
        }
        self.un(Un::Not, a)
    }

    fn select(&mut self, on: Reg, accept: Reg, reject: Reg) -> Refused<Reg> {
        match (self.known(on), self.known(accept), self.known(reject)) {
            (Some(ON), ..) => return Ok(accept),
            (Some(0), ..) => return Ok(reject),
            (_, Some(ON), Some(0)) => return Ok(on),
            (_, Some(0), Some(ON)) => return self.not(on),
            _ => {}
        }
        if let Some(Op::Un(Un::Not, inner)) = self.registers[on as usize].op {
            return self.select(inner, reject, accept);
        }
        // What an arm that is itself a choice by `on` holds in the other arm's lanes is never
        // seen.
        let reject = match self.registers[reject as usize].op {
            Some(Op::Tri(Tri::Select, same, _, other)) if same == on => other,
            _ => reject,
        };
        let accept = match self.registers[accept as usize].op {
            Some(Op::Tri(Tri::Select, same, other, _)) if same == on => other,
            _ => accept,
        };
        if accept == reject {
            return Ok(accept);
        }
        self.tri(Tri::Select, on, accept, reject)
    }

    /// The lanes of `outer` that `on` has on, or `None` when that is every lane.
    fn within(&mut self, outer: Option<Reg>, on: Reg) -> Refused<Option<Reg>> {
        let on = match outer {
            Some(outer) => self.and(outer, on)?,
            None => on,
        };
        Ok((self.known(on) != Some(ON)).then_some(on))
    }

    // --- Variables and memory ----------------------------------------------------------------

    fn allocate(&mut self, len: usize) -> Refused<u16> {
        let base = self.memory;
        self.memory += len;
        if self.memory > usize::from(u16::MAX) {
            return Err("its arrays are too large".to_owned());
        }
        Ok(base as u16)
    }

    /// Puts `parts` in memory at `base`, at the level they are known.
    fn fill(&mut self, level: usize, base: u16, parts: &[Reg]) -> Refused<()> {
        for (at, &v) in parts.iter().enumerate() {
            let at = base + at as u16;
            self.push(
                level,
                Inst::Write {
                    at,
                    v,
                    mask: NO_REG,
                },
            )?;
        }
        Ok(())
    }

    fn variable(&mut self, owner: usize, initial: &[Reg], in_memory: bool) -> Refused<usize> {
        let storage = if in_memory {
            let base = self.allocate(initial.len())?;
            self.fill(PER_SPAN, base, initial)?;
            Storage::Memory {
                base,
                len: initial.len() as u16,
            }
        } else {
            Storage::Registers {
                home: Vec::new(),
                now: initial.iter().copied().map(Now::In).collect(),
            }
        };
        self.vars.push(Var { owner, storage });
        Ok(self.vars.len() - 1)
    }

    /// A variable of `count` components that nothing reads before it is written.
    fn unset_variable(&mut self, owner: usize, count: usize) -> usize {
        self.vars.push(Var {
            owner,
            storage: Storage::Registers {
                home: Vec::new(),
                now: vec![Now::Unset; count],
            },
        });
        self.vars.len() - 1
    }

    fn flag(&mut self, owner: usize) -> Refused<usize> {
        let off = self.constant(mask(false))?;
        self.variable(owner, &[off], false)
    }

    fn home(&mut self, var: usize) -> Refused<Vec<Reg>> {
        let len = match &self.vars[var].storage {
            Storage::Registers { home, now } if home.is_empty() => now.len(),
            Storage::Registers { home, .. } => return Ok(home.clone()),
            Storage::Memory { .. } => return Ok(Vec::new()),
        };
        let mut fresh = Vec::with_capacity(len);
        for _ in 0..len {
            let reg = self.register(PER_SPAN)?;
            self.registers[reg as usize].home = true;
            fresh.push(reg);
        }
        if let Storage::Registers { home, .. } = &mut self.vars[var].storage {
            home.clone_from(&fresh);
        }
        Ok(fresh)
    }

    /// The newest value of component `at` of a variable held in registers.
    fn load_var(&mut self, var: usize, at: usize) -> Refused<Reg> {
        let Storage::Registers { now, .. } = &self.vars[var].storage else {
            return Err("an indexed variable is read as a register".to_owned());
        };
        match now[at] {
            Now::In(reg) => Ok(reg),
            Now::Unset => self.constant(0),
            Now::Home => {
                let home = self.home(var)?[at];
                let d = self.register(PER_SPAN)?;
                self.copy(home, d)?;
                self.set_now(var, at, Now::In(d));
                Ok(d)
            }
        }
    }

    fn copy(&mut self, from: Reg, d: Reg) -> Refused<()> {
        let op = Op::Un(Un::Copy, from);
        self.push(PER_SPAN, Inst::Op { op, d })
    }

    fn set_now(&mut self, var: usize, at: usize, value: Now) {
        if let Storage::Registers { now, .. } = &mut self.vars[var].storage {
            now[at] = value;
        }
    }

    /// Stores `value` in the lanes `on` has on.
    fn store_var(&mut self, var: usize, at: usize, value: Reg, on: Option<Reg>) -> Refused<()> {
        let unset = matches!(&self.vars[var].storage,
            Storage::Registers { now, .. } if now[at] == Now::Unset);
        let value = match on {
            Some(on) if !unset => {
                let old = self.load_var(var, at)?;
                self.select(on, value, old)?
            }
            _ => value,
        };
        self.set_now(var, at, Now::In(value));
        Ok(())
    }

    /// Brings the home registers of `vars` up to date, for code reached another way to read.
    fn settle(&mut self, vars: &BTreeSet<usize>) -> Refused<()> {
        for &var in vars {
            for (at, home) in self.home(var)?.into_iter().enumerate() {
                let Storage::Registers { now, .. } = &self.vars[var].storage else {
                    continue;
                };
                if let Now::In(value) = now[at] {
                    self.copy(value, home)?;
                }
            }
        }
        Ok(())
    }

    fn snapshot(&self) -> (usize, Vec<Vec<Now>>) {
        let now = self
            .vars
            .iter()
            .map(|var| match &var.storage {
                Storage::Registers { now, .. } => now.clone(),
                Storage::Memory { .. } => Vec::new(),
            })
            .collect();
        (self.held_order.len(), now)
    }

    /// Forgets what was computed since `snapshot` on a path that may not have run; `changed`
    /// variables are then only known to be in their homes.
    fn forget_since(&mut self, snapshot: (usize, Vec<Vec<Now>>), changed: &BTreeSet<usize>) {
        for op in self.held_order.drain(snapshot.0..) {
            self.held.remove(&op);
        }
        for (var, before) in snapshot.1.into_iter().enumerate() {
            if let Storage::Registers { now, .. } = &mut self.vars[var].storage {
                *now = before;
            }
        }
        self.now_at_home(changed);
    }

    fn now_at_home(&mut self, vars: &BTreeSet<usize>) {
        for &var in vars {
            if let Storage::Registers { now, .. } = &mut self.vars[var].storage {
                now.fill(Now::Home);
            }
        }
    }

    /// The running lanes of the whole span, not only of this call.
    fn lanes(&mut self, frame: &Frame<'a>) -> Refused<Option<Reg>> {
        match (frame.entered, frame.running) {
            (Some(entered), Some(running)) => Ok(Some(self.and(entered, running)?)),
            (entered, running) => Ok(entered.or(running)),
        }
    }

    /// The `count` components from `at` on of `parts`, `offset` components further along.
    fn fetch(&mut self, parts: &[Reg], at: u32, offset: Reg, count: u32) -> Refused<Vec<Reg>> {
        let written = self.level_of(parts);
        let base = match self.arrays.get(parts) {
            Some(&base) => base,
            None => {
                let base = self.allocate(parts.len())?;
                self.fill(written, base, parts)?;
                if written != PER_SPAN {
                    self.arrays.insert(parts.to_vec(), base);
                }
                base
            }
        };
        let len = parts.len() as u16;
        (at..at + count)
            .map(|at| {
                let at = self.offset_by(offset, at)?;
                let level = self.level_of(&[at]).max(written);
                self.op_at(level, Op::Fetch { base, len, at })
            })
            .collect()
    }

    fn offset_by(&mut self, offset: Reg, at: u32) -> Refused<Reg> {
        if at == 0 {
            return Ok(offset);
        }
        let at = self.constant(at)?;
        self.bin(Bin::IAdd, offset, at)
    }

    fn load(&mut self, place: Place, count: u32) -> Refused<Vec<Reg>> {
        let range = place.at..place.at + count;
        let var = match place.root {
            Root::Uniform => {
                let parts: Vec<Reg> = self.uniform.iter().map(|(reg, _)| *reg).collect();
                return match place.offset {
                    None => Ok(parts[range.start as usize..range.end as usize].to_vec()),
                    Some(offset) => self.fetch(&parts, place.at, offset, count),
                };
            }
            Root::Var(var) => var,
        };
        let Storage::Memory { base, len } = self.vars[var].storage else {
            return range.map(|at| self.load_var(var, at as usize)).collect();
        };
        range
            .map(|at| {
                let inst = match place.offset {
                    Some(offset) => Inst::Gather {
                        base,
                        len,
                        at: self.offset_by(offset, at)?,
                        d: self.register(PER_SPAN)?,
                    },
                    None => Inst::Read {
                        at: base + at as u16,
                        d: self.register(PER_SPAN)?,
                    },
                };
                self.push(PER_SPAN, inst)?;
                Ok(inst.results()[0])
            })
            .collect()
    }

    fn store(&mut self, frame: &Frame<'a>, place: Place, parts: &[Reg]) -> Refused<()> {
        let Root::Var(var) = place.root else {
            return Err("it writes to a uniform".to_owned());
        };
        // What lanes outside the call leave in its own variables is never seen.
        let on = if self.vars[var].owner == frame.id {
            frame.running
        } else {
            self.lanes(frame)?
        };
        let mask = on.unwrap_or(NO_REG);
        for (at, &v) in (place.at..).zip(parts) {
            let Storage::Memory { base, len } = self.vars[var].storage else {
                self.store_var(var, at as usize, v, on)?;
                continue;
            };
            let inst = match place.offset {
                Some(offset) => Inst::Scatter {
                    base,
                    len,
                    at: self.offset_by(offset, at)?,
                    v,
                    mask,
                },
                None => Inst::Write {
                    at: base + at as u16,
                    v,
                    mask,
                },
            };
            self.push(PER_SPAN, inst)?;
        }
        Ok(())
    }

    /// `index * size`, with `index` held inside `len` elements.
    fn element_offset(
        &mut self,
        index: Reg,
        signed: bool,
        (len, size): (u32, u32),
    ) -> Refused<Reg> {
        let index = if signed {
            let zero = self.constant(0)?;
            self.bin(Bin::IMax, index, zero)?
        } else {
            index
        };
        let last = self.constant(len.saturating_sub(1))?;
        let index = self.bin(Bin::UMin, index, last)?;
        if size == 1 {
            return Ok(index);
        }
        let size = self.constant(size)?;
        self.bin(Bin::IMul, index, size)
    }

    // --- Globals -----------------------------------------------------------------------------

    fn declare_globals(&mut self) -> Refused<()> {
        let module = self.module;
        let functions: Vec<&Function> = module
            .functions
            .iter()
            .map(|(_, function)| function)
            .chain(module.entry_points.iter().map(|entry| &entry.function))
            .collect();
        for (handle, global) in module.global_variables.iter() {
            let inner = &module.types[global.ty].inner;
            match (global.space, global.binding) {
                (AddressSpace::Private, _) => {
                    let initial = match global.init {
                        Some(init) => self.constant_expression(init)?,
                        None => self.zeros(inner)?,
                    };
                    let names_it = |e: &Expression| matches!(e, Expression::GlobalVariable(global) if *global == handle);
                    let in_memory = functions.iter().any(|f| needs_memory(f, &names_it));
                    let var = self.variable(usize::MAX, &initial, in_memory)?;
                    self.globals.insert(handle, var);
                }
                (AddressSpace::Uniform, Some(binding))
                    if (binding.group, binding.binding) == (0, 0) =>
                {
                    let mut offsets = Vec::new();
                    self.flatten_uniform(inner, 0, &mut offsets)?;
                    for offset in offsets {
                        let reg = self.register(PER_PASS)?;
                        self.uniform.push((reg, offset));
                    }
                }
                _ => {}
            }
        }
        if functions.iter().any(|function| has_kill(&function.body)) {
            self.killed = Some(self.flag(usize::MAX)?);
        }
        Ok(())
    }

    /// The byte offset of every scalar of a uniform block, in component order.
    fn flatten_uniform(
        &self,
        inner: &'a TypeInner,
        base: u32,
        offsets: &mut Vec<u32>,
    ) -> Refused<()> {
        let count = self.components(inner)?;
        match *inner {
            TypeInner::Matrix { columns, rows, .. } => {
                let stride = if rows as u32 == 2 { 8 } else { 16 };
                for column in 0..columns as u32 {
                    offsets.extend((0..rows as u32).map(|row| base + column * stride + row * 4));
                }
            }
            TypeInner::Array {
                base: element,
                size: naga::ArraySize::Constant(len),
                stride,
            } => {
                let element = &self.module.types[element].inner;
                for index in 0..len.get() {
                    self.flatten_uniform(element, base + index * stride, offsets)?;
                }
            }
            TypeInner::Struct { ref members, .. } => {
                for member in members {
                    let inner = &self.module.types[member.ty].inner;
                    self.flatten_uniform(inner, base + member.offset, offsets)?;
                }
            }
            _ => {
                self.kind(inner)?;
                offsets.extend((0..count).map(|at| base + at * 4));
            }
        }
        Ok(())
    }

    fn literal(&mut self, literal: Literal) -> Refused<Reg> {
        let bits = match literal {
            Literal::F32(value) => value.to_bits(),
            Literal::I32(value) => value as u32,
            Literal::U32(value) => value,
            Literal::Bool(value) => mask(value),
            other => return Err(format!("it uses the literal {other:?}")),
        };
        self.constant(bits)
    }

    /// `parts`, which are to fill a value of `count` scalars.
    fn composed(parts: Vec<Reg>, count: u32) -> Refused<Vec<Reg>> {
        if parts.len() == count as usize {
            Ok(parts)
        } else {
            Err("it composes a value of parts that do not fill it".to_owned())
        }
    }

    fn constant_expression(&mut self, expression: Handle<Expression>) -> Refused<Vec<Reg>> {
        let module = self.module;
        match module.global_expressions[expression] {
            Expression::Literal(literal) => Ok(vec![self.literal(literal)?]),
            Expression::Constant(constant) => {
                self.constant_expression(module.constants[constant].init)
            }
            Expression::ZeroValue(ty) => self.zeros(&module.types[ty].inner),
            Expression::Compose { ty, ref components } => {
                // Before it is written out, as it may name one large part over and over.
                let count = self.components(&module.types[ty].inner)?;
                let mut parts = Vec::with_capacity(count as usize);
                for &component in components {
                    parts.extend(self.constant_expression(component)?);
                }
                Self::composed(parts, count)
            }
            Expression::Splat { size, value } => {
                let value = self.constant_expression(value)?;
                Ok(vec![value[0]; size as usize])
            }
            ref other => Err(format!("it uses the constant expression {other:?}")),
        }
    }

    // --- Functions and statements ------------------------------------------------------------

    fn function(
        &mut self,
        function: &'a Function,
        info: &'a naga::valid::FunctionInfo,
        arguments: Vec<Value>,
        entered: Option<Reg>,
        depth: usize,
    ) -> Refused<Vec<Reg>> {
        if depth > MAX_CALL_DEPTH {
            return Err(format!("its calls nest deeper than {MAX_CALL_DEPTH}"));
        }
        if self.calls >= MAX_CALLS {
            return Err(format!("it makes more than {MAX_CALLS} calls"));
        }
        self.calls += 1;
        let id = self.calls;
        let count = match &function.result {
            Some(result) => self.components(&self.module.types[result.ty].inner)? as usize,
            None => 0,
        };
        let mut frame = Frame {
            id,
            depth,
            function,
            info,
            values: HashMap::new(),
            arguments,
            locals: HashMap::new(),
            entered,
            running: None,
            returned: self.flag(id)?,
            result: self.unset_variable(id, count),
            targets: Vec::new(),
        };
        for (handle, local) in function.local_variables.iter() {
            let initial = match local.init {
                Some(init) => self.parts(&mut frame, init)?,
                None => self.zeros(&self.module.types[local.ty].inner)?,
            };
            let in_memory = needs_memory(
                function,
                &|e| matches!(e, Expression::LocalVariable(local) if *local == handle),
            );
            let var = self.variable(id, &initial, in_memory)?;
            frame.locals.insert(handle, var);
        }
        self.block(&mut frame, &function.body)?;
        (0..count)
            .map(|at| self.load_var(frame.result, at))
            .collect()
    }

    /// Lowers `statements` for the lanes still running.
    fn block(&mut self, frame: &mut Frame<'a>, statements: &'a [Statement]) -> Refused<()> {
        for (index, statement) in statements.iter().enumerate() {
            let running = frame.running;
            match statement {
                Statement::Emit(range) => {
                    for expression in range.clone() {
                        // Anew each time, as a loop written out comes by here once a trip.
                        let value = self.expression(frame, expression)?;
                        frame.values.insert(expression, value);
                    }
                }
                Statement::Block(inner) => self.block(frame, inner)?,
                Statement::If {
                    condition,
                    accept,
                    reject,
                } => {
                    let on = self.scalar(frame, *condition)?;
                    let off = self.not(on)?;
                    for (block, on) in [(accept, on), (reject, off)] {
                        if !block.is_empty() {
                            frame.running = self.within(running, on)?;
                            self.branch(frame, block)?;
                        }
                    }
                }
                Statement::Switch { selector, cases } => self.switch(frame, *selector, cases)?,
                Statement::Loop {
                    body,
                    continuing,
                    break_if,
                } => self.repeat(frame, body, continuing, *break_if)?,
                Statement::Store { pointer, value } => {
                    let parts = self.parts(frame, *value)?;
                    let Value::Place(place) = self.value(frame, *pointer)? else {
                        return Err("it stores through something that is no pointer".to_owned());
                    };
                    self.store(frame, place, &parts)?;
                }
                Statement::Call {
                    function,
                    arguments,
                    result,
                } => {
                    let arguments = arguments
                        .iter()
                        .map(|argument| self.value(frame, *argument))
                        .collect::<Refused<Vec<_>>>()?;
                    let lanes = self.lanes(frame)?;
                    let callee = &self.module.functions[*function];
                    let info = &self.info[*function];
                    let parts = self.function(callee, info, arguments, lanes, frame.depth + 1)?;
                    if let Some(result) = result {
                        frame.values.insert(*result, Value::Parts(Rc::new(parts)));
                    }
                }
                Statement::Return { value } => {
                    if let Some(value) = value {
                        for (at, part) in self.parts(frame, *value)?.into_iter().enumerate() {
                            self.store_var(frame.result, at, part, running)?;
                        }
                    }
                    return self.leave(frame, Some(frame.returned));
                }
                Statement::Kill => {
                    if let Some(killed) = self.killed {
                        let lanes = self.lanes(frame)?;
                        let on = self.constant(ON)?;
                        self.store_var(killed, 0, on, lanes)?;
                    }
                    return self.leave(frame, Some(frame.returned));
                }
                Statement::Break => return self.leave(frame, frame.broke()),
                Statement::Continue => return self.leave(frame, frame.continued()),
                Statement::ControlBarrier(_) | Statement::MemoryBarrier(_) => {
                    return Err("it waits at a barrier".to_owned())
                }
                _ => return Err("it uses a statement no material may".to_owned()),
            }
            frame.running = running;
            let left = escapes(std::slice::from_ref(statement));
            if left.any() {
                frame.running = self.still_running(frame, running, left)?;
                // Nothing is left to do for a span whose every lane has left.
                return self.branch(frame, &statements[index + 1..]);
            }
        }
        Ok(())
    }

    /// Turns `flag` on for the running lanes, which leave the block here.
    fn leave(&mut self, frame: &Frame<'a>, flag: Option<usize>) -> Refused<()> {
        let flag = flag.ok_or("a `break` or `continue` is in no loop")?;
        let on = self.constant(ON)?;
        self.store_var(flag, 0, on, frame.running)
    }

    /// The lanes of `running` that did not leave in any of the ways `left` names.
    fn still_running(
        &mut self,
        frame: &Frame<'a>,
        mut running: Option<Reg>,
        left: Escapes,
    ) -> Refused<Option<Reg>> {
        let flags = [
            left.returns.then_some(frame.returned),
            frame.broke().filter(|_| left.breaks),
            frame.continued().filter(|_| left.continues),
        ];
        for flag in flags.into_iter().flatten() {
            let gone = self.load_var(flag, 0)?;
            let stays = self.not(gone)?;
            running = self.within(running, stays)?;
        }
        Ok(running)
    }

    /// Lowers `block` for the running lanes, jumped over when there are none and it is worth it.
    fn branch(&mut self, frame: &mut Frame<'a>, block: &'a [Statement]) -> Refused<()> {
        let lanes = self.lanes(frame)?;
        if lanes.is_some_and(|lanes| self.known(lanes) == Some(0)) {
            return Ok(());
        }
        let Some(mask) = lanes.filter(|_| self.cost(frame.function, block) >= WORTH_SKIPPING)
        else {
            return self.block(frame, block);
        };
        let changed = self.changed_in(frame, block);
        self.settle(&changed)?;
        let skip = self.code[PER_SPAN].len();
        self.push(PER_SPAN, Inst::SkipIfNone { mask, to: 0 })?;
        let before = self.snapshot();
        self.block(frame, block)?;
        self.settle(&changed)?;
        self.forget_since(before, &changed);
        self.land(skip);
        Ok(())
    }

    /// Points the jump at `skip` here.
    fn land(&mut self, skip: usize) {
        let here = self.code[PER_SPAN].len() as u32;
        if let Inst::SkipIfNone { to, .. } = &mut self.code[PER_SPAN][skip] {
            *to = here;
        }
    }

    fn either(&mut self, all: Option<Reg>, one: Reg) -> Refused<Option<Reg>> {
        Ok(Some(match all {
            Some(all) => self.bin(Bin::Or, all, one)?,
            None => one,
        }))
    }

    fn switch(
        &mut self,
        frame: &mut Frame<'a>,
        selector: Handle<Expression>,
        cases: &'a [naga::SwitchCase],
    ) -> Refused<()> {
        let running = frame.running;
        let selector = self.scalar(frame, selector)?;
        // Cases that fall through share the body of the one they reach: the lanes whose value
        // one of them names, whether the default is among them, and that body.
        let mut groups: Vec<(Option<Reg>, bool, &'a [Statement])> = Vec::new();
        let (mut chosen, mut default) = (None, false);
        for case in cases {
            let value = match case.value {
                SwitchValue::Default => None,
                SwitchValue::I32(value) => Some(value as u32),
                SwitchValue::U32(value) => Some(value),
            };
            if let Some(value) = value {
                let value = self.constant(value)?;
                let equal = self.bin(Bin::IEq, selector, value)?;
                chosen = self.either(chosen, equal)?;
            } else {
                default = true;
            }
            if !case.fall_through {
                groups.push((chosen.take(), std::mem::take(&mut default), &case.body));
            } else if !case.body.is_empty() {
                return Err("a `switch` case runs on into the next".to_owned());
            }
        }
        let mut named = None;
        for (chosen, default, _) in &groups {
            if let (Some(chosen), false) = (*chosen, *default) {
                named = self.either(named, chosen)?;
            }
        }
        let broke = self.flag(frame.id)?;
        frame.targets.push(Target {
            broke,
            continued: None,
        });
        for (chosen, default, body) in groups {
            let on = match (default, chosen) {
                (true, _) => match named {
                    Some(named) => self.not(named)?,
                    None => self.constant(ON)?,
                },
                (false, Some(chosen)) => chosen,
                (false, None) => continue,
            };
            // A `break` in another case never reached these lanes.
            let off = self.constant(0)?;
            self.set_now(broke, 0, Now::In(off));
            frame.running = self.within(running, on)?;
            self.branch(frame, body)?;
        }
        frame.targets.pop();
        Ok(())
    }

    fn repeat(
        &mut self,
        frame: &mut Frame<'a>,
        body: &'a naga::Block,
        continuing: &'a naga::Block,
        break_if: Option<Handle<Expression>>,
    ) -> Refused<()> {
        let before = (self.clone(), frame.clone());
        if self.unroll(frame, body, continuing, break_if) == Ok(true) {
            return Ok(());
        }
        let unrolled = self.unrolled;
        (*self, *frame) = before;
        self.unrolled = unrolled;

        // A `break` or `continue` in here leaves this loop, whose flags are made below.
        let mut changed = BTreeSet::new();
        self.collect_changed(frame, body, &mut changed);
        self.collect_changed(frame, continuing, &mut changed);
        let left = escapes(body);
        let left_after = escapes(continuing);
        if left.returns || left_after.returns {
            changed.extend([frame.returned, frame.result]);
        }
        let lanes = match self.lanes(frame)? {
            Some(lanes) => lanes,
            None => self.constant(ON)?,
        };
        let looping = self.variable(frame.id, &[lanes], false)?;
        changed.insert(looping);
        self.settle(&changed)?;
        let before = self.snapshot();
        self.now_at_home(&changed);

        let start = self.code[PER_SPAN].len();
        let on = self.load_var(looping, 0)?;
        let skip = self.code[PER_SPAN].len();
        self.push(PER_SPAN, Inst::SkipIfNone { mask: on, to: 0 })?;
        let target = Target {
            broke: self.flag(frame.id)?,
            continued: Some(self.flag(frame.id)?),
        };
        frame.targets.push(target);
        frame.running = Some(on);
        self.block(frame, body)?;
        let mut going_on = self.still_running(
            frame,
            Some(on),
            Escapes {
                continues: false,
                ..left
            },
        )?;
        frame.targets.pop();
        frame.running = going_on;
        self.block(frame, continuing)?;
        // A `discard` in there ends its lanes' loop as well.
        going_on = self.still_running(frame, going_on, left_after)?;
        if let Some(condition) = break_if {
            let done = self.scalar(frame, condition)?;
            let more = self.not(done)?;
            going_on = self.within(going_on, more)?;
        }
        let going_on = match going_on {
            Some(going_on) => going_on,
            None => self.constant(ON)?,
        };
        self.set_now(looping, 0, Now::In(going_on));
        self.settle(&changed)?;
        let bound = self.bounds.get(&std::ptr::from_ref(body)).copied();
        self.push(
            PER_SPAN,
            Inst::Repeat {
                to: start as u32,
                bound: bound.unwrap_or(0),
            },
        )?;
        self.land(skip);
        self.forget_since(before, &changed);
        Ok(())
    }

    /// Writes a loop out trip by trip; `false`, or a refusal, leaves it half done where its end
    /// is not known or too far off.
    fn unroll(
        &mut self,
        frame: &mut Frame<'a>,
        body: &'a naga::Block,
        continuing: &'a naga::Block,
        break_if: Option<Handle<Expression>>,
    ) -> Refused<bool> {
        let left = Escapes {
            continues: false,
            ..escapes(body)
        };
        let left_after = escapes(continuing);
        let ended = |lowering: &Self, lanes: Option<Reg>| {
            lanes.is_some_and(|lanes| lowering.known(lanes) == Some(0))
        };
        let broke = self.flag(frame.id)?;
        let continued = self.flag(frame.id)?;
        frame.targets.push(Target {
            broke,
            continued: Some(continued),
        });
        let longest = self.code[PER_SPAN].len() + MAX_UNROLLED_INSTRUCTIONS;
        for _ in 0..=MAX_UNROLLED_TRIPS {
            self.unrolled += 1;
            if self.unrolled > MAX_UNROLLED_IN_ALL || self.code[PER_SPAN].len() > longest {
                return Ok(false);
            }
            let running = frame.running;
            let off = self.constant(0)?;
            self.set_now(continued, 0, Now::In(off));
            self.block(frame, body)?;
            let mut going_on = self.still_running(frame, running, left)?;
            frame.running = going_on;
            if ended(self, going_on) {
                frame.targets.pop();
                return Ok(true);
            }
            if break_if.is_some() {
                // Never jumped over, as it computes what the condition below reads.
                self.block(frame, continuing)?;
            } else {
                self.branch(frame, continuing)?;
            }
            going_on = self.still_running(frame, going_on, left_after)?;
            if let Some(condition) = break_if {
                let done = self.scalar(frame, condition)?;
                let more = self.not(done)?;
                going_on = self.within(going_on, more)?;
            }
            if ended(self, going_on) {
                frame.targets.pop();
                return Ok(true);
            }
            frame.running = going_on;
        }
        Ok(false)
    }

    /// The variables held in registers that `block` may change and that outlive it.
    fn changed_in(&self, frame: &Frame<'a>, block: &[Statement]) -> BTreeSet<usize> {
        let mut changed = BTreeSet::new();
        self.collect_changed(frame, block, &mut changed);
        let left = escapes(block);
        if left.returns {
            changed.extend([frame.returned, frame.result]);
        }
        changed.extend(frame.broke().filter(|_| left.breaks));
        changed.extend(frame.continued().filter(|_| left.continues));
        changed
    }

    fn collect_changed(
        &self,
        frame: &Frame<'a>,
        block: &[Statement],
        changed: &mut BTreeSet<usize>,
    ) {
        let variable = |pointer| match *root_of(frame.function, pointer) {
            Expression::LocalVariable(local) => frame.locals.get(&local).copied(),
            Expression::GlobalVariable(global) => self.globals.get(&global).copied(),
            Expression::FunctionArgument(index) => match frame.arguments.get(index as usize) {
                Some(Value::Place(Place {
                    root: Root::Var(var),
                    ..
                })) => Some(*var),
                _ => None,
            },
            _ => None,
        };
        let found = std::cell::RefCell::new(BTreeSet::new());
        any_statement(block, &|statement| {
            let mut found = found.borrow_mut();
            match statement {
                Statement::Store { pointer, .. } => found.extend(variable(*pointer)),
                Statement::Call { arguments, .. } => {
                    found.extend(arguments.iter().filter_map(|a| variable(*a)));
                    found.extend(self.globals.values());
                    found.extend(self.killed);
                }
                Statement::Kill => found.extend(self.killed),
                _ => {}
            }
            false
        });
        changed.extend(
            found
                .into_inner()
                .into_iter()
                .filter(|var| matches!(self.vars[*var].storage, Storage::Registers { .. })),
        );
    }

    /// Roughly the work of `block`, to tell whether jumping over it pays.
    fn cost(&mut self, function: &Function, block: &[Statement]) -> u32 {
        let mut total = 0u32;
        for statement in block {
            let cost = match statement {
                Statement::Emit(range) => range
                    .clone()
                    .map(|expression| match function.expressions[expression] {
                        Expression::ImageLoad { .. } => 8,
                        Expression::Math { .. } => 4,
                        Expression::Binary { .. } | Expression::Select { .. } => 2,
                        Expression::As { .. } | Expression::Unary { .. } => 1,
                        _ => 0,
                    })
                    .sum::<u32>(),
                Statement::Block(inner) => self.cost(function, inner),
                Statement::If { accept, reject, .. } => self
                    .cost(function, accept)
                    .saturating_add(self.cost(function, reject)),
                Statement::Switch { cases, .. } => cases.iter().fold(0, |sum: u32, case| {
                    sum.saturating_add(self.cost(function, &case.body))
                }),
                Statement::Loop { .. } => WORTH_SKIPPING,
                Statement::Call { function, .. } => match self.call_costs.get(function) {
                    Some(&cost) => cost,
                    None => {
                        let callee = &self.module.functions[*function];
                        let cost = self.cost(callee, &callee.body);
                        self.call_costs.insert(*function, cost);
                        cost
                    }
                },
                Statement::Store { .. } => 1,
                _ => 0,
            };
            total = total.saturating_add(cost);
        }
        total
    }

    // --- Expressions -------------------------------------------------------------------------

    fn parts(&mut self, frame: &mut Frame<'a>, e: Handle<Expression>) -> Refused<Vec<Reg>> {
        match self.value(frame, e)? {
            Value::Parts(parts) => Ok(Rc::unwrap_or_clone(parts)),
            Value::Place(_) | Value::Image(_) => {
                Err("it uses a pointer or a texture as a value".to_owned())
            }
        }
    }

    fn scalar(&mut self, frame: &mut Frame<'a>, e: Handle<Expression>) -> Refused<Reg> {
        let parts = self.parts(frame, e)?;
        parts
            .first()
            .copied()
            .ok_or_else(|| "it uses an empty value".to_owned())
    }

    fn value(&mut self, frame: &mut Frame<'a>, e: Handle<Expression>) -> Refused<Value> {
        if let Some(value) = frame.values.get(&e) {
            return Ok(value.clone());
        }
        let value = self.expression(frame, e)?;
        frame.values.insert(e, value.clone());
        Ok(value)
    }

    fn expression(&mut self, frame: &mut Frame<'a>, e: Handle<Expression>) -> Refused<Value> {
        let module = self.module;
        let parts = match frame.function.expressions[e] {
            Expression::Literal(literal) => vec![self.literal(literal)?],
            Expression::Constant(constant) => {
                self.constant_expression(module.constants[constant].init)?
            }
            Expression::ZeroValue(ty) => self.zeros(&module.types[ty].inner)?,
            Expression::Compose { ty, ref components } => {
                let count = self.components(&module.types[ty].inner)?;
                let mut parts = Vec::with_capacity(count as usize);
                for &component in components {
                    parts.extend(self.parts(frame, component)?);
                }
                Self::composed(parts, count)?
            }
            Expression::Splat { size, value } => {
                vec![self.scalar(frame, value)?; size as usize]
            }
            Expression::Swizzle {
                size,
                vector,
                pattern,
            } => {
                let vector = self.parts(frame, vector)?;
                pattern[..size as usize]
                    .iter()
                    .map(|component| vector[*component as usize])
                    .collect()
            }
            Expression::Access { base, index } => {
                let signed = self.kind(self.type_of(frame, index))? == Kind::Sint;
                let elements = self.elements(self.type_of(frame, base))?;
                let index = self.scalar(frame, index)?;
                let offset = self.element_offset(index, signed, elements)?;
                match self.value(frame, base)? {
                    Value::Place(place) => {
                        let offset = match place.offset {
                            Some(outer) => self.bin(Bin::IAdd, outer, offset)?,
                            None => offset,
                        };
                        return Ok(Value::Place(Place {
                            offset: Some(offset),
                            ..place
                        }));
                    }
                    Value::Parts(parts) => self.fetch(&parts, 0, offset, elements.1)?,
                    Value::Image(_) => return Err("it indexes a texture".to_owned()),
                }
            }
            Expression::AccessIndex { base, index } => {
                let (at, count) = self.member(self.type_of(frame, base), index)?;
                match self.value(frame, base)? {
                    Value::Place(place) => {
                        return Ok(Value::Place(Place {
                            at: place.at + at,
                            ..place
                        }))
                    }
                    Value::Parts(parts) => parts[at as usize..(at + count) as usize].to_vec(),
                    Value::Image(_) => return Err("it indexes a texture".to_owned()),
                }
            }
            Expression::FunctionArgument(index) => {
                return Ok(frame.arguments[index as usize].clone())
            }
            Expression::GlobalVariable(handle) => return self.global(handle),
            Expression::LocalVariable(local) => {
                return Ok(Place::start(Root::Var(frame.locals[&local])))
            }
            Expression::Load { pointer } => {
                let count = self.components(self.type_of(frame, e))?;
                let Value::Place(place) = self.value(frame, pointer)? else {
                    return Err("it reads through something that is no pointer".to_owned());
                };
                self.load(place, count)?
            }
            Expression::ImageLoad {
                image,
                coordinate,
                array_index: None,
                sample: None,
                level,
            } => {
                Self::check_level(frame, level)?;
                let slot = self.image(frame, image)?;
                let unsigned = self.kind(self.type_of(frame, coordinate))? == Kind::Uint;
                let [mut x, mut y] = self.parts(frame, coordinate)?[..] else {
                    return Err("it loads a texel at a coordinate that is not 2D".to_owned());
                };
                if unsigned {
                    // Past `i32::MAX` is past every edge as well.
                    let most = self.constant(i32::MAX as u32)?;
                    x = self.bin(Bin::UMin, x, most)?;
                    y = self.bin(Bin::UMin, y, most)?;
                }
                let level = self.level_of(&[x, y]);
                let mut d = [NO_REG; 4];
                for d in &mut d {
                    *d = self.register(level)?;
                }
                self.push(level, Inst::Texel { slot, x, y, d })?;
                d.to_vec()
            }
            Expression::ImageQuery {
                image,
                query: ImageQuery::Size { level },
            } => {
                Self::check_level(frame, level)?;
                let slot = self.image(frame, image)?;
                vec![
                    self.op(Op::Size { slot, axis: 0 })?,
                    self.op(Op::Size { slot, axis: 1 })?,
                ]
            }
            Expression::Unary { op, expr } => {
                let kind = self.kind(self.type_of(frame, expr))?;
                let parts = self.parts(frame, expr)?;
                parts
                    .into_iter()
                    .map(|a| match (op, kind) {
                        (UnaryOperator::Negate, Kind::Float) => self.un(Un::FNeg, a),
                        (UnaryOperator::Negate, _) => self.un(Un::INeg, a),
                        (UnaryOperator::LogicalNot | UnaryOperator::BitwiseNot, _) => self.not(a),
                    })
                    .collect::<Refused<_>>()?
            }
            Expression::Binary { op, left, right } => self.binary(frame, op, left, right)?,
            Expression::Select {
                condition,
                accept,
                reject,
            } => {
                let on = self.parts(frame, condition)?;
                let accept = self.parts(frame, accept)?;
                let reject = self.parts(frame, reject)?;
                (0..accept.len())
                    .map(|at| self.select(nth(&on, at), accept[at], reject[at]))
                    .collect::<Refused<_>>()?
            }
            Expression::Relational { fun, argument } => {
                let f = match fun {
                    RelationalFunction::All => Bin::And,
                    RelationalFunction::Any => Bin::Or,
                    other => return Err(format!("it uses {other:?}")),
                };
                let parts = self.parts(frame, argument)?;
                let (&first, rest) = parts.split_first().ok_or("it uses an empty value")?;
                vec![rest
                    .iter()
                    .try_fold(first, |all, &part| self.bin(f, all, part))?]
            }
            Expression::As {
                expr,
                kind,
                convert,
            } => {
                let from = self.kind(self.type_of(frame, expr))?;
                let parts = self.parts(frame, expr)?;
                if convert.is_none() {
                    parts
                } else {
                    parts
                        .into_iter()
                        .map(|a| self.convert(a, from, kind))
                        .collect::<Refused<_>>()?
                }
            }
            Expression::Math {
                fun,
                arg,
                arg1,
                arg2,
                arg3: _,
            } => {
                let inner = self.type_of(frame, arg);
                let kind = self.kind(inner)?;
                let mut arguments = vec![self.parts(frame, arg)?];
                for argument in [arg1, arg2].into_iter().flatten() {
                    arguments.push(self.parts(frame, argument)?);
                }
                self.math(fun, kind, &self.shape(inner)?, &arguments)?
            }
            Expression::CallResult(_) => {
                return Err("it uses the result of a call not made".to_owned())
            }
            Expression::ImageSample { .. } => {
                return Err(
                    "it samples a texture, and a material reads its inputs with `textureLoad`"
                        .to_owned(),
                )
            }
            Expression::Derivative { .. } => {
                return Err("it takes a derivative between neighbouring pixels".to_owned())
            }
            ref other => return Err(format!("it uses an expression no material may: {other:?}")),
        };
        Ok(Value::Parts(Rc::new(parts)))
    }

    fn global(&self, handle: Handle<naga::GlobalVariable>) -> Refused<Value> {
        let global = &self.module.global_variables[handle];
        if let Some(&var) = self.globals.get(&handle) {
            return Ok(Place::start(Root::Var(var)));
        }
        let plain_texture = matches!(
            self.module.types[global.ty].inner,
            TypeInner::Image {
                dim: ImageDimension::D2,
                arrayed: false,
                class: ImageClass::Sampled {
                    kind: ScalarKind::Float,
                    multi: false
                },
            }
        );
        let binding = global.binding.map(|b| (b.group, b.binding));
        match (global.space, binding) {
            (AddressSpace::Uniform, Some((0, 0))) => Ok(Place::start(Root::Uniform)),
            (AddressSpace::Handle, Some((1, slot @ 0..=1))) if plain_texture => {
                Ok(Value::Image(slot as u8))
            }
            _ => Err(format!(
                "it reads `{}`, and a material reads only the uniform block at group 0 binding 0 \
                 and a `texture_2d<f32>` at group 1 bindings 0 and 1",
                global.name.as_deref().unwrap_or("a global variable")
            )),
        }
    }

    fn image(&mut self, frame: &mut Frame<'a>, image: Handle<Expression>) -> Refused<u8> {
        match self.value(frame, image)? {
            Value::Image(slot) => Ok(slot),
            _ => Err("it loads a texel from something that is no texture".to_owned()),
        }
    }

    fn check_level(frame: &Frame<'a>, level: Option<Handle<Expression>>) -> Refused<()> {
        let zero = level.is_none_or(|level| {
            matches!(
                frame.function.expressions[level],
                Expression::Literal(Literal::I32(0) | Literal::U32(0))
            )
        });
        if zero {
            Ok(())
        } else {
            Err("it reads a texture level other than level 0".to_owned())
        }
    }

    fn convert(&mut self, a: Reg, from: Kind, to: ScalarKind) -> Refused<Reg> {
        match (from, to) {
            (Kind::Float, ScalarKind::Float)
            | (Kind::Sint | Kind::Uint, ScalarKind::Sint | ScalarKind::Uint)
            | (Kind::Bool, ScalarKind::Bool) => Ok(a),
            (Kind::Float, ScalarKind::Sint) => self.un(Un::FToI, a),
            (Kind::Float, ScalarKind::Uint) => self.un(Un::FToU, a),
            (Kind::Sint, ScalarKind::Float) => self.un(Un::IToF, a),
            (Kind::Uint, ScalarKind::Float) => self.un(Un::UToF, a),
            (Kind::Bool, ScalarKind::Float | ScalarKind::Sint | ScalarKind::Uint) => {
                let one = if to == ScalarKind::Float { ONE } else { 1 };
                let one = self.constant(one)?;
                self.and(a, one)
            }
            (Kind::Float | Kind::Sint | Kind::Uint, ScalarKind::Bool) => {
                let differs = if from == Kind::Float {
                    Bin::FNe
                } else {
                    Bin::INe
                };
                let zero = self.constant(0)?;
                self.bin(differs, a, zero)
            }
            (_, other) => Err(format!("it converts to {other:?}")),
        }
    }

    fn binary(
        &mut self,
        frame: &mut Frame<'a>,
        op: BinaryOperator,
        left: Handle<Expression>,
        right: Handle<Expression>,
    ) -> Refused<Vec<Reg>> {
        use BinaryOperator as B;
        use Kind::{Float, Sint, Uint};

        let (left_type, right_type) = (self.type_of(frame, left), self.type_of(frame, right));
        let kind = self.kind(left_type)?;
        let a = self.parts(frame, left)?;
        let b = self.parts(frame, right)?;
        if op == B::Multiply {
            match (self.shape(left_type)?, self.shape(right_type)?) {
                (Shape::Matrix { rows, .. }, Shape::Vector(_)) => {
                    return self.matrix_times(&a, rows, &b)
                }
                (Shape::Matrix { rows, .. }, Shape::Matrix { rows: inner, .. }) => {
                    let mut product = Vec::new();
                    for column in b.chunks(inner as usize) {
                        product.extend(self.matrix_times(&a, rows, column)?);
                    }
                    return Ok(product);
                }
                (Shape::Vector(_), Shape::Matrix { rows, .. }) => {
                    return b
                        .chunks(rows as usize)
                        .map(|column| self.dot(&a, column, Float))
                        .collect();
                }
                _ => {}
            }
        }
        // Greater-than is less-than with its operands changed over.
        let (op, a, b) = match op {
            B::Greater => (B::Less, b, a),
            B::GreaterEqual => (B::LessEqual, b, a),
            op => (op, a, b),
        };
        let f = match (op, kind) {
            (B::Add, Float) => Bin::FAdd,
            (B::Add, _) => Bin::IAdd,
            (B::Subtract, Float) => Bin::FSub,
            (B::Subtract, _) => Bin::ISub,
            (B::Multiply, Float) => Bin::FMul,
            (B::Multiply, _) => Bin::IMul,
            (B::Divide, Float) => Bin::FDiv,
            (B::Divide, Sint) => Bin::IDiv,
            (B::Divide, _) => Bin::UDiv,
            (B::Modulo, Float) => Bin::FRem,
            (B::Modulo, Sint) => Bin::IRem,
            (B::Modulo, _) => Bin::URem,
            (B::Equal, Float) => Bin::FEq,
            (B::Equal, _) => Bin::IEq,
            (B::NotEqual, Float) => Bin::FNe,
            (B::NotEqual, _) => Bin::INe,
            (B::Less | B::Greater, Float) => Bin::FLt,
            (B::Less | B::Greater, Sint) => Bin::ILt,
            (B::Less | B::Greater, _) => Bin::ULt,
            (B::LessEqual | B::GreaterEqual, Float) => Bin::FLe,
            (B::LessEqual | B::GreaterEqual, Sint) => Bin::ILe,
            (B::LessEqual | B::GreaterEqual, _) => Bin::ULe,
            (B::And | B::LogicalAnd, _) => Bin::And,
            (B::InclusiveOr | B::LogicalOr, _) => Bin::Or,
            (B::ExclusiveOr, _) => Bin::Xor,
            (B::ShiftLeft, _) => Bin::Shl,
            (B::ShiftRight, Uint) => Bin::UShr,
            (B::ShiftRight, _) => Bin::IShr,
        };
        (0..a.len().max(b.len()))
            .map(|at| self.bin(f, nth(&a, at), nth(&b, at)))
            .collect()
    }

    fn matrix_times(&mut self, matrix: &[Reg], rows: u32, vector: &[Reg]) -> Refused<Vec<Reg>> {
        let rows = rows as usize;
        (0..rows)
            .map(|row| {
                let across: Vec<Reg> = matrix.iter().skip(row).step_by(rows).copied().collect();
                self.dot(&across, vector, Kind::Float)
            })
            .collect()
    }

    fn dot(&mut self, a: &[Reg], b: &[Reg], kind: Kind) -> Refused<Reg> {
        let float = kind == Kind::Float;
        let multiply = if float { Bin::FMul } else { Bin::IMul };
        let mut sum = self.bin(multiply, a[0], b[0])?;
        for (&a, &b) in a.iter().zip(b).skip(1) {
            sum = if float {
                self.tri(Tri::MulAdd, a, b, sum)?
            } else {
                let product = self.bin(multiply, a, b)?;
                self.bin(Bin::IAdd, sum, product)?
            };
        }
        Ok(sum)
    }

    fn length(&mut self, a: &[Reg]) -> Refused<Reg> {
        if let [a] = *a {
            return self.un(Un::FAbs, a);
        }
        let squared = self.dot(a, a, Kind::Float)?;
        self.un(Un::Sqrt, squared)
    }

    /// The determinant of the square matrix of `columns`, expanded along its first column.
    fn determinant(&mut self, columns: &[Vec<Reg>]) -> Refused<Reg> {
        if let [column] = columns {
            return Ok(column[0]);
        }
        let mut sum = self.constant(0)?;
        for row in 0..columns.len() {
            let minor: Vec<Vec<Reg>> = columns[1..]
                .iter()
                .map(|column| {
                    let mut column = column.clone();
                    column.remove(row);
                    column
                })
                .collect();
            let minor = self.determinant(&minor)?;
            let term = self.bin(Bin::FMul, columns[0][row], minor)?;
            let join = if row % 2 == 1 { Bin::FSub } else { Bin::FAdd };
            sum = self.bin(join, sum, term)?;
        }
        Ok(sum)
    }

    fn math(
        &mut self,
        fun: MathFunction,
        kind: Kind,
        shape: &Shape<'a>,
        arguments: &[Vec<Reg>],
    ) -> Refused<Vec<Reg>> {
        use MathFunction as M;
        let a = &arguments[0];
        let argument = |index: usize| -> Refused<&Vec<Reg>> {
            arguments
                .get(index)
                .ok_or_else(|| format!("{fun:?} is called with too few arguments"))
        };
        let unary = match (fun, kind) {
            (M::Abs, Kind::Float) => Some(Un::FAbs),
            (M::Abs, Kind::Sint) => Some(Un::IAbs),
            (M::Abs, _) => return Ok(a.clone()),
            (M::Sign, Kind::Float) => Some(Un::FSign),
            (M::Sign, _) => Some(Un::ISign),
            (M::Saturate, _) => Some(Un::Saturate),
            (M::Sin, _) => Some(Un::Sin),
            (M::Cos, _) => Some(Un::Cos),
            (M::Tan, _) => Some(Un::Tan),
            (M::Asin, _) => Some(Un::Asin),
            (M::Acos, _) => Some(Un::Acos),
            (M::Atan, _) => Some(Un::Atan),
            (M::Sinh, _) => Some(Un::Sinh),
            (M::Cosh, _) => Some(Un::Cosh),
            (M::Tanh, _) => Some(Un::Tanh),
            (M::Asinh, _) => Some(Un::Asinh),
            (M::Acosh, _) => Some(Un::Acosh),
            (M::Atanh, _) => Some(Un::Atanh),
            (M::Ceil, _) => Some(Un::Ceil),
            (M::Floor, _) => Some(Un::Floor),
            (M::Round, _) => Some(Un::Round),
            (M::Fract, _) => Some(Un::Fract),
            (M::Trunc, _) => Some(Un::Trunc),
            (M::Exp, _) => Some(Un::Exp),
            (M::Exp2, _) => Some(Un::Exp2),
            (M::Log, _) => Some(Un::Log),
            (M::Log2, _) => Some(Un::Log2),
            (M::Sqrt, _) => Some(Un::Sqrt),
            (M::InverseSqrt, _) => Some(Un::InverseSqrt),
            _ => None,
        };
        if let Some(f) = unary {
            return a.iter().map(|&a| self.un(f, a)).collect();
        }
        let (smallest, largest) = match kind {
            Kind::Float => (Bin::FMin, Bin::FMax),
            Kind::Sint => (Bin::IMin, Bin::IMax),
            Kind::Uint | Kind::Bool => (Bin::UMin, Bin::UMax),
        };
        let binary = match fun {
            M::Min => Some(smallest),
            M::Max => Some(largest),
            M::Step => Some(Bin::Step),
            M::Pow => Some(Bin::Pow),
            M::Atan2 => Some(Bin::Atan2),
            _ => None,
        };
        if let Some(f) = binary {
            let b = argument(1)?;
            return a
                .iter()
                .enumerate()
                .map(|(at, &a)| self.bin(f, a, nth(b, at)))
                .collect();
        }
        let ternary = match fun {
            M::Clamp if kind == Kind::Float => Some(Tri::FClamp),
            M::Mix => Some(Tri::Mix),
            M::SmoothStep => Some(Tri::SmoothStep),
            M::Fma => Some(Tri::MulAdd),
            _ => None,
        };
        if let Some(f) = ternary {
            let (b, c) = (argument(1)?, argument(2)?);
            return (0..a.len().max(c.len()))
                .map(|at| self.tri(f, nth(a, at), nth(b, at), nth(c, at)))
                .collect();
        }
        match fun {
            M::Clamp => {
                let (low, high) = (argument(1)?, argument(2)?);
                a.iter()
                    .enumerate()
                    .map(|(at, &a)| {
                        let raised = self.bin(largest, a, nth(low, at))?;
                        self.bin(smallest, raised, nth(high, at))
                    })
                    .collect()
            }
            M::Radians | M::Degrees => {
                let factor = if fun == M::Radians {
                    std::f32::consts::PI / 180.0
                } else {
                    180.0 / std::f32::consts::PI
                };
                let factor = self.constant(factor.to_bits())?;
                a.iter().map(|&a| self.bin(Bin::FMul, a, factor)).collect()
            }
            M::Dot => Ok(vec![self.dot(a, argument(1)?, kind)?]),
            M::Cross => {
                let b = argument(1)?;
                [(1, 2), (2, 0), (0, 1)]
                    .into_iter()
                    .map(|(i, j)| {
                        let first = self.bin(Bin::FMul, a[i], b[j])?;
                        let second = self.bin(Bin::FMul, a[j], b[i])?;
                        self.bin(Bin::FSub, first, second)
                    })
                    .collect()
            }
            M::Length => Ok(vec![self.length(a)?]),
            M::Distance => {
                let between = a
                    .iter()
                    .zip(argument(1)?)
                    .map(|(&a, &b)| self.bin(Bin::FSub, a, b))
                    .collect::<Refused<Vec<_>>>()?;
                Ok(vec![self.length(&between)?])
            }
            M::Normalize => {
                let length = self.length(a)?;
                a.iter().map(|&a| self.bin(Bin::FDiv, a, length)).collect()
            }
            M::FaceForward => {
                // `a` where the third argument faces away from the second, else `-a`.
                let facing = self.dot(argument(1)?, argument(2)?, Kind::Float)?;
                let zero = self.constant(0)?;
                let away = self.bin(Bin::FLt, facing, zero)?;
                a.iter()
                    .map(|&a| {
                        let turned = self.un(Un::FNeg, a)?;
                        self.select(away, a, turned)
                    })
                    .collect()
            }
            M::Reflect => {
                let normal = argument(1)?;
                let along = self.dot(normal, a, Kind::Float)?;
                let twice = self.bin(Bin::FAdd, along, along)?;
                a.iter()
                    .zip(normal)
                    .map(|(&a, &normal)| {
                        let back = self.bin(Bin::FMul, twice, normal)?;
                        self.bin(Bin::FSub, a, back)
                    })
                    .collect()
            }
            M::Refract => {
                let (normal, ratio) = (argument(1)?, nth(argument(2)?, 0));
                let (zero, one) = (self.constant(0)?, self.constant(ONE)?);
                // k = 1 - ratio² (1 - along²), below 0 where all light is reflected.
                let along = self.dot(normal, a, Kind::Float)?;
                let along2 = self.bin(Bin::FMul, along, along)?;
                let across = self.bin(Bin::FSub, one, along2)?;
                let ratio2 = self.bin(Bin::FMul, ratio, ratio)?;
                let bent = self.bin(Bin::FMul, ratio2, across)?;
                let k = self.bin(Bin::FSub, one, bent)?;
                let reflected = self.bin(Bin::FLt, k, zero)?;
                let root = self.un(Un::Sqrt, k)?;
                let toward = self.tri(Tri::MulAdd, ratio, along, root)?;
                a.iter()
                    .zip(normal)
                    .map(|(&a, &normal)| {
                        let kept = self.bin(Bin::FMul, ratio, a)?;
                        let turned = self.bin(Bin::FMul, toward, normal)?;
                        let through = self.bin(Bin::FSub, kept, turned)?;
                        self.select(reflected, zero, through)
                    })
                    .collect()
            }
            M::Outer => {
                let mut product = Vec::new();
                for &b in argument(1)? {
                    for &a in a {
                        product.push(self.bin(Bin::FMul, a, b)?);
                    }
                }
                Ok(product)
            }
            M::Transpose | M::Determinant => {
                let Shape::Matrix { rows, .. } = *shape else {
                    return Err(format!(
                        "it takes the {fun:?} of something that is no matrix"
                    ));
                };
                let columns: Vec<Vec<Reg>> = a.chunks(rows as usize).map(<[Reg]>::to_vec).collect();
                if fun == M::Determinant {
                    return Ok(vec![self.determinant(&columns)?]);
                }
                Ok((0..rows as usize)
                    .flat_map(|row| columns.iter().map(move |column| column[row]))
                    .collect())
            }
            other => Err(format!("it uses the built-in function {other:?}")),
        }
    }

    // --- Finishing ---------------------------------------------------------------------------

    fn finish(mut self, inputs: [Reg; 4], outputs: Vec<Reg>) -> Refused<CpuShader> {
        let mut code = std::mem::take(&mut self.code);
        drop_unused(&mut code, &outputs, self.registers.len());
        let count: usize = code.iter().map(Vec::len).sum();
        if count > ThemeWgslProfile::MAX_INSTRUCTIONS {
            return Err(format!(
                "it lowers to {count} instructions, more than {}",
                ThemeWgslProfile::MAX_INSTRUCTIONS
            ));
        }
        let (names, registers) = self.name_registers(&code, &outputs);
        let name = |reg: Reg| names.get(reg as usize).copied().unwrap_or(NO_REG);
        for inst in code.iter_mut().flatten() {
            *inst = inst.rename(name);
        }
        let named = |pairs: &mut dyn Iterator<Item = (Reg, u32)>| -> Vec<(Reg, u32)> {
            pairs
                .map(|(reg, word)| (name(reg), word))
                .filter(|(reg, _)| *reg != NO_REG)
                .collect()
        };
        let mut constants = named(&mut self.constants.iter().map(|(&value, &reg)| (reg, value)));
        constants.sort_unstable();
        Ok(CpuShader {
            code: code.map(Code::new),
            registers,
            memory: self.memory,
            constants,
            uniforms: named(&mut self.uniform.iter().copied()),
            inputs: inputs.map(name),
            outputs: outputs.into_iter().map(name).collect(),
        })
    }

    /// Where each register lives in the running program, and how many that takes: a value
    /// computed per span gives its place up after its last use, so a span's registers stay
    /// few enough for the nearest cache.
    fn name_registers(&self, code: &[Vec<Inst>; 3], outputs: &[Reg]) -> (Vec<Reg>, usize) {
        const UNUSED: usize = usize::MAX;
        let present = |regs: &[Reg]| -> Vec<usize> {
            regs.iter()
                .filter(|reg| **reg != NO_REG)
                .map(|reg| *reg as usize)
                .collect()
        };
        let span = &code[PER_SPAN];
        let mut last_use = vec![UNUSED; self.registers.len()];
        let mut defined = vec![0usize; self.registers.len()];
        let mut fixed = vec![false; self.registers.len()];
        for inst in code.iter().flatten() {
            for reg in present(&inst.operands())
                .into_iter()
                .chain(present(&inst.results()))
            {
                let info = self.registers[reg];
                // The first registers are the inputs, written before the program starts.
                fixed[reg] |= info.home || info.level != PER_SPAN || reg < INPUTS;
            }
        }
        for reg in present(outputs) {
            fixed[reg] = true;
        }
        for (at, inst) in span.iter().enumerate() {
            for reg in present(&inst.operands()) {
                last_use[reg] = at;
            }
            for reg in present(&inst.results()) {
                defined[reg] = at;
                last_use[reg] = at;
            }
        }
        // What a loop reads from before it is read again by every later iteration. Inner loops
        // end first.
        for (end, inst) in span.iter().enumerate() {
            if let Inst::Repeat { to, .. } = *inst {
                let start = to as usize;
                for (last, defined) in last_use.iter_mut().zip(&defined) {
                    if *last != UNUSED && *defined < start && (start..end).contains(last) {
                        *last = end;
                    }
                }
            }
        }
        let mut names = vec![NO_REG; self.registers.len()];
        let mut count: Reg = 0;
        for (name, _) in names.iter_mut().zip(&fixed).filter(|(_, fixed)| **fixed) {
            *name = count;
            count += 1;
        }
        let mut ending: HashMap<usize, Vec<usize>> = HashMap::new();
        for (reg, &last) in last_use.iter().enumerate() {
            if last != UNUSED && !fixed[reg] {
                ending.entry(last).or_default().push(reg);
            }
        }
        let mut free: Vec<Reg> = Vec::new();
        for (at, inst) in span.iter().enumerate() {
            for reg in present(&inst.results()) {
                if !fixed[reg] {
                    names[reg] = free.pop().unwrap_or_else(|| {
                        count += 1;
                        count - 1
                    });
                }
            }
            // Only now: an instruction's result never takes the place of what it reads.
            let ending = ending.remove(&at).unwrap_or_default();
            free.extend(ending.into_iter().map(|reg| names[reg]));
        }
        (names, usize::from(count))
    }
}

/// `parts[at]`, or the only part there is.
fn nth(parts: &[Reg], at: usize) -> Reg {
    if let [only] = *parts {
        only
    } else {
        parts[at]
    }
}

/// Drops every instruction whose results nothing reads, and moves the jumps to match.
fn drop_unused(code: &mut [Vec<Inst>; 3], outputs: &[Reg], registers: usize) {
    let mut reads = vec![0u32; registers];
    let operands = |inst: &Inst| inst.operands().into_iter().filter(|reg| *reg != NO_REG);
    for &reg in outputs {
        reads[reg as usize] += 1;
    }
    for reg in code.iter().flatten().flat_map(operands) {
        reads[reg as usize] += 1;
    }
    let mut kept: [Vec<bool>; 3] = std::array::from_fn(|level| vec![true; code[level].len()]);
    loop {
        let mut dropped = false;
        for (code, kept) in code.iter().zip(&mut kept).rev() {
            for (inst, kept) in code.iter().zip(kept.iter_mut()).rev() {
                let read = |reg: &Reg| *reg != NO_REG && reads[*reg as usize] > 0;
                if !*kept || inst.has_effect() || inst.results().iter().any(read) {
                    continue;
                }
                *kept = false;
                dropped = true;
                for reg in operands(inst) {
                    reads[reg as usize] -= 1;
                }
            }
        }
        if !dropped {
            break;
        }
    }
    for (code, kept) in code.iter_mut().zip(&kept) {
        let mut moved = Vec::with_capacity(kept.len() + 1);
        let mut count = 0u32;
        for &kept in kept {
            moved.push(count);
            count += u32::from(kept);
        }
        moved.push(count);
        let mut kept = kept.iter();
        code.retain(|_| *kept.next().unwrap_or(&true));
        for inst in code {
            match inst {
                Inst::SkipIfNone { to, .. } | Inst::Repeat { to, .. } => {
                    *to = moved[*to as usize];
                }
                Inst::Texel { d, .. } => {
                    for d in d {
                        if reads[*d as usize] == 0 {
                            *d = NO_REG;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
