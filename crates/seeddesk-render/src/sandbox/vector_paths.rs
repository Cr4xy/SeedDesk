//! Vector paths a world module draws with `emit_vector_path` during
//! `world_render_output`.
//!
//! A path is a run of fixed-size commands in the module's exported memory,
//! [`SANDBOX_VECTOR_COMMAND_BYTES`] each:
//!
//! ```text
//! [0..4]   verb: u32 — 0 MoveTo, 1 LineTo, 2 QuadTo, 3 CubicTo, 4 Close
//! [4..28]  six f32 — MoveTo/LineTo use (x, y); QuadTo (x1, y1, x, y);
//!          CubicTo (x1, y1, x2, y2, x, y); the rest are ignored
//! ```
//!
//! Its style travels as the call's arguments: `flags` (fill, stroke, even-odd
//! fill rule, line cap and line join), straight sRGB colours packed as
//! `0xRRGGBBAA` (as `host_emit_background_text` takes them), stroke width,
//! miter limit and an opacity that scales both colours' alpha.
//!
//! The host turns each accepted path into an ordinary
//! [`NodeKind::VectorPath`] decoration, so the very checks every other
//! decoration passes ([`super::sanitize_decorations`]) apply to it: the layers
//! the bundle may draw on (an overlay layer needs the bundle's overlay
//! permission), no overlap with protected host surfaces on the chrome and
//! foreground layers, nothing under High contrast, no foreground under Reduce
//! motion or with screen effects off, nothing wholly off the output, and the
//! frame's fill budget.

use seeddesk_scene::{
    FillRule, NodeId, NodeKind, RectF, StrokeCap, StrokeJoin, VectorFill, VectorPathCommand,
    VectorStroke,
};

use super::host_api::{
    DecorationLayer, EmittedDecoration, HOST_ERR_BUDGET_EXCEEDED, HOST_ERR_INVALID_INPUT,
};
use super::text_decor::unpack_rgba_u32;
use crate::vector::{MAX_VECTOR_SCALE, MAX_VECTOR_TILE_DIMENSION, MIN_VECTOR_SCALE};

/// The most paths one frame of one output may draw.
pub const MAX_SANDBOX_VECTOR_PATHS_PER_FRAME: usize = 256;
/// The most commands one path may have.
pub const MAX_SANDBOX_VECTOR_PATH_COMMANDS: usize = 128;
/// The most commands all paths of one frame may have together.
pub const MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME: usize = 4096;
/// Wire size of one path command.
pub const SANDBOX_VECTOR_COMMAND_BYTES: usize = 28;
/// The widest stroke, in logical pixels.
pub const MAX_SANDBOX_STROKE_WIDTH: f32 = 256.0;
/// The largest miter limit; smaller ones count as given, down to 1.
pub const MAX_SANDBOX_MITER_LIMIT: f32 = 16.0;
/// How far past the output's edges a coordinate may lie; farther ones are
/// clamped to this margin.
pub const SANDBOX_VECTOR_SURFACE_MARGIN: f32 = 4096.0;

/// Fuel each command costs, on top of the call's base cost.
pub(crate) const HOST_FUEL_VECTOR_COMMAND: u64 = 8;

/// Flag: fill the path.
pub const VECTOR_PATH_FILL: u32 = 1;
/// Flag: stroke the path.
pub const VECTOR_PATH_STROKE: u32 = 1 << 1;
/// Flag: fill by the even-odd rule rather than non-zero.
pub const VECTOR_PATH_EVEN_ODD: u32 = 1 << 2;
/// Two bits from here: 0 butt, 1 round, 2 square line caps.
pub const VECTOR_PATH_CAP_SHIFT: u32 = 4;
/// Two bits from here: 0 miter, 1 round, 2 bevel line joins.
pub const VECTOR_PATH_JOIN_SHIFT: u32 = 6;

const KNOWN_FLAGS: u32 = VECTOR_PATH_FILL
    | VECTOR_PATH_STROKE
    | VECTOR_PATH_EVEN_ODD
    | (0b11 << VECTOR_PATH_CAP_SHIFT)
    | (0b11 << VECTOR_PATH_JOIN_SHIFT);

/// A path's style, as `emit_vector_path` receives it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VectorPathStyle {
    pub flags: u32,
    pub fill_rgba: u32,
    pub stroke_rgba: u32,
    pub stroke_width: f32,
    pub miter_limit: f32,
    pub opacity: f32,
}

/// One accepted path, ready to become a decoration's node.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DecodedVectorPath {
    pub kind: NodeKind,
    pub commands: usize,
}

