//! The Tier 0 evaluator of material shaders: runs a validated, bounds-restricted
//! `naga::Module`'s `fs_main` as a small register program over spans of [`LANES`] pixels,
//! allocating nothing per pixel.
//!
//! [`super::cpu_lower`] splits every vector into scalars and inlines every call, so one
//! instruction is one scalar operation over a whole span. What depends only on the pass's
//! uniforms runs once per pass, what also depends on the pixel row once per row, and the rest
//! once per span. Lanes that take different branches are told apart by masks.
//!
//! [`ThemeWgslProfile`] is the WGSL a material may use on *every* tier. It is enforced by
//! attempting this very lowering while the shader is validated, so a shader the GPU tiers
//! accept is one this evaluator runs.

use naga::ShaderStage;

use super::cpu_lower::{lower_entry_point, LoopBounds};
use crate::pass3d::{InputImage, MaterialPassUniforms};

/// How many pixels one instruction computes: enough that choosing the next instruction costs
/// little beside them, and few enough that a shipped shader's registers stay in a 32 KiB
/// first-level cache.
pub const LANES: usize = 64;

pub(super) type Lane = [u32; LANES];
pub(super) type Reg = u16;
/// A result, or why the shader is outside the profile.
pub(super) type Refused<T> = Result<T, String>;

pub(super) const NO_REG: Reg = Reg::MAX;
/// A lane of a mask that is on.
pub(super) const ON: u32 = u32::MAX;

/// When a value is computed: once per pass, once per pixel row, or once per span.
pub(super) const PER_PASS: usize = 0;
pub(super) const PER_ROW: usize = 1;
pub(super) const PER_SPAN: usize = 2;

/// The WGSL a theme material may use, the same on every tier: what this evaluator can run,
/// within [`Self::MAX_INSTRUCTIONS`] and [`Self::MAX_FRAGMENT_WORK`].
///
/// Inside it: `f32`, `i32`, `u32` and `bool` scalars, vectors, matrices, fixed-size arrays and
/// structs; local and private variables; `if`, `switch`, bounded loops, `discard` and helper
/// calls; the uniform block at group 0 binding 0; `textureLoad` and `textureDimensions` of the
/// two inputs; and the float, integer and geometric built-ins. Outside it: samplers,
/// derivatives, `frexp`, `modf`, `ldexp`, and the bit-field and packing built-ins.
#[derive(Clone, Copy, Debug)]
pub struct ThemeWgslProfile;

impl ThemeWgslProfile {
    /// The most instructions a fragment shader may lower to.
    pub const MAX_INSTRUCTIONS: usize = 16_384;
    /// The most work one fragment may take with every loop run to its proven bound, where a
    /// plain operation is 1 and a transcendental function or a texel load is 8.
    pub const MAX_FRAGMENT_WORK: u64 = 65_536;

    /// Whether every fragment entry point of `module` is inside the profile; otherwise the
    /// entry point that is not, and why.
    pub(super) fn check(
        module: &naga::Module,
        info: &naga::valid::ModuleInfo,
        bounds: &LoopBounds,
    ) -> Result<(), (String, String)> {
        for (index, entry) in module.entry_points.iter().enumerate() {
            if entry.stage != ShaderStage::Fragment {
                continue;
            }
            let outside = |reason: String| (entry.name.clone(), reason);
            let shader = lower_entry_point(module, info, index, bounds).map_err(outside)?;
            let Some(work) = shader.worst_case_work() else {
                return Err(outside("nothing proves that its loops end".to_owned()));
            };
            if work > Self::MAX_FRAGMENT_WORK {
                return Err(outside(format!(
                    "one fragment may take {work} units of work, more than {}",
                    Self::MAX_FRAGMENT_WORK
                )));
            }
        }
        Ok(())
    }
}

/// The work one span may take before its pass is given up: past what the profile admits,
/// counting the bounds checks the restriction adds.
const MAX_SPAN_WORK: u64 = 4 * ThemeWgslProfile::MAX_FRAGMENT_WORK;
/// The work a whole pass may take before the rest of it stays transparent: enough for a shader
/// of the quality ladder's `High` class over a 4K display, and some seconds at the very most.
const MAX_PASS_WORK: u64 = 1 << 30;

#[cfg(not(test))]
const fn pass_work_allowance() -> u64 {
    MAX_PASS_WORK
}

#[cfg(test)]
thread_local! {
    /// What a test lets one pass on its thread take, so that running out costs it no seconds.
    pub(crate) static PASS_WORK_ALLOWANCE: std::cell::Cell<u64> =
        const { std::cell::Cell::new(MAX_PASS_WORK) };
}

