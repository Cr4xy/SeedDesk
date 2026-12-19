//! The unified render engine's hardware-free scene vocabulary.
//!
//! These are the values the broker, the desktop and the render daemon
//! share (`docs/agents/reference/RENDER_ENGINE.md`): identities of scenes and
//! their nodes, colours, transforms, rectangles, vector paths, the retained
//! scene tree, engine-evaluated animations and live bindings, the binary delta codec
//! of the shared-memory scene ring, deterministic damage tracking, and the
//! metadata that keeps shown text and controls reachable by tests and assistive
//! technology. It extends the device-grid geometry of `seeddesk-core`'s `scene`
//! module rather than repeating it, and it touches no GPU, display or input
//! device.

pub mod animation;
pub mod damage;
pub mod nodes;
pub mod ring;
pub mod tree;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use animation::{
    shader_clock_seconds, AnimatableProperty, AnimationBinding, AnimationCurve, AnimationTrack,
    AnimationValue, EvaluatedGroup, EvaluatedNode, EvaluatedScene, FrameEvalContext, Keyframe,
    LiveSource, LoopMode, SpringSpec, OPAQUE_GROUP_OPACITY, SHADER_CLOCK_PERIOD_NS,
};
pub use damage::{visual_bounds, DamageTracker};
pub use nodes::{
    sdf_box_distance, BoxFill, BoxShadow, ClipShape, ContourBand, CornerSpec, FillRule,
    ImageSampling, LightSource, MagneticDipole, MaterialInput, MaterialRef, NodeKind,
    PositionedGlyph, ResourceId, SceneBudget, SceneNode, ShaderId, ShownLine, SolidRun,
    SourceLocation, StrokeCap, StrokeJoin, SurfaceId, TileCacheHint, VectorFill, VectorStroke,
    Vertex3D, MAX_CONTOUR_CHART_BANDS, MAX_CONTOUR_CHART_WALLS, MAX_MAGNETIC_DIPOLES,
    MAX_OPTICS_WALLS, MAX_SOLID_RUNS_PER_NODE, MAX_WAVE_FIELD_WALLS, SCOOP_ENCODING_OFFSET,
};
pub use ring::{decode_batch, encode_batch, SceneDelta, SceneDeltaBatch};
pub use tree::{bind_animation, SceneTree};

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SceneError {
    #[error("the vector path data is not valid SVG path data: {0}")]
    PathData(#[from] svgtypes::Error),
    /// Never serialized: `SceneError` crosses no process boundary.
    #[error("the vector path data has a number beyond ±{MAX_SVG_PATH_NUMBER:e}")]
    PathNumberTooLarge,
    #[error("scene field `{field}` contains a non-finite floating-point value")]
    NonFiniteValue { field: &'static str },
    #[error("scene field `{field}` has an invalid geometric value")]
    InvalidGeometry { field: &'static str },
    #[error("scene field `{field}` has a color channel greater than alpha")]
    NotPremultiplied { field: &'static str },
    #[error("scene node {0:?} does not exist")]
    NodeNotFound(NodeId),
    #[error("scene node {0:?} is not a group")]
    NotAGroup(NodeId),
    #[error("scene node {node:?} does not support property `{property}`")]
    UnsupportedProperty {
        node: NodeId,
        property: &'static str,
    },
    #[error("scene graph cycle detected involving node {node:?}")]
    CycleDetected { node: NodeId },
    #[error("scene group {parent:?} lists child {child:?} more than once")]
    DuplicateChild { parent: NodeId, child: NodeId },
    #[error("scene budget `{resource}` exceeded: {actual} exceeds limit {limit}")]
    BudgetExceeded {
        resource: &'static str,
        limit: usize,
        actual: usize,
    },
    #[error("scene delta batch targets {found:?}, but tree is {expected:?}")]
    SceneIdMismatch { expected: SceneId, found: SceneId },
    #[error("mesh index {index} is out of bounds for {vertex_count} vertices")]
    InvalidMeshIndex { index: u32, vertex_count: usize },
    #[error("invalid animation: {reason}")]
    InvalidAnimation { reason: &'static str },
    #[error("unexpected end of binary scene delta payload")]
    CodecUnexpectedEof,
    #[error("unknown binary tag {tag} for {kind}")]
    CodecInvalidTag { kind: &'static str, tag: u8 },
    #[error("binary scene delta string is not valid UTF-8")]
    CodecInvalidUtf8,
    /// A binary delta batch had an invalid header, version, or trailing bytes.
    #[error("invalid binary scene delta batch header or length")]
    CodecInvalidHeader,
}

/// One node of a retained scene, unique within its scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(pub u64);

/// One retained scene, unique within a render session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SceneId(pub u64);

/// A straight-alpha colour in linear light, each channel in `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColorRgba(pub [f32; 4]);

impl ColorRgba {
    pub const TRANSPARENT: Self = Self([0.0, 0.0, 0.0, 0.0]);
    pub const BLACK: Self = Self([0.0, 0.0, 0.0, 1.0]);
    pub const WHITE: Self = Self([1.0, 1.0, 1.0, 1.0]);

    pub fn to_rgba8(self) -> [u8; 4] {
        self.0
            .map(|channel| (channel.clamp(0.0, 1.0) * 255.0).round() as u8)
    }

    pub fn is_finite(self) -> bool {
        self.0.iter().all(|c| c.is_finite())
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self([
            self.0[0] + (other.0[0] - self.0[0]) * t,
            self.0[1] + (other.0[1] - self.0[1]) * t,
            self.0[2] + (other.0[2] - self.0[2]) * t,
            self.0[3] + (other.0[3] - self.0[3]) * t,
        ])
    }

    pub(crate) fn validate(self, field: &'static str) -> Result<(), SceneError> {
        if self.is_finite() {
            Ok(())
        } else {
            Err(SceneError::NonFiniteValue { field })
        }
    }
}

/// A rectangle in logical scene units.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectF {
    pub const EMPTY: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
    }

    pub fn is_valid(self) -> bool {
        self.is_finite() && self.width >= 0.0 && self.height >= 0.0
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn center(self) -> [f32; 2] {
        [self.x + self.width * 0.5, self.y + self.height * 0.5]
    }

    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }

    pub fn expand(self, amount: f32) -> Self {
        Self {
            x: self.x - amount,
            y: self.y - amount,
            width: (self.width + amount * 2.0).max(0.0),
            height: (self.height + amount * 2.0).max(0.0),
        }
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Some(Self {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            })
        } else {
            None
        }
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self {
            x: x0,
            y: y0,
            width: (x1 - x0).max(0.0),
            height: (y1 - y0).max(0.0),
        }
    }

    pub(crate) fn validate(self, field: &'static str) -> Result<(), SceneError> {
        if !self.is_finite() {
            return Err(SceneError::NonFiniteValue { field });
        }
        if self.width < 0.0 || self.height < 0.0 {
            return Err(SceneError::InvalidGeometry { field });
        }
        Ok(())
    }
}

/// A node's placement in 2.5D/3D space, applied to column vectors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform3D(pub glam::Mat4);

impl Transform3D {
    pub const IDENTITY: Self = Self(glam::Mat4::IDENTITY);

    pub fn from_cols_array(cols: [f32; 16]) -> Self {
        Self(glam::Mat4::from_cols_array(&cols))
    }

    pub fn translation(x: f32, y: f32, z: f32) -> Self {
        Self(glam::Mat4::from_translation(glam::Vec3::new(x, y, z)))
    }

    pub fn scale(x: f32, y: f32, z: f32) -> Self {
        Self(glam::Mat4::from_scale(glam::Vec3::new(x, y, z)))
    }

    pub fn rotation_x(radians: f32) -> Self {
        Self(glam::Mat4::from_rotation_x(radians))
    }

    pub fn rotation_y(radians: f32) -> Self {
        Self(glam::Mat4::from_rotation_y(radians))
    }

    pub fn rotation_z(radians: f32) -> Self {
        Self(glam::Mat4::from_rotation_z(radians))
    }

    /// `self` applied after `inner`.
    pub fn then(self, inner: Self) -> Self {
        Self(self.0 * inner.0)
    }

    pub fn is_finite(self) -> bool {
        self.0.is_finite()
    }

    pub fn transform_point(self, x: f32, y: f32, z: f32) -> [f32; 3] {
        self.0.transform_point3(glam::Vec3::new(x, y, z)).to_array()
    }

    pub fn transform_rect_aabb(self, rect: RectF) -> RectF {
        let project = |x: f32, y: f32| -> [f32; 2] {
            let v = self.0 * glam::Vec4::new(x, y, 0.0, 1.0);
            if v.w.abs() > 1e-6 {
                [v.x / v.w, v.y / v.w]
            } else {
                [v.x, v.y]
            }
        };
        let corners = [
            project(rect.x, rect.y),
            project(rect.x + rect.width, rect.y),
            project(rect.x, rect.y + rect.height),
            project(rect.x + rect.width, rect.y + rect.height),
        ];
        let mut min_x = corners[0][0];
        let mut max_x = corners[0][0];
        let mut min_y = corners[0][1];
        let mut max_y = corners[0][1];
        for &[cx, cy] in &corners[1..] {
            min_x = min_x.min(cx);
            max_x = max_x.max(cx);
            min_y = min_y.min(cy);
            max_y = max_y.max(cy);
        }
        RectF {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        }
    }

    /// Intersects the screen ray `(x, y, t)` with this transform's local `z = 0`
    /// plane, returning the local 2D coordinates `(lx, ly)` when invertible and
    /// not edge-on.
    pub fn unproject_xy_to_local_plane(self, x: f32, y: f32) -> Option<[f32; 2]> {
        let det = self.0.determinant();
        if !det.is_finite() || det.abs() <= 1e-12 {
            return None;
        }
        let inv = self.0.inverse();
        if !inv.is_finite() {
            return None;
        }
        let a = inv * glam::Vec4::new(x, y, 0.0, 1.0);
        let b = inv * glam::Vec4::new(0.0, 0.0, 1.0, 0.0);
        if b.z.abs() <= 1e-6 {
            return None;
        }
        let t = -a.z / b.z;
        let p = a + b * t;
        if !p.w.is_finite() || p.w.abs() <= 1e-6 {
            return None;
        }
        let lx = p.x / p.w;
        let ly = p.y / p.w;
        if lx.is_finite() && ly.is_finite() {
            Some([lx, ly])
        } else {
            None
        }
    }

    /// The matrix's sixteen values, column by column, as the ring carries them.
    pub fn to_cols_array(self) -> [f32; 16] {
        self.0.to_cols_array()
    }
}

impl Serialize for Transform3D {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_cols_array().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Transform3D {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let cols = <[f32; 16]>::deserialize(deserializer)?;
        Ok(Self::from_cols_array(cols))
    }
}

/// One command of a vector path in absolute coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum VectorPathCommand {
    MoveTo {
        x: f32,
        y: f32,
    },
    LineTo {
        x: f32,
        y: f32,
    },
    QuadTo {
        x1: f32,
        y1: f32,
        x: f32,
        y: f32,
    },
    CubicTo {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        x: f32,
        y: f32,
    },
    Close,
}

impl VectorPathCommand {
    #[must_use]
    pub fn is_finite(self) -> bool {
        match self {
            Self::MoveTo { x, y } | Self::LineTo { x, y } => x.is_finite() && y.is_finite(),
            Self::QuadTo { x1, y1, x, y } => [x1, y1, x, y].iter().all(|v| v.is_finite()),
            Self::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => [x1, y1, x2, y2, x, y].iter().all(|v| v.is_finite()),
            Self::Close => true,
        }
    }
}

/// The `role` of a [`NodeKind::ControlAnchorNode`] a desktop's own retained
/// scene places over each dialog it shows itself: a confirmation, a notice or
/// a portal's question. A renderer reads it from the desktop's tree alone,
/// never from a client's scene, to tell which outputs show one.
pub const DIALOG_CONTROL_ROLE: &str = "dialog";

/// The `role` of a [`NodeKind::ControlAnchorNode`] a desktop's own retained
/// scene places over an administrator or credential prompt's curtain. Unlike
/// ordinary dialogs, cards and the On-screen Keyboard — which restrict only
/// external repository themes — credential prompts suppress every theme's
/// effects and pointer delivery regardless of origin, alongside the exclusive
/// plane.
pub const AUTHENTICATION_CONTROL_ROLE: &str = "authentication";

/// The `role` of a [`NodeKind::ControlAnchorNode`] a desktop's own retained
/// scene places over the On-screen Keyboard while it shows, whose keys a
/// pointer picks. Read from the desktop's tree alone, like
/// [`DIALOG_CONTROL_ROLE`].
pub const ONSCREEN_KEYBOARD_CONTROL_ROLE: &str = "on-screen keyboard";

/// Parses SVG path data into absolute move, line, quadratic, cubic and close
/// commands: relative coordinates become absolute, shorthand curves are
/// expanded and arcs become cubic curves.
pub fn parse_svg_path(data: &str) -> Result<Vec<VectorPathCommand>, SceneError> {
    svg_path_commands(data).collect()
}

/// Bounds arc-to-cubic expansion in svgtypes 0.16 / kurbo 0.13 to <=~300 pieces; recheck on
/// upgrade.
pub const MAX_SVG_PATH_NUMBER: f64 = 1e9;

/// Checks segments as written (before arc-to-curve expansion) against [`MAX_SVG_PATH_NUMBER`];
/// parse errors stop early so the main parser reports them.
fn has_path_number_beyond_limit(data: &str) -> bool {
    use svgtypes::PathSegment as S;
    let beyond = |numbers: &[f64]| numbers.iter().any(|n| n.abs() > MAX_SVG_PATH_NUMBER);
    for segment in svgtypes::PathParser::from(data) {
        let Ok(segment) = segment else {
            return false;
        };
        let out_of_range = match segment {
            S::MoveTo { x, y, .. } | S::LineTo { x, y, .. } | S::SmoothQuadratic { x, y, .. } => {
                beyond(&[x, y])
            }
            S::HorizontalLineTo { x, .. } => beyond(&[x]),
            S::VerticalLineTo { y, .. } => beyond(&[y]),
            S::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
                ..
            } => beyond(&[x1, y1, x2, y2, x, y]),
            S::SmoothCurveTo { x2, y2, x, y, .. } => beyond(&[x2, y2, x, y]),
            S::Quadratic { x1, y1, x, y, .. } => beyond(&[x1, y1, x, y]),
            S::EllipticalArc {
                rx,
                ry,
                x_axis_rotation,
                x,
                y,
                ..
            } => beyond(&[rx, ry, x_axis_rotation, x, y]),
            S::ClosePath { .. } => false,
        };
        if out_of_range {
            return true;
        }
    }
    false
}

/// Streams [`parse_svg_path`] commands lazily so untrusted input can stop at a limit; numbers
/// beyond [`MAX_SVG_PATH_NUMBER`] yield one [`SceneError::PathNumberTooLarge`] before arc
/// expansion.
pub fn svg_path_commands(
    data: &str,
) -> impl Iterator<Item = Result<VectorPathCommand, SceneError>> + '_ {
    let refused = has_path_number_beyond_limit(data);
    let refusal = refused.then_some(Err(SceneError::PathNumberTooLarge));
    let commands = (!refused).then(|| simplified_svg_path_commands(data));
    refusal.into_iter().chain(commands.into_iter().flatten())
}

