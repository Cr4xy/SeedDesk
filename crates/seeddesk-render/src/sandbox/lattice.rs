//! How a world module bends one window: the optional `eval_window_lattice`
//! export, what the host asks it and how the host checks the answer.
//!
//! The host asks about one window at a time, naming it only by an anonymous
//! hash, with what is happening to it (a transition and how far along it is,
//! or a live drag or resize) and the control grid it wants. The module answers
//! with a pointer into its own exported memory, or a negative number to leave
//! the window flat:
//!
//! ```text
//! [ptr + 0]                   u32 flags: WINDOW_LATTICE_SHADE | WINDOW_LATTICE_SMOOTH
//! [ptr + 4]                   cols * rows × (dx: f32, dy: f32), row-major
//! [ptr + 4 + cols*rows*8]     cols * rows × shade: f32, only with WINDOW_LATTICE_SHADE
//! ```
//!
//! A transition that leads somewhere, as a minimising window to its button,
//! carries that place as well. It is not among the export's arguments, which
//! every module already compiled has: the module asks for it with the import
//! `host_lattice_target(out_ptr) -> i32`, which answers 1 and writes `[dx, dy]`
//! as two `f32`, or answers 0 where there is none.
//!
//! The module returns a pointer rather than taking one because only the module
//! knows which part of its memory is free.
//!
//! The host never trusts the answer. Every displacement must be finite and
//! within [`MAX_WINDOW_LATTICE_DISPLACEMENT`]; otherwise the window draws flat.
//! Shades must be finite and are clamped into `-1.0..=1.0`, from white to black
//! as the renderer mixes them. The grid follows
//! the renderer protocol's control lattice (`SurfaceDeformLattice`): every
//! side in `2..=`[`MAX_WINDOW_LATTICE_SIDE`].

use crate::effects::deform::{ControlLattice, MAX_DEFORM_EXTENT};

/// The optional world export that bends windows.
pub const WINDOW_LATTICE_EXPORT: &str = "eval_window_lattice";

/// The fewest control points along either side of a window's lattice.
pub const MIN_WINDOW_LATTICE_SIDE: u32 = 2;

/// The most control points along either side of a window's lattice. Equal to
/// the renderer protocol's `MAX_SURFACE_DEFORM_SIDE`, so every lattice a
/// module gives can be sent to the renderer unchanged.
pub const MAX_WINDOW_LATTICE_SIDE: u32 = 17;

/// The farthest a control point may move along either axis, in logical
/// pixels. Smooth (Catmull-Rom) interpolation can overshoot its control
/// points by at most a factor of 1.5625 in two dimensions, so half of
/// [`MAX_DEFORM_EXTENT`] keeps every sampled vertex inside the extent the
/// renderer accepts around the unbent frame.
pub const MAX_WINDOW_LATTICE_DISPLACEMENT: f32 = MAX_DEFORM_EXTENT / 2.0;

/// The bound for the worst smooth overshoot of control points held within
/// [`MAX_WINDOW_LATTICE_DISPLACEMENT`].
const _: () = assert!(MAX_WINDOW_LATTICE_DISPLACEMENT * 1.5625 <= MAX_DEFORM_EXTENT);

/// The largest window side, in logical pixels, the host asks about.
pub const MAX_WINDOW_LATTICE_EXTENT: f32 = 32_768.0;

/// The farthest, along either axis, the place a transition leads to may lie
/// from the window's middle, in logical pixels. Equal to the renderer
/// protocol's limit of the same name.
pub const MAX_WINDOW_LATTICE_TARGET: f32 = 32_768.0;

/// The most fuel one `eval_window_lattice` call may burn, however much the
/// theme's frame budget allows. A lattice is a few hundred points: a module
/// needing more is broken or hostile, and the call ends its world.
pub const MAX_WINDOW_LATTICE_FUEL: u64 = 200_000;

/// Total `eval_window_lattice` fuel budget shared across all bent surfaces on a single frame so a
/// burst of up to 64 surfaces cannot stall the draw thread.
pub const MAX_FRAME_WINDOW_LATTICE_FUEL: u64 = 400_000;

