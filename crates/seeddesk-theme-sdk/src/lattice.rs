//! Bending windows: the optional `eval_window_lattice` export.
//!
//! The host asks for a grid of control points over one window. The answer lies
//! in the module's memory:
//!
//! ```text
//! [ptr + 0]                 u32 flags
//! [ptr + 4]                 cols * rows × (dx: f32, dy: f32), row-major
//! [ptr + 4 + cols*rows*8]   cols * rows × shade: f32, only when shaded
//! ```
//!
//! A window with a SeedDesk title bar is bent as one sheet with it: the grid
//! covers both, and the request's size is that of the two together.

use crate::{
    ffi, WorldCell, MAX_WINDOW_LATTICE_DISPLACEMENT, MAX_WINDOW_LATTICE_POINTS,
    MAX_WINDOW_LATTICE_SIDE, MIN_WINDOW_LATTICE_SIDE, WINDOW_LATTICE_SHADE, WINDOW_LATTICE_SMOOTH,
};

/// What is happening to the window.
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

/// One window the host asks about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowLatticeRequest {
    /// An anonymous, stable name for the window, as [`Self::window_id`]
    /// widens it.
    pub window_id_hash: u32,
    pub mode: WindowLatticeMode,
    /// A transition's progress or a live mode's intensity, from 0 to 1.
    ///
    /// A window let go of after a drag or a resize is asked about on in the
    /// same mode, at an intensity of 0, while the world keeps asking to be
    /// woken and for at most 2.5 seconds: so what swings behind it can come to
    /// rest. A world that goes idle ends it, and the window stands flat.
    pub progress: f32,
    /// The unbent window's size in logical pixels, its title bar included.
    pub width: f32,
    pub height: f32,
    /// Control points across and down.
    pub cols: u32,
    pub rows: u32,
}

impl WindowLatticeRequest {
    /// The name [`crate::AnonymizedWindowRect::id`] and the window events
    /// give this window.
    #[must_use]
    pub const fn window_id(&self) -> u64 {
        self.window_id_hash as u64
    }

    /// The request from the export's arguments, or none for a mode newer than
    /// this SDK.
    #[must_use]
    pub fn from_wire(
        window_id_hash: u32,
        mode: u32,
        progress: f32,
        width: f32,
        height: f32,
        cols: u32,
        rows: u32,
    ) -> Option<Self> {
        Some(Self {
            window_id_hash,
            mode: WindowLatticeMode::from_u32(mode)?,
            progress,
            width,
            height,
            cols,
            rows,
        })
    }
}

/// Where the transition `eval_window_lattice` is asked about leads, in logical
/// pixels from the middle of the window: the window's button on the bar while
/// it is minimised or comes back. None where it leads nowhere, or outside that
/// export.
#[must_use]
pub fn lattice_target() -> Option<[f32; 2]> {
    let mut target = [0.0; 2];
    // SAFETY: the host writes two `f32`, the array's size.
    let answer = unsafe { ffi::host_lattice_target(target.as_mut_ptr()) };
    (answer == 1).then_some(target)
}

/// What `eval_window_lattice` answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LatticeAnswer(i32);

impl LatticeAnswer {
    /// Leaves the window as it is.
    pub const FLAT: Self = Self(-1);

    /// The number the export returns.
    #[must_use]
    pub const fn into_raw(self) -> i32 {
        self.0
    }
}

/// A window's control points, laid out as the host reads them. `MAX_POINTS` is
/// how many fit; [`MAX_WINDOW_LATTICE_POINTS`] holds every grid the host asks
/// for.
#[repr(C)]
#[derive(Clone, Debug)]
pub struct LatticeWriter<const MAX_POINTS: usize = MAX_WINDOW_LATTICE_POINTS> {
    // The answer: `flags`, then the offsets and right behind them the shades,
    // packed into the front of `values` for the grid in use.
    flags: u32,
    values: [[f32; 3]; MAX_POINTS],
    cols: u32,
    rows: u32,
}

const _: () = assert!(core::mem::offset_of!(LatticeWriter<1>, values) == 4);