fn simplified_svg_path_commands(
    data: &str,
) -> impl Iterator<Item = Result<VectorPathCommand, SceneError>> + '_ {
    svgtypes::SimplifyingPathParser::from(data).map(|segment| {
        Ok(match segment? {
            svgtypes::SimplePathSegment::MoveTo { x, y } => VectorPathCommand::MoveTo {
                x: x as f32,
                y: y as f32,
            },
            svgtypes::SimplePathSegment::LineTo { x, y } => VectorPathCommand::LineTo {
                x: x as f32,
                y: y as f32,
            },
            svgtypes::SimplePathSegment::Quadratic { x1, y1, x, y } => VectorPathCommand::QuadTo {
                x1: x1 as f32,
                y1: y1 as f32,
                x: x as f32,
                y: y as f32,
            },
            svgtypes::SimplePathSegment::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => VectorPathCommand::CubicTo {
                x1: x1 as f32,
                y1: y1 as f32,
                x2: x2 as f32,
                y2: y2 as f32,
                x: x as f32,
                y: y as f32,
            },
            svgtypes::SimplePathSegment::ClosePath => VectorPathCommand::Close,
        })
    })
}

/// Counts commands up to `stop_after + 1` (bounding implicit repetitions) and validates SVG syntax
/// and `f32` finiteness; theme installation and the renderer both enforce budgets through this.
pub fn count_svg_path_commands(data: &str, stop_after: usize) -> Result<usize, String> {
    read_svg_path_commands(data, stop_after, |_| {})
}