/// Flag: per-control-point shades follow the offsets.
pub const WINDOW_LATTICE_SHADE: u32 = 1;
/// Flag: interpolate the control points smoothly (Catmull-Rom) rather than
/// piecewise-linearly.
pub const WINDOW_LATTICE_SMOOTH: u32 = 2;

const KNOWN_FLAGS: u32 = WINDOW_LATTICE_SHADE | WINDOW_LATTICE_SMOOTH;
const HEADER_BYTES: usize = 4;

/// What is happening to the window the host asks about. Transitions carry
/// their progress; live modes carry a normalised intensity the host chooses
/// (such as how fast the window moves).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum WindowLatticeMode {
    Open = 0,
    Close = 1,
    Minimise = 2,
    Unminimise = 3,
    Maximise = 4,
    Unmaximise = 5,
    /// The person is dragging the window.
    Drag = 6,
    /// The person is resizing the window.
    Resize = 7,
}

impl WindowLatticeMode {
    pub const ALL: [Self; 8] = [
        Self::Open,
        Self::Close,
        Self::Minimise,
        Self::Unminimise,
        Self::Maximise,
        Self::Unmaximise,
        Self::Drag,
        Self::Resize,
    ];

    #[must_use]
    pub fn from_u32(raw: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| *mode as u32 == raw)
    }

    /// Whether the window bends while the person handles it, rather than
    /// during a transition.
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Drag | Self::Resize)
    }
}

/// One window the host asks a world module to bend.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowLatticeRequest {
    /// An anonymous, stable name for the window; never its title, application
    /// or process.
    pub window_id_hash: u32,
    pub mode: WindowLatticeMode,
    /// A transition's progress, or a live mode's intensity; clamped into
    /// `0.0..=1.0`.
    pub progress: f32,
    /// The unbent window's size in logical pixels.
    pub width: f32,
    pub height: f32,
    /// Control points across and down, each in
    /// `MIN_WINDOW_LATTICE_SIDE..=MAX_WINDOW_LATTICE_SIDE`.
    pub cols: u32,
    pub rows: u32,
    /// Where a transition leads, in logical pixels from the window's middle.
    pub toward: Option<[f32; 2]>,
}

impl WindowLatticeRequest {
    /// The request as the module sees it, or none when the host may not ask
    /// it: a number is not finite, the window is empty or huge, its target is
    /// out of reach, or the grid is outside the renderer's limits.
    #[must_use]
    pub fn validated(self) -> Option<Self> {
        let sides = MIN_WINDOW_LATTICE_SIDE..=MAX_WINDOW_LATTICE_SIDE;
        let extent =
            |side: f32| side.is_finite() && side > 0.0 && side <= MAX_WINDOW_LATTICE_EXTENT;
        let reachable = |along: &f32| along.is_finite() && along.abs() <= MAX_WINDOW_LATTICE_TARGET;
        if !self.progress.is_finite()
            || !self.toward.iter().flatten().all(reachable)
            || !extent(self.width)
            || !extent(self.height)
            || !sides.contains(&self.cols)
            || !sides.contains(&self.rows)
        {
            return None;
        }
        Some(Self {
            progress: self.progress.clamp(0.0, 1.0),
            ..self
        })
    }

    fn points(&self) -> usize {
        self.cols as usize * self.rows as usize
    }
}

/// A module's checked answer: a control lattice the renderer accepts as it
/// stands.
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluatedWindowLattice {
    pub window_id_hash: u32,
    pub mode: WindowLatticeMode,
    pub cols: u32,
    pub rows: u32,
    pub smooth: bool,
    /// Per control point `[dx, dy]` in logical pixels, row-major, each within
    /// [`MAX_WINDOW_LATTICE_DISPLACEMENT`].
    pub offsets: Vec<[f32; 2]>,
    /// Empty, or one shade in `-1.0..=1.0` per control point.
    pub shade: Vec<f32>,
    pub fuel_used: u64,
}