/// A vector path a world module drew, as an output's picture carries it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EmittedVectorPath<'a> {
    pub layer: DecorationLayer,
    pub id: NodeId,
    pub bounds: RectF,
    pub commands: &'a [VectorPathCommand],
    pub fill: Option<VectorFill>,
    pub stroke: Option<VectorStroke>,
    pub fill_rule: FillRule,
}

#[cfg(test)]
impl EmittedVectorPath<'_> {
    /// Converts this emitted path into a [`seeddesk_scene::SceneNode`] (`NodeKind::VectorPath`)
    /// rendered identically across Tier 0 CPU, Tier 1 GLES3, and Tier 2 Vulkan through the shared
    /// `vello_cpu` atlas cache.
    #[must_use]
    pub fn to_scene_node(&self) -> seeddesk_scene::SceneNode {
        seeddesk_scene::SceneNode::new(
            self.id,
            NodeKind::VectorPath {
                bounds: self.bounds,
                commands: self.commands.to_vec(),
                fill: self.fill,
                stroke: self.stroke,
                fill_rule: self.fill_rule,
            },
        )
    }
}

/// The vector paths among `decorations`, in drawing order.
pub fn vector_paths(decorations: &[EmittedDecoration]) -> Vec<EmittedVectorPath<'_>> {
    decorations
        .iter()
        .filter_map(|decoration| match &decoration.node.kind {
            NodeKind::VectorPath {
                bounds,
                commands,
                fill,
                stroke,
                fill_rule,
            } => Some(EmittedVectorPath {
                layer: decoration.layer,
                id: decoration.node.id,
                bounds: *bounds,
                commands,
                fill: *fill,
                stroke: *stroke,
                fill_rule: *fill_rule,
            }),
            _ => None,
        })
        .collect()
}