impl<const MAX_POINTS: usize> Default for LatticeWriter<MAX_POINTS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const MAX_POINTS: usize> LatticeWriter<MAX_POINTS> {
    /// A writer without a grid; [`begin`](Self::begin) gives it one.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            flags: 0,
            values: [[0.0; 3]; MAX_POINTS],
            cols: 0,
            rows: 0,
        }
    }

    /// Starts a flat, unshaded grid interpolated smoothly. A grid the host
    /// never asks for, or one that does not fit, is refused with `false` and
    /// leaves the writer without a grid.
    pub fn begin(&mut self, cols: u32, rows: u32) -> bool {
        let sides = MIN_WINDOW_LATTICE_SIDE..=MAX_WINDOW_LATTICE_SIDE;
        let fits = sides.contains(&cols)
            && sides.contains(&rows)
            && cols as usize * rows as usize <= MAX_POINTS;
        (self.cols, self.rows) = if fits { (cols, rows) } else { (0, 0) };
        self.flags = WINDOW_LATTICE_SMOOTH;
        let points = self.points();
        self.values[..points].fill([0.0; 3]);
        fits
    }

    #[must_use]
    pub const fn cols(&self) -> u32 {
        self.cols
    }

    #[must_use]
    pub const fn rows(&self) -> u32 {
        self.rows
    }

    /// Interpolates smoothly between control points, or in straight pieces.
    pub fn set_smooth(&mut self, smooth: bool) {
        if smooth {
            self.flags |= WINDOW_LATTICE_SMOOTH;
        } else {
            self.flags &= !WINDOW_LATTICE_SMOOTH;
        }
    }

    /// Moves a control point to `offset` logical pixels from its flat place,
    /// clamped to [`MAX_WINDOW_LATTICE_DISPLACEMENT`]. An offset that is not a
    /// number is 0, and a point outside the grid is ignored.
    pub fn set_offset(&mut self, col: u32, row: u32, offset: [f32; 2]) {
        if let Some(index) = self.index(col, row) {
            let limit = MAX_WINDOW_LATTICE_DISPLACEMENT;
            let offset = offset.map(|along| held(along, limit));
            self.values.as_flattened_mut()[index * 2..index * 2 + 2].copy_from_slice(&offset);
        }
    }

    #[must_use]
    pub fn offset(&self, col: u32, row: u32) -> Option<[f32; 2]> {
        let index = self.index(col, row)?;
        let values = self.values.as_flattened();
        Some([values[index * 2], values[index * 2 + 1]])
    }

    /// Darkens (to 1) or lightens (to -1) a control point. The first shade
    /// makes the whole lattice shaded, with 0 elsewhere.
    pub fn set_shade(&mut self, col: u32, row: u32, shade: f32) {
        if let Some(index) = self.index(col, row) {
            let index = self.points() * 2 + index;
            self.flags |= WINDOW_LATTICE_SHADE;
            self.values.as_flattened_mut()[index] = held(shade, 1.0);
        }
    }

    /// A control point's shade: 0 while the lattice is not shaded.
    #[must_use]
    pub fn shade(&self, col: u32, row: u32) -> Option<f32> {
        let index = self.index(col, row)?;
        Some(self.values.as_flattened()[self.points() * 2 + index])
    }

    /// Adds what `bend` answers for each control point, given its column and
    /// row: an offset and a shade, held to the same bounds as
    /// [`set_offset`](Self::set_offset) and [`set_shade`](Self::set_shade)
    /// hold them. A shade of 0 leaves the lattice unshaded. For a whole grid
    /// this costs a fraction of setting its points one by one.
    pub fn add_each(&mut self, mut bend: impl FnMut(u32, u32) -> ([f32; 2], f32)) {
        const LIMIT: f32 = MAX_WINDOW_LATTICE_DISPLACEMENT;
        let points = self.points();
        let values = &mut self.values.as_flattened_mut()[..points * 3];
        let (offsets, shades) = values.split_at_mut(points * 2);
        let mut places = offsets.as_chunks_mut::<2>().0.iter_mut().zip(shades);
        let mut shaded = false;
        for row in 0..self.rows {
            for (col, (place, shade)) in (0..self.cols).zip(&mut places) {
                let ([dx, dy], darker) = bend(col, row);
                *place = [
                    held(place[0] + held(dx, LIMIT), LIMIT),
                    held(place[1] + held(dy, LIMIT), LIMIT),
                ];
                // Neither 0 nor a shade that is not a number passes.
                if darker.abs() > 0.0 {
                    *shade = held(*shade + held(darker, 1.0), 1.0);
                    shaded = true;
                }
            }
        }
        if shaded {
            self.flags |= WINDOW_LATTICE_SHADE;
        }
    }

    /// The answer word by word, as the host reads it; empty without a grid.
    pub fn wire_words(&self) -> impl Iterator<Item = u32> + '_ {
        let points = self.points();
        let used = if self.flags & WINDOW_LATTICE_SHADE != 0 {
            points * 3
        } else {
            points * 2
        };
        let values = &self.values.as_flattened()[..used];
        (points > 0)
            .then_some(self.flags)
            .into_iter()
            .chain(values.iter().map(|value| value.to_bits()))
    }

    const fn points(&self) -> usize {
        self.cols as usize * self.rows as usize
    }

    fn index(&self, col: u32, row: u32) -> Option<usize> {
        (col < self.cols && row < self.rows)
            .then(|| row as usize * self.cols as usize + col as usize)
    }
}