impl EvaluatedWindowLattice {
    /// The lattice as [`crate::effects::deform`] samples it onto a window.
    #[must_use]
    pub fn as_control_lattice(&self) -> ControlLattice<'_> {
        ControlLattice {
            columns: self.cols as usize,
            rows: self.rows as usize,
            smooth: self.smooth,
            offsets: &self.offsets,
            shade: &self.shade,
        }
    }
}

/// Outcome of one non-blocking [`super::WorldVmRunner::eval_window_lattice`] call.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowLatticeOutcome {
    /// Module ran and returned a validated control lattice.
    Evaluated(EvaluatedWindowLattice),
    /// The worker thread currently holds the WASM instance (or initial instantiation has not
    /// completed yet); callers may preserve the last evaluated lattice for the exact same surface,
    /// mode, size, and grid while policy permits bending.
    Busy,
    /// Request was invalid, policy forbids bending, the world is inactive or quarantined,
    /// `eval_window_lattice` or exported memory is absent, or the module declined/returned an
    /// unusable answer or trapped. Callers MUST drop any cached lattice and render flat.
    Declined {
        /// Fuel consumed if the module ran before declining or trapping (0 otherwise).
        fuel_used: u64,
    },
}

impl WindowLatticeOutcome {
    #[must_use]
    pub fn into_evaluated(self) -> Option<EvaluatedWindowLattice> {
        match self {
            Self::Evaluated(lattice) => Some(lattice),
            Self::Busy | Self::Declined { .. } => None,
        }
    }

    #[must_use]
    pub const fn is_busy(&self) -> bool {
        matches!(self, Self::Busy)
    }

    #[must_use]
    pub const fn is_declined(&self) -> bool {
        matches!(self, Self::Declined { .. })
    }

    #[must_use]
    pub fn fuel_used(&self) -> u64 {
        match self {
            Self::Evaluated(lattice) => lattice.fuel_used,
            Self::Busy => 0,
            Self::Declined { fuel_used } => *fuel_used,
        }
    }
}

/// Reads and checks the answer at `ptr` in `memory` for `request`, or none
/// when the module declined or its answer is unusable.
pub(crate) fn read_window_lattice(
    memory: &[u8],
    ptr: i32,
    request: &WindowLatticeRequest,
    fuel_used: u64,
) -> Option<EvaluatedWindowLattice> {
    let start = usize::try_from(ptr).ok()?;
    let points = request.points();
    let flags = read_u32(memory, start)?;
    if flags & !KNOWN_FLAGS != 0 {
        return None;
    }
    let offsets_at = start.checked_add(HEADER_BYTES)?;
    let shade_at = offsets_at.checked_add(points.checked_mul(8)?)?;
    let end = if flags & WINDOW_LATTICE_SHADE != 0 {
        shade_at.checked_add(points.checked_mul(4)?)?
    } else {
        shade_at
    };
    // The whole answer lies in memory before anything is allocated for it.
    memory.get(start..end)?;
    let mut offsets = Vec::with_capacity(points);
    for index in 0..points {
        let at = offsets_at + index * 8;
        let dx = read_f32(memory, at)?;
        let dy = read_f32(memory, at + 4)?;
        let within = |d: f32| d.is_finite() && d.abs() <= MAX_WINDOW_LATTICE_DISPLACEMENT;
        if !within(dx) || !within(dy) {
            return None;
        }
        offsets.push([dx, dy]);
    }
    let mut shade = Vec::new();
    if flags & WINDOW_LATTICE_SHADE != 0 {
        shade.reserve_exact(points);
        for index in 0..points {
            let value = read_f32(memory, shade_at + index * 4)?;
            if !value.is_finite() {
                return None;
            }
            shade.push(value.clamp(-1.0, 1.0));
        }
    }
    Some(EvaluatedWindowLattice {
        window_id_hash: request.window_id_hash,
        mode: request.mode,
        cols: request.cols,
        rows: request.rows,
        smooth: flags & WINDOW_LATTICE_SMOOTH != 0,
        offsets,
        shade,
        fuel_used,
    })
}

fn read_u32(memory: &[u8], at: usize) -> Option<u32> {
    let bytes = memory.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_f32(memory: &[u8], at: usize) -> Option<f32> {
    read_u32(memory, at).map(f32::from_bits)
}