/// Checks `command_count` against the per-path and per-frame limits, given
/// `paths_so_far` paths of `commands_so_far` commands already drawn.
pub(crate) fn check_vector_budget(
    command_count: u32,
    paths_so_far: usize,
    commands_so_far: usize,
) -> Result<usize, i32> {
    let count = command_count as usize;
    if count == 0 {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    if count > MAX_SANDBOX_VECTOR_PATH_COMMANDS
        || paths_so_far >= MAX_SANDBOX_VECTOR_PATHS_PER_FRAME
        || commands_so_far.saturating_add(count) > MAX_SANDBOX_VECTOR_COMMANDS_PER_FRAME
    {
        return Err(HOST_ERR_BUDGET_EXCEEDED);
    }
    Ok(count)
}

/// Decodes the commands in `bytes` and `style` into a path node for an
/// output of `viewport` size drawn at `scale_factor`, or the host error the
/// call answers.
pub(crate) fn decode_vector_path(
    bytes: &[u8],
    style: VectorPathStyle,
    viewport: [f32; 2],
    scale_factor: f32,
) -> Result<DecodedVectorPath, i32> {
    let (fill, stroke, fill_rule) = decode_style(style)?;
    let records = bytes.as_chunks::<SANDBOX_VECTOR_COMMAND_BYTES>();
    if !records.1.is_empty() || records.0.is_empty() {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    let extent = |side: f32| {
        if side.is_finite() && side > 0.0 {
            side
        } else {
            0.0
        }
    };
    let (width, height) = (extent(viewport[0]), extent(viewport[1]));
    let margin = SANDBOX_VECTOR_SURFACE_MARGIN;
    let clamp_point = |x: f32, y: f32| {
        [
            x.clamp(-margin, width + margin),
            y.clamp(-margin, height + margin),
        ]
    };
    let mut commands = Vec::with_capacity(records.0.len());
    let mut low = [f32::INFINITY; 2];
    let mut high = [f32::NEG_INFINITY; 2];
    let mut include = |[x, y]: [f32; 2]| {
        low = [low[0].min(x), low[1].min(y)];
        high = [high[0].max(x), high[1].max(y)];
    };
    for (index, record) in records.0.iter().enumerate() {
        let verb = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
        let value = |slot: usize| {
            let at = 4 + slot * 4;
            f32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]])
        };
        let used = match verb {
            0 | 1 => 2,
            2 => 4,
            3 => 6,
            4 => 0,
            _ => return Err(HOST_ERR_INVALID_INPUT),
        };
        // A path starts with a MoveTo; later ones start new subpaths.
        if index == 0 && verb != 0 {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        if (0..used).any(|slot| !value(slot).is_finite()) {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        let mut points = [[0.0f32; 2]; 3];
        for (point, slot) in points.iter_mut().zip((0..used).step_by(2)) {
            *point = clamp_point(value(slot), value(slot + 1));
            include(*point);
        }
        let [p0, p1, p2] = points;
        commands.push(match verb {
            0 => VectorPathCommand::MoveTo { x: p0[0], y: p0[1] },
            1 => VectorPathCommand::LineTo { x: p0[0], y: p0[1] },
            2 => VectorPathCommand::QuadTo {
                x1: p0[0],
                y1: p0[1],
                x: p1[0],
                y: p1[1],
            },
            3 => VectorPathCommand::CubicTo {
                x1: p0[0],
                y1: p0[1],
                x2: p1[0],
                y2: p1[1],
                x: p2[0],
                y: p2[1],
            },
            _ => VectorPathCommand::Close,
        });
    }
    // A stroke reaches past its centre line by half its width, a miter join
    // up to the miter limit times that, a square cap by √2 times.
    let stroke_reach = stroke.map_or(0.0, |stroke| {
        let join = if stroke.join == StrokeJoin::Miter {
            stroke.miter_limit
        } else {
            1.0
        };
        stroke.width * 0.5 * join.max(std::f32::consts::SQRT_2)
    });
    let painted = (high[0] - low[0]).max(high[1] - low[1]) + stroke_reach * 2.0;
    let reach = stroke_reach + antialias_reach(painted, scale_factor);
    let bounds = RectF::new(
        low[0] - reach,
        low[1] - reach,
        (high[0] - low[0]) + reach * 2.0,
        (high[1] - low[1]) + reach * 2.0,
    );
    if !bounds.is_valid() {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    let count = commands.len();
    Ok(DecodedVectorPath {
        kind: NodeKind::VectorPath {
            bounds,
            commands,
            fill,
            stroke,
            fill_rule,
        },
        commands: count,
    })
}

/// How far past its painted extent, in logical pixels, a path's tile may
/// reach: one device pixel, since the rasterizer rounds the tile out to whole
/// device pixels, and never less than one logical pixel. A device pixel
/// covers `1 / scale_factor` logical pixels, and more once the rasterizer
/// shrinks a path wider than [`MAX_VECTOR_TILE_DIMENSION`] allows (less two
/// pixels of slack) to fit: then `extent / (MAX_VECTOR_TILE_DIMENSION - 2)`.
pub(crate) fn antialias_reach(extent: f32, scale_factor: f32) -> f32 {
    let scale = if scale_factor.is_finite() {
        scale_factor.clamp(MIN_VECTOR_SCALE, MAX_VECTOR_SCALE)
    } else {
        1.0
    };
    let shrunk = extent / (MAX_VECTOR_TILE_DIMENSION - 2) as f32;
    (1.0 / scale).max(shrunk).max(1.0)
}

type DecodedStyle = (Option<VectorFill>, Option<VectorStroke>, FillRule);

fn decode_style(style: VectorPathStyle) -> Result<DecodedStyle, i32> {
    let flags = style.flags;
    if flags & !KNOWN_FLAGS != 0
        || flags & (VECTOR_PATH_FILL | VECTOR_PATH_STROKE) == 0
        || !style.opacity.is_finite()
    {
        return Err(HOST_ERR_INVALID_INPUT);
    }
    let cap = match (flags >> VECTOR_PATH_CAP_SHIFT) & 0b11 {
        0 => StrokeCap::Butt,
        1 => StrokeCap::Round,
        2 => StrokeCap::Square,
        _ => return Err(HOST_ERR_INVALID_INPUT),
    };
    let join = match (flags >> VECTOR_PATH_JOIN_SHIFT) & 0b11 {
        0 => StrokeJoin::Miter,
        1 => StrokeJoin::Round,
        2 => StrokeJoin::Bevel,
        _ => return Err(HOST_ERR_INVALID_INPUT),
    };
    let opacity = style.opacity.clamp(0.0, 1.0);
    let color = |rgba: u32| {
        let mut color = unpack_rgba_u32(rgba);
        color.0[3] *= opacity;
        color
    };
    let fill = (flags & VECTOR_PATH_FILL != 0).then(|| VectorFill::Solid(color(style.fill_rgba)));
    let stroke = if flags & VECTOR_PATH_STROKE != 0 {
        let width = style.stroke_width;
        if !(width.is_finite() && width > 0.0 && width <= MAX_SANDBOX_STROKE_WIDTH)
            || !style.miter_limit.is_finite()
        {
            return Err(HOST_ERR_INVALID_INPUT);
        }
        Some(VectorStroke {
            color: color(style.stroke_rgba),
            width,
            cap,
            join,
            miter_limit: style.miter_limit.clamp(1.0, MAX_SANDBOX_MITER_LIMIT),
        })
    } else {
        None
    };
    let fill_rule = if flags & VECTOR_PATH_EVEN_ODD != 0 {
        FillRule::EvenOdd
    } else {
        FillRule::NonZero
    };
    Ok((fill, stroke, fill_rule))
}
