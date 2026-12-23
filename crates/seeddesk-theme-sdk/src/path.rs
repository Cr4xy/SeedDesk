//! Vector paths, built in a buffer of fixed size.

use crate::{
    ffi, DecorationLayer, HostError, Place, MAX_SANDBOX_VECTOR_PATH_COMMANDS,
    SANDBOX_VECTOR_COMMAND_BYTES, VECTOR_PATH_CAP_SHIFT, VECTOR_PATH_EVEN_ODD, VECTOR_PATH_FILL,
    VECTOR_PATH_JOIN_SHIFT, VECTOR_PATH_STROKE,
};

/// One drawing command, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathCommand {
    MoveTo([f32; 2]),
    LineTo([f32; 2]),
    /// The control point, then the end.
    QuadTo([f32; 2], [f32; 2]),
    /// Both control points, then the end.
    CubicTo([f32; 2], [f32; 2], [f32; 2]),
    Close,
}

impl PathCommand {
    /// The command as the host reads it: a little-endian `u32` verb and six
    /// `f32`, unused ones 0.
    #[must_use]
    pub fn to_wire_bytes(self) -> [u8; SANDBOX_VECTOR_COMMAND_BYTES] {
        const NONE: [f32; 2] = [0.0; 2];
        let (verb, points) = match self {
            Self::MoveTo(to) => (0u32, [to, NONE, NONE]),
            Self::LineTo(to) => (1, [to, NONE, NONE]),
            Self::QuadTo(control, to) => (2, [control, to, NONE]),
            Self::CubicTo(first, second, to) => (3, [first, second, to]),
            Self::Close => (4, [NONE; 3]),
        };
        let mut bytes = [0; SANDBOX_VECTOR_COMMAND_BYTES];
        bytes[..4].copy_from_slice(&verb.to_le_bytes());
        for (slot, value) in points.as_flattened().iter().enumerate() {
            let at = 4 + slot * 4;
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    /// Reads a command back, or none for an unknown verb.
    #[must_use]
    pub fn from_wire_bytes(bytes: &[u8; SANDBOX_VECTOR_COMMAND_BYTES]) -> Option<Self> {
        let word = |at: usize| [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
        let point =
            |slot: usize| [4 + slot * 8, 8 + slot * 8].map(|at| f32::from_le_bytes(word(at)));
        Some(match u32::from_le_bytes(word(0)) {
            0 => Self::MoveTo(point(0)),
            1 => Self::LineTo(point(0)),
            2 => Self::QuadTo(point(0), point(1)),
            3 => Self::CubicTo(point(0), point(1), point(2)),
            4 => Self::Close,
            _ => return None,
        })
    }

    #[must_use]
    pub fn is_finite(&self) -> bool {
        let finite = |points: &[[f32; 2]]| points.as_flattened().iter().all(|v| v.is_finite());
        match self {
            Self::MoveTo(to) | Self::LineTo(to) => finite(&[*to]),
            Self::QuadTo(control, to) => finite(&[*control, *to]),
            Self::CubicTo(first, second, to) => finite(&[*first, *second, *to]),
            Self::Close => true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineCap {
    #[default]
    Butt = 0,
    Round = 1,
    Square = 2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineJoin {
    #[default]
    Miter = 0,
    Round = 1,
    Bevel = 2,
}

/// A line along a path, in a colour packed by [`rgba_u32`](crate::rgba_u32).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub rgba: u32,
    /// Above 0, at most
    /// [`MAX_SANDBOX_STROKE_WIDTH`](crate::MAX_SANDBOX_STROKE_WIDTH).
    pub width: f32,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f32,
}

impl Stroke {
    /// A line with butt caps and mitred joins.
    #[must_use]
    pub const fn new(rgba: u32, width: f32) -> Self {
        Self {
            rgba,
            width,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        }
    }

    /// The same line with round caps and joins.
    #[must_use]
    pub const fn rounded(self) -> Self {
        Self {
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..self
        }
    }
}

/// How a path is painted. One with neither fill nor stroke is refused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathStyle {
    /// A colour packed by [`rgba_u32`](crate::rgba_u32).
    pub fill: Option<u32>,
    pub stroke: Option<Stroke>,
    /// Fill by the even-odd rule, which leaves a path within a path empty.
    pub even_odd: bool,
    /// Scales the alpha of both colours.
    pub opacity: f32,
}

impl PathStyle {
    #[must_use]
    pub const fn filled(rgba: u32) -> Self {
        Self {
            fill: Some(rgba),
            stroke: None,
            even_odd: false,
            opacity: 1.0,
        }
    }

    #[must_use]
    pub const fn stroked(stroke: Stroke) -> Self {
        Self {
            fill: None,
            stroke: Some(stroke),
            even_odd: false,
            opacity: 1.0,
        }
    }

    /// The `flags` argument of `emit_vector_path`.
    #[must_use]
    pub const fn flags(&self) -> u32 {
        let mut flags = 0;
        if self.fill.is_some() {
            flags |= VECTOR_PATH_FILL;
        }
        if let Some(stroke) = self.stroke {
            flags |= VECTOR_PATH_STROKE
                | (stroke.cap as u32) << VECTOR_PATH_CAP_SHIFT
                | (stroke.join as u32) << VECTOR_PATH_JOIN_SHIFT;
        }
        if self.even_odd {
            flags |= VECTOR_PATH_EVEN_ODD;
        }
        flags
    }
}

/// Collects up to `N` commands, at most
/// [`MAX_SANDBOX_VECTOR_PATH_COMMANDS`], and draws them.
///
/// A command that does not fit or is not finite spoils the path: it is kept
/// from being drawn half, and [`emit`](Self::emit) answers why.
///
/// ```
/// use seeddesk_theme_sdk::VectorPathBuilder;
///
/// let mut path = VectorPathBuilder::<4>::new();
/// path.move_to([0.0, 0.0]).line_to([8.0, 0.0]).line_to([4.0, 6.0]).close();
/// assert_eq!(path.check(), Ok(()));
/// assert_eq!(path.as_wire_bytes().len(), 4 * 28);
/// ```
#[derive(Clone, Debug)]
pub struct VectorPathBuilder<const N: usize> {
    commands: [[u8; SANDBOX_VECTOR_COMMAND_BYTES]; N],
    len: usize,
    spoiled: Option<HostError>,
}

impl<const N: usize> Default for VectorPathBuilder<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> VectorPathBuilder<N> {
    #[must_use]
    pub const fn new() -> Self {
        const {
            assert!(
                N <= MAX_SANDBOX_VECTOR_PATH_COMMANDS,
                "a path has at most 128 commands"
            );
        }
        Self {
            commands: [[0; SANDBOX_VECTOR_COMMAND_BYTES]; N],
            len: 0,
            spoiled: None,
        }
    }

    pub fn clear(&mut self) -> &mut Self {
        self.len = 0;
        self.spoiled = None;
        self
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many more commands fit.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        N - self.len
    }

    pub fn push(&mut self, command: PathCommand) -> &mut Self {
        if self.spoiled.is_some() {
            return self;
        }
        let starts = self.len > 0 || matches!(command, PathCommand::MoveTo(_));
        if !starts || !command.is_finite() {
            self.spoiled = Some(HostError::InvalidInput);
        } else if self.len == N {
            self.spoiled = Some(HostError::BudgetExceeded);
        } else {
            self.commands[self.len] = command.to_wire_bytes();
            self.len += 1;
        }
        self
    }

    /// Starts a new outline; every path begins with one.
    pub fn move_to(&mut self, to: [f32; 2]) -> &mut Self {
        self.push(PathCommand::MoveTo(to))
    }

    pub fn line_to(&mut self, to: [f32; 2]) -> &mut Self {
        self.push(PathCommand::LineTo(to))
    }

    pub fn quad_to(&mut self, control: [f32; 2], to: [f32; 2]) -> &mut Self {
        self.push(PathCommand::QuadTo(control, to))
    }

    pub fn cubic_to(&mut self, first: [f32; 2], second: [f32; 2], to: [f32; 2]) -> &mut Self {
        self.push(PathCommand::CubicTo(first, second, to))
    }

    pub fn close(&mut self) -> &mut Self {
        self.push(PathCommand::Close)
    }

    /// Whether the path can be drawn, or why not.
    pub const fn check(&self) -> Result<(), HostError> {
        match self.spoiled {
            Some(error) => Err(error),
            None if self.len == 0 => Err(HostError::InvalidInput),
            None => Ok(()),
        }
    }

    /// The commands as the host reads them,
    /// [`SANDBOX_VECTOR_COMMAND_BYTES`] each.
    #[must_use]
    pub fn as_wire_bytes(&self) -> &[u8] {
        self.commands[..self.len].as_flattened()
    }

    pub fn commands(&self) -> impl Iterator<Item = PathCommand> + '_ {
        self.commands[..self.len]
            .iter()
            .filter_map(PathCommand::from_wire_bytes)
    }

    /// Draws the path in `place`: on a layer, or in a [`crate::Group`] — a chrome slot's
    /// among them — whose layer it shares and which moves and clips it. World modules only.
    pub fn emit_in(&self, place: impl Into<Place>, style: &PathStyle) -> Result<(), HostError> {
        self.check()?;
        let (parent, layer) = place.into().parts();
        let stroke = style.stroke.unwrap_or(Stroke::new(0, 0.0));
        // SAFETY: the pointer covers `len` commands of the interface's size.
        HostError::check(unsafe {
            ffi::emit_vector_path_in(
                parent,
                layer,
                self.as_wire_bytes().as_ptr(),
                self.len as u32,
                style.flags(),
                style.fill.unwrap_or(0),
                stroke.rgba,
                stroke.width,
                stroke.miter_limit,
                style.opacity,
            )
        })?;
        Ok(())
    }

    /// Draws the path. World modules only.
    pub fn emit(&self, layer: DecorationLayer, style: &PathStyle) -> Result<(), HostError> {
        self.check()?;
        let stroke = style.stroke.unwrap_or(Stroke::new(0, 0.0));
        // SAFETY: the pointer covers `len` commands of the interface's size.
        HostError::check(unsafe {
            ffi::emit_vector_path(
                layer as i32,
                self.as_wire_bytes().as_ptr(),
                self.len as u32,
                style.flags(),
                style.fill.unwrap_or(0),
                stroke.rgba,
                stroke.width,
                stroke.miter_limit,
                style.opacity,
            )
        })?;
        Ok(())
    }
}