/// Bounded [`svg_path_commands`] for untrusted input: enforces `max_bytes`, `f32` finiteness, and
/// `max_commands` (remaining share of document-wide `shared_limit`, named on refusal), stopping at
/// the first command past the limit.
pub fn svg_path_commands_bounded(
    data: &str,
    max_bytes: u64,
    max_commands: usize,
    shared_limit: usize,
) -> Result<Vec<VectorPathCommand>, String> {
    if data.len() as u64 > max_bytes {
        return Err(format!(
            "the path data is {} bytes, beyond the {max_bytes} byte limit",
            data.len()
        ));
    }
    let max_commands = max_commands.min(shared_limit);
    let mut commands = Vec::new();
    let count = read_svg_path_commands(data, max_commands, |command| commands.push(command))?;
    if count > max_commands {
        return Err(format!(
            "the path has more than {max_commands} commands, all that is left of the \
             limit of {shared_limit} a document's paths share"
        ));
    }
    Ok(commands)
}

/// The one reading of untrusted path data: hands each command to `keep`,
/// stops one past `stop_after` and answers how many it read, that one
/// included.
fn read_svg_path_commands(
    data: &str,
    stop_after: usize,
    mut keep: impl FnMut(VectorPathCommand),
) -> Result<usize, String> {
    let mut count = 0;
    for command in svg_path_commands(data) {
        let command = command
            .map_err(|error| format!("the path data is not valid SVG path data: {error}"))?;
        if count == stop_after {
            return Ok(count + 1);
        }
        if !command.is_finite() {
            return Err("the path has a coordinate too large for single precision".into());
        }
        keep(command);
        count += 1;
    }
    Ok(count)
}