#[cfg(test)]
fn pass_work_allowance() -> u64 {
    PASS_WORK_ALLOWANCE.get()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Un {
    Copy,
    Not,
    FNeg,
    INeg,
    FAbs,
    IAbs,
    Floor,
    Ceil,
    Round,
    Trunc,
    Fract,
    Sqrt,
    InverseSqrt,
    Saturate,
    FSign,
    ISign,
    Sin,
    Cos,
    Tan,
    Exp,
    Exp2,
    Log,
    Log2,
    Asin,
    Acos,
    Atan,
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    FToI,
    FToU,
    IToF,
    UToF,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Bin {
    FAdd,
    FSub,
    FMul,
    FDiv,
    FRem,
    FMin,
    FMax,
    IAdd,
    ISub,
    IMul,
    IDiv,
    UDiv,
    IRem,
    URem,
    IMin,
    IMax,
    UMin,
    UMax,
    And,
    Or,
    Xor,
    Shl,
    IShr,
    UShr,
    FEq,
    FNe,
    FLt,
    FLe,
    IEq,
    INe,
    ILt,
    ILe,
    ULt,
    ULe,
    Step,
    Pow,
    Atan2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Tri {
    /// `a ? b : c`, by lane.
    Select,
    /// `a * b + c`, rounded twice as the GLSL translation's is.
    MulAdd,
    FClamp,
    Mix,
    SmoothStep,
}

/// A computation without effects, whose value can be reused wherever it is still held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Op {
    Un(Un, Reg),
    Bin(Bin, Reg, Reg),
    Tri(Tri, Reg, Reg, Reg),
    /// Element `at` of the `len` at `base` of memory that is never written again.
    Fetch {
        base: u16,
        len: u16,
        at: Reg,
    },
    Size {
        slot: u8,
        axis: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Inst {
    Op {
        op: Op,
        d: Reg,
    },
    /// The texel of input `slot` at integer `x`, `y`, clamped into it.
    Texel {
        slot: u8,
        x: Reg,
        y: Reg,
        d: [Reg; 4],
    },
    Read {
        at: u16,
        d: Reg,
    },
    Gather {
        base: u16,
        len: u16,
        at: Reg,
        d: Reg,
    },
    /// Writes `v` in the lanes `mask` has on, or in all of them without one.
    Write {
        at: u16,
        v: Reg,
        mask: Reg,
    },
    Scatter {
        base: u16,
        len: u16,
        at: Reg,
        v: Reg,
        mask: Reg,
    },
    SkipIfNone {
        mask: Reg,
        to: u32,
    },
    /// The end of a loop that runs at most `bound` times (0: unproven).
    Repeat {
        to: u32,
        bound: u32,
    },
}

impl Op {
    pub(super) fn operands(self) -> [Reg; 3] {
        match self {
            Self::Un(_, a) | Self::Fetch { at: a, .. } => [a, NO_REG, NO_REG],
            Self::Bin(_, a, b) => [a, b, NO_REG],
            Self::Tri(_, a, b, c) => [a, b, c],
            Self::Size { .. } => [NO_REG; 3],
        }
    }

    fn map(self, reg: impl Fn(Reg) -> Reg) -> Self {
        match self {
            Self::Un(f, a) => Self::Un(f, reg(a)),
            Self::Bin(f, a, b) => Self::Bin(f, reg(a), reg(b)),
            Self::Tri(f, a, b, c) => Self::Tri(f, reg(a), reg(b), reg(c)),
            Self::Fetch { base, len, at } => Self::Fetch {
                base,
                len,
                at: reg(at),
            },
            size @ Self::Size { .. } => size,
        }
    }
}

impl Inst {
    pub(super) fn operands(&self) -> [Reg; 3] {
        match *self {
            Self::Op { op, .. } => op.operands(),
            Self::Texel { x, y, .. } => [x, y, NO_REG],
            Self::Gather { at, .. } => [at, NO_REG, NO_REG],
            Self::Write { v, mask, .. } => [v, mask, NO_REG],
            Self::Scatter { at, v, mask, .. } => [at, v, mask],
            Self::SkipIfNone { mask, .. } => [mask, NO_REG, NO_REG],
            Self::Read { .. } | Self::Repeat { .. } => [NO_REG; 3],
        }
    }

    pub(super) fn results(&self) -> [Reg; 4] {
        match *self {
            Self::Op { d, .. } | Self::Read { d, .. } | Self::Gather { d, .. } => {
                [d, NO_REG, NO_REG, NO_REG]
            }
            Self::Texel { d, .. } => d,
            _ => [NO_REG; 4],
        }
    }

    pub(super) fn has_effect(&self) -> bool {
        matches!(
            self,
            Self::Write { .. }
                | Self::Scatter { .. }
                | Self::SkipIfNone { .. }
                | Self::Repeat { .. }
        )
    }

    /// The same instruction with its registers renamed.
    pub(super) fn rename(self, name: impl Fn(Reg) -> Reg) -> Self {
        match self {
            Self::Op { op, d } => Self::Op {
                op: op.map(&name),
                d: name(d),
            },
            Self::Texel { slot, x, y, d } => Self::Texel {
                slot,
                x: name(x),
                y: name(y),
                d: d.map(name),
            },
            Self::Read { at, d } => Self::Read { at, d: name(d) },
            Self::Gather { base, len, at, d } => Self::Gather {
                base,
                len,
                at: name(at),
                d: name(d),
            },
            Self::Write { at, v, mask } => Self::Write {
                at,
                v: name(v),
                mask: name(mask),
            },
            Self::Scatter {
                base,
                len,
                at,
                v,
                mask,
            } => Self::Scatter {
                base,
                len,
                at: name(at),
                v: name(v),
                mask: name(mask),
            },
            Self::SkipIfNone { mask, to } => Self::SkipIfNone {
                mask: name(mask),
                to,
            },
            repeat @ Self::Repeat { .. } => repeat,
        }
    }

    fn work(&self) -> u32 {
        match *self {
            Self::Op {
                op:
                    Op::Un(
                        Un::Sin
                        | Un::Cos
                        | Un::Tan
                        | Un::Exp
                        | Un::Exp2
                        | Un::Log
                        | Un::Log2
                        | Un::Asin
                        | Un::Acos
                        | Un::Atan
                        | Un::Sinh
                        | Un::Cosh
                        | Un::Tanh
                        | Un::Asinh
                        | Un::Acosh
                        | Un::Atanh,
                        _,
                    )
                    | Op::Bin(Bin::Pow | Bin::Atan2 | Bin::IDiv | Bin::UDiv | Bin::IRem | Bin::URem, ..),
                ..
            } => 8,
            Self::Texel { .. } => 8,
            Self::Gather { .. } | Self::Scatter { .. } => 4,
            _ => 1,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Code {
    insts: Vec<Inst>,
    /// The work of every instruction before each index.
    work: Vec<u64>,
}

impl Code {
    pub(super) fn new(insts: Vec<Inst>) -> Self {
        let mut total = 0;
        let mut work = vec![0];
        for inst in &insts {
            total += u64::from(inst.work());
            work.push(total);
        }
        Self { insts, work }
    }
}

/// A material shader's `fs_main`, ready to run on the CPU.
#[derive(Clone, Debug, PartialEq)]
pub struct CpuShader {
    pub(super) code: [Code; 3],
    pub(super) registers: usize,
    pub(super) memory: usize,
    pub(super) constants: Vec<(Reg, u32)>,
    /// Registers filled from the uniform block, with each one's byte offset.
    pub(super) uniforms: Vec<(Reg, u32)>,
    /// `position.x`, `position.y`, `uv.x`, `uv.y`; for a vertex stage, the vertex index first.
    /// Those it does not read have no register.
    pub(super) inputs: [Reg; 4],
    pub(super) outputs: Vec<Reg>,
}

impl CpuShader {
    /// Lowers fragment entry point `entry` of `module`, which `info` validates.
    pub fn new(
        module: &naga::Module,
        info: &naga::valid::ModuleInfo,
        entry: &str,
    ) -> Result<Self, String> {
        Self::of_stage(module, info, entry, ShaderStage::Fragment)
    }

    fn of_stage(
        module: &naga::Module,
        info: &naga::valid::ModuleInfo,
        entry: &str,
        stage: ShaderStage,
    ) -> Refused<Self> {
        let index = module
            .entry_points
            .iter()
            .position(|ep| ep.name == entry && ep.stage == stage)
            .ok_or_else(|| format!("there is no {stage:?} entry point `{entry}`"))?;
        lower_entry_point(module, info, index, &LoopBounds::new())
    }

    /// Lowers the material-pass `module` read back from a compiled shader's WGSL: validates
    /// it, holds it in bounds as the GLES tier's translation is, and checks that its vertex
    /// stage covers the pass rectangle as every tier expects.
    pub fn from_material(
        module: &naga::Module,
        vertex: &str,
        fragment: &str,
    ) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(module)
        .context("the material shader does not pass validation")?;
        let (module, info) = super::restrict::restrict_module_for_gles(module, &info)?;
        let refused = |reason: String| {
            anyhow::anyhow!("the material shader is outside the theme WGSL profile: {reason}")
        };
        let shader = Self::new(&module, &info, fragment).map_err(refused)?;
        let reads_uv = shader.inputs[2..].iter().any(|reg| *reg != NO_REG);
        Self::of_stage(&module, &info, vertex, ShaderStage::Vertex)
            .and_then(|vertex| vertex.check_covers_the_pass_rectangle(reads_uv))
            .map_err(refused)?;
        Ok(shader)
    }

    /// How many instructions run per pass, per row and per span.
    pub fn instruction_counts(&self) -> [usize; 3] {
        [PER_PASS, PER_ROW, PER_SPAN].map(|level| self.code[level].insts.len())
    }

    /// The work one span takes with every loop run to its bound, or `None` with a loop whose
    /// bound is unproven.
    fn worst_case_work(&self) -> Option<u64> {
        let mut total = 0u64;
        for code in &self.code {
            let mut times = vec![1u64; code.insts.len()];
            for (end, inst) in code.insts.iter().enumerate() {
                if let Inst::Repeat { to, bound } = *inst {
                    if bound == 0 {
                        return None;
                    }
                    for times in &mut times[to as usize..=end] {
                        *times = times.saturating_mul(u64::from(bound) + 1);
                    }
                }
            }
            for (inst, times) in code.insts.iter().zip(times) {
                total = total.saturating_add(times.saturating_mul(u64::from(inst.work())));
            }
        }
        Some(total)
    }

    /// What of the pass this vertex stage may go by: the size of the target and the rectangle.
    /// Anything else could move its vertices from one frame to the next.
    fn check_goes_by_the_rectangle_alone(&self) -> Refused<()> {
        const SIZE: usize = std::mem::offset_of!(MaterialPassUniforms, target_size);
        const RECT: usize = std::mem::offset_of!(MaterialPassUniforms, rect);
        for &(_, offset) in &self.uniforms {
            let offset = offset as usize;
            // Of `target_size`, its width and height; the rest is the scale and the opacity.
            if !(SIZE..SIZE + 8).contains(&offset) && !(RECT..RECT + 16).contains(&offset) {
                return Err(
                    "its vertex stage goes by more of the uniform block than the target's width \
                     and height and the pass rectangle"
                        .to_owned(),
                );
            }
        }
        let reads_an_input = |inst: &Inst| {
            matches!(
                inst,
                Inst::Texel { .. }
                    | Inst::Op {
                        op: Op::Size { .. },
                        ..
                    }
            )
        };
        if self
            .code
            .iter()
            .any(|code| code.insts.iter().any(reads_an_input))
        {
            return Err("its vertex stage reads an input texture".to_owned());
        }
        Ok(())
    }

    /// The CPU shades the pixels of the pass rectangle with `uv` running 0 to 1 across it. A
    /// vertex stage that puts its six vertices anywhere else would draw differently on the GPU.
    fn check_covers_the_pass_rectangle(&self, reads_uv: bool) -> Refused<()> {
        const CORNERS: [[f32; 2]; 6] = [
            [0.0, 0.0],
            [1.0, 0.0],
            [0.0, 1.0],
            [0.0, 1.0],
            [1.0, 0.0],
            [1.0, 1.0],
        ];
        let gives_uv = self.outputs.len() > 4;
        if reads_uv && !gives_uv {
            return Err(
                "its fragment stage reads a `uv` its vertex stage does not give".to_owned(),
            );
        }
        self.check_goes_by_the_rectangle_alone()?;
        // Small and large, past the edges and off the target, as displays and windows give them.
        for (size, rect) in [
            ([64.0f32, 32.0f32], [8.0f32, 4.0, 40.0, 28.0]),
            ([1.0, 1.0], [0.0, 0.0, 1.0, 1.0]),
            ([1920.0, 1080.0], [-100.0, 0.0, 2500.0, 1080.0]),
            ([1080.0, 1920.0], [200.5, -40.25, 900.0, 3000.0]),
            ([3840.0, 2160.0], [0.0, 0.0, 3840.0, 2160.0]),
            ([7680.0, 4320.0], [-7680.0, -4320.0, -100.0, -50.0]),
        ] {
            let uniforms = MaterialPassUniforms {
                target_size: [size[0], size[1], 1.0, 1.0],
                rect,
                ..MaterialPassUniforms::default()
            };
            let mut pass = CpuPass::new(self, &uniforms, [None, None]);
            pass.set(self.inputs[0], std::array::from_fn(|lane| lane as u32));
            if !pass.run(PER_ROW) || !pass.run(PER_SPAN) {
                return Err("its vertex stage does not finish".to_owned());
            }
            let out = |vertex: usize, at: usize| {
                f32::from_bits(pass.registers[self.outputs[at] as usize][vertex])
            };
            for (vertex, corner) in CORNERS.iter().enumerate() {
                let w = out(vertex, 3);
                // Outside the depth range or behind the eye nothing is drawn, and with `w` uneven
                // `uv` runs unevenly between the corners.
                let drawn = w > 0.0 && (0.0..=1.0).contains(&(out(vertex, 2) / w));
                let even = (w - out(0, 3)).abs() <= 1e-6 * w;
                for axis in 0..2 {
                    let point = rect[axis] + (rect[axis + 2] - rect[axis]) * corner[axis];
                    let flip = [1.0, -1.0][axis];
                    let clip = flip * (point / size[axis] * 2.0 - 1.0);
                    let placed = (out(vertex, axis) / w - clip).abs() < 1e-3;
                    let mapped = !gives_uv || (out(vertex, 4 + axis) - corner[axis]).abs() < 1e-3;
                    if !drawn || !even || !placed || !mapped {
                        return Err(
                            "its vertex stage does not cover the pass rectangle with `uv` from 0 \
                             to 1, as the material prelude's does"
                                .to_owned(),
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

/// One pass of a [`CpuShader`] over its target: its registers, allocated once for the pass.
pub struct CpuPass<'a> {
    shader: &'a CpuShader,
    inputs: [Option<InputImage<'a>>; 2],
    rect: [f32; 4],
    span: [f32; 2],
    registers: Vec<Lane>,
    memory: Vec<Lane>,
    work_left: u64,
    gave_up: bool,
}

impl<'a> CpuPass<'a> {
    pub fn new(
        shader: &'a CpuShader,
        uniforms: &MaterialPassUniforms,
        inputs: [Option<InputImage<'a>>; 2],
    ) -> Self {
        let rect = uniforms.rect;
        let mut pass = Self {
            shader,
            inputs,
            rect,
            span: [(rect[2] - rect[0]).max(1e-6), (rect[3] - rect[1]).max(1e-6)],
            registers: vec![[0; LANES]; shader.registers],
            memory: vec![[0; LANES]; shader.memory],
            work_left: pass_work_allowance(),
            gave_up: false,
        };
        for &(reg, value) in &shader.constants {
            pass.set(reg, [value; LANES]);
        }
        let words: &[u32] = bytemuck::cast_slice(bytemuck::bytes_of(uniforms));
        for &(reg, offset) in &shader.uniforms {
            let word = words.get(offset as usize / 4).copied().unwrap_or(0);
            pass.set(reg, [word; LANES]);
        }
        pass.run(PER_PASS);
        pass
    }

    /// Whether the pass took more work than one may and stopped; what it had not drawn by then
    /// is transparent.
    pub fn gave_up(&self) -> bool {
        self.gave_up
    }

    fn set(&mut self, reg: Reg, value: Lane) {
        if reg != NO_REG {
            self.registers[reg as usize] = value;
        }
    }

    /// Shades the pixels of row `y` in `columns`, handing each span to `put`: how many pixels
    /// came before it, how many it has, and their four channels, straight encoded colour or
    /// simulation state, each made [`storable`].
    pub fn shade_row(
        &mut self,
        columns: std::ops::Range<u32>,
        y: u32,
        mut put: impl FnMut(usize, usize, &[[f32; LANES]; 4]),
    ) {
        let [px, py, u, v] = self.shader.inputs;
        let cy = y as f32 + 0.5;
        self.set(py, [cy.to_bits(); LANES]);
        self.set(v, [((cy - self.rect[1]) / self.span[1]).to_bits(); LANES]);
        let shaded = self.run(PER_ROW);
        let (left, width) = (self.rect[0], self.span[0]);
        for first in columns.clone().step_by(LANES) {
            let count = (columns.end - first).min(LANES as u32);
            let before = (first - columns.start) as usize;
            // Lanes past the end repeat the last pixel, so they never take a branch, or keep a
            // loop running, that no real pixel does.
            let cx: [f32; LANES] =
                std::array::from_fn(|lane| (first + (lane as u32).min(count - 1)) as f32 + 0.5);
            self.set(px, cx.map(f32::to_bits));
            self.set(u, cx.map(|cx| ((cx - left) / width).to_bits()));
            let mut channels = [[0.0; LANES]; 4];
            if shaded && self.run(PER_SPAN) {
                for (out, reg) in channels.iter_mut().zip(&self.shader.outputs) {
                    for (out, value) in out.iter_mut().zip(&self.registers[*reg as usize]) {
                        *out = storable(f32::from_bits(*value));
                    }
                }
            }
            put(before, count as usize, &channels);
        }
    }

    /// Runs one level's instructions; `false` once the pass has given up.
    fn run(&mut self, level: usize) -> bool {
        if self.gave_up {
            return false;
        }
        let allowed = self.work_left.min(MAX_SPAN_WORK);
        let Some(used) = execute(
            &self.shader.code[level],
            &mut self.registers,
            &mut self.memory,
            &self.inputs,
            allowed,
        ) else {
            self.gave_up = true;
            return false;
        };
        self.work_left -= used;
        true
    }
}

/// `value` as a pass stores it: 0 for what is no number, and the largest float for infinity,
/// which the GPU tiers' targets and the quad that shows them treat alike.
#[inline(always)]
pub(crate) fn storable(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-f32::MAX, f32::MAX)
    }
}

/// Whether any lane is a number of `limit` or more in size, or no number at all.
#[inline(always)]
fn any_from(a: &Lane, limit: f32) -> bool {
    let limit = limit.to_bits();
    a.iter()
        .fold(0, |any, a| any | u32::from(a & 0x7fff_ffff >= limit))
        != 0
}

#[inline(always)]
fn each1(out: &mut Lane, a: &Lane, f: impl Fn(u32) -> u32) {
    for (out, a) in out.iter_mut().zip(a) {
        *out = f(*a);
    }
}

#[inline(always)]
fn float1(out: &mut Lane, a: &Lane, f: impl Fn(f32) -> f32) {
    each1(out, a, |a| f(f32::from_bits(a)).to_bits());
}

#[inline(always)]
fn each2(out: &mut Lane, a: &Lane, b: &Lane, f: impl Fn(u32, u32) -> u32) {
    for lane in 0..LANES {
        out[lane] = f(a[lane], b[lane]);
    }
}

#[inline(always)]
fn float2(out: &mut Lane, a: &Lane, b: &Lane, f: impl Fn(f32, f32) -> f32) {
    each2(out, a, b, |a, b| {
        f(f32::from_bits(a), f32::from_bits(b)).to_bits()
    });
}

#[inline(always)]
fn compare(out: &mut Lane, a: &Lane, b: &Lane, f: impl Fn(f32, f32) -> bool) {
    each2(out, a, b, |a, b| {
        mask(f(f32::from_bits(a), f32::from_bits(b)))
    });
}

#[inline(always)]
fn float3(out: &mut Lane, [a, b, c]: [&Lane; 3], f: impl Fn(f32, f32, f32) -> f32) {
    for lane in 0..LANES {
        out[lane] = f(
            f32::from_bits(a[lane]),
            f32::from_bits(b[lane]),
            f32::from_bits(c[lane]),
        )
        .to_bits();
    }
}

#[inline(always)]
pub(super) fn mask(on: bool) -> u32 {
    if on {
        ON
    } else {
        0
    }
}

/// `x` to the nearest integer, halves to even. The baseline x86-64 instruction set has no
/// rounding instruction, so this and what builds on it round by adding and taking away 2^23,
/// which the compiler turns into vector code.
#[inline(always)]
fn round_even(x: f32) -> f32 {
    const WHOLE: f32 = 8_388_608.0;
    let up = (x + WHOLE) - WHOLE;
    let down = (x - WHOLE) + WHOLE;
    let rounded = if x >= 0.0 { up } else { down };
    if x.abs() < WHOLE {
        rounded
    } else {
        x
    }
}

#[inline(always)]
fn floor(x: f32) -> f32 {
    let nearest = round_even(x);
    if nearest > x {
        nearest - 1.0
    } else {
        nearest
    }
}

#[inline(always)]
fn trunc(x: f32) -> f32 {
    if x < 0.0 {
        -floor(-x)
    } else {
        floor(x)
    }
}

/// Adding this to a small `f64` leaves its nearest integer in the low bits.
const INTEGER_BITS: f64 = 6_755_399_441_055_744.0;
/// The largest angle [`sine`] reduces exactly; a larger one goes to the system's function.
const LARGEST_REDUCED_ANGLE: f32 = 1_048_576.0;

/// The sine of `x` plus `quarters` quarter turns, accurate to an `f32`'s last place, in
/// arithmetic every machine does alike.
#[inline(always)]
fn sine(x: f32, quarters: u64) -> f64 {
    // A quarter turn as a part short enough that its multiples are exact, and the rest of it.
    const HIGH: f64 = f64::from_bits(std::f64::consts::FRAC_PI_2.to_bits() & (!0u64 << 32));
    const LOW: f64 = (std::f64::consts::FRAC_PI_2 - HIGH) + 6.123_233_995_736_766e-17;
    let x = f64::from(x);
    let turns = x * std::f64::consts::FRAC_2_PI + INTEGER_BITS;
    let whole = turns - INTEGER_BITS;
    let r = (x - whole * HIGH) - whole * LOW;
    let r2 = r * r;
    // The Taylor series, whose first terms left out are below 1e-11 over an eighth turn.
    let odd = -1.0 / 5040.0 + r2 * (1.0 / 362_880.0 - r2 / 39_916_800.0);
    let odd = r * (1.0 + r2 * (-1.0 / 6.0 + r2 * (1.0 / 120.0 + r2 * odd)));
    let even = 1.0 / 40_320.0 + r2 * (-1.0 / 3_628_800.0 + r2 / 479_001_600.0);
    let even = 1.0 + r2 * (-0.5 + r2 * (1.0 / 24.0 + r2 * (-1.0 / 720.0 + r2 * even)));
    let quarter = turns.to_bits().wrapping_add(quarters);
    let value = if quarter & 1 == 0 { odd } else { even };
    f64::from_bits(value.to_bits() ^ ((quarter & 2) << 62))
}

/// Applies `reduced` to every lane, and `exact` instead to the angles too large for it.
#[inline(always)]
fn angle(out: &mut Lane, a: &Lane, reduced: impl Fn(f32) -> f32, exact: impl Fn(f32) -> f32) {
    float1(out, a, reduced);
    if any_from(a, LARGEST_REDUCED_ANGLE) {
        for (out, a) in out.iter_mut().zip(a) {
            let x = f32::from_bits(*a);
            if x.is_nan() || x.abs() >= LARGEST_REDUCED_ANGLE {
                *out = exact(x).to_bits();
            }
        }
    }
}

/// `2^x`.
#[inline(always)]
fn exp2(x: f64) -> f32 {
    let held = x.clamp(-200.0, 200.0);
    let turns = held + INTEGER_BITS;
    let r = (held - (turns - INTEGER_BITS)) * std::f64::consts::LN_2;
    let tail = 1.0 / 720.0 + r * (1.0 / 5040.0 + r * (1.0 / 40_320.0 + r / 362_880.0));
    let tail = 1.0 / 6.0 + r * (1.0 / 24.0 + r * (1.0 / 120.0 + r * tail));
    let fraction = 1.0 + r * (1.0 + r * (0.5 + r * tail));
    let power = f64::from_bits(turns.to_bits().wrapping_add(1023) << 52);
    (fraction * power) as f32
}

/// The base-2 logarithm of `x`: minus infinity at 0 and not a number below it.
#[inline(always)]
fn log2(x: f32) -> f64 {
    const SQRT_HALF: u64 = std::f64::consts::FRAC_1_SQRT_2.to_bits();
    const ONE_BITS: u64 = 1.0f64.to_bits();
    const WHOLE: f64 = 4_503_599_627_370_496.0;
    let bits = f64::from(x).to_bits();
    let power = bits.wrapping_sub(SQRT_HALF).wrapping_add(ONE_BITS) >> 52;
    let exponent = f64::from_bits(power | WHOLE.to_bits()) - (WHOLE + 1023.0);
    let mantissa = f64::from_bits(bits.wrapping_sub(power << 52).wrapping_add(ONE_BITS));
    let s = (mantissa - 1.0) / (mantissa + 1.0);
    let t = s * s;
    let tail = 1.0 / 7.0 + t * (1.0 / 9.0 + t * (1.0 / 11.0 + t / 13.0));
    let series = 1.0 + t * (1.0 / 3.0 + t * (1.0 / 5.0 + t * tail));
    let value = exponent + s * series * (2.0 * std::f64::consts::LOG2_E);
    let special = if x == 0.0 {
        f64::NEG_INFINITY
    } else if x > 0.0 {
        f64::INFINITY
    } else {
        f64::NAN
    };
    if x > 0.0 && x < f32::INFINITY {
        value
    } else {
        special
    }
}

#[inline(always)]
fn pow(x: f32, y: f32) -> f32 {
    let power = exp2(f64::from(y) * log2(x));
    if y == 0.0 {
        1.0
    } else {
        power
    }
}

/// `x` held in `low..=high`; a value that is no number comes out as `low`.
#[inline(always)]
fn held(x: f32, low: f32, high: f32) -> f32 {
    x.max(low).min(high)
}

#[inline(always)]
fn smoothstep(low: f32, high: f32, x: f32) -> f32 {
    let t = held((x - low) / (high - low), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `a` without its fraction, held to what an `i32` can be.
#[inline(always)]
fn to_int(out: &mut Lane, a: &Lane) {
    // Below 2^23 a whole number added to it is the low bits of the sum.
    const WHOLE: f32 = 8_388_608.0;
    each1(out, a, |a| {
        let x = f32::from_bits(a);
        let size = (floor(x.abs()) + WHOLE).to_bits() & 0x7f_ffff;
        if x < 0.0 {
            size.wrapping_neg()
        } else {
            size
        }
    });
    if any_from(a, WHOLE) {
        each1(out, a, |a| f32::from_bits(a) as i32 as u32);
    }
}

// Kept out of line: inlined into the loop over instructions, the compiler no longer knows that
// `out` is none of the operands, and the vector code it writes takes twice as long.
#[inline(never)]
fn unary(f: Un, out: &mut Lane, a: &Lane) {
    use std::f64::consts::{LN_2, LOG2_E};
    match f {
        Un::Copy => *out = *a,
        Un::Not => each1(out, a, |a| !a),
        Un::FNeg => each1(out, a, |a| a ^ 0x8000_0000),
        Un::INeg => each1(out, a, u32::wrapping_neg),
        Un::FAbs => each1(out, a, |a| a & 0x7fff_ffff),
        Un::IAbs => each1(out, a, |a| (a as i32).wrapping_abs() as u32),
        Un::Floor => float1(out, a, floor),
        Un::Ceil => float1(out, a, |a| -floor(-a)),
        Un::Round => float1(out, a, round_even),
        Un::Trunc => float1(out, a, trunc),
        Un::Fract => float1(out, a, |a| a - floor(a)),
        Un::Sqrt => float1(out, a, f32::sqrt),
        Un::InverseSqrt => float1(out, a, |a| 1.0 / a.sqrt()),
        Un::Saturate => float1(out, a, |a| held(a, 0.0, 1.0)),
        Un::FSign => float1(out, a, |a| {
            if a > 0.0 {
                1.0
            } else if a < 0.0 {
                -1.0
            } else {
                0.0
            }
        }),
        Un::ISign => each1(out, a, |a| (a as i32).signum() as u32),
        Un::Sin => angle(out, a, |a| sine(a, 0) as f32, f32::sin),
        Un::Cos => angle(out, a, |a| sine(a, 1) as f32, f32::cos),
        Un::Tan => angle(out, a, |a| (sine(a, 0) / sine(a, 1)) as f32, f32::tan),
        Un::Exp => float1(out, a, |a| exp2(f64::from(a) * LOG2_E)),
        Un::Exp2 => float1(out, a, |a| exp2(f64::from(a))),
        Un::Log => float1(out, a, |a| (log2(a) * LN_2) as f32),
        Un::Log2 => float1(out, a, |a| log2(a) as f32),
        Un::Asin => float1(out, a, f32::asin),
        Un::Acos => float1(out, a, f32::acos),
        Un::Atan => float1(out, a, f32::atan),
        Un::Sinh => float1(out, a, f32::sinh),
        Un::Cosh => float1(out, a, f32::cosh),
        Un::Tanh => float1(out, a, f32::tanh),
        Un::Asinh => float1(out, a, f32::asinh),
        Un::Acosh => float1(out, a, f32::acosh),
        Un::Atanh => float1(out, a, f32::atanh),
        Un::FToI => to_int(out, a),
        Un::FToU => each1(out, a, |a| f32::from_bits(a) as u32),
        Un::IToF => each1(out, a, |a| (a as i32 as f32).to_bits()),
        Un::UToF => each1(out, a, |a| (a as f32).to_bits()),
    }
}

#[inline(always)]
fn signed2(out: &mut Lane, a: &Lane, b: &Lane, f: impl Fn(i32, i32) -> i32) {
    each2(out, a, b, |a, b| f(a as i32, b as i32) as u32);
}

#[inline(never)]
fn binary(f: Bin, out: &mut Lane, a: &Lane, b: &Lane) {
    match f {
        Bin::FAdd => float2(out, a, b, |a, b| a + b),
        Bin::FSub => float2(out, a, b, |a, b| a - b),
        Bin::FMul => float2(out, a, b, |a, b| a * b),
        Bin::FDiv => float2(out, a, b, |a, b| a / b),
        Bin::FRem => float2(out, a, b, |a, b| a - b * trunc(a / b)),
        Bin::FMin => float2(out, a, b, f32::min),
        Bin::FMax => float2(out, a, b, f32::max),
        Bin::IAdd => each2(out, a, b, u32::wrapping_add),
        Bin::ISub => each2(out, a, b, u32::wrapping_sub),
        Bin::IMul => each2(out, a, b, u32::wrapping_mul),
        // WGSL defines a division by zero as the dividend, with remainder 0.
        Bin::IDiv => signed2(out, a, b, |a, b| if b == 0 { a } else { a.wrapping_div(b) }),
        Bin::IRem => signed2(out, a, b, |a, b| if b == 0 { 0 } else { a.wrapping_rem(b) }),
        Bin::UDiv => each2(out, a, b, |a, b| a.checked_div(b).unwrap_or(a)),
        Bin::URem => each2(out, a, b, |a, b| a.checked_rem(b).unwrap_or(0)),
        Bin::IMin => signed2(out, a, b, i32::min),
        Bin::IMax => signed2(out, a, b, i32::max),
        Bin::UMin => each2(out, a, b, u32::min),
        Bin::UMax => each2(out, a, b, u32::max),
        Bin::And => each2(out, a, b, |a, b| a & b),
        Bin::Or => each2(out, a, b, |a, b| a | b),
        Bin::Xor => each2(out, a, b, |a, b| a ^ b),
        Bin::Shl => each2(out, a, b, u32::wrapping_shl),
        Bin::IShr => each2(out, a, b, |a, b| (a as i32).wrapping_shr(b) as u32),
        Bin::UShr => each2(out, a, b, u32::wrapping_shr),
        Bin::FEq => compare(out, a, b, |a, b| a == b),
        Bin::FNe => compare(out, a, b, |a, b| a != b),
        Bin::FLt => compare(out, a, b, |a, b| a < b),
        Bin::FLe => compare(out, a, b, |a, b| a <= b),
        Bin::IEq => each2(out, a, b, |a, b| mask(a == b)),
        Bin::INe => each2(out, a, b, |a, b| mask(a != b)),
        Bin::ILt => each2(out, a, b, |a, b| mask((a as i32) < (b as i32))),
        Bin::ILe => each2(out, a, b, |a, b| mask((a as i32) <= (b as i32))),
        Bin::ULt => each2(out, a, b, |a, b| mask(a < b)),
        Bin::ULe => each2(out, a, b, |a, b| mask(a <= b)),
        Bin::Step => float2(out, a, b, |edge, x| if edge <= x { 1.0 } else { 0.0 }),
        Bin::Pow => float2(out, a, b, pow),
        Bin::Atan2 => float2(out, a, b, f32::atan2),
    }
}

#[inline(never)]
fn ternary(f: Tri, out: &mut Lane, a: &Lane, b: &Lane, c: &Lane) {
    match f {
        Tri::Select => {
            for lane in 0..LANES {
                out[lane] = c[lane] ^ (a[lane] & (b[lane] ^ c[lane]));
            }
        }
        Tri::MulAdd => float3(out, [a, b, c], |a, b, c| a * b + c),
        Tri::FClamp => float3(out, [a, b, c], held),
        Tri::Mix => float3(out, [a, b, c], |a, b, t| a * (1.0 - t) + b * t),
        Tri::SmoothStep => float3(out, [a, b, c], smoothstep),
    }
}

/// What `op`, one of the plain operations, makes of three known operands.
pub(super) fn evaluate(op: Op, operands: [u32; 3]) -> u32 {
    let [a, b, c] = operands.map(|value| [value; LANES]);
    let mut out = [0; LANES];
    match op {
        Op::Un(f, _) => unary(f, &mut out, &a),
        Op::Bin(f, ..) => binary(f, &mut out, &a, &b),
        Op::Tri(f, ..) => ternary(f, &mut out, &a, &b, &c),
        Op::Fetch { .. } | Op::Size { .. } => {}
    }
    out[0]
}

/// Register `d` to write and `operands` to read. The lowering never has an instruction write
/// a register it reads, which spares copying the operands.
#[inline(always)]
fn apart<const N: usize>(
    registers: &mut [Lane],
    d: Reg,
    operands: [Reg; N],
) -> (&mut Lane, [&Lane; N]) {
    let d = d as usize;
    let (below, from) = registers.split_at_mut(d);
    let (out, above) = from.split_at_mut(1);
    let (below, above) = (&*below, &*above);
    let operands = operands.map(|reg| {
        let reg = reg as usize;
        if reg < d {
            &below[reg]
        } else {
            &above[reg - d - 1]
        }
    });
    (&mut out[0], operands)
}

/// Runs `code`, returning the work it took, or `None` once that passes `allowed`.
fn execute(
    code: &Code,
    registers: &mut [Lane],
    memory: &mut [Lane],
    inputs: &[Option<InputImage<'_>>; 2],
    allowed: u64,
) -> Option<u64> {
    let mut used = 0;
    let mut counted_from = 0usize;
    let mut at = 0usize;
    while let Some(inst) = code.insts.get(at) {
        match *inst {
            Inst::Op { op, d } => match op {
                Op::Un(f, a) => {
                    let (out, [a]) = apart(registers, d, [a]);
                    unary(f, out, a);
                }
                Op::Bin(f, a, b) => {
                    let (out, [a, b]) = apart(registers, d, [a, b]);
                    binary(f, out, a, b);
                }
                Op::Tri(f, a, b, c) => {
                    let (out, [a, b, c]) = apart(registers, d, [a, b, c]);
                    ternary(f, out, a, b, c);
                }
                Op::Fetch { base, len, at } => {
                    registers[d as usize] = gather(memory, base, len, &registers[at as usize]);
                }
                Op::Size { slot, axis } => {
                    let size = inputs[slot as usize].map_or([1, 1], |i| [i.width, i.height]);
                    registers[d as usize] = [size[axis as usize]; LANES];
                }
            },
            Inst::Texel { slot, x, y, d } => {
                let (x, y) = (&registers[x as usize], &registers[y as usize]);
                // What an unbound input's binding holds on the GPU tiers: one white texel.
                let texels = inputs[slot as usize].map_or([[1.0; LANES]; 4], |image| {
                    image.texels(&x.map(|v| v as i32), &y.map(|v| v as i32))
                });
                for (channel, d) in texels.iter().zip(d) {
                    if d != NO_REG {
                        registers[d as usize] = channel.map(f32::to_bits);
                    }
                }
            }
            Inst::Read { at, d } => registers[d as usize] = memory[at as usize],
            Inst::Gather { base, len, at, d } => {
                registers[d as usize] = gather(memory, base, len, &registers[at as usize]);
            }
            Inst::Write { at, v, mask } => {
                let on = lanes_on(registers, mask);
                let value = &registers[v as usize];
                let out = &mut memory[at as usize];
                for lane in 0..LANES {
                    out[lane] = (on[lane] & value[lane]) | (!on[lane] & out[lane]);
                }
            }
            Inst::Scatter {
                base,
                len,
                at,
                v,
                mask,
            } => {
                let on = lanes_on(registers, mask);
                let (value, at) = (&registers[v as usize], &registers[at as usize]);
                for lane in 0..LANES {
                    if on[lane] != 0 {
                        memory[element(base, len, at[lane])][lane] = value[lane];
                    }
                }
            }
            Inst::SkipIfNone { mask, to } => {
                if registers[mask as usize].iter().all(|on| *on == 0) {
                    used += code.work[at + 1] - code.work[counted_from];
                    at = to as usize;
                    counted_from = at;
                    continue;
                }
            }
            Inst::Repeat { to, .. } => {
                used += code.work[at + 1] - code.work[counted_from];
                if used > allowed {
                    return None;
                }
                at = to as usize;
                counted_from = at;
                continue;
            }
        }
        at += 1;
    }
    used += code.work[at] - code.work[counted_from];
    (used <= allowed).then_some(used)
}

/// Where element `at` of an array is, the last one standing for any past it.
#[inline(always)]
fn element(base: u16, len: u16, at: u32) -> usize {
    base as usize + at.min(u32::from(len) - 1) as usize
}

fn gather(memory: &[Lane], base: u16, len: u16, at: &Lane) -> Lane {
    std::array::from_fn(|lane| memory[element(base, len, at[lane])][lane])
}

fn lanes_on(registers: &[Lane], mask: Reg) -> Lane {
    if mask == NO_REG {
        [ON; LANES]
    } else {
        registers[mask as usize]
    }
}