/// `value` between `-limit` and `limit`, or 0 when it is not a number.
#[inline]
fn held(value: f32, limit: f32) -> f32 {
    // One comparison settles the usual case: fuel is short here.
    if value.abs() <= limit {
        value
    } else if value.is_nan() {
        0.0
    } else {
        limit.copysign(value)
    }
}

/// A [`LatticeWriter`] in a `static`, where the host still finds the answer
/// after `eval_window_lattice` has returned.
///
/// ```
/// use seeddesk_theme_sdk::{LatticeAnswer, LatticeSlot, WindowLatticeRequest};
///
/// static LATTICE: LatticeSlot = LatticeSlot::new();
///
/// fn bend(request: &WindowLatticeRequest) -> LatticeAnswer {
///     LATTICE.answer(request, |lattice| {
///         for col in 0..request.cols {
///             lattice.set_offset(col, request.rows - 1, [0.0, 12.0 * request.progress]);
///         }
///     })
/// }
/// ```
pub struct LatticeSlot<const MAX_POINTS: usize = MAX_WINDOW_LATTICE_POINTS> {
    writer: WorldCell<LatticeWriter<MAX_POINTS>>,
}

impl<const MAX_POINTS: usize> Default for LatticeSlot<MAX_POINTS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const MAX_POINTS: usize> LatticeSlot<MAX_POINTS> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            writer: WorldCell::new(LatticeWriter::new()),
        }
    }

    /// Has `bend` fill the grid `request` asks for and answers it, or leaves
    /// the window flat when the grid does not fit.
    pub fn answer(
        &'static self,
        request: &WindowLatticeRequest,
        bend: impl FnOnce(&mut LatticeWriter<MAX_POINTS>),
    ) -> LatticeAnswer {
        let written = self.writer.with(|lattice| {
            if !lattice.begin(request.cols, request.rows) {
                return LatticeAnswer::FLAT;
            }
            bend(lattice);
            Self::publish(lattice)
        });
        written.unwrap_or(LatticeAnswer::FLAT)
    }

    /// On `wasm32` the host reads the slot's own writer, so its address answers.
    #[cfg(target_arch = "wasm32")]
    fn publish(lattice: &LatticeWriter<MAX_POINTS>) -> LatticeAnswer {
        LatticeAnswer(core::ptr::from_ref(lattice) as i32)
    }

    /// Natively a pointer does not fit the answer: the mock host takes a copy
    /// into its own stand-in for the module's memory.
    #[cfg(not(target_arch = "wasm32"))]
    fn publish(lattice: &LatticeWriter<MAX_POINTS>) -> LatticeAnswer {
        #[cfg(feature = "mock-host")]
        if let Some(at) = crate::mock::with_running(|host| host.take_lattice(lattice.wire_words()))
        {
            return LatticeAnswer(at);
        }
        let _ = lattice;
        LatticeAnswer::FLAT
    }
}