/// The text a node shows, so tests and assistive technology read what the
/// person sees rather than what a renderer was asked to draw.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShownTextMeta {
    pub node: NodeId,
    pub text: String,
    /// The BCP 47 language of `text`, when the client knows it.
    pub language: Option<String>,
}

/// A control's identity and where it is shown, for AT-SPI and test lookup.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlAnchor {
    pub node: NodeId,
    pub role: String,
    pub name: String,
    pub bounds: RectF,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_compose_with_the_outer_one_applied_last() {
        let moved_then_scaled =
            Transform3D::scale(2.0, 3.0, 1.0).then(Transform3D::translation(1.0, 1.0, 0.0));
        assert_eq!(
            moved_then_scaled.transform_point(1.0, 2.0, 0.0),
            [4.0, 9.0, 0.0]
        );
        assert_eq!(
            Transform3D::IDENTITY.transform_point(5.0, -1.0, 2.0),
            [5.0, -1.0, 2.0]
        );
        let half_turn =
            Transform3D::rotation_y(std::f32::consts::PI).transform_point(1.0, 0.0, 0.0);
        assert!((half_turn[0] + 1.0).abs() < 1e-6 && half_turn[2].abs() < 1e-6);
        let columns = Transform3D::translation(7.0, 8.0, 9.0).to_cols_array();
        assert_eq!(&columns[12..16], &[7.0, 8.0, 9.0, 1.0]);
    }

    #[test]
    fn svg_path_data_becomes_absolute_commands() {
        assert_eq!(
            parse_svg_path("M10 20 l5 0 q5 5 10 0 C 30 0 40 0 50 20 z").unwrap(),
            vec![
                VectorPathCommand::MoveTo { x: 10.0, y: 20.0 },
                VectorPathCommand::LineTo { x: 15.0, y: 20.0 },
                VectorPathCommand::QuadTo {
                    x1: 20.0,
                    y1: 25.0,
                    x: 25.0,
                    y: 20.0
                },
                VectorPathCommand::CubicTo {
                    x1: 30.0,
                    y1: 0.0,
                    x2: 40.0,
                    y2: 0.0,
                    x: 50.0,
                    y: 20.0
                },
                VectorPathCommand::Close,
            ]
        );
        let arc = parse_svg_path("M0 0 H4 A2 2 0 0 1 4 4").unwrap();
        assert_eq!(arc[1], VectorPathCommand::LineTo { x: 4.0, y: 0.0 });
        match arc.last() {
            Some(VectorPathCommand::CubicTo { x, y, .. }) => {
                assert!((x - 4.0).abs() < 1e-4 && (y - 4.0).abs() < 1e-4)
            }
            other => panic!("the arc ended with {other:?}"),
        }
    }

    #[test]
    fn svg_path_numbers_beyond_a_billion_are_refused_before_any_arc_is_split() {
        for data in ["M0 0 A1e70 1e70 0 1 1 1 0", "M0 0 A1 1 0 1 1 1e70 0"] {
            let mut commands = svg_path_commands(data);
            assert_eq!(commands.next(), Some(Err(SceneError::PathNumberTooLarge)));
            assert_eq!(
                commands.next(),
                None,
                "{data} answered more than its refusal"
            );
        }
        assert_eq!(
            parse_svg_path("M0 0 L-1e9 1e9"),
            parse_svg_path("M0 0 L-1000000000 1000000000")
        );
        assert!(parse_svg_path("M0 0 L-1e9 1e9").is_ok());
        assert_eq!(
            parse_svg_path("M0 0 l1000000001 0"),
            Err(SceneError::PathNumberTooLarge)
        );
        // A parse error in the first reading is the main parser's to report.
        assert!(matches!(
            parse_svg_path("M0 0 L1e70"),
            Err(SceneError::PathData(_))
        ));
    }

    #[test]
    fn malformed_svg_path_data_is_refused() {
        assert!(matches!(
            parse_svg_path("M 10 L"),
            Err(SceneError::PathData(_))
        ));
        assert_eq!(parse_svg_path(""), Ok(Vec::new()));
    }

    #[test]
    fn colours_round_to_eight_bits_after_clamping() {
        assert_eq!(
            ColorRgba([0.5, 1.5, -1.0, 1.0]).to_rgba8(),
            [128, 255, 0, 255]
        );
        assert_eq!(ColorRgba::TRANSPARENT.to_rgba8(), [0, 0, 0, 0]);
    }

    #[test]
    fn rectangles_contain_their_top_left_edge_but_not_their_bottom_right_one() {
        let rect = RectF {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
        };
        assert!(rect.contains(1.0, 2.0));
        assert!(!rect.contains(4.0, 2.0));
        assert!(!rect.contains(1.0, 6.0));
    }

    #[test]
    fn easing_curves_start_and_end_on_their_endpoints() {
        assert_eq!(AnimationCurve::Linear.sample(0.25), 0.25);
        assert_eq!(AnimationCurve::Linear.sample(2.0), 1.0);
        assert!(AnimationCurve::EASE.sample(0.0).abs() < 1e-6);
        assert!((AnimationCurve::EASE.sample(1.0) - 1.0).abs() < 1e-6);
        assert!(AnimationCurve::EASE.sample(0.5) > 0.75);
        let straight = AnimationCurve::CubicBezier {
            x1: 1.0 / 3.0,
            y1: 1.0 / 3.0,
            x2: 2.0 / 3.0,
            y2: 2.0 / 3.0,
        };
        assert!((straight.sample(0.3) - 0.3).abs() < 1e-5);
    }
}
